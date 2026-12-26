use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    cache::Cache,
    drives,
    error::{Error, Result},
    feeds::{self, Feeds, Origin, Published},
    files,
    folders::{self, Package},
    hash::Sha256,
    http::HttpClient,
    manifest::{Wanted, fetch_installer},
    mirrors::{self, Mirror, Source},
    names::is_safe_file_name,
    starter::Group,
    state::{
        FolderLeftovers, InnerPath, Installed, Release, State, Store, ToolPath, read_json,
        rename_durably, validate_entry, write_json,
    },
    version,
};

const FAT_MAX_FILE: u64 = u32::MAX as u64;
const PARTIAL_EXTENSION: &str = "partial";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    ReadingManifest,
    Downloading,
    SavingPrevious,
    Copying,
    Verifying,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: Option<u64>,
}

pub type Report<'a> = &'a mut dyn FnMut(Progress);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    UpToDate,
    Outdated,
    Modified,
    /// Installed, but no catalog says which version is the latest.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub installed: Installed,
    pub intact: bool,
    /// Whether the previous version is saved on this PC.
    pub can_roll_back: bool,
}

pub fn status(found: Option<&Found>, latest: Option<&str>) -> Status {
    match (found, latest) {
        (None, _) => Status::NotInstalled,
        (Some(found), _) if !found.intact => Status::Modified,
        (Some(found), Some(latest))
            if version::compare(&found.installed.release.version, latest).is_lt() =>
        {
            Status::Outdated
        }
        (Some(_), None) => Status::Unknown,
        _ => Status::UpToDate,
    }
}

#[derive(Clone)]
pub struct Target {
    root: PathBuf,
    file_system: String,
    free_space: fn(&Path) -> io::Result<u64>,
    is_connected: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Target {
    pub fn new(root: PathBuf, file_system: String) -> Self {
        Self { root, file_system, free_space: drives::free_space, is_connected: Arc::new(|| true) }
    }

    /// Lets tests simulate a full drive.
    #[doc(hidden)]
    pub fn with_free_space(mut self, free_space: fn(&Path) -> io::Result<u64>) -> Self {
        self.free_space = free_space;
        self
    }

    /// Another USB can take the same letter during a long download.
    pub fn with_connection_check(
        mut self,
        is_connected: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.is_connected = Arc::new(is_connected);
        self
    }

    /// Any write can fail when the drive is removed, and that explains it better than the raw error.
    fn explain<T>(&self, result: Result<T>) -> Result<T> {
        match result {
            Err(Error::UsbIo(_)) if !(self.is_connected)() => Err(Error::UsbRemoved),
            result => result,
        }
    }

    fn check_connected(&self) -> Result<()> {
        if (self.is_connected)() { Ok(()) } else { Err(Error::UsbRemoved) }
    }

    pub fn store(&self) -> Store {
        Store::new(&self.root)
    }

    fn check_capacity(&self, needed: u64) -> Result<()> {
        if needed > FAT_MAX_FILE && self.file_system.to_uppercase().starts_with("FAT") {
            let file_system = self.file_system.clone();
            return Err(Error::FileTooLarge { size: needed, file_system });
        }
        let free = (self.free_space)(&self.root).map_err(Error::UsbIo)?;
        if free < needed { Err(Error::NoSpace { needed, free }) } else { Ok(()) }
    }
}

pub struct Request {
    pub id: String,
    pub version: String,
    pub group: Group,
}

/// Written before the final rename, so an interrupted replacement can be completed later.
#[derive(Serialize, Deserialize)]
struct Pending {
    id: String,
    installed: Installed,
}

/// Another source can help with these; the rest are problems on this PC, the USB or the user's choice.
fn is_source_failure(error: &Error) -> bool {
    matches!(
        error,
        Error::HttpStatus { .. }
            | Error::Network { .. }
            | Error::IncompleteDownload { .. }
            | Error::WebPage { .. }
    )
}

pub struct Engine {
    http: HttpClient,
    manifests: Url,
    cache: Cache,
    mirrors: Vec<Mirror>,
    feeds: Feeds,
}

impl Engine {
    pub fn new(http: HttpClient, manifests: Url, cache: Cache) -> Self {
        Self { http, manifests, cache, mirrors: mirrors::known(), feeds: Feeds::default() }
    }

    #[doc(hidden)]
    pub fn with_mirrors(mut self, mirrors: Vec<Mirror>) -> Self {
        self.mirrors = mirrors;
        self
    }

