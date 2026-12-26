use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    error::{Error, Result},
    folders::Contents,
    hash::Sha256,
    names::{
        is_own_id, is_safe_file_name, is_safe_inner_name, is_valid_package_id, is_valid_version,
    },
    starter::Group,
};

const FORMAT: u32 = 1;
/// Stops older versions of the app, which would drop the list of files of a folder.
const FORMAT_WITH_FOLDERS: u32 = 2;
/// Stops older versions of the app, which do not know how these programs are updated or restored.
const FORMAT_WITH_OWN_PROGRAMS: u32 = 3;
/// Leaves room for the letter, `Tools` and the folders before it within the 260 of Windows.
const MAX_INNER_PATH: usize = 140;
const MAX_STATE_SIZE: u64 = 16 * 1024 * 1024;
pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// The only folder of a group that contains programs, one for each branch.
pub(crate) const RST_FOLDER: &str = "Intel RST";

/// Location of a program relative to `Tools`: `<group>/<file name>`, or `Drivers/Intel RST/<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ToolPath {
    pub group: Group,
    pub file_name: String,
}

impl ToolPath {
    /// USB file systems ignore case, so two paths that differ only in case are the same file.
    fn key(&self) -> String {
        self.to_string().to_uppercase()
    }

    pub fn is_same_file(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl fmt::Display for ToolPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.group.folder(), self.file_name)
    }
}

impl From<ToolPath> for String {
    fn from(path: ToolPath) -> Self {
        path.to_string()
    }
}

impl TryFrom<String> for ToolPath {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        text.split_once('/')
            .and_then(|(folder, name)| Some((Group::from_folder(folder)?, name)))
            .filter(|(group, name)| {
                let inner = name.strip_prefix(RST_FOLDER).and_then(|name| name.strip_prefix('/'));
                is_safe_file_name(inner.filter(|_| *group == Group::Drivers).unwrap_or(name))
            })
            .map(|(group, name)| Self { group, file_name: name.to_owned() })
            .ok_or_else(|| format!("path not allowed: {text}"))
    }
}

/// Location of a file inside the folder of a program, with `/` between its parts.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct InnerPath(String);

impl InnerPath {
    pub(crate) fn key(&self) -> String {
        self.0.to_uppercase()
    }

    pub(crate) fn resolve(&self, folder: &Path) -> PathBuf {
        folder.join(self.0.replace('/', "\\"))
    }

    /// Programs rewrite these files, so a change in them is not damage.
    pub(crate) fn is_settings(&self) -> bool {
        self.key().ends_with(".INI")
    }
}

impl fmt::Display for InnerPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<InnerPath> for String {
    fn from(path: InnerPath) -> Self {
        path.0
    }
}

impl TryFrom<String> for InnerPath {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        if text.chars().count() <= MAX_INNER_PATH && text.split('/').all(is_safe_inner_name) {
            Ok(Self(text))
        } else {
            Err(format!("path not allowed: {text}"))
        }
    }
}

/// How the downloaded or packed file ends up on the USB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// As it is. Older states also have it in the extracted programs that the app knows.
    #[default]
    File,
    /// Extracted. Its settings belong to the user once they are copied.
    Folder,
    /// Extracted, and every file has to be equal to the original.
    Mirror,
}

impl Layout {
    fn is_file(&self) -> bool {
        *self == Self::File
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub path: ToolPath,
    /// Of the downloaded file, also when it was extracted.
    pub sha256: Sha256,
    /// What an extracted program contains; then `path` is its folder. Empty for a single file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<InnerPath, Sha256>,
    #[serde(default, skip_serializing_if = "Layout::is_file")]
    pub layout: Layout,
}

impl Release {
    pub fn contents(&self) -> Contents<'_> {
        Contents { files: &self.files, keeps_settings: self.layout != Layout::Mirror }
    }

    pub fn is_folder(&self) -> bool {
        !self.files.is_empty()
    }
}

/// Files of an extracted program that a newer version no longer has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderLeftovers {
    pub folder: ToolPath,
    pub files: BTreeSet<InnerPath>,
    /// The ones listed here are only deleted while their content is still this one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hashes: BTreeMap<InnerPath, Sha256>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    #[serde(flatten)]
    pub release: Release,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Release>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    format: u32,
    pub programs: BTreeMap<String, Installed>,
    /// Replaced files that could not be deleted yet, for example because they were open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leftovers: Vec<ToolPath>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_leftovers: Vec<FolderLeftovers>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            format: FORMAT,
            programs: BTreeMap::new(),
            leftovers: Vec::new(),
            folder_leftovers: Vec::new(),
        }
    }
}

