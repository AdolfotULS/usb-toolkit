//! The user's own files and folders on this PC, copied to `Tools\Custom\<name>`.

use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Serialize};

use crate::{
    cache::{Cache, Packed},
    clock::local_date,
    error::{Error, Result},
    files::{self, Hashing, Progress},
    folders::{Files, Item, MAX_FILES, SourceErrors},
    names::{is_safe_file_name, own_id},
    state::InnerPath,
};

const KIND: &str = "local";
const UNKNOWN_DATE: &str = "Unknown date";
const MAX_DEPTH: usize = 70;

/// Saved only on this PC: the USB never learns where its files come from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalTool {
    pub name: String,
    pub source: PathBuf,
    pub selected: bool,
}

impl LocalTool {
    pub fn new(source: PathBuf) -> Result<Self> {
        let invalid = |detail: &str| Error::InvalidSource {
            path: source.display().to_string(),
            detail: detail.to_owned(),
        };
        let is_file = fs::metadata(&source).map_err(|error| unavailable(&source, error))?.is_file();
        let name = if is_file { source.file_stem() } else { source.file_name() };
        let name = name.ok_or_else(|| invalid("it is a whole drive"))?.to_str();
        let name = name.filter(|name| source.to_str().is_some() && is_safe_file_name(name));
        let name = name.ok_or_else(|| invalid("its name cannot be used on the USB drive"))?;
        Ok(Self { name: name.to_owned(), source: source.clone(), selected: true })
    }

    pub fn id(&self) -> String {
        id_of(&self.name)
    }

    pub fn is_valid(&self, id: &str) -> bool {
        is_safe_file_name(&self.name) && self.id() == id
    }
}

pub fn id_of(name: &str) -> String {
    own_id(KIND, name)
}

/// A change on the USB in one of these is work of the user, so it is never overwritten silently.
pub fn is_local(id: &str) -> bool {
    id.to_lowercase().starts_with("usb-toolkit.local.")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// The date of the newest file. Only the content decides whether there are changes.
    pub version: String,
    pub files: Files,
}

pub fn scan(
    source: &Path,
    usb: &Path,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<Snapshot> {
    let listing = Listing::read(source, usb, cancel)?;
    let total = listing.size();
    let mut files = Files::new();
    let mut done = 0;
    for Item { path, source, size } in &listing.items {
        let file = fs::File::open(source).map_err(|error| unavailable(source, error))?;
        let mut reader = Hashing::new(file);
        done += files::transfer(
            &mut reader,
            &mut io::sink(),
            cancel,
            &mut |read| progress(done + read, total.max(done + size)),
            |error| unavailable(source, error),
            Error::LocalIo,
        )?;
        files.insert(path.clone(), reader.finish());
    }
    Ok(Snapshot { version: listing.version(), files })
}

pub fn pack(
    cache: &Cache,
    id: &str,
    source: &Path,
    usb: &Path,
    report: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<(String, Packed)> {
    let listing = Listing::read(source, usb, cancel)?;
    let total = listing.size();
    let progress: Progress = &mut |done| report(done, total);
    let packed = cache.pack(
        id,
        &listing.items,
        progress,
        SourceErrors { unreadable: unavailable, changed },
        || {
            let is_same = Listing::read(source, usb, cancel)?.marks == listing.marks;
            if is_same { Ok(()) } else { Err(changed(source)) }
        },
        cancel,
    )?;
    Ok((listing.version(), packed))
}

struct Listing {
    items: Vec<Item>,
    /// Path, size and date of every file, to notice changes while they are being read.
    marks: Vec<(InnerPath, u64, u64)>,
}

impl Listing {
    fn read(source: &Path, usb: &Path, cancel: &AtomicBool) -> Result<Self> {
        let metadata = fs::symlink_metadata(source).map_err(|error| unavailable(source, error))?;
        if metadata.file_type().is_symlink() {
            return Err(Error::SourceIsLink(source.display().to_string()));
        }
        check_outside(source, usb)?;
        let mut listing = Self { items: Vec::new(), marks: Vec::new() };
        if metadata.is_file() {
            let name = source.file_name().unwrap_or_default();
            listing.add(source, name.to_str(), &metadata)?;
        } else {
            listing.add_folder(source, "", 0, cancel)?;
        }
        if listing.items.is_empty() {
            return Err(invalid(source, "it contains no files"));
        }
        listing.items.sort_by(|left, right| left.path.cmp(&right.path));
        listing.marks.sort();
        Ok(listing)
    }

    fn add_folder(
        &mut self,
        folder: &Path,
        prefix: &str,
        depth: usize,
        cancel: &AtomicBool,
    ) -> Result<()> {
        files::check_cancelled(cancel)?;
        if depth > MAX_DEPTH {
            return Err(invalid(folder, "it has too many levels of folders"));
        }
        for entry in fs::read_dir(folder).map_err(|error| unavailable(folder, error))? {
            let entry = entry.map_err(|error| unavailable(folder, error))?;
            let path = entry.path();
            let metadata =
                fs::symlink_metadata(&path).map_err(|error| unavailable(&path, error))?;
            let name = entry.file_name().to_str().map(|name| format!("{prefix}{name}"));
            if metadata.file_type().is_symlink() {
                return Err(Error::SourceIsLink(path.display().to_string()));
            } else if metadata.is_dir() {
                let name = name.ok_or_else(|| invalid_name(&path))?;
                self.add_folder(&path, &format!("{name}/"), depth + 1, cancel)?;
            } else {
                self.add(&path, name.as_deref(), &metadata)?;
            }
        }
        Ok(())
    }

    fn add(&mut self, source: &Path, name: Option<&str>, metadata: &fs::Metadata) -> Result<()> {
        let path = name.and_then(|name| InnerPath::try_from(name.to_owned()).ok());
        let path = path.ok_or_else(|| invalid_name(source))?;
        if self.items.len() == MAX_FILES {
            return Err(invalid(source, &format!("the folder has more than {MAX_FILES} files")));
        }
        self.marks.push((path.clone(), metadata.len(), metadata.last_write_time()));
        self.items.push(Item { path, source: source.to_owned(), size: metadata.len() });
        Ok(())
    }

    fn size(&self) -> u64 {
        self.items.iter().map(|item| item.size).sum()
    }

    fn version(&self) -> String {
        let newest = self.marks.iter().map(|(.., date)| *date).max();
        newest.and_then(local_date).unwrap_or_else(|| UNKNOWN_DATE.to_owned())
    }
}

/// Resolves links and other names of the same drive before comparing.
fn check_outside(source: &Path, usb: &Path) -> Result<()> {
    let real_source = fs::canonicalize(source).map_err(|error| unavailable(source, error))?;
    let real_usb = fs::canonicalize(usb).map_err(Error::UsbIo)?;
    if real_source.starts_with(&real_usb) || real_usb.starts_with(&real_source) {
        return Err(Error::SourceOnUsb(source.display().to_string()));
    }
    Ok(())
}

fn unavailable(path: &Path, error: io::Error) -> Error {
    Error::SourceUnavailable { path: path.display().to_string(), detail: error.to_string() }
}

fn changed(path: &Path) -> Error {
    Error::SourceChanged(path.display().to_string())
}

fn invalid(path: &Path, detail: &str) -> Error {
    Error::InvalidSource { path: path.display().to_string(), detail: detail.to_owned() }
}

fn invalid_name(path: &Path) -> Error {
    invalid(path, "its name or path is too long or cannot be used on the USB drive")
}