    pub fn with_feeds(mut self, feeds: Feeds) -> Self {
        self.feeds = feeds;
        self
    }

    /// Other catalogs only describe their latest version, which can be newer than the requested one.
    fn fetch(&self, id: &str, version: &str) -> Result<Published> {
        let (id, _) = feeds::archive_of(id);
        if let Some(published) = self.feeds.fetch(&self.http, id) {
            return published;
        }
        let (id, wanted) = match feeds::origin(id) {
            Some(Origin::WingetPortable(base)) => (base, Wanted::Portable),
            _ => (id, Wanted::Installer),
        };
        let installer = fetch_installer(&self.http, &self.manifests, id, version, wanted)?;
        Ok(Published { version: version.to_owned(), installer })
    }

    fn can_roll_back(&self, id: &str, installed: &Installed) -> bool {
        installed.previous.as_ref().is_some_and(|release| self.cache.contains(id, release.sha256))
    }

    pub fn inspect(&self, target: &Target, cancel: &AtomicBool) -> Result<BTreeMap<String, Found>> {
        target.check_connected()?;
        let store = target.store();
        let state = load_recovered(&store, cancel)?;
        let inspect = |(id, installed): (String, Installed)| {
            let intact = match is_intact(&store, &installed.release, cancel) {
                Err(Error::UsbIo(_)) => {
                    target.check_connected()?;
                    false
                }
                result => result?,
            };
            let can_roll_back = self.can_roll_back(&id, &installed);
            Ok((id, Found { installed, intact, can_roll_back }))
        };
        state.programs.into_iter().map(inspect).collect()
    }

    pub fn install(
        &self,
        target: &Target,
        request: &Request,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        let id = &request.id;
        target.check_connected()?;
        let store = target.store();
        let state = target.explain(load_recovered(&store, cancel))?;
        report(Progress { phase: Phase::ReadingManifest, done: 0, total: None });
        let published = self.fetch(id, &request.version)?;
        files::check_cancelled(cancel)?;
        let (_, folder) = feeds::archive_of(id);
        let file_name = folder.unwrap_or(&published.installer.file_name);
        let release = Release {
            version: published.version.clone(),
            path: destination(&state, id, request.group, file_name)?,
            sha256: published.installer.sha256,
            files: BTreeMap::new(),
        };
        if folder.is_none() {
            check_ownership(&store, &state, id, &release, cancel)?;
        }
        let source = match self.cache.find(id, release.sha256, cancel)? {
            Some(source) => source,
            None => self.download(target, id, &published, report, cancel)?,
        };
        target.explain(self.place(target, id, release, &source, report, cancel))
    }