impl State {
    pub fn owner_of(&self, path: &ToolPath) -> Option<&str> {
        self.programs
            .iter()
            .find(|(_, installed)| installed.release.path.is_same_file(path))
            .map(|(id, _)| id.as_str())
    }

    /// Keys of the files that this app copied into the folder of a program. One with a hash is only
    /// ours while it has that content.
    pub(crate) fn files_in(&self, folder: &ToolPath) -> HashMap<String, Option<Sha256>> {
        let installed = self
            .programs
            .values()
            .filter(|installed| installed.release.path.is_same_file(folder))
            .flat_map(|installed| installed.release.files.keys())
            .map(|path| (path.key(), None));
        let leftovers = self
            .folder_leftovers
            .iter()
            .filter(|leftovers| leftovers.folder.is_same_file(folder))
            .flat_map(|leftovers| {
                let hash = |path| leftovers.hashes.get(path).copied();
                leftovers.files.iter().map(move |path| (path.key(), hash(path)))
            });
        leftovers.chain(installed).collect()
    }

    fn validate(self) -> Result<Self> {
        let damaged = |detail: String| Err(Error::DamagedState(detail));
        if ![FORMAT, FORMAT_WITH_FOLDERS, FORMAT_WITH_OWN_PROGRAMS].contains(&self.format) {
            return damaged(format!("unknown format {}", self.format));
        }
        let mut paths = HashSet::new();
        for (id, installed) in &self.programs {
            validate_entry(id, installed)?;
            if !paths.insert(installed.release.path.key()) {
                return damaged(format!("repeated path: {}", installed.release.path));
            }
        }
        Ok(self)
    }
}

