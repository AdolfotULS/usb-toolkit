//! Intel RST drivers, taken from the setup files that the user downloads from Intel.
//!
//! Intel rejects automatic downloads. The setup is only run to extract its drivers, never to
//! install them, and only after the user confirms it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, File, OpenOptions},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use serde::{Deserialize, Serialize};

use crate::{
    cache::Cache,
    elevated,
    error::{Error, Result},
    files,
    folders::{Item, MAX_FILES, SourceErrors},
    hash::Sha256,
    names::{OWN_ID_PREFIX, is_valid_version},
    signature,
    starter::Group,
    state::{FILE_ATTRIBUTE_REPARSE_POINT, InnerPath, RST_FOLDER, ToolPath},
    version,
};

pub const DOWNLOAD_PAGE: &str = "https://www.intel.com/content/www/us/en/support/products/55005/technologies/intel-rapid-storage-technology-intel-rst.html";
const SIGNER: &str = "Intel Corporation";
const MAX_INF_SIZE: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 20;
/// Setup classes of the storage controllers, the only drivers that “Load driver” needs.
const STORAGE_CLASSES: [&str; 2] =
    ["4D36E97B-E325-11CE-BFC1-08002BE10318", "4D36E96A-E325-11CE-BFC1-08002BE10318"];

/// The known branches and the PCs they are for, from the pages of Intel and Dell.
pub const BRANCHES: [(u32, &str); 5] = [
    (17, "PCs with 100, 200 and 300 series chipsets"),
    (18, "11th generation and some 10th generation PCs"),
    (19, "11th to 13th generation (19.2 only up to the 12th)"),
    (20, "12th to 15th generation"),
    (21, "Core Ultra Series 3, not confirmed by Intel"),
];

pub fn compatible_with(major: u32) -> Option<&'static str> {
    BRANCHES.iter().find(|(known, _)| *known == major).map(|(_, text)| *text)
}

pub fn id_of(major: u32) -> String {
    format!("{OWN_ID_PREFIX}rst.{major}")
}

pub fn branch_of(id: &str) -> Option<u32> {
    let major = id.strip_prefix(OWN_ID_PREFIX)?.strip_prefix("rst.")?.parse().ok()?;
    (id_of(major) == id).then_some(major)
}

pub fn path_of(major: u32) -> ToolPath {
    ToolPath { group: Group::Drivers, file_name: format!("{RST_FOLDER}/{major}") }
}

/// The last version of a branch that was imported. Saved only on this PC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub major: u32,
    pub version: String,
    /// Of the package in the cache.
    pub sha256: Sha256,
    pub selected: bool,
}

impl Branch {
    pub fn is_valid(&self, id: &str) -> bool {
        id_of(self.major) == id && is_valid_version(&self.version)
    }
}

/// A setup file that Intel signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    pub path: PathBuf,
    pub version: String,
}

type Inspect = dyn Fn(&File, &Path) -> Result<String> + Send + Sync;
type Extract = dyn Fn(&Path, &Path, &AtomicBool) -> Result<u32> + Send + Sync;

/// What Windows does with a setup file; tests replace it because Intel's files are not public.
#[derive(Clone)]
pub struct Tools {
    /// Checks the signature and returns the version inside the file.
    pub inspect: Arc<Inspect>,
    /// Extracts the drivers to a folder that does not exist yet and returns the exit code.
    pub extract: Arc<Extract>,
}

impl Default for Tools {
    fn default() -> Self {
        Self { inspect: Arc::new(inspect), extract: Arc::new(extract) }
    }
}

fn inspect(file: &File, path: &Path) -> Result<String> {
    let signer = signature::signer(file, path)?;
    if signer != SIGNER {
        return Err(Error::OtherSigner { path: path.display().to_string(), signer });
    }
    signature::file_version(path).ok_or_else(|| Error::InvalidSetup {
        path: path.display().to_string(),
        detail: "it does not say its version".into(),
    })
}

fn extract(setup: &Path, folder: &Path, cancel: &AtomicBool) -> Result<u32> {
    // Windows does not allow quotes in a path, so they cannot be closed early.
    elevated::run(setup, &format!("-extractdrivers \"{}\"", folder.display()), cancel)
}

