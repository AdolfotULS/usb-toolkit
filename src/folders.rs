//! Programs copied as a folder: extracted, moved, checked and deleted file by file, so whatever
//! the user or the program adds to the folder is never touched.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use sha2::Digest;

use crate::{
    error::{Error, Result, size_text},
    files::{self, Progress},
    hash::Sha256,
    names::is_safe_file_name,
    state::{FILE_ATTRIBUTE_REPARSE_POINT, InnerPath, rename_durably},
};

const MAX_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FILES: usize = 20_000;
/// Every file wastes part of its last cluster, which reaches 64 KB on large drives.
const CLUSTER: u64 = 64 * 1024;

pub type Files = BTreeMap<InnerPath, Sha256>;

struct Entry {
    index: usize,
    path: InnerPath,
    size: u64,
}

pub struct Package {
    id: String,
    archive: zip::ZipArchive<File>,
    entries: Vec<Entry>,
}

impl Package {
    pub fn open(path: &Path, id: &str) -> Result<Self> {
        let file = File::open(path).map_err(Error::LocalIo)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|error| invalid(id, error))?;
        let mut found = Vec::new();
        for index in 0..archive.len() {
            let entry = archive.by_index_raw(index).map_err(|error| invalid(id, error))?;
            if entry.is_symlink() {
                return Err(invalid(id, "it contains a link"));
            }
            if !entry.is_dir() {
                let name = entry.name().map_err(|error| invalid(id, error))?.into_owned();
                found.push((index, name, entry.size()));
            }
        }
        let root = common_root(found.iter().map(|(_, name, _)| name.as_str()));
        let entries = found
            .into_iter()
            .map(|(index, name, size)| {
                let path = InnerPath::try_from(name[root..].to_owned());
                Ok(Entry { index, path: path.map_err(|error| invalid(id, error))?, size })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut keys = HashSet::new();
        if entries.is_empty() || entries.len() > MAX_FILES {
            return Err(invalid(id, format!("it contains {} files", entries.len())));
        }
        if let Some(entry) = entries.iter().find(|entry| !keys.insert(entry.path.key())) {
            return Err(invalid(id, format!("repeated file: {}", entry.path)));
        }
        let package = Self { id: id.to_owned(), archive, entries };
        if package.size() > MAX_SIZE {
            return Err(invalid(id, format!("it declares {}", size_text(package.size()))));
        }
        Ok(package)
    }

    pub fn size(&self) -> u64 {
        self.entries.iter().fold(0, |total, entry| total.saturating_add(entry.size))
    }

    pub fn needed_space(&self) -> u64 {
        self.size() + self.entries.len() as u64 * CLUSTER
    }

    pub fn extract(
        &mut self,
        folder: &Path,
        copying: Progress,
        verifying: Progress,
        cancel: &AtomicBool,
    ) -> Result<Files> {
        let id = &self.id;
        fs::create_dir(folder).map_err(Error::UsbIo)?;
        let mut extracted = Files::new();
        let mut done = 0;
        for Entry { index, path, size } in &self.entries {
            let target = path.resolve(folder);
            create_parent(&target)?;
            let mut output = File::create_new(target).map_err(Error::UsbIo)?;
            let entry = self.archive.by_index(*index).map_err(|error| invalid(id, error))?;
            let mut source = Hashing { source: entry.take(*size), hasher: sha2::Sha256::new() };
            files::copy(
                &mut source,
                &mut output,
                cancel,
                &mut |copied| copying(done + copied),
                |error| invalid(id, error),
                Error::UsbIo,
            )?;
            done += size;
            extracted.insert(path.clone(), <[u8; 32]>::from(source.hasher.finalize()).into());
        }
        done = 0;
        for Entry { path, size, .. } in &self.entries {
            let mut verified = |read| verifying(done + read);
            let target = path.resolve(folder);
            let hash = files::hash_from_disk(&target, cancel, &mut verified, Error::UsbIo)?;
            if extracted.get(path) != Some(&hash) {
                return Err(Error::DamagedCopy);
            }
            done += size;
        }
        Ok(extracted)
    }
}

struct Hashing<R> {
    source: R,
    hasher: sha2::Sha256,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(buffer)?;
        self.hasher.update(&buffer[..count]);
        Ok(count)
    }
}