    fn download(
        &self,
        target: &Target,
        id: &str,
        Published { version, installer }: &Published,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<PathBuf> {
        let mut download = |source: &Source| {
            self.cache.download(
                &self.http,
                id,
                source,
                &|size| target.check_capacity(size),
                &mut |done, total| report(Progress { phase: Phase::Downloading, done, total }),
                cancel,
            )
        };
        let vendor = Source { url: installer.url.clone(), sha256: installer.sha256, entry: None };
        let error = match download(&vendor) {
            Err(error) if is_source_failure(&error) => error,
            result => return result,
        };
        let mirror = self.mirrors.iter().find(|mirror| mirror.id == id);
        let mirror = mirror.and_then(|mirror| mirror.source(installer, version));
        let Some(mirror) = mirror else { return Err(error) };
        files::check_cancelled(cancel)?;
        download(&mirror).map_err(|failure| {
            let is_invalid =
                matches!(failure, Error::HashMismatch(_) | Error::InvalidPackage { .. });
            if is_invalid || is_source_failure(&failure) {
                Error::MirrorFailed { vendor: error.into(), mirror: failure.into() }
            } else {
                failure
            }
        })
    }

    pub fn roll_back(
        &self,
        target: &Target,
        id: &str,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        target.check_connected()?;
        let store = target.store();
        let state = load_recovered(&store, cancel)?;
        let missing = || Error::PreviousNotCached(id.to_owned());
        let installed = state.programs.get(id).ok_or_else(missing)?;
        let mut release = installed.previous.clone().ok_or_else(missing)?;
        let source = self.cache.find(id, release.sha256, cancel)?.ok_or_else(missing)?;
        release.path = destination(&state, id, release.path.group, &release.path.file_name)?;
        target.explain(self.place(target, id, release, &source, report, cancel))
    }

    fn place(
        &self,
        target: &Target,
        id: &str,
        mut release: Release,
        source: &Path,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        // The download can take long enough for the USB, or its content, to change meanwhile.
        target.check_connected()?;
        let store = target.store();
        let state = load_recovered(&store, cancel)?;
        // The files of a folder are not known until they are extracted.
        let mut package = match feeds::archive_of(id) {
            (_, Some(_)) => Some(Package::open(source, id)?),
            _ => {
                check_ownership(&store, &state, id, &release, cancel)?;
                None
            }
        };
        store.create_folders(release.path.group)?;
        let mut source = File::open(source).map_err(Error::LocalIo)?;
        let size = match &package {
            Some(package) => package.size(),
            None => source.metadata().map_err(Error::LocalIo)?.len(),
        };
        target.check_capacity(package.as_ref().map_or(size, Package::needed_space))?;
        let previous = match state.programs.get(id) {
            Some(current) if current.release.sha256 == release.sha256 => current.previous.clone(),
            Some(current) => self.keep_previous(&store, id, current, report, cancel)?,
            None => None,
        };
        let previous = previous.filter(|previous| previous.sha256 != release.sha256);

        let partial = partial_path(&store, release.sha256);
        let total = Some(size);
        let report = RefCell::new(report);
        let mut copying =
            |done| report.borrow_mut()(Progress { phase: Phase::Copying, done, total });
        let mut verifying =
            |done| report.borrow_mut()(Progress { phase: Phase::Verifying, done, total });
        let copied = match &mut package {
            Some(package) => package.extract(&partial, &mut copying, &mut verifying, cancel),
            None => copy_file(
                &mut source,
                &partial,
                release.sha256,
                &mut copying,
                &mut verifying,
                cancel,
            )
            .map(|()| BTreeMap::new()),
        };
        release.files = match copied {
            Ok(files) => files,
            Err(error) => {
                // The next operation retries this cleanup if the drive is no longer there.
                remove_partial(&partial);
                return Err(error);
            }
        };

        target.check_connected()?;
        check_ownership(&store, &state, id, &release, cancel)?;
        let pending = Pending { id: id.to_owned(), installed: Installed { release, previous } };
        write_json(&pending_path(&store), &pending)?;
        let hashes: Vec<_> =
            [Some(&pending.installed.release), pending.installed.previous.as_ref()]
                .into_iter()
                .flatten()
                .map(|release| release.sha256)
                .collect();
        if let Err(error) = replace(&store, &pending) {
            if is_replaced_version_safe(&store, &state, id) {
                discard(&store, &state, &pending);
            }
            return Err(error);
        }
        let installed = pending.installed.clone();
        commit(&store, state, pending)?;
        self.cache.prune(id, &hashes);
        let can_roll_back = self.can_roll_back(id, &installed);
        Ok(Found { installed, intact: true, can_roll_back })
    }

    /// Falls back to the older version when the current file is damaged and not saved anywhere.
    fn keep_previous(
        &self,
        store: &Store,
        id: &str,
        current: &Installed,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Option<Release>> {
        let release = &current.release;
        if self.cache.find(id, release.sha256, cancel)?.is_none() {
            if release.is_folder() {
                return Ok(current.previous.clone());
            }
            let path = store.resolve(&release.path);
            if !is_intact(store, release, cancel)? {
                return Ok(current.previous.clone());
            }
            let total = fs::metadata(&path).ok().map(|metadata| metadata.len());
            let phase = Phase::SavingPrevious;
            self.cache.preserve(
                id,
                release.sha256,
                &path,
                &mut |done| report(Progress { phase, done, total }),
                cancel,
            )?;
        }
        Ok(Some(Release { files: BTreeMap::new(), ..release.clone() }))
    }
}

fn copy_file(
    source: &mut File,
    partial: &Path,
    expected: Sha256,
    copying: files::Progress,
    verifying: files::Progress,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut output = File::create_new(partial).map_err(Error::UsbIo)?;
    files::copy(source, &mut output, cancel, copying, Error::LocalIo, Error::UsbIo)?;
    drop(output);
    let hash = files::hash_from_disk(partial, cancel, verifying, Error::UsbIo)?;
    if hash == expected { Ok(()) } else { Err(Error::DamagedCopy) }
}

fn load_recovered(store: &Store, cancel: &AtomicBool) -> Result<State> {
    let state = finish_interrupted(store, cancel)?;
    remove_partials(store);
    Ok(state)
}

/// The partial copy can be the only complete version left, so a temporary failure keeps it.
fn finish_interrupted(store: &Store, cancel: &AtomicBool) -> Result<State> {
    let state = store.load()?;
    let pending = match read_json::<Pending>(&pending_path(store)) {
        Ok(Some(pending)) if validate_entry(&pending.id, &pending.installed).is_ok() => pending,
        Ok(None) => return Ok(state),
        Err(error @ Error::UsbIo(_)) => return Err(error),
        Ok(Some(_)) | Err(_) => {
            fs::remove_file(pending_path(store)).map_err(Error::UsbIo)?;
            return Ok(state);
        }
    };
    let release = &pending.installed.release;
    let is_allowed = match check_ownership(store, &state, &pending.id, release, cancel) {
        Err(Error::ForeignFile(_) | Error::Obstructed(_)) => false,
        result => result.map(|()| true)?,
    };
    if is_allowed && is_intact(store, release, cancel)? {
        return commit(store, state, pending);
    }
    let partial = partial_path(store, release.sha256);
    let is_complete = || {
        if release.is_folder() {
            folders::can_finish(&partial, &store.resolve(&release.path), &release.files, cancel)
        } else {
            Ok(files::usable_hash(&partial, cancel)? == Some(release.sha256))
        }
    };
    if !is_allowed || !is_complete()? {
        discard(store, &state, &pending);
        return Ok(state);
    }
    match replace(store, &pending) {
        Ok(()) => commit(store, state, pending),
        Err(_) if is_replaced_version_safe(store, &state, &pending.id) => {
            discard(store, &state, &pending);
            Ok(state)
        }
        Err(error) => Err(error),
    }
}

fn is_replaced_version_safe(store: &Store, state: &State, id: &str) -> bool {
    let never = AtomicBool::new(false);
    state
        .programs
        .get(id)
        .is_none_or(|installed| is_intact(store, &installed.release, &never).unwrap_or(false))
}

fn replace(store: &Store, pending: &Pending) -> Result<()> {
    let release = &pending.installed.release;
    let (partial, path) = (partial_path(store, release.sha256), store.resolve(&release.path));
    if release.is_folder() {
        return folders::move_into(&partial, &path, &release.files);
    }
    rename_durably(&partial, &path)
        .map_err(|error| Error::replacing_file(error, release.path.to_string()))
}

fn commit(store: &Store, mut state: State, pending: Pending) -> Result<State> {
    let replaced = state.programs.insert(pending.id, pending.installed);
    match replaced.map(|replaced| replaced.release) {
        Some(release) if release.is_folder() => {
            let current = state.files_in(&release.path);
            let is_leftover =
                |path: &InnerPath| !path.is_settings() && !current.contains(&path.key());
            let files = release.files.into_keys().filter(is_leftover).collect();
            state.folder_leftovers.push(FolderLeftovers { folder: release.path, files });
        }
        Some(release) => state.leftovers.push(release.path),
        None => {}
    }
    let mut leftovers = std::mem::take(&mut state.leftovers);
    leftovers.retain(|leftover| state.owner_of(leftover).is_none());
    state.leftovers = leftovers;
    store.save(&state)?;
    fs::remove_file(pending_path(store)).map_err(Error::UsbIo)?;

    let count = state.leftovers.len();
    state.leftovers.retain(|leftover| match fs::remove_file(store.resolve(leftover)) {
        Ok(()) => false,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    });
    let folder_leftovers = std::mem::take(&mut state.folder_leftovers);
    let folder_count = folder_leftovers.len();
    for FolderLeftovers { folder, mut files } in folder_leftovers {
        // A later version can bring back a file that could not be deleted before.
        let current = state.files_in(&folder);
        files.retain(|path| !current.contains(&path.key()));
        let files = folders::delete(&store.resolve(&folder), files);
        if !files.is_empty() {
            state.folder_leftovers.push(FolderLeftovers { folder, files });
        }
    }
    if state.leftovers.len() != count || state.folder_leftovers.len() != folder_count {
        store.save(&state)?;
    }
    // The settings that were already there stay, and so does their new copy in the partial folder.
    remove_partials(store);
    Ok(state)
}

fn discard(store: &Store, state: &State, pending: &Pending) {
    let release = &pending.installed.release;
    let partial = partial_path(store, release.sha256);
    if release.is_folder() {
        let ours = state.files_in(&release.path);
        folders::undo_move(&partial, &store.resolve(&release.path), &release.files, &ours);
    }
    // Both files are harmless and are checked again by the next operation.
    let _ = fs::remove_file(pending_path(store));
    remove_partial(&partial);
}

fn remove_partial(path: &Path) {
    let is_folder = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let _ = if is_folder { fs::remove_dir_all(path) } else { fs::remove_file(path) };
}

fn remove_partials(store: &Store) {
    let entries = fs::read_dir(store.system_folder()).into_iter().flatten().flatten();
    for path in entries.map(|entry| entry.path()) {
        let is_partial = path.extension().is_some_and(|extension| extension == PARTIAL_EXTENSION)
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.parse::<Sha256>().is_ok());
        if is_partial {
            remove_partial(&path);
        }
    }
}

fn destination(state: &State, id: &str, group: Group, file_name: &str) -> Result<ToolPath> {
    let (stem, extension) = file_name.rsplit_once('.').unwrap_or((file_name, "exe"));
    [file_name.to_owned(), format!("{stem} ({id}).{extension}")]
        .into_iter()
        .filter(|name| is_safe_file_name(name))
        .map(|file_name| ToolPath { group, file_name })
        .find(|path| owner_allows(state, id, path))
        .ok_or_else(|| Error::ForeignFile(format!("{}/{file_name}", group.folder())))
}

fn owner_allows(state: &State, id: &str, path: &ToolPath) -> bool {
    state.owner_of(path).is_none_or(|owner| owner == id)
}

fn check_ownership(
    store: &Store,
    state: &State,
    id: &str,
    release: &Release,
    cancel: &AtomicBool,
) -> Result<()> {
    let path = &release.path;
    let foreign = || Err(Error::ForeignFile(path.to_string()));
    if !owner_allows(state, id, path) {
        return foreign();
    }
    if release.is_folder() {
        let folder = store.resolve(path);
        if let Some(inner) = folders::obstruction(&folder, &release.files)? {
            let obstructed = format!("{path}/{inner}");
            return Err(Error::Obstructed(obstructed.trim_end_matches('/').to_owned()));
        }
        let ours = state.files_in(path);
        return match folders::foreign_file(&folder, &release.files, &ours, cancel)? {
            Some(file) => Err(Error::ForeignFile(format!("{path}/{file}"))),
            None => Ok(()),
        };
    }
    let is_ours = state.owner_of(path).is_some()
        || state.leftovers.iter().any(|leftover| leftover.is_same_file(path));
    let is_free = || match fs::symlink_metadata(store.resolve(path)) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(Error::UsbIo(error)),
    };
    if is_ours || is_free()? {
        return Ok(());
    }
    match is_intact(store, release, cancel) {
        Ok(true) => Ok(()),
        Err(Error::Cancelled) => Err(Error::Cancelled),
        // An unreadable file, or a folder with that name, is not ours either.
        Ok(false) | Err(_) => foreign(),
    }
}

fn is_intact(store: &Store, release: &Release, cancel: &AtomicBool) -> Result<bool> {
    if release.is_folder() {
        return folders::is_intact(&store.resolve(&release.path), &release.files, cancel);
    }
    let hash = files::usable_hash(&store.resolve(&release.path), cancel)?;
    Ok(hash == Some(release.sha256))
}

fn pending_path(store: &Store) -> PathBuf {
    store.system_folder().join("pending.json")
}

fn partial_path(store: &Store, hash: Sha256) -> PathBuf {
    store.system_folder().join(format!("{hash}.{PARTIAL_EXTENSION}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_the_fat32_file_limit() {
        let target = |file_system: &str| {
            Target::new(PathBuf::from("X:\\"), file_system.into()).with_free_space(|_| Ok(u64::MAX))
        };
        assert!(target("FAT32").check_capacity(FAT_MAX_FILE).is_ok());
        let error = target("FAT32").check_capacity(FAT_MAX_FILE + 1).unwrap_err();
        assert!(matches!(error, Error::FileTooLarge { .. }));
        assert!(target("exFAT").check_capacity(FAT_MAX_FILE + 1).is_ok());
        assert!(target("NTFS").check_capacity(FAT_MAX_FILE + 1).is_ok());
    }
}