impl Tools {
    pub fn check(&self, path: &Path) -> Result<Setup> {
        let file = open_locked(path).map_err(|error| unavailable(path, error))?;
        Ok(Setup { path: path.to_owned(), version: (self.inspect)(&file, path)? })
    }

    /// Runs the setup to extract its drivers and saves them in the cache. `imported` has the
    /// version of every branch that this PC already has.
    pub fn import(
        &self,
        cache: &Cache,
        source: &Path,
        imported: &BTreeMap<u32, String>,
        cancel: &AtomicBool,
    ) -> Result<Branch> {
        // Alone in a new folder, it cannot load a library that someone left next to the original.
        let folder = tempfile::Builder::new()
            .prefix("usb-toolkit-rst-")
            .tempdir()
            .map_err(Error::LocalIo)?;
        let setup = folder.path().join("SetupRST.exe");
        // Keeps the mark of the web, so Windows can still warn about the file.
        fs::copy(source, &setup).map_err(|error| unavailable(source, error))?;
        files::check_cancelled(cancel)?;
        let file = open_locked(&setup).map_err(Error::LocalIo)?;
        let version = (self.inspect)(&file, &setup).map_err(|error| error.about(source))?;
        let extracted = folder.path().join("drivers");
        let code = (self.extract)(&setup, &extracted, cancel)?;
        // Until here nobody could replace the file that was checked.
        drop(file);
        files::check_cancelled(cancel)?;

        let drivers = Drivers::read(&extracted).map_err(|error| match error {
            Error::InvalidDrivers(detail) if code != 0 => {
                Error::InvalidDrivers(format!("{detail}; the setup ended with code {code}"))
            }
            error => error,
        })?;
        let version = drivers.version_for(version);
        let major = major_of(&version)?;
        if let Some(newer) = imported.get(&major)
            && version::compare(&version, newer).is_lt()
        {
            return Err(Error::OlderSetup { version, imported: newer.clone() });
        }
        let errors = SourceErrors {
            unreadable: |_, error| Error::LocalIo(error),
            changed: |path| Error::SourceChanged(path.display().to_string()),
        };
        let packed =
            cache.pack(&id_of(major), &drivers.items, &mut |_| {}, errors, || Ok(()), cancel)?;
        Ok(Branch { major, version, sha256: packed.sha256, selected: true })
    }
}

/// Others can read and run the file, but not change, replace or delete it.
fn open_locked(path: &Path) -> std::io::Result<File> {
    const FILE_SHARE_READ: u32 = 1;
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)
}

fn unavailable(path: &Path, error: std::io::Error) -> Error {
    Error::InvalidSetup { path: path.display().to_string(), detail: error.to_string() }
}

fn major_of(version: &str) -> Result<u32> {
    let major = version.split('.').next().and_then(|major| major.parse().ok());
    major.ok_or_else(|| Error::InvalidDrivers(format!("the version {version} is not valid")))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Vmd,
    NonVmd,
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Vmd => "VMD",
            Self::NonVmd => "Non-VMD",
        })
    }
}

struct Drivers {
    items: Vec<Item>,
    version: String,
}

/// A folder with a storage driver.
struct Package {
    /// Relative to the extracted folder.
    parts: Vec<String>,
    folder: PathBuf,
    kind: Kind,
    version: String,
}

impl Drivers {
    fn read(root: &Path) -> Result<Self> {
        let mut packages = Vec::new();
        find_packages(root, &mut Vec::new(), &mut packages)?;
        let newest = packages
            .iter()
            .map(|package| &package.version)
            .max_by(|left, right| version::compare(left, right));
        let Some(version) = newest.cloned() else {
            return Err(Error::InvalidDrivers("there is no storage driver for 64 bits".into()));
        };
        let mut items = Vec::new();
        for kind in [Kind::Vmd, Kind::NonVmd] {
            let packages: Vec<_> = packages.iter().filter(|package| package.kind == kind).collect();
            let common = common_parts(&packages);
            for package in packages {
                let parts = [kind.to_string()].into_iter();
                let parts = parts.chain(package.parts[common..].iter().cloned());
                let prefix = parts.collect::<Vec<_>>().join("/");
                add_files(&package.folder, &prefix, 0, &mut items)?;
            }
        }
        items.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Self { items, version })
    }

    /// Some setups have a version of their own, and the branch has to be the one of the drivers.
    fn version_for(&self, setup: String) -> String {
        let is_same = major_of(&setup).ok() == major_of(&self.version).ok();
        if is_same { setup } else { self.version.clone() }
    }
}

