use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    cache::Cache,
    drives,
    error::{Error, Result},
    feeds::{self, Feeds, Origin, Published},
    files,
    folders::{self, Files, Package, SourceErrors},
    hash::Sha256,
    http::HttpClient,
    local,
    manifest::{Wanted, fetch_installer},
    mirrors::{self, Mirror, Source},
    rst::{self, Branch},
    starter::Group,
    state::{
        FolderLeftovers, InnerPath, Installed, Layout, Release, State, Store, ToolPath, read_json,
        rename_durably, validate_entry, write_json,
    },
    version,
};

const FAT_MAX_FILE: u64 = u32::MAX as u64;
const PARTIAL_EXTENSION: &str = "partial";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    ReadingManifest,
    ReadingSource,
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
    /// The last version that the user imported. The app cannot know whether there is a newer one.
    Imported,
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

    pub fn root(&self) -> &Path {
        &self.root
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

    fn check_capacity(&self, needed: u64, largest_file: u64) -> Result<()> {
        if largest_file > FAT_MAX_FILE && self.file_system.to_uppercase().starts_with("FAT") {
            let file_system = self.file_system.clone();
            return Err(Error::FileTooLarge { size: largest_file, file_system });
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

struct Order<'a> {
    id: &'a str,
    group: Group,
    published: &'a Published,
    /// Where it is extracted.
    folder: Option<&'a str>,
    layout: Layout,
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
            | Error::RateLimited { .. }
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
    /// The last import of every Intel RST branch.
    imported: Mutex<BTreeMap<String, Sha256>>,
}

impl Engine {
    pub fn new(http: HttpClient, manifests: Url, cache: Cache) -> Self {
        Self {
            http,
            manifests,
            cache,
            mirrors: mirrors::known(),
            feeds: Feeds::default(),
            imported: Mutex::default(),
        }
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
        let state = target.explain(load_recovered(&target.store(), cancel))?;
        report(Progress { phase: Phase::ReadingManifest, done: 0, total: None });
        let published = self.fetch(id, &request.version)?;
        files::check_cancelled(cancel)?;
        let (_, folder) = feeds::archive_of(id);
        let placed = self.install_published(
            target,
            &state,
            Order { id, group: request.group, published: &published, folder, layout: Layout::File },
            report,
            cancel,
        );
        target.explain(placed)
    }

    /// The release was already read, so this does not spend another query. With a folder, the file
    /// is extracted there.
    pub fn install_release(
        &self,
        target: &Target,
        id: &str,
        published: &Published,
        folder: Option<&str>,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        target.check_connected()?;
        let state = target.explain(load_recovered(&target.store(), cancel))?;
        let layout = if folder.is_some() { Layout::Folder } else { Layout::File };
        let order = Order { id, group: Group::Custom, published, folder, layout };
        target.explain(self.install_published(target, &state, order, report, cancel))
    }

    fn install_published(
        &self,
        target: &Target,
        state: &State,
        Order { id, group, published, folder, layout }: Order,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        let file_name = folder.unwrap_or(&published.installer.file_name);
        let release = Release {
            version: published.version.clone(),
            path: destination(state, id, group, file_name)?,
            sha256: published.installer.sha256,
            files: BTreeMap::new(),
            layout,
        };
        if folder.is_none() {
            check_ownership(&target.store(), state, id, &release, cancel)?;
        }
        let source = match self.cache.find(id, release.sha256, cancel)? {
            Some(source) => source,
            None => self.download(target, id, published, report, cancel)?,
        };
        self.place(target, id, release, &source, false, report, cancel)
    }

    /// `replaces_changes` is the confirmation of the user to lose what changed on the USB.
    pub fn install_local(
        &self,
        target: &Target,
        name: &str,
        source: &Path,
        replaces_changes: bool,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        target.check_connected()?;
        let id = &local::id_of(name);
        let state = target.explain(load_recovered(&target.store(), cancel))?;
        let path = destination(&state, id, Group::Custom, name)?;
        let phase = Phase::ReadingSource;
        let mut reading = |done, total| report(Progress { phase, done, total: Some(total) });
        let (version, packed) =
            local::pack(&self.cache, id, source, &target.root, &mut reading, cancel)?;
        let release = Release {
            version,
            path,
            sha256: packed.sha256,
            files: BTreeMap::new(),
            layout: Layout::Mirror,
        };
        let placed =
            self.place(target, id, release, &packed.path, replaces_changes, report, cancel);
        target.explain(placed)
    }

    pub fn install_branch(
        &self,
        target: &Target,
        branch: &Branch,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        target.check_connected()?;
        let id = &rst::id_of(branch.major);
        let state = target.explain(load_recovered(&target.store(), cancel))?;
        if let Some(installed) = state.programs.get(id)
            && version::compare(&installed.release.version, &branch.version).is_gt()
        {
            let installed = installed.release.version.clone();
            return Err(Error::NewerOnUsb { installed, imported: branch.version.clone() });
        }
        let source = self.cache.find(id, branch.sha256, cancel)?;
        let source = source.ok_or_else(|| Error::ImportNotCached(branch.version.clone()))?;
        let release = Release {
            version: branch.version.clone(),
            path: rst::path_of(branch.major),
            sha256: branch.sha256,
            files: BTreeMap::new(),
            layout: Layout::Mirror,
        };
        target.explain(self.place(target, id, release, &source, false, report, cancel))
    }

    /// Keeps the imported package even when no drive uses it, because it cannot be downloaded again.
    pub fn protect(&self, branch: &Branch) {
        let mut imported = self.imported.lock().unwrap_or_else(PoisonError::into_inner);
        imported.insert(rst::id_of(branch.major), branch.sha256);
    }

    fn prune(&self, id: &str, mut in_use: Vec<Sha256>) {
        let imported = self.imported.lock().unwrap_or_else(PoisonError::into_inner);
        in_use.extend(imported.get(id));
        self.cache.prune(id, &in_use);
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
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
                &|size| target.check_capacity(size, size),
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
        replaces_changes: bool,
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
        let placed = self.place(target, id, release, &source, replaces_changes, report, cancel);
        target.explain(placed)
    }

    #[expect(clippy::too_many_arguments)]
    fn place(
        &self,
        target: &Target,
        id: &str,
        mut release: Release,
        source: &Path,
        replaces_changes: bool,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Found> {
        // The download can take long enough for the USB, or its content, to change meanwhile.
        target.check_connected()?;
        let store = target.store();
        let state = load_recovered(&store, cancel)?;
        // The files of a folder are not known until they are extracted.
        let is_known_folder = feeds::archive_of(id).1.is_some();
        let mut package = match release.layout {
            Layout::File if !is_known_folder => {
                check_ownership(&store, &state, id, &release, cancel)?;
                None
            }
            Layout::File | Layout::Folder => Some(Package::open_downloaded(source, id)?),
            Layout::Mirror => Some(Package::open_packed(source, id)?),
        };
        let current = state.programs.get(id).map(|installed| &installed.release);
        let protected = current.filter(|_| local::is_local(id) && !replaces_changes);
        let modified = || Error::ModifiedOnUsb(release.path.file_name.clone());
        if let Some(current) = protected
            && !is_intact(&store, current, cancel)?
        {
            return Err(modified());
        }
        if let (Some(package), Some(current)) = (&mut package, current)
            && current.path.is_same_file(&release.path)
        {
            package.skip_unchanged(&store.resolve(&release.path), &current.files, cancel)?;
        }
        store.create_folders(release.path.group)?;
        let mut source = File::open(source).map_err(Error::LocalIo)?;
        let size = match &package {
            Some(package) => package.size(),
            None => source.metadata().map_err(Error::LocalIo)?.len(),
        };
        let (needed, largest_file) = match &package {
            Some(package) => (package.needed_space(), package.largest_file()),
            None => (size, size),
        };
        target.check_capacity(needed, largest_file)?;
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
        if let Some(current) = protected {
            let folder = store.resolve(&current.path);
            if folders::edited_file(&partial, &folder, &current.files, cancel)?.is_some() {
                remove_partial(&partial);
                return Err(modified());
            }
        }
        let pending = Pending { id: id.to_owned(), installed: Installed { release, previous } };
        let reserved = store
            .check_size(&state, id, &pending.installed)
            .and_then(|()| store.reserve_for(id, &state));
        if let Err(error) = reserved {
            remove_partial(&partial);
            return Err(error);
        }
        write_json(&pending_path(&store), &pending)?;
        let hashes: Vec<_> =
            [Some(&pending.installed.release), pending.installed.previous.as_ref()]
                .into_iter()
                .flatten()
                .map(|release| release.sha256)
                .collect();
        if let Err(error) = replace(&store, &state, &pending) {
            if is_replaced_version_safe(&store, &state, id) {
                discard(&store, &state, &pending);
            }
            return Err(error);
        }
        let installed = pending.installed.clone();
        commit(&store, state, pending)?;
        self.prune(id, hashes);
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
            if release.layout == Layout::Mirror {
                return self.repack_previous(store, id, current, report, cancel);
            }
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

    /// The USB has every file of these programs, so it is enough to go back from any PC.
    fn repack_previous(
        &self,
        store: &Store,
        id: &str,
        current: &Installed,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Option<Release>> {
        let release = &current.release;
        if !is_intact(store, release, cancel)? {
            return Ok(current.previous.clone());
        }
        let folder = store.resolve(&release.path);
        let items = folders::items(&folder, &release.files)?;
        let total = Some(items.iter().map(|item| item.size).sum());
        let phase = Phase::SavingPrevious;
        let packed = self.cache.pack(
            id,
            &items,
            &mut |done| report(Progress { phase, done, total }),
            SourceErrors {
                unreadable: |_, error| Error::UsbIo(error),
                changed: |_| Error::DamagedCopy,
            },
            || Ok(()),
            cancel,
        )?;
        if packed.files != release.files {
            return Err(Error::DamagedCopy);
        }
        Ok(Some(Release { files: BTreeMap::new(), sha256: packed.sha256, ..release.clone() }))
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
    let partial = partial_path(store, release.sha256);
    // The USB may have been edited on another PC since it was removed.
    let is_edited = match state.programs.get(&pending.id).map(|installed| &installed.release) {
        Some(current) if local::is_local(&pending.id) => {
            let folder = store.resolve(&current.path);
            folders::edited_file(&partial, &folder, &current.files, cancel)?.is_some()
        }
        _ => false,
    };
    let is_allowed = is_allowed && !is_edited;
    if is_allowed && is_intact(store, release, cancel)? {
        return commit(store, state, pending);
    }
    let is_complete = || {
        if release.is_folder() {
            folders::can_finish(&partial, &store.resolve(&release.path), release.contents(), cancel)
        } else {
            Ok(files::usable_hash(&partial, cancel)? == Some(release.sha256))
        }
    };
    if !is_allowed || !is_complete()? {
        discard(store, &state, &pending);
        return Ok(state);
    }
    match replace(store, &state, &pending) {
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

fn replace(store: &Store, state: &State, pending: &Pending) -> Result<()> {
    let release = &pending.installed.release;
    let (partial, path) = (partial_path(store, release.sha256), store.resolve(&release.path));
    if release.is_folder() {
        let obstacles = obstacles(state, &pending.id, release);
        return folders::move_into(&partial, &path, release.contents(), &obstacles);
    }
    rename_durably(&partial, &path)
        .map_err(|error| Error::replacing_file(error, release.path.to_string()))
}

fn commit(store: &Store, mut state: State, pending: Pending) -> Result<State> {
    let replaced = state.programs.insert(pending.id, pending.installed);
    match replaced.map(|replaced| replaced.release) {
        Some(release) if release.is_folder() => {
            let current = state.files_in(&release.path);
            let contents = release.contents();
            let is_leftover = |path: &InnerPath| {
                !contents.is_settings(path) && !current.contains_key(&path.key())
            };
            let files: BTreeSet<_> =
                release.files.keys().filter(|path| is_leftover(path)).cloned().collect();
            let mut hashes = BTreeMap::new();
            if release.layout == Layout::Mirror {
                hashes.clone_from(&release.files);
                hashes.retain(|path, _| files.contains(path));
            }
            state.folder_leftovers.push(FolderLeftovers { folder: release.path, files, hashes });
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
    for FolderLeftovers { folder, mut files, mut hashes } in folder_leftovers {
        // A later version can bring back a file that could not be deleted before.
        let current = state.files_in(&folder);
        files.retain(|path| !current.contains_key(&path.key()));
        let files = folders::delete(&store.resolve(&folder), files, &hashes);
        if !files.is_empty() {
            hashes.retain(|path, _| files.contains(path));
            state.folder_leftovers.push(FolderLeftovers { folder, files, hashes });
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
        folders::undo_move(&partial, &store.resolve(&release.path), release.contents(), &ours);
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
    let with_id = match file_name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem} ({id}).{extension}"),
        None => format!("{file_name} ({id})"),
    };
    [file_name.to_owned(), with_id]
        .into_iter()
        .filter_map(|name| ToolPath::try_from(format!("{}/{name}", group.folder())).ok())
        .find(|path| owner_allows(state, id, path))
        .ok_or_else(|| Error::ForeignFile(format!("{}/{file_name}", group.folder())))
}

/// The app only knows the content of every file in the programs that are a mirror.
fn obstacles(state: &State, id: &str, release: &Release) -> Files {
    let replaced = state.programs.get(id).map(|installed| &installed.release);
    replaced
        .filter(|replaced| {
            replaced.layout == Layout::Mirror && replaced.path.is_same_file(&release.path)
        })
        .map(|replaced| folders::obstacles(&release.files, &replaced.files))
        .unwrap_or_default()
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
    if let Some((parent, _)) = path.file_name.split_once('/') {
        let is_file = store.resolve(path).parent().is_some_and(Path::is_file);
        if is_file {
            return Err(Error::Obstructed(format!("{}/{parent}", path.group.folder())));
        }
    }
    if release.is_folder() {
        let folder = store.resolve(path);
        if let Some(inner) =
            folders::obstruction(&folder, &release.files, &obstacles(state, id, release), cancel)?
        {
            let obstructed = format!("{path}/{inner}");
            return Err(Error::Obstructed(obstructed.trim_end_matches('/').to_owned()));
        }
        let ours = state.files_in(path);
        return match folders::foreign_file(&folder, release.contents(), &ours, cancel)? {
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
        return folders::is_intact(&store.resolve(&release.path), release.contents(), cancel);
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
        assert!(target("FAT32").check_capacity(2 * FAT_MAX_FILE, FAT_MAX_FILE).is_ok());
        let error = target("FAT32").check_capacity(0, FAT_MAX_FILE + 1).unwrap_err();
        assert!(matches!(error, Error::FileTooLarge { .. }));
        assert!(target("exFAT").check_capacity(0, FAT_MAX_FILE + 1).is_ok());
        assert!(target("NTFS").check_capacity(0, FAT_MAX_FILE + 1).is_ok());
    }
}
