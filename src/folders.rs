//! Programs copied as a folder: extracted, moved, checked and deleted file by file, so whatever
//! the user or the program adds to the folder is never touched.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use crate::{
    error::{Error, Result, size_text},
    files::{self, Hashing, Progress},
    hash::Sha256,
    names::is_safe_file_name,
    state::{FILE_ATTRIBUTE_REPARSE_POINT, InnerPath, rename_durably},
};

/// For packages that come from the internet.
pub const MAX_DOWNLOADED_SIZE: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_FILES: usize = 20_000;
/// Every file wastes part of its last cluster, which reaches 64 KB on large drives.
const CLUSTER: u64 = 64 * 1024;

pub type Files = BTreeMap<InnerPath, Sha256>;

#[derive(Clone, Copy)]
pub struct Contents<'a> {
    pub files: &'a Files,
    /// Programs rewrite their settings, which belong to the user once they are copied.
    pub keeps_settings: bool,
}

impl<'a> Contents<'a> {
    pub fn is_settings(&self, path: &InnerPath) -> bool {
        self.keeps_settings && path.is_settings()
    }

    fn checked(self) -> impl Iterator<Item = (&'a InnerPath, &'a Sha256)> {
        self.files.iter().filter(move |(path, _)| !self.is_settings(path))
    }
}

/// A file that goes into a package.
pub struct Item {
    pub path: InnerPath,
    pub source: PathBuf,
    pub size: u64,
}

/// How to explain what goes wrong with the files that are being packed.
#[derive(Clone, Copy)]
pub struct SourceErrors {
    pub unreadable: fn(&Path, io::Error) -> Error,
    /// The size is no longer the one it was listed with.
    pub changed: fn(&Path) -> Error,
}

/// Writes a package that only depends on the names and the content, so equal folders have the same
/// SHA256.
pub fn pack(
    items: &[Item],
    target: impl Write + Seek,
    progress: Progress,
    SourceErrors { unreadable, changed }: SourceErrors,
    cancel: &AtomicBool,
) -> Result<Files> {
    let zip_error = |error: zip::result::ZipError| Error::LocalIo(io::Error::other(error));
    let mut writer = zip::ZipWriter::new(target);
    let mut files = Files::new();
    let mut done = 0;
    for Item { path, source, size } in items {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::default())
            .large_file(*size >= u32::MAX.into());
        writer.start_file(path.to_string(), options).map_err(zip_error)?;
        let file = File::open(source).map_err(|error| unreadable(source, error))?;
        // One byte more than expected is enough to notice that it grew.
        let mut reader = Hashing::new(file.take(size + 1));
        let copied = files::transfer(
            &mut reader,
            &mut writer,
            cancel,
            &mut |copied| progress(done + copied),
            |error| unreadable(source, error),
            Error::LocalIo,
        )?;
        if copied != *size {
            return Err(changed(source));
        }
        done += size;
        files.insert(path.clone(), reader.finish());
    }
    writer.finish().map_err(zip_error)?;
    Ok(files)
}

struct Entry {
    index: usize,
    path: InnerPath,
    size: u64,
}

pub struct Package {
    id: String,
    archive: zip::ZipArchive<File>,
    entries: Vec<Entry>,
    /// Already on the USB with the same content.
    unchanged: Files,
}

impl Package {
    pub fn open(path: &Path, id: &str, max_size: u64) -> Result<Self> {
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
        let package = Self { id: id.to_owned(), archive, entries, unchanged: Files::new() };
        if package.size() > max_size {
            return Err(invalid(id, format!("it declares {}", size_text(package.size()))));
        }
        Ok(package)
    }

    /// Finds which files do not have to be copied again, given the ones that this app copied.
    pub fn skip_unchanged(
        &mut self,
        folder: &Path,
        copied: &Files,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let id = &self.id;
        for Entry { index, path, size } in &self.entries {
            let Some(hash) = copied.get(path) else { continue };
            let entry = self.archive.by_index(*index).map_err(|error| invalid(id, error))?;
            let mut source = Hashing::new(entry.take(*size));
            files::transfer(
                &mut source,
                &mut io::sink(),
                cancel,
                &mut |_| {},
                |error| invalid(id, error),
                Error::LocalIo,
            )?;
            if source.finish() == *hash
                && files::usable_hash(&path.resolve(folder), cancel)? == Some(*hash)
            {
                self.unchanged.insert(path.clone(), *hash);
            }
        }
        Ok(())
    }

