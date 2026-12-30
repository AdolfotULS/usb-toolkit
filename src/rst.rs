//! Intel RST drivers, taken from the setup files that the user downloads from Intel.
//!
//! Intel rejects automatic downloads. The setup is only run to extract its drivers, never to
//! install them, and only after the user confirms it.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt,
    fs::{self, File, OpenOptions},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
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
    signature::{self, Details},
    starter::Group,
    state::{FILE_ATTRIBUTE_REPARSE_POINT, InnerPath, RST_FOLDER, ToolPath},
    version,
};

pub const DOWNLOAD_PAGE: &str = "https://www.intel.com/content/www/us/en/support/products/55005/technologies/intel-rapid-storage-technology-intel-rst.html";
const SIGNER: &str = "Intel Corporation";
const TEMPORARY_PREFIX: &str = "usb-toolkit-rst-";
const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_INF_SIZE: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 20;
/// Setup classes of the storage controllers, the only drivers that “Load driver” needs.
const STORAGE_CLASSES: [&str; 2] =
    ["4D36E97B-E325-11CE-BFC1-08002BE10318", "4D36E96A-E325-11CE-BFC1-08002BE10318"];

pub struct KnownBranch {
    pub major: u32,
    /// The PCs it is for, from the pages of Intel and Dell.
    pub compatible: &'static str,
    /// Where Intel publishes the latest version of the branch.
    pub page: &'static str,
}

pub const BRANCHES: [KnownBranch; 5] = [
    KnownBranch {
        major: 17,
        compatible: "PCs with 100, 200 and 300 series chipsets",
        page: "https://www.intel.com/content/www/us/en/download/19755/intel-rapid-storage-technology-driver-installation-software-with-intel-optane-memory-8th-and-9th-gen-platforms.html",
    },
    KnownBranch {
        major: 18,
        compatible: "11th generation and some 10th generation PCs",
        page: "https://www.intel.com/content/www/us/en/download/19512/intel-rapid-storage-technology-driver-installation-software-with-intel-optane-memory-10th-and-11th-gen-platforms.html",
    },
    KnownBranch {
        major: 19,
        compatible: "11th to 13th generation (19.2 only up to the 12th)",
        page: "https://www.intel.com/content/www/us/en/download/849933/intel-rapid-storage-technology-driver-installation-software-with-intel-optane-memory-12th-to-13th-gen-platforms.html",
    },
    KnownBranch {
        major: 20,
        compatible: "12th to 15th generation",
        page: "https://www.intel.com/content/www/us/en/download/849936/intel-rapid-storage-technology-driver-installation-software-with-intel-optane-memory-12th-to-15th-gen-platforms.html",
    },
    KnownBranch {
        major: 21,
        compatible: "Core Ultra Series 3",
        page: "https://www.intel.com/content/www/us/en/download/920456/intel-rapid-storage-technology-driver-installation-software-for-intel-core-ultra-series-3-platforms.html",
    },
];

pub fn compatible_with(major: u32) -> Option<&'static str> {
    BRANCHES.iter().find(|known| known.major == major).map(|known| known.compatible)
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
    /// Checks the signature and the product, and returns the version that the file says.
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
    let invalid = |detail: &str| Error::InvalidSetup {
        path: path.display().to_string(),
        detail: detail.into(),
    };
    let details = Details::read(path).ok_or_else(|| invalid("it does not say what it is"))?;
    // Another program of Intel would ignore the option to extract and do its own work.
    if !is_setup(details.text("ProductName"), details.text("OriginalFilename")) {
        return Err(invalid("Intel signed it, but it is not the Intel RST setup"));
    }
    // The numeric version is the one of the installer technology, not the one that Intel publishes.
    let published = details.text("ProductVersion").filter(|version| is_valid_version(version));
    published
        .or_else(|| details.file_version())
        .ok_or_else(|| invalid("it does not say its version"))
}

fn is_setup(product: Option<String>, original_name: Option<String>) -> bool {
    // Intel separates the words with spaces that do not break.
    let product = product.map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "));
    product.is_some_and(|name| name.ends_with("Rapid Storage Technology"))
        || original_name.is_some_and(|name| name.eq_ignore_ascii_case("SetupRST.exe"))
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
        remove_old_folders();
        // Alone in a new folder, it cannot load a library that someone left next to the original.
        let folder =
            tempfile::Builder::new().prefix(TEMPORARY_PREFIX).tempdir().map_err(Error::LocalIo)?;
        let setup = folder.path().join("SetupRST.exe");
        // Keeps the mark of the web, so Windows can still warn about the file.
        fs::copy(source, &setup).map_err(|error| unavailable(source, error))?;
        files::check_cancelled(cancel)?;
        let file = open_locked(&setup).map_err(Error::LocalIo)?;
        (self.inspect)(&file, &setup).map_err(|error| error.about(source))?;
        let extracted = folder.path().join("drivers");
        let code = (self.extract)(&setup, &extracted, cancel)?;
        // Until here nobody could replace the file that was checked.
        drop(file);
        files::check_cancelled(cancel)?;

        // What it wrote before failing can look complete.
        if code != 0 {
            return Err(Error::InvalidDrivers(format!("the setup ended with code {code}")));
        }
        // The setup has a version of its own, which can even be lower than an older one.
        let Drivers { items, version } = Drivers::read(&extracted)?;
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
        let packed = cache.pack(&id_of(major), &items, &mut |_| {}, errors, || Ok(()), cancel)?;
        Ok(Branch { major, version, sha256: packed.sha256, selected: true })
    }
}

