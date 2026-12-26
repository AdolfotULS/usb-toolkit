use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::SystemTime,
};

use tempfile::NamedTempFile;

use crate::{
    drives::free_space,
    error::{Error, Result, size_text},
    files::{self, Progress},
    folders::{self, Files, Item, SourceErrors},
    hash::Sha256,
    http::HttpClient,
    mirrors::Source,
};

/// Besides the versions in use, one more stays for a second USB that is behind.
const EXTRA_VERSIONS: usize = 1;
/// Mirrors only serve small tools, and the size inside their packages is untrusted.
const MAX_PACKAGED_FILE: u64 = 256 * 1024 * 1024;

pub struct Packed {
    pub path: PathBuf,
    pub sha256: Sha256,
    pub files: Files,
}

/// Installers saved on this PC as `<program>/<SHA256>`.
pub struct Cache {
    folder: PathBuf,
}

impl Cache {
    pub fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    pub fn contains(&self, id: &str, hash: Sha256) -> bool {
        self.path(id, hash).is_file()
    }

    pub fn find(&self, id: &str, hash: Sha256, cancel: &AtomicBool) -> Result<Option<PathBuf>> {
        let path = self.path(id, hash);
        if !path.is_file() {
            return Ok(None);
        }
        if files::hash_from_disk(&path, cancel, &mut |_| {}, Error::LocalIo)? == hash {
            return Ok(Some(path));
        }
        fs::remove_file(path).map_err(Error::LocalIo)?;
        Ok(None)
    }

    pub fn download(
        &self,
        http: &HttpClient,
        id: &str,
        source: &Source,
        check_size: &dyn Fn(u64) -> Result<()>,
        progress: &mut dyn FnMut(u64, Option<u64>),
        cancel: &AtomicBool,
    ) -> Result<PathBuf> {
        let mut temporary = self.temporary(id)?;
        let download = http.get(&source.url)?;
        let length = download.length;
        let web_page = download.is_web_page.then(|| download.host.clone());
        if let Some(needed) = length {
            if source.entry.is_none() {
                check_size(needed)?;
            }
            self.check_space(needed)?;
        }
        let mut hash =
            download.save(&mut temporary, u64::MAX, cancel, &mut |done| progress(done, length))?;
        if let Some(entry) = &source.entry {
            temporary = self.extract(id, &temporary, entry, check_size, cancel)?;
            hash = files::hash_from_disk(temporary.path(), cancel, &mut |_| {}, Error::LocalIo)?;
        }
        if hash != source.sha256 {
            if let Some(host) = web_page {
                return Err(Error::WebPage { host });
            }
            return Err(Error::HashMismatch(id.to_owned()));
        }
        self.keep(id, hash, temporary)
    }

    fn extract(
        &self,
        id: &str,
        package: &NamedTempFile,
        entry: &str,
        check_size: &dyn Fn(u64) -> Result<()>,
        cancel: &AtomicBool,
    ) -> Result<NamedTempFile> {
        let invalid = |detail: String| Error::InvalidPackage { id: id.to_owned(), detail };
        let package = package.reopen().map_err(Error::LocalIo)?;
        let mut archive =
            zip::ZipArchive::new(package).map_err(|error| invalid(error.to_string()))?;
        let entry = archive.by_name(entry).map_err(|error| invalid(error.to_string()))?;
        let size = entry.size();
        if size > MAX_PACKAGED_FILE {
            return Err(invalid(format!("it declares a file of {}", size_text(size))));
        }
        check_size(size)?;
        self.check_space(size)?;
        let mut temporary = self.temporary(id)?;
        files::copy(
            // The declared size is untrusted, so it also limits what is written.
            &mut entry.take(size),
            temporary.as_file_mut(),
            cancel,
            &mut |_| {},
            |error| invalid(error.to_string()),
            Error::LocalIo,
        )?;
        Ok(temporary)
    }

    fn check_space(&self, needed: u64) -> Result<()> {
        let free = free_space(&self.folder).map_err(Error::LocalIo)?;
        if free < needed { Err(Error::NoLocalSpace { needed, free }) } else { Ok(()) }
    }

    pub fn preserve(
        &self,
        id: &str,
        hash: Sha256,
        source: &Path,
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let mut temporary = self.temporary(id)?;
        let mut source = File::open(source).map_err(Error::UsbIo)?;
        files::copy(
            &mut source,
            temporary.as_file_mut(),
            cancel,
            progress,
            Error::UsbIo,
            Error::LocalIo,
        )?;
        let copied = files::hash_from_disk(temporary.path(), cancel, &mut |_| {}, Error::LocalIo)?;
        if copied != hash {
            return Err(Error::DamagedCopy);
        }
        self.keep(id, hash, temporary).map(drop)
    }

    /// Saves a folder as one package. The callback checks the source once it was completely read.
    pub fn pack(
        &self,
        id: &str,
        items: &[Item],
        progress: Progress,
        errors: SourceErrors,
        check_source: impl FnOnce() -> Result<()>,
        cancel: &AtomicBool,
    ) -> Result<Packed> {
        let mut temporary = self.temporary(id)?;
        self.check_space(items.iter().fold(0, |total, item| total.saturating_add(item.size)))?;
        let files = folders::pack(items, temporary.as_file_mut(), progress, errors, cancel)?;
        check_source()?;
        let sha256 = files::hash_from_disk(temporary.path(), cancel, &mut |_| {}, Error::LocalIo)?;
        let path = self.keep(id, sha256, temporary)?;
        Ok(Packed { path, sha256, files })
    }

    pub fn prune(&self, id: &str, in_use: &[Sha256]) {
        let in_use: Vec<_> = in_use.iter().map(Sha256::to_string).collect();
        let mut others: Vec<_> = fs::read_dir(self.program_folder(id))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| !in_use.iter().any(|name| entry.file_name() == name.as_str()))
            .collect();
        others.sort_by_key(|entry| {
            let modified = entry.metadata().and_then(|metadata| metadata.modified());
            std::cmp::Reverse(modified.unwrap_or(SystemTime::UNIX_EPOCH))
        });
        for entry in others.into_iter().skip(EXTRA_VERSIONS) {
            // Old versions only waste space, so failing to delete one is not worth an error.
            let _ = fs::remove_file(entry.path());
        }
    }

    fn keep(&self, id: &str, hash: Sha256, temporary: NamedTempFile) -> Result<PathBuf> {
        let path = self.path(id, hash);
        temporary.as_file().sync_all().map_err(Error::LocalIo)?;
        temporary.persist(&path).map_err(|error| Error::LocalIo(error.error))?;
        Ok(path)
    }

    fn temporary(&self, id: &str) -> Result<NamedTempFile> {
        let folder = self.program_folder(id);
        fs::create_dir_all(&folder).map_err(Error::LocalIo)?;
        NamedTempFile::new_in(folder).map_err(Error::LocalIo)
    }

    fn path(&self, id: &str, hash: Sha256) -> PathBuf {
        self.program_folder(id).join(hash.to_string())
    }

    fn program_folder(&self, id: &str) -> PathBuf {
        self.folder.join(id.to_lowercase())
    }
}