/// How many folders all of them share, which say nothing to who chooses the driver.
fn common_parts(packages: &[&Package]) -> usize {
    let [first, others @ ..] = packages else { return 0 };
    if others.is_empty() {
        return first.parts.len();
    }
    let is_shared = |index: &usize| {
        let part = first.parts.get(*index);
        part.is_some() && others.iter().all(|other| other.parts.get(*index) == part)
    };
    (0..first.parts.len()).take_while(is_shared).count()
}

fn find_packages(
    folder: &Path,
    parts: &mut Vec<String>,
    packages: &mut Vec<Package>,
) -> Result<()> {
    let Listing { files, folders } = Listing::read(folder)?;
    let mut found: Option<(Kind, String)> = None;
    let infs = files.iter().filter(|name| name.to_lowercase().ends_with(".inf"));
    for name in infs {
        let path = folder.join(name);
        let size = fs::metadata(&path).map_err(Error::LocalIo)?.len();
        if size > MAX_INF_SIZE {
            return Err(Error::InvalidDrivers(format!("{name} is too large")));
        }
        let inf = Inf::read(&fs::read(&path).map_err(Error::LocalIo)?);
        if !inf.is_storage_driver() {
            continue;
        }
        let version = inf.check(name, &names_inside(folder, 0)?)?;
        let kind = kind_of(parts, name, &inf);
        found = Some(match found {
            Some((known, _)) if known != kind => {
                let detail = "a folder mixes VMD and non-VMD drivers";
                return Err(Error::InvalidDrivers(detail.into()));
            }
            Some((_, known)) if version::compare(&known, &version).is_ge() => (kind, known),
            _ => (kind, version),
        });
    }
    if let Some((kind, version)) = found {
        packages.push(Package { parts: parts.clone(), folder: folder.to_owned(), kind, version });
        return Ok(());
    }
    if parts.len() >= MAX_DEPTH {
        return Err(Error::InvalidDrivers("it has too many levels of folders".into()));
    }
    for name in folders {
        let inner = folder.join(&name);
        parts.push(name);
        find_packages(&inner, parts, packages)?;
        parts.pop();
    }
    Ok(())
}

/// The name of the folder decides, then the name of the driver and last its description.
fn kind_of(parts: &[String], name: &str, inf: &Inf) -> Kind {
    let folder =
        parts.iter().rev().map(|part| part.to_uppercase()).find(|part| part.contains("VMD"));
    let is_vmd = match folder {
        Some(folder) => !folder.contains("NON"),
        None => {
            name.to_uppercase().starts_with("IASTORVD") || inf.text.to_uppercase().contains("VMD")
        }
    };
    if is_vmd { Kind::Vmd } else { Kind::NonVmd }
}

/// Sorted names. Links are never followed.
struct Listing {
    files: BTreeSet<String>,
    folders: BTreeSet<String>,
}

impl Listing {
    fn read(folder: &Path) -> Result<Self> {
        let mut listing = Self { files: BTreeSet::new(), folders: BTreeSet::new() };
        let entries = match fs::read_dir(folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::InvalidDrivers("nothing was extracted".into()));
            }
            entries => entries.map_err(Error::LocalIo)?,
        };
        for entry in entries {
            let entry = entry.map_err(Error::LocalIo)?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(Error::LocalIo)?;
            let name = entry.file_name().to_str().map(str::to_owned);
            let is_link = metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            let name = name.filter(|_| !is_link).ok_or_else(|| {
                Error::InvalidDrivers(format!("{} is not allowed", entry.path().display()))
            })?;
            if metadata.is_dir() { &mut listing.folders } else { &mut listing.files }.insert(name);
        }
        Ok(listing)
    }
}