/// A setup that was still running when its import ended leaves its folder behind.
fn remove_old_folders() {
    for entry in fs::read_dir(env::temp_dir()).into_iter().flatten().flatten() {
        let is_ours = entry.file_name().to_str().is_some_and(|n| n.starts_with(TEMPORARY_PREFIX));
        let metadata = entry.metadata().ok().filter(|metadata| is_ours && metadata.is_dir());
        let age = metadata.and_then(|metadata| metadata.modified().ok()?.elapsed().ok());
        if age.is_some_and(|age| age > ABANDONED_AFTER) {
            // It only wastes space, and the next import tries again.
            let _ = fs::remove_dir_all(entry.path());
        }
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
    /// The files that each description needs, relative to the folder.
    needed: Vec<(String, BTreeSet<String>)>,
}

impl Package {
    fn check(&self, prefix: &str, items: &[Item]) -> Result<()> {
        let sizes: BTreeMap<_, _> = items
            .iter()
            .filter_map(|item| {
                let path = item.path.to_string().strip_prefix(prefix)?.to_lowercase();
                Some((path.trim_start_matches('/').to_owned(), item.size))
            })
            .collect();
        for (inf, files) in &self.needed {
            for file in files {
                let problem = match sizes.get(file) {
                    None => "missing",
                    Some(0) => "empty",
                    Some(_) => continue,
                };
                let detail = format!("{inf} needs {file}, which is {problem}");
                return Err(Error::InvalidDrivers(detail));
            }
        }
        Ok(())
    }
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
        let folders: BTreeSet<_> = packages.iter().map(|package| &*package.folder).collect();
        let mut items = Vec::new();
        for kind in [Kind::Vmd, Kind::NonVmd] {
            let packages: Vec<_> = packages.iter().filter(|package| package.kind == kind).collect();
            let common = common_parts(&packages);
            for package in packages {
                let parts = [kind.to_string()].into_iter();
                let parts = parts.chain(package.parts[common..].iter().cloned());
                let prefix = parts.collect::<Vec<_>>().join("/");
                let start = items.len();
                add_files(&package.folder, &prefix, 0, &folders, &mut items)?;
                package.check(&prefix, &items[start..])?;
            }
        }
        items.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Self { items, version })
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
    let mut needed = Vec::new();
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
        let version = inf.version(name)?;
        needed.push((name.clone(), inf.needed_files(name)?));
        let kind = kind_of(parts, name);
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
        let (parts, folder) = (parts.clone(), folder.to_owned());
        packages.push(Package { parts, folder, kind, version, needed });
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

/// The name of the driver decides, and the folder only when the name is not known.
fn kind_of(parts: &[String], name: &str) -> Kind {
    let name = name.to_uppercase();
    if name.starts_with("IASTORVD") {
        return Kind::Vmd;
    }
    if name.starts_with("IASTORA") || name.starts_with("IAAHCI") {
        return Kind::NonVmd;
    }
    let mut folders = parts.iter().rev().map(|part| part.to_uppercase());
    match folders.find(|part| part.contains("VMD")) {
        Some(folder) if !folder.contains("NON") => Kind::Vmd,
        _ => Kind::NonVmd,
    }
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

/// Leaves out the folders inside it that are `packages` of their own.
fn add_files(
    folder: &Path,
    prefix: &str,
    depth: usize,
    packages: &BTreeSet<&Path>,
    items: &mut Vec<Item>,
) -> Result<()> {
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
    folders.iter().filter(|name| !packages.contains(&*folder.join(name))).try_for_each(|name| {
        add_files(&folder.join(name), &format!("{prefix}/{name}"), depth + 1, packages, items)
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
                let units = rest.as_chunks().0.iter().map(|pair| u16::from_le_bytes(*pair));
                String::from_utf16_lossy(&units.collect::<Vec<_>>())
            }
            _ => String::from_utf8_lossy(bytes).into_owned(),
        };
        let text = text.trim_start_matches('\u{feff}').to_owned();
        let mut section = String::new();
        let mut values = Vec::new();
        for line in text.lines() {
            let line = without_comment(line).trim();
            if let Some(name) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
                section = name.trim().to_lowercase();
            } else if !line.is_empty() {
                let (key, value) = line.split_once('=').unwrap_or((line, ""));
                let clean = |text: &str| text.trim().trim_matches('"').to_owned();
                // A value with several fields keeps its quotes, which can contain commas.
                let value =
                    if value.contains(',') { value.trim().to_owned() } else { clean(value) };
                values.push((section.clone(), clean(key).to_lowercase(), value));
            }
        }
        Self { text, values }
    }

    fn section(&self, name: &str) -> impl Iterator<Item = (&str, &str)> {
        let values = self.values.iter().filter(move |(section, ..)| section == name);
        values.map(|(_, key, value)| (key.as_str(), value.as_str()))
    }

    /// What the section only for 64 bits says replaces what the general one says.
    fn section_for_64_bits(&self, name: &str) -> BTreeMap<&str, &str> {
        let specific = format!("{name}.amd64");
        self.section(name).chain(self.section(&specific)).collect()
    }

    /// Replaces the names between `%` with their text.
    fn resolve(&self, value: &str) -> String {
        let strings = self.section("strings");
        strings.fold(value.to_lowercase(), |value, (name, text)| {
            value.replace(&format!("%{name}%"), &text.to_lowercase())
        })
    }

    fn is_storage_driver(&self) -> bool {
        let class = self.section("version").find(|(key, _)| *key == "classguid");
        let class = class.map(|(_, value)| value.to_uppercase()).unwrap_or_default();
        STORAGE_CLASSES.iter().any(|storage| class.contains(storage))
            && self.text.to_lowercase().contains("ntamd64")
    }

    fn needed_files(&self, name: &str) -> Result<BTreeSet<String>> {
        const CATALOG_KEYS: [&str; 3] = ["catalogfile", "catalogfile.nt", "catalogfile.ntamd64"];
        let catalogs = self.section("version").filter(|(key, _)| CATALOG_KEYS.contains(key));
        let disks: BTreeMap<_, _> = self
            .section_for_64_bits("sourcedisksnames")
            .into_iter()
            .map(|(disk, value)| (disk, fields(value).into_iter().nth(3).unwrap_or_default()))
            .collect();
        let sources =
            self.section_for_64_bits("sourcedisksfiles").into_iter().map(|(file, value)| {
                let mut fields = fields(value).into_iter();
                let disk = fields.next().unwrap_or_default().to_lowercase();
                let disk = disks.get(disk.as_str()).map(String::as_str).unwrap_or_default();
                let subfolder = fields.next().unwrap_or_default();
                let path = self.resolve(&format!("{disk}/{subfolder}/{file}"));
                let parts = path.split(['/', '\\']).map(str::trim);
                parts.filter(|part| !part.is_empty() && *part != ".").collect::<Vec<_>>().join("/")
            });
        let files: BTreeSet<_> =
            catalogs.map(|(_, catalog)| self.resolve(catalog)).chain(sources).collect();
        for extension in [".cat", ".sys"] {
            if !files.iter().any(|file| file.ends_with(extension)) {
                let detail = format!("{name} does not mention a {extension} file");
                return Err(Error::InvalidDrivers(detail));
            }
        }
        Ok(files)
    }

    fn version(&self, name: &str) -> Result<String> {
        let version = self.section("version").find(|(key, _)| *key == "driverver");
        let version = version.and_then(|(_, value)| value.split_once(','));
        let version = version.map(|(_, version)| version.trim().to_owned());
        version
            .filter(|version| is_valid_version(version))
            .ok_or_else(|| Error::InvalidDrivers(format!("{name} does not say its version")))
    }
}

