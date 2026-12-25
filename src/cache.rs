use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::SystemTime,
};

use tempfile::NamedTempFile;

use crate::{
    drives::free_space,
    error::{Error, Result},
    files::{self, Progress},
    hash::Sha256,
    http::HttpClient,
    manifest::Installer,
};

/// Besides the versions in use, one more stays for a second USB that is behind.
const EXTRA_VERSIONS: usize = 1;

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
        installer: &Installer,
        check_size: &dyn Fn(u64) -> Result<()>,
        progress: &mut dyn FnMut(u64, Option<u64>),
        cancel: &AtomicBool,
    ) -> Result<PathBuf> {
        let mut temporary = self.temporary(id)?;
        let download = http.get(&installer.url)?;
        let length = download.length;
        if let Some(needed) = length {
            check_size(needed)?;
            let free = free_space(&self.folder).map_err(Error::LocalIo)?;
            if free < needed {
                return Err(Error::NoLocalSpace { needed, free });
            }
        }
        let hash =
            download.save(&mut temporary, u64::MAX, cancel, &mut |done| progress(done, length))?;
        if hash != installer.sha256 {
            return Err(Error::HashMismatch(id.to_owned()));
        }
        self.keep(id, hash, temporary)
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