pub(crate) fn validate_entry(id: &str, installed: &Installed) -> Result<()> {
    if !is_valid_package_id(id) {
        return Err(Error::DamagedState(format!("invalid program: {id}")));
    }
    if !installed.release.layout.is_file() && !installed.release.is_folder() {
        return Err(Error::DamagedState(format!("{id} has no list of files")));
    }
    let releases = [Some(&installed.release), installed.previous.as_ref()];
    match releases.into_iter().flatten().find(|release| !is_valid_version(&release.version)) {
        Some(release) => Err(Error::DamagedState(format!("invalid version: {}", release.version))),
        None => Ok(()),
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    tools: PathBuf,
}

impl Store {
    pub fn new(usb_root: &Path) -> Self {
        Self { tools: usb_root.join("Tools") }
    }

    pub fn resolve(&self, path: &ToolPath) -> PathBuf {
        self.tools.join(path.group.folder()).join(path.file_name.replace('/', "\\"))
    }

    pub(crate) fn system_folder(&self) -> PathBuf {
        self.tools.join(".toolkit")
    }

    fn state_file(&self) -> PathBuf {
        self.system_folder().join("state.json")
    }

    pub fn load(&self) -> Result<State> {
        self.check_folders()?;
        let file = self.state_file();
        if !file.try_exists().map_err(Error::UsbIo)? {
            // A drive removed during a save can keep only the finished temporary copy.
            return match read_json::<State>(&temporary(&file))
                .map(|state| state.map(State::validate))
            {
                Ok(Some(Ok(state))) => {
                    fs::rename(temporary(&file), file).map_err(Error::UsbIo)?;
                    Ok(state)
                }
                Err(error @ Error::UsbIo(_)) => Err(error),
                _ => Ok(State::default()),
            };
        }
        read_json::<State>(&file)?.map_or_else(|| Ok(State::default()), State::validate)
    }

    /// Older versions of the app must not finish an interrupted copy of one of these programs.
    pub(crate) fn reserve_for(&self, id: &str, state: &State) -> Result<()> {
        if !is_own_id(id) || state.format == FORMAT_WITH_OWN_PROGRAMS {
            return Ok(());
        }
        self.check_folders()?;
        let state = State { format: FORMAT_WITH_OWN_PROGRAMS, ..state.clone() };
        write_json(&self.state_file(), &state)
    }

    pub fn save(&self, state: &State) -> Result<()> {
        self.check_folders()?;
        let mut releases = state.programs.values().map(|installed| &installed.release);
        let has_own = state.programs.keys().any(|id| is_own_id(id))
            || state.folder_leftovers.iter().any(|leftovers| !leftovers.hashes.is_empty());
        let has_folders = !state.folder_leftovers.is_empty() || releases.any(Release::is_folder);
        let format = match (has_own, has_folders) {
            (true, _) => FORMAT_WITH_OWN_PROGRAMS,
            (false, true) => FORMAT_WITH_FOLDERS,
            (false, false) => FORMAT,
        };
        write_json(&self.state_file(), &State { format, ..state.clone() })
    }

    /// Called before replacing files, so a registry that cannot be saved is found in time.
    pub(crate) fn check_size(&self, state: &State, id: &str, installed: &Installed) -> Result<()> {
        let size = |value: serde_json::Result<Vec<u8>>| {
            value.map(|text| text.len() as u64).map_err(|error| Error::UsbIo(error.into()))
        };
        let alone = |installed: &Installed| {
            size(serde_json::to_vec_pretty(&State {
                programs: [(id.to_owned(), installed.clone())].into(),
                ..State::default()
            }))
        };
        // The files that the replaced version leaves behind are listed twice.
        let replaced = state.programs.get(id).map_or(Ok(0), alone)?;
        let total = size(serde_json::to_vec_pretty(state))? + alone(installed)? + replaced;
        if total >= MAX_STATE_SIZE { Err(Error::RegistryFull) } else { Ok(()) }
    }

    pub fn set_damaged_state_aside(&self) -> Result<()> {
        self.check_folders()?;
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        for file in [self.state_file(), temporary(&self.state_file())] {
            let copy = file.with_extension(format!("damaged-{seconds}.json"));
            match fs::rename(&file, copy) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(Error::UsbIo(error));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn create_folders(&self, group: Group) -> Result<()> {
        self.check_folders()?;
        fs::create_dir_all(self.system_folder()).map_err(Error::UsbIo)?;
        fs::create_dir_all(self.tools.join(group.folder())).map_err(Error::UsbIo)?;
        self.check_folders()
    }

    /// A junction inside `Tools` would redirect writes and deletions outside of it.
    pub(crate) fn check_folders(&self) -> Result<()> {
        let groups = Group::ALL.map(|group| self.tools.join(group.folder()));
        let rst = self.tools.join(Group::Drivers.folder()).join(RST_FOLDER);
        for folder in [self.tools.clone(), self.system_folder(), rst].into_iter().chain(groups) {
            match fs::symlink_metadata(&folder) {
                Ok(metadata) if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                    return Err(Error::LinkedFolder(folder.display().to_string()));
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(Error::UsbIo(error));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn temporary(file: &Path) -> PathBuf {
    file.with_extension("json.tmp")
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let mut text = String::new();
    match File::open(path) {
        Ok(file) => file.take(MAX_STATE_SIZE).read_to_string(&mut text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => Err(error),
    }
    .map_err(|error| match error.kind() {
        io::ErrorKind::InvalidData => Error::DamagedState("it is not text".into()),
        _ => Error::UsbIo(error),
    })?;
    serde_json::from_str(&text).map(Some).map_err(|error| Error::DamagedState(error.to_string()))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let content = serde_json::to_vec_pretty(value).map_err(|error| Error::UsbIo(error.into()))?;
    if content.len() as u64 >= MAX_STATE_SIZE {
        return Err(Error::RegistryFull);
    }
    let temporary = temporary(path);
    let write = || {
        // Creating it anew never follows a link left in its place.
        match fs::remove_file(&temporary) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = File::create_new(&temporary)?;
        file.write_all(&content)?;
        file.sync_all()?;
        drop(file);
        rename_durably(&temporary, path)
    };
    write().map_err(Error::UsbIo)
}

/// FAT has no journal: flushing after the rename keeps later deletions from reaching the drive first.
pub(crate) fn rename_durably(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    // An antivirus may hold the new file for a moment, and the rename itself already succeeded.
    let _ = File::options().write(true).open(to).and_then(|file| file.sync_all());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(path: &str) -> Release {
        Release {
            version: "1.0".into(),
            path: path.to_owned().try_into().unwrap(),
            sha256: [7; 32].into(),
            files: BTreeMap::new(),
            layout: Layout::File,
        }
    }

    fn sample() -> State {
        let installed = Installed {
            release: release("Essentials/app.exe"),
            previous: Some(release("Essentials/old.exe")),
        };
        State { programs: [("Some.App".to_owned(), installed)].into(), ..State::default() }
    }

    fn store_with(content: &str) -> (tempfile::TempDir, Store) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path());
        fs::create_dir_all(store.system_folder()).unwrap();
        fs::write(store.state_file(), content).unwrap();
        (folder, store)
    }

    #[test]
    fn saves_and_loads_the_state() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path());
        assert_eq!(store.load().unwrap(), State::default());
        store.create_folders(Group::Essentials).unwrap();
        store.save(&sample()).unwrap();
        assert_eq!(store.load().unwrap(), sample());
    }

    #[test]
    fn recovers_the_finished_temporary_copy() {
        let (_folder, store) = store_with("");
        store.save(&sample()).unwrap();
        fs::rename(store.state_file(), temporary(&store.state_file())).unwrap();
        assert_eq!(store.load().unwrap(), sample());
        assert!(store.state_file().exists() && !temporary(&store.state_file()).exists());
    }

    #[test]
    fn ignores_a_first_save_that_was_cut() {
        let (_folder, store) = store_with("");
        fs::remove_file(store.state_file()).unwrap();
        fs::write(temporary(&store.state_file()), "{ \"format\"").unwrap();
        assert_eq!(store.load().unwrap(), State::default());
        store.save(&sample()).unwrap();
        assert_eq!(store.load().unwrap(), sample());
    }

    #[test]
    fn saving_never_writes_through_a_link() {
        let (folder, store) = store_with("");
        let outside = folder.path().join("outside.txt");
        fs::write(&outside, "mine").unwrap();
        fs::hard_link(&outside, temporary(&store.state_file())).unwrap();
        store.save(&sample()).unwrap();
        assert_eq!(fs::read_to_string(outside).unwrap(), "mine");
    }

    #[test]
    fn rejects_malicious_or_damaged_states() {
        let valid = serde_json::to_string(&sample()).unwrap();
        for broken in [
            String::new(),
            "{".to_owned(),
            valid.replace("\"format\":1", "\"format\":9"),
            valid.replace("Essentials/app.exe", "../../Windows/app.exe"),
            valid.replace("Essentials/app.exe", "Essentials/../app.exe"),
            valid.replace("Essentials/app.exe", "Essentials/..\\\\..\\\\app.exe"),
            valid.replace("Essentials/app.exe", "C:/app.exe"),
            valid.replace("Essentials/app.exe", ".toolkit/state.json"),
            valid.replace("Essentials/old.exe", "Essentials/nul"),
            valid.replace("Essentials/app.exe", "Essentials/Intel RST/20"),
            valid.replace("Essentials/app.exe", "Drivers/Intel RST/../20"),
            valid.replace("Essentials/app.exe", "Drivers/Intel RST/20/a.sys"),
            valid.replace("Essentials/app.exe", "Drivers/Other/20"),
            valid.replace("Some.App", "..\\\\evil"),
            valid.replace("1.0", "../1"),
        ] {
            let (_folder, store) = store_with(&broken);
            assert!(matches!(store.load(), Err(Error::DamagedState(_))), "{broken}");
            assert_eq!(fs::read_to_string(store.state_file()).unwrap(), broken);
        }
    }

    #[test]
    fn rejects_two_programs_that_share_a_file() {
        let mut state = sample();
        let other = Installed { release: release("Essentials/APP.exe"), previous: None };
        assert_eq!(state.owner_of(&other.release.path), Some("Some.App"));
        state.programs.insert("Other.App".into(), other);
        let (_folder, store) = store_with(&serde_json::to_string(&state).unwrap());
        assert!(matches!(store.load(), Err(Error::DamagedState(_))));
    }

    #[test]
    fn sets_a_damaged_state_aside_without_losing_it() {
        let (_folder, store) = store_with("broken");
        store.set_damaged_state_aside().unwrap();
        assert_eq!(store.load().unwrap(), State::default());
        let copies = fs::read_dir(store.system_folder()).unwrap().flatten();
        let contents: Vec<_> =
            copies.map(|copy| fs::read_to_string(copy.path()).unwrap()).collect();
        assert_eq!(contents, ["broken"]);
    }

    #[test]
    fn refuses_folders_that_point_elsewhere() {
        let (folder, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([folder.path().join("Tools"), outside.path().to_owned()])
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let store = Store::new(folder.path());
        assert!(matches!(store.load(), Err(Error::LinkedFolder(_))));
        assert!(matches!(store.create_folders(Group::Custom), Err(Error::LinkedFolder(_))));
        assert!(matches!(store.save(&sample()), Err(Error::LinkedFolder(_))));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