fn names_inside(folder: &Path, depth: usize) -> Result<BTreeSet<String>> {
    let Listing { files, folders } = Listing::read(folder)?;
    let mut names: BTreeSet<_> = files.iter().map(|name| name.to_lowercase()).collect();
    for inner in folders.iter().filter(|_| depth < MAX_DEPTH) {
        names.extend(names_inside(&folder.join(inner), depth + 1)?);
    }
    Ok(names)
}

fn add_files(folder: &Path, prefix: &str, depth: usize, items: &mut Vec<Item>) -> Result<()> {
    let Listing { files, folders } = Listing::read(folder)?;
    for name in files {
        let source = folder.join(&name);
        let path =
            InnerPath::try_from(format!("{prefix}/{name}")).map_err(Error::InvalidDrivers)?;
        let size = fs::metadata(&source).map_err(Error::LocalIo)?.len();
        items.push(Item { path, source, size });
    }
    if items.len() > MAX_FILES || depth > MAX_DEPTH {
        return Err(Error::InvalidDrivers("it has too many files or folders".into()));
    }
    folders.iter().try_for_each(|name| {
        add_files(&folder.join(name), &format!("{prefix}/{name}"), depth + 1, items)
    })
}

/// The part of a driver description that says which files it needs.
struct Inf {
    text: String,
    /// Section, key and value of every line that has them, the first two in lowercase.
    values: Vec<(String, String, String)>,
}

impl Inf {
    fn read(bytes: &[u8]) -> Self {
        let text = match bytes {
            [0xff, 0xfe, rest @ ..] => {
                let units = rest.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
                String::from_utf16_lossy(&units.collect::<Vec<_>>())
            }
            _ => String::from_utf8_lossy(bytes).into_owned(),
        };
        let mut section = String::new();
        let mut values = Vec::new();
        for line in text.lines() {
            let line = line.split(';').next().unwrap_or_default().trim();
            if let Some(name) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
                section = name.trim().to_lowercase();
            } else if !line.is_empty() {
                let (key, value) = line.split_once('=').unwrap_or((line, ""));
                let clean = |text: &str| text.trim().trim_matches('"').to_owned();
                values.push((section.clone(), clean(key).to_lowercase(), clean(value)));
            }
        }
        Self { text, values }
    }

    fn section<'a>(&'a self, name: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
        // A suffix like `.amd64` limits a section to one architecture.
        let is_named = move |section: &str| {
            section.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        let values = self.values.iter().filter(move |(section, ..)| is_named(section));
        values.map(|(_, key, value)| (key.as_str(), value.as_str()))
    }

    fn is_storage_driver(&self) -> bool {
        let class = self.section("version").find(|(key, _)| *key == "classguid");
        let class = class.map(|(_, value)| value.to_uppercase()).unwrap_or_default();
        STORAGE_CLASSES.iter().any(|storage| class.contains(storage))
            && self.text.to_lowercase().contains("ntamd64")
    }

    /// Returns its version when every file that it needs is there.
    fn check(&self, name: &str, files: &BTreeSet<String>) -> Result<String> {
        let invalid = |detail: String| Error::InvalidDrivers(detail);
        let catalogs = self
            .section("version")
            .filter(|(key, _)| key.starts_with("catalogfile"))
            .map(|(_, v)| v);
        let needed: BTreeSet<_> = catalogs
            .map(str::to_lowercase)
            .chain(self.section("sourcedisksfiles").map(|(key, _)| key.to_owned()))
            .collect();
        for extension in [".cat", ".sys"] {
            if !needed.iter().any(|file| file.ends_with(extension)) {
                return Err(invalid(format!("{name} does not mention a {extension} file")));
            }
        }
        if let Some(missing) = needed.iter().find(|file| !files.contains(*file)) {
            return Err(invalid(format!("{name} needs {missing}, which is missing")));
        }
        let version = self.section("version").find(|(key, _)| *key == "driverver");
        let version = version.and_then(|(_, value)| value.split_once(','));
        let version = version.map(|(_, version)| version.trim().to_owned());
        version
            .filter(|version| is_valid_version(version))
            .ok_or_else(|| invalid(format!("{name} does not say its version")))
    }
}