/// Length of the single top folder that some packages wrap everything in.
fn common_root<'a>(mut names: impl Iterator<Item = &'a str>) -> usize {
    let Some((root, _)) = names.next().and_then(|name| name.split_once('/')) else { return 0 };
    let is_common = |name: &str| name.split_once('/').is_some_and(|(first, _)| first == root);
    if is_safe_file_name(root) && names.all(is_common) { root.len() + 1 } else { 0 }
}

/// Settings are ignored: programs rewrite them, and they belong to the user from then on.
pub fn is_intact(folder: &Path, files: &Files, cancel: &AtomicBool) -> Result<bool> {
    for (path, hash) in checked(files) {
        if files::usable_hash(&path.resolve(folder), cancel)? != Some(*hash) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether every file is either already in its place or still complete in the partial copy.
pub fn can_finish(
    partial: &Path,
    folder: &Path,
    files: &Files,
    cancel: &AtomicBool,
) -> Result<bool> {
    for (path, hash) in checked(files) {
        if files::usable_hash(&path.resolve(partial), cancel)? != Some(*hash)
            && files::usable_hash(&path.resolve(folder), cancel)? != Some(*hash)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What has to be moved away first: a file where a folder is needed, or the opposite. Renaming
/// would fail halfway. The path is relative to `folder`, and empty when it is `folder` itself.
pub fn obstruction(folder: &Path, files: &Files) -> Result<Option<String>> {
    let metadata = |path: &Path| match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::UsbIo(error)),
    };
    for parent in parents(folder, files.keys()) {
        if metadata(&parent)?.is_some_and(|metadata| metadata.is_file()) {
            let inner = parent.strip_prefix(folder).unwrap_or(&parent);
            return Ok(Some(inner.display().to_string().replace('\\', "/")));
        }
    }
    for path in files.keys() {
        if metadata(&path.resolve(folder))?.is_some_and(|metadata| !metadata.is_file()) {
            return Ok(Some(path.to_string()));
        }
    }
    Ok(None)
}

/// The first file that exists, is not one of `ours` and has other content.
pub fn foreign_file(
    folder: &Path,
    files: &Files,
    ours: &HashSet<String>,
    cancel: &AtomicBool,
) -> Result<Option<InnerPath>> {
    check_links(folder, files.keys())?;
    for (path, hash) in checked(files) {
        let target = path.resolve(folder);
        if !ours.contains(&path.key())
            && exists(&target)?
            && files::usable_hash(&target, cancel)? != Some(*hash)
        {
            return Ok(Some(path.clone()));
        }
    }
    Ok(None)
}

/// Moves the files that are still in the partial copy, so it can be repeated after a failure.
pub fn move_into(partial: &Path, folder: &Path, files: &Files) -> Result<()> {
    check_links(folder, files.keys())?;
    for path in files.keys() {
        check_not_in_use(&path.resolve(folder))
            .map_err(|error| Error::replacing(error, folder, path))?;
    }
    // Settings go first: `is_intact` ignores them, so recovery would not notice one left behind.
    let (settings, others): (Vec<_>, Vec<_>) = files.keys().partition(|path| path.is_settings());
    for path in settings.into_iter().chain(others) {
        let (from, to) = (path.resolve(partial), path.resolve(folder));
        if !exists(&from)? || (path.is_settings() && exists(&to)?) {
            continue;
        }
        create_parent(&to)?;
        rename_durably(&from, &to).map_err(|error| Error::replacing(error, folder, path))?;
    }
    Ok(())
}

/// Takes back the files that `move_into` had already moved, except the ones in `ours`.
pub fn undo_move(partial: &Path, folder: &Path, files: &Files, ours: &HashSet<String>) {
    let is_moved = |path: &InnerPath| exists(&path.resolve(partial)).is_ok_and(|exists| !exists);
    if !partial.is_dir() || check_links(folder, files.keys()).is_err() {
        return;
    }
    let never = AtomicBool::new(false);
    let moved: BTreeSet<_> = checked(files)
        .filter(|(path, _)| !ours.contains(&path.key()) && is_moved(path))
        .filter(|(path, hash)| {
            files::usable_hash(&path.resolve(folder), &never)
                .is_ok_and(|found| found == Some(**hash))
        })
        .map(|(path, _)| path.clone())
        .collect();
    delete(folder, moved);
}

/// Returns the files that could not be deleted. Folders stay while they contain anything else.
pub fn delete(folder: &Path, mut files: BTreeSet<InnerPath>) -> BTreeSet<InnerPath> {
    if check_links(folder, files.iter()).is_err() {
        return files;
    }
    let parents = parents(folder, files.iter());
    files.retain(|path| match fs::remove_file(path.resolve(folder)) {
        Ok(()) => false,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    });
    for parent in parents.iter().rev() {
        // This only succeeds with an empty folder.
        let _ = fs::remove_dir(parent);
    }
    files
}

fn checked(files: &Files) -> impl Iterator<Item = (&InnerPath, &Sha256)> {
    files.iter().filter(|(path, _)| !path.is_settings())
}

/// A folder always comes before the ones inside it.
fn parents<'a>(folder: &Path, files: impl Iterator<Item = &'a InnerPath>) -> BTreeSet<PathBuf> {
    files
        .flat_map(|path| {
            let target = path.resolve(folder);
            let inner = target.ancestors().skip(1).take_while(|parent| parent.starts_with(folder));
            inner.map(Path::to_owned).collect::<Vec<_>>()
        })
        .collect()
}

/// A link inside the folder would redirect writes and deletions outside of it.
fn check_links<'a>(folder: &Path, files: impl Iterator<Item = &'a InnerPath>) -> Result<()> {
    for parent in parents(folder, files) {
        match fs::symlink_metadata(&parent) {
            Ok(metadata) if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return Err(Error::LinkedFolder(parent.display().to_string()));
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(Error::UsbIo(error));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Finding a program that is running before the first move avoids a mix of two versions.
fn check_not_in_use(path: &Path) -> io::Result<()> {
    match OpenOptions::new().write(true).open(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn create_parent(path: &Path) -> Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all).map_err(Error::UsbIo)
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::UsbIo(error)),
    }
}

fn invalid(id: &str, detail: impl ToString) -> Error {
    Error::InvalidPackage { id: id.to_owned(), detail: detail.to_string() }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn open(names: &[&str]) -> Result<Vec<String>> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("package.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        for name in names {
            writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(b"content").unwrap();
        }
        writer.finish().unwrap();
        let package = Package::open(&path, "Some.App")?;
        Ok(package.entries.iter().map(|entry| entry.path.to_string()).collect())
    }

    #[test]
    fn removes_only_a_folder_that_wraps_everything() {
        assert_eq!(open(&["app/a.exe", "app/lib/b.dll"]).unwrap(), ["a.exe", "lib/b.dll"]);
        assert_eq!(open(&["app/a.exe", "b.dll"]).unwrap(), ["app/a.exe", "b.dll"]);
        assert_eq!(open(&["app/a.exe", "lib/b.dll"]).unwrap(), ["app/a.exe", "lib/b.dll"]);
        assert_eq!(open(&["a.exe"]).unwrap(), ["a.exe"]);
    }

    #[test]
    fn rejects_dangerous_packages() {
        for names in [
            &["../a.exe"][..],
            &["a.exe", "lib/../../b.dll"],
            &["a.exe", "/b.dll"],
            &["a.exe", "C:/b.dll"],
            &["a.exe", "lib\\..\\b.dll"],
            &["a.exe", "nul"],
            &["a.exe", "A.EXE"],
            &[],
        ] {
            assert!(matches!(open(names), Err(Error::InvalidPackage { .. })), "{names:?}");
        }
    }
}