    fn pending(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| !self.unchanged.contains_key(&entry.path))
    }

    /// Of the files that have to be copied.
    pub fn size(&self) -> u64 {
        self.pending().fold(0, |total, entry| total.saturating_add(entry.size))
    }

    pub fn largest_file(&self) -> u64 {
        self.pending().map(|entry| entry.size).max().unwrap_or_default()
    }

    pub fn needed_space(&self) -> u64 {
        self.size().saturating_add(self.pending().count() as u64 * CLUSTER)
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
        let mut extracted = self.unchanged.clone();
        let mut done = 0;
        let is_pending = |entry: &&Entry| !self.unchanged.contains_key(&entry.path);
        for Entry { index, path, size } in self.entries.iter().filter(is_pending) {
            let target = path.resolve(folder);
            create_parent(&target)?;
            let mut output = File::create_new(target).map_err(Error::UsbIo)?;
            let entry = self.archive.by_index(*index).map_err(|error| invalid(id, error))?;
            let mut source = Hashing::new(entry.take(*size));
            files::copy(
                &mut source,
                &mut output,
                cancel,
                &mut |copied| copying(done + copied),
                |error| invalid(id, error),
                Error::UsbIo,
            )?;
            done += size;
            extracted.insert(path.clone(), source.finish());
        }
        done = 0;
        for Entry { path, size, .. } in self.entries.iter().filter(is_pending) {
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

/// Length of the single top folder that some packages wrap everything in.
fn common_root<'a>(mut names: impl Iterator<Item = &'a str>) -> usize {
    let Some((root, _)) = names.next().and_then(|name| name.split_once('/')) else { return 0 };
    let is_common = |name: &str| name.split_once('/').is_some_and(|(first, _)| first == root);
    if is_safe_file_name(root) && names.all(is_common) { root.len() + 1 } else { 0 }
}

pub fn is_intact(folder: &Path, contents: Contents, cancel: &AtomicBool) -> Result<bool> {
    for (path, hash) in contents.checked() {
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
    contents: Contents,
    cancel: &AtomicBool,
) -> Result<bool> {
    for (path, hash) in contents.checked() {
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
    contents: Contents,
    ours: &HashSet<String>,
    cancel: &AtomicBool,
) -> Result<Option<InnerPath>> {
    check_links(folder, contents.files.keys())?;
    for (path, hash) in contents.checked() {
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

/// The files of a folder that was copied, to pack them again.
pub fn items(folder: &Path, files: &Files) -> Result<Vec<Item>> {
    check_links(folder, files.keys())?;
    let item = |path: &InnerPath| {
        let source = path.resolve(folder);
        let size = fs::symlink_metadata(&source).map_err(Error::UsbIo)?.len();
        Ok(Item { path: path.clone(), source, size })
    };
    files.keys().map(item).collect()
}

/// The first file that is about to be replaced and does not have the content that was copied.
pub fn edited_file(
    partial: &Path,
    folder: &Path,
    copied: &Files,
    cancel: &AtomicBool,
) -> Result<Option<InnerPath>> {
    for (path, hash) in copied {
        if exists(&path.resolve(partial))?
            && files::usable_hash(&path.resolve(folder), cancel)?.is_some_and(|now| now != *hash)
        {
            return Ok(Some(path.clone()));
        }
    }
    Ok(None)
}

/// Moves the files that are still in the partial copy, so it can be repeated after a failure.
pub fn move_into(partial: &Path, folder: &Path, contents: Contents) -> Result<()> {
    let files = contents.files;
    check_links(folder, files.keys())?;
    for path in files.keys() {
        check_not_in_use(&path.resolve(folder))
            .map_err(|error| Error::replacing(error, folder, path))?;
    }
    // Settings go first: `is_intact` ignores them, so recovery would not notice one left behind.
    let (settings, others): (Vec<_>, Vec<_>) =
        files.keys().partition(|path| contents.is_settings(path));
    for path in settings.into_iter().chain(others) {
        let (from, to) = (path.resolve(partial), path.resolve(folder));
        if !exists(&from)? || (contents.is_settings(path) && exists(&to)?) {
            continue;
        }
        create_parent(&to)?;
        rename_durably(&from, &to).map_err(|error| Error::replacing(error, folder, path))?;
    }
    Ok(())
}

/// Takes back the files that `move_into` had already moved, except the ones in `ours`.
pub fn undo_move(partial: &Path, folder: &Path, contents: Contents, ours: &HashSet<String>) {
    let is_moved = |path: &InnerPath| exists(&path.resolve(partial)).is_ok_and(|exists| !exists);
    if !partial.is_dir() || check_links(folder, contents.files.keys()).is_err() {
        return;
    }
    let never = AtomicBool::new(false);
    let moved: BTreeSet<_> = contents
        .checked()
        .filter(|(path, _)| !ours.contains(&path.key()) && is_moved(path))
        .filter(|(path, hash)| {
            files::usable_hash(&path.resolve(folder), &never)
                .is_ok_and(|found| found == Some(**hash))
        })
        .map(|(path, _)| path.clone())
        .collect();
    delete(folder, moved, &Files::new());
}

/// Returns the files that could not be deleted. Folders stay while they contain anything else.
/// One with a hash is forgotten instead when its content changed: it is no longer ours.
pub fn delete(
    folder: &Path,
    mut files: BTreeSet<InnerPath>,
    hashes: &Files,
) -> BTreeSet<InnerPath> {
    if check_links(folder, files.iter()).is_err() {
        return files;
    }
    let parents = parents(folder, files.iter());
    let never = AtomicBool::new(false);
    files.retain(|path| {
        let target = path.resolve(folder);
        if let Some(hash) = hashes.get(path) {
            match files::usable_hash(&target, &never) {
                Ok(Some(found)) if found == *hash => {}
                Ok(_) => return false,
                Err(_) => return true,
            }
        }
        match fs::remove_file(target) {
            Ok(()) => false,
            Err(error) => error.kind() != io::ErrorKind::NotFound,
        }
    });
    for parent in parents.iter().rev() {
        // This only succeeds with an empty folder.
        let _ = fs::remove_dir(parent);
    }
    files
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
        let package = Package::open(&path, "Some.App", MAX_DOWNLOADED_SIZE)?;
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