fn without_comment(line: &str) -> &str {
    let mut is_quoted = false;
    let comment = line.find(|character| {
        is_quoted ^= character == '"';
        character == ';' && !is_quoted
    });
    comment.map_or(line, |start| &line[..start])
}

/// Splits a value by its commas, except the ones between quotes.
fn fields(value: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut is_quoted = false;
    for character in value.chars() {
        match character {
            '"' => is_quoted = !is_quoted,
            ',' if !is_quoted => fields.push(String::new()),
            _ => fields.last_mut().expect("there is always one").push(character),
        }
    }
    fields.into_iter().map(|field| field.trim().to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_setup_of_intel_rst_can_run() {
        let is_setup =
            |product: &str, name: &str| is_setup(Some(product.into()), Some(name.into()));
        assert!(is_setup("Intel®\u{a0}Rapid\u{a0}Storage\u{a0}Technology", "Setup.exe"));
        assert!(is_setup("Intel(R) Rapid Storage Technology", "Setup.exe"));
        assert!(is_setup("Other", "setuprst.exe"));
        assert!(!is_setup(
            "Intel(R) Rapid Storage Technology Management Service",
            "RstMwService.exe"
        ));
        assert!(!is_setup("Intel(R) Optane(TM) Memory Service", "iaStorAfsService.exe"));
        assert!(!super::is_setup(None, None));
    }
}
