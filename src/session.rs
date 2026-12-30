use std::{
    collections::{BTreeMap, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

use url::Url;

use crate::{
    cache::Cache,
    drives::{Drive, usb_drives},
    engine::{Engine, Found, Phase, Progress, Request, Status, Target, status},
    error::{Error, Result},
    feeds::{Feeds, Published},
    files,
    github::{self, Asset, GithubTool, Known, ReleaseStore, Repository},
    hash::Sha256,
    http::HttpClient,
    index::{Catalog, INDEX_URL, IndexStore, Package},
    local::{self, LocalTool, Snapshot},
    manifest::{Installer, MANIFESTS_URL},
    names::is_own_id,
    rst::{self, Branch, Setup},
    selection::{Selection, SelectionFile},
    starter::{Group, PROGRAMS},
    state::{Layout, Release},
    version,
};

const SEARCH_LIMIT: usize = 30;

pub type Repaint = Arc<dyn Fn() + Send + Sync>;
pub type DriveList = Arc<dyn Fn() -> std::io::Result<Vec<Drive>> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    File,
    Folder,
    IntelSetups,
}

/// Asks the user for files or folders of this PC. Nothing is returned when they cancel.
pub type Picker = Arc<dyn Fn(Pick) -> Vec<PathBuf> + Send + Sync>;

/// Where the session gets its data from; tests replace every part.
pub struct Sources {
    pub http: HttpClient,
    pub index_url: Url,
    pub manifests_url: Url,
    pub feeds: Feeds,
    pub github_url: Url,
    pub drives: DriveList,
    pub drive_poll: Duration,
    pub picker: Picker,
    pub rst: rst::Tools,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            http: HttpClient::default(),
            index_url: INDEX_URL.parse().expect("constant URL"),
            manifests_url: MANIFESTS_URL.parse().expect("constant URL"),
            feeds: Feeds::default(),
            github_url: github::API_URL.parse().expect("constant URL"),
            drives: Arc::new(usb_drives),
            drive_poll: Duration::from_secs(3),
            picker: Arc::new(pick),
            rst: rst::Tools::default(),
        }
    }
}

fn pick(what: Pick) -> Vec<PathBuf> {
    let dialog = rfd::FileDialog::new();
    match what {
        Pick::File => dialog.pick_file().into_iter().collect(),
        Pick::Folder => dialog.pick_folder().into_iter().collect(),
        Pick::IntelSetups => {
            let downloads = std::env::home_dir().map(|home| home.join("Downloads"));
            let dialog = match downloads.filter(|folder| folder.is_dir()) {
                Some(folder) => dialog.set_directory(folder),
                None => dialog,
            };
            dialog.add_filter("Intel RST setup", &["exe"]).pick_files().unwrap_or_default()
        }
    }
}

enum Event {
    Drives(std::io::Result<Vec<Drive>>),
    Catalog(Result<Catalog>),
    CatalogRefreshed,
    Release(String, Result<Known>),
    Inspected(Result<BTreeMap<String, Found>>),
    Progress(String, Progress),
    Finished(String, Result<Found>),
    Scanned(String, Result<Snapshot>),
    Picked(Pick, Vec<PathBuf>),
    SetupChecked(Result<Setup>),
    Imported(Result<Branch>),
    ImportStep(ImportStep),
    ImportEnded,
    PickerClosed,
    SelectionNotSaved(Error),
    JobEnded,
}

pub struct Row {
    pub id: String,
    pub name: String,
    pub notices: Vec<String>,
    pub selected: bool,
    pub is_listed: bool,
    pub is_custom: bool,
    pub status: Option<Status>,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub previous: Option<String>,
    pub activity: Option<Activity>,
    pub error: Option<String>,
    /// Its changes on the USB are work of the user, so replacing them has to be confirmed.
    pub needs_confirmation: bool,
    pub release_files: Option<ReleaseFiles>,
}

/// What the user can decide about a tool published on GitHub.
pub struct ReleaseFiles {
    pub names: Vec<String>,
    pub chosen: Option<String>,
    /// Only for a ZIP file: whether it is extracted.
    pub extract: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Waiting,
    Running(Progress),
}

/// The setups of Intel RST are first checked, then the user confirms, and then they are extracted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportStep {
    Checking,
    Extracting(String),
}

#[derive(Default)]
pub struct Import {
    pub step: Option<ImportStep>,
    /// Signed by Intel and waiting for the user to accept running them.
    pub setups: Vec<Setup>,
    pub errors: Vec<String>,
    pub is_cancelling: bool,
}

enum Task {
    Package(Request),
    Local { id: String, tool: LocalTool, replaces_changes: bool },
    Release { id: String, published: Published, folder: Option<String> },
    Branch { id: String, branch: Branch },
}

impl Task {
    fn id(&self) -> &str {
        match self {
            Self::Package(request) => &request.id,
            Self::Local { id, .. } | Self::Release { id, .. } | Self::Branch { id, .. } => id,
        }
    }
}

/// The programs a removed USB drive left unfinished. Restoring a version is not recorded:
/// it may be completed on reconnection, and resuming it as an install would undo it.
struct Interrupted {
    drive: Drive,
    programs: HashSet<String>,
}

pub struct Session {
    engine: Arc<Engine>,
    index: Arc<IndexStore>,
    releases: Arc<ReleaseStore>,
    sources: Arc<Sources>,
    selection: Selection,
    selections_to_save: Option<Sender<Selection>>,
    sender: Sender<Event>,
    receiver: Receiver<Event>,
    repaint: Repaint,
    cancel: Arc<AtomicBool>,
    drives: Vec<Drive>,
    drive: Option<Drive>,
    catalog: Option<Catalog>,
    found: Option<BTreeMap<String, Found>>,
    activities: HashMap<String, Activity>,
    errors: HashMap<String, String>,
    /// What the local tools contain on this PC, or why they could not be read.
    snapshots: HashMap<String, std::result::Result<Snapshot, String>>,
    /// The last answer of GitHub for every tool, and why the newest query failed.
    known_releases: HashMap<String, Known>,
    release_errors: HashMap<String, String>,
    interrupted: Option<Interrupted>,
    index_error: Option<String>,
    usb_error: Option<Error>,
    drives_error: Option<String>,
    notice: Option<String>,
    is_refreshing: bool,
    is_busy: bool,
    is_auto_select_paused: bool,
    is_picking: bool,
    import: Import,
    cancel_import: Arc<AtomicBool>,
}

impl Session {
    pub fn start(data_folder: &Path, sources: Sources, repaint: Repaint) -> Self {
        let (sender, receiver) = mpsc::channel();
        let cache = Cache::new(data_folder.join("cache"));
        let engine = Engine::new(sources.http.clone(), sources.manifests_url.clone(), cache)
            .with_feeds(sources.feeds.clone());
        let selection_file = SelectionFile::new(data_folder.join("selection.json"));
        let events = Events { sender: sender.clone(), repaint: repaint.clone() };
        let (selection, selections_to_save, notice) = match selection_file.load() {
            Ok(selection) => (selection, Some(save_in_background(selection_file, events)), None),
            Err(Error::DamagedSelection) => {
                let sender = save_in_background(selection_file, events);
                (Selection::default(), Some(sender), Some(Error::DamagedSelection.to_string()))
            }
            // Saving now would replace a file that may still be fine.
            Err(error) => (Selection::default(), None, Some(error.to_string())),
        };
        selection.branches().for_each(|(_, branch)| engine.protect(branch));
        let releases = Arc::new(ReleaseStore::new(data_folder.join("github.json")));
        let known_releases = selection
            .github()
            .filter_map(|(id, _)| Some((id.to_owned(), releases.known(id)?)))
            .collect();
        let mut session = Self {
            engine: Arc::new(engine),
            index: Arc::new(IndexStore::new(data_folder.join("index"))),
            releases,
            sources: Arc::new(sources),
            selection,
            selections_to_save,
            sender,
            receiver,
            repaint,
            cancel: Arc::default(),
            drives: Vec::new(),
            drive: None,
            catalog: None,
            found: None,
            activities: HashMap::new(),
            errors: HashMap::new(),
            snapshots: HashMap::new(),
            known_releases,
            release_errors: HashMap::new(),
            interrupted: None,
            index_error: None,
            usb_error: None,
            drives_error: None,
            notice,
            is_refreshing: false,
            is_busy: false,
            is_auto_select_paused: false,
            is_picking: false,
            import: Import::default(),
            cancel_import: Arc::default(),
        };
        session.watch_drives();
        session.refresh(false);
        session
    }

    pub fn drives(&self) -> &[Drive] {
        &self.drives
    }

    pub fn drive(&self) -> Option<&Drive> {
        self.drive.as_ref()
    }

    pub fn catalog(&self) -> Option<&Catalog> {
        self.catalog.as_ref()
    }

    pub fn is_busy(&self) -> bool {
        self.is_busy
    }

    pub fn is_inspecting(&self) -> bool {
        self.is_busy && self.found.is_none()
    }

    pub fn is_cancelling(&self) -> bool {
        self.is_busy && self.cancel.load(Ordering::Relaxed)
    }

    pub fn is_refreshing(&self) -> bool {
        self.is_refreshing
    }

    pub fn index_error(&self) -> Option<&str> {
        self.index_error.as_deref()
    }

    pub fn usb_error(&self) -> Option<&Error> {
        self.usb_error.as_ref()
    }

    pub fn notices(&self) -> impl Iterator<Item = &str> {
        [&self.drives_error, &self.notice].into_iter().flatten().map(String::as_str)
    }

    pub fn search(&self, query: &str) -> Vec<&Package> {
        self.catalog.as_ref().map(|catalog| catalog.search(query, SEARCH_LIMIT)).unwrap_or_default()
    }

    pub fn is_listed(&self, id: &str) -> bool {
        self.selection.contains(id)
    }

    pub fn select_drive(&mut self, drive: Drive) {
        if self.is_busy {
            return;
        }
        self.notice = None;
        self.use_drive(drive);
    }

    fn use_drive(&mut self, drive: Drive) {
        if self.interrupted.as_ref().is_some_and(|job| job.drive.is_same_volume(&drive)) {
            self.notice = None;
        }
        self.drive = Some(drive);
        self.is_auto_select_paused = false;
        self.errors.clear();
        self.inspect();
    }

    pub fn set_selected(&mut self, id: &str, selected: bool) {
        self.selection.set_selected(id, selected);
        self.save_selection();
    }

    pub fn add_program(&mut self, id: &str, name: &str) {
        self.selection.add(id, name);
        self.save_selection();
    }

    pub fn is_picking(&self) -> bool {
        self.is_picking
    }

    /// Opens a system dialog without blocking the window.
    pub fn pick(&mut self, what: Pick) {
        if self.is_picking {
            return;
        }
        self.is_picking = true;
        let (events, picker) = (self.events(), self.sources.picker.clone());
        thread::spawn(move || {
            let events = EndsWith { events, last: Some(Event::PickerClosed) };
            events.send(Event::Picked(what, picker(what)));
        });
    }

    pub fn add_local(&mut self, source: PathBuf) {
        match LocalTool::new(source).and_then(|tool| self.selection.add_local(tool)) {
            Ok(()) => {
                self.notice = None;
                self.save_selection();
                self.scan_new_tools();
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    pub fn import(&self) -> &Import {
        &self.import
    }

    /// The last version of a branch that was imported on this PC.
    pub fn imported_version(&self, major: u32) -> Option<&str> {
        self.selection.find_branch(&rst::id_of(major)).map(|branch| branch.version.as_str())
    }

    /// Only reads the files; running them needs `import_setups`.
    pub fn check_setups(&mut self, paths: Vec<PathBuf>) {
        if self.import.step.is_some() || paths.is_empty() {
            return;
        }
        self.import = Import { step: Some(ImportStep::Checking), ..Import::default() };
        self.run_import(move |sources, _, events, cancel| {
            for path in paths {
                if files::check_cancelled(cancel).is_err() {
                    return;
                }
                let check = || sources.rst.check(&path);
                let result = catch_unwind(AssertUnwindSafe(check)).unwrap_or(Err(Error::Internal));
                events.send(Event::SetupChecked(result));
            }
        });
    }

    /// The user accepted running the setups to extract their drivers.
    pub fn import_setups(&mut self) {
        if self.import.step.is_some() || self.import.setups.is_empty() {
            return;
        }
        let setups = std::mem::take(&mut self.import.setups);
        self.import = Import { step: Some(ImportStep::Checking), ..Import::default() };
        let mut imported: BTreeMap<_, _> = self
            .selection
            .branches()
            .map(|(_, branch)| (branch.major, branch.version.clone()))
            .collect();
        self.run_import(move |sources, engine, events, cancel| {
            for setup in setups {
                if files::check_cancelled(cancel).is_err() {
                    return;
                }
                events.send(Event::ImportStep(ImportStep::Extracting(setup.version.clone())));
                let import = || sources.rst.import(engine.cache(), &setup.path, &imported, cancel);
                let result = catch_unwind(AssertUnwindSafe(import)).unwrap_or(Err(Error::Internal));
                if let Ok(branch) = &result {
                    imported.insert(branch.major, branch.version.clone());
                    engine.protect(branch);
                }
                events.send(Event::Imported(result));
            }
        });
    }

    pub fn discard_setups(&mut self) {
        self.import.setups.clear();
    }

    pub fn cancel_import(&mut self) {
        self.import.is_cancelling = true;
        self.cancel_import.store(true, Ordering::Relaxed);
    }

    /// It only writes to the cache of this PC, so it does not need a USB drive.
    fn run_import(
        &mut self,
        work: impl FnOnce(&Sources, &Engine, &Events, &AtomicBool) + Send + 'static,
    ) {
        self.cancel_import = Arc::default();
        let events = EndsWith { events: self.events(), last: Some(Event::ImportEnded) };
        let (sources, engine) = (self.sources.clone(), self.engine.clone());
        let cancel = self.cancel_import.clone();
        thread::spawn(move || work(&sources, &engine, &events, &cancel));
    }

    /// Returns whether the text was a repository.
    pub fn add_github(&mut self, text: &str) -> bool {
        let repository = match text.parse::<Repository>() {
            Ok(repository) => repository,
            Err(error) => {
                self.notice = Some(error.to_string());
                return false;
            }
        };
        self.notice = None;
        self.selection.add_github(GithubTool::new(repository.clone()));
        self.save_selection();
        let (releases, sources) = (self.releases.clone(), self.sources.clone());
        let events = self.events();
        thread::spawn(move || refresh_release(&releases, &sources, &repository, false, &events));
        true
    }

    pub fn choose_file(&mut self, id: &str, name: &str) {
        let Some(latest) = self.known_releases.get(id).map(|known| &known.latest) else { return };
        let asset = latest.assets.iter().find(|asset| asset.name == name);
        if let (Some(asset), Some(tool)) = (asset, self.selection.find_github_mut(id)) {
            tool.choose(asset, &latest.version);
            self.errors.remove(id);
            self.save_selection();
        }
    }

    pub fn set_extracted(&mut self, id: &str, extract: bool) {
        if let Some(tool) = self.selection.find_github_mut(id) {
            tool.extract = extract;
            self.save_selection();
        }
    }

    /// Reads the local tools that were added after the last check.
    fn scan_new_tools(&mut self) {
        if self.is_busy || self.found.is_none() {
            return;
        }
        let tools = self.local_tools(|id| !self.snapshots.contains_key(id));
        if !tools.is_empty() {
            self.run(move |job| job.scan(tools));
        }
    }

    fn local_tools(&self, is_wanted: impl Fn(&str) -> bool) -> Vec<(String, PathBuf)> {
        let tools = self.selection.local().filter(|(id, _)| is_wanted(id));
        tools.map(|(id, tool)| (id.to_owned(), tool.source.clone())).collect()
    }

    pub fn remove_program(&mut self, id: &str) {
        self.selection.remove(id);
        self.save_selection();
    }

    fn save_selection(&self) {
        // The thread that saves it ends together with the session.
        if let Some(sender) = &self.selections_to_save {
            let _ = sender.send(self.selection.clone());
        }
    }

    pub fn rows(&self, group: Group) -> Vec<Row> {
        let starters = PROGRAMS.iter().filter(|program| program.group == group).map(|program| {
            let notices = program.notice.into_iter().map(str::to_owned).collect();
            self.row(program.id, program.name, notices)
        });
        let local = self
            .selection
            .local()
            .filter(|_| group == Group::Custom)
            .map(|(id, tool)| self.row(id, &tool.name, self.local_notices(id, tool)));
        let github =
            self.selection.github().filter(|_| group == Group::Custom).map(|(id, tool)| {
                self.row(id, &tool.repository.to_string(), self.github_notices(id, tool))
            });
        let branches = self
            .selection
            .branches()
            .filter(|_| group == Group::Drivers)
            .map(|(id, branch)| self.row(id, &branch_name(branch.major), Vec::new()));
        let custom = self
            .selection
            .custom()
            .filter(|_| group == Group::Custom)
            .map(|(id, program)| self.row(id, &program.name, Vec::new()));
        let unlisted = self
            .found
            .iter()
            .flatten()
            .filter(|(id, found)| {
                found.installed.release.path.group == group && !self.selection.contains(id)
            })
            .map(|(id, found)| {
                let package = self.catalog.as_ref().and_then(|catalog| catalog.find(id));
                let known = package.map(|package| package.name.as_str());
                let folder = found.installed.release.path.file_name.as_str();
                let name = known.unwrap_or(if is_own_id(id) { folder } else { id });
                let branch = rst::branch_of(id).map(branch_name);
                self.row(id, branch.as_deref().unwrap_or(name), Vec::new())
            });
        starters.chain(branches).chain(custom).chain(local).chain(github).chain(unlisted).collect()
    }

    fn local_notices(&self, id: &str, tool: &LocalTool) -> Vec<String> {
        let origin = format!("Copied from {}", tool.source.display());
        let problem = self.snapshots.get(id).and_then(|snapshot| snapshot.as_ref().err());
        [origin].into_iter().chain(problem.cloned()).collect()
    }

    fn github_notices(&self, id: &str, tool: &GithubTool) -> Vec<String> {
        let origin = format!("Latest release of https://github.com/{}", tool.repository);
        let known = self.known_releases.contains_key(id);
        let outdated = self.release_errors.get(id).map(|error| {
            let suffix = if known { " The last known release is used." } else { "" };
            format!("{error}{suffix}")
        });
        let problem = known.then(|| self.release_asset(id, tool).err()).flatten();
        let problem = problem.map(|error| error.to_string());
        [Some(origin), outdated, problem].into_iter().flatten().collect()
    }

    /// The file to install, which always has a SHA256.
    fn release_asset(&self, id: &str, tool: &GithubTool) -> Result<(&Known, &Asset, Sha256)> {
        let name = || tool.repository.to_string();
        let known = self.known_releases.get(id).ok_or_else(|| Error::UnknownRelease(name()))?;
        let asset = tool.find(&known.latest).ok_or_else(|| Error::FileNotChosen(name()))?;
        let hash = asset.sha256.ok_or_else(|| Error::NoDigest(asset.name.clone()))?;
        Ok((known, asset, hash))
    }

    fn release_task(&self, id: &str, tool: &GithubTool) -> Result<Task> {
        let (known, asset, sha256) = self.release_asset(id, tool)?;
        let installer = Installer { url: asset.url()?, sha256, file_name: asset.name.clone() };
        Ok(Task::Release {
            id: id.to_owned(),
            published: Published { version: known.latest.version.clone(), installer },
            folder: tool.folder(asset).map(str::to_owned),
        })
    }

    fn release_files(&self, id: &str) -> Option<ReleaseFiles> {
        let tool = self.selection.find_github(id)?;
        let latest = &self.known_releases.get(id)?.latest;
        let chosen = tool.find(latest);
        Some(ReleaseFiles {
            names: latest.assets.iter().map(|asset| asset.name.clone()).collect(),
            chosen: chosen.map(|asset| asset.name.clone()),
            extract: chosen.filter(|asset| asset.is_zip()).map(|_| tool.extract),
        })
    }

    fn row(&self, id: &str, name: &str, mut notices: Vec<String>) -> Row {
        notices.extend(rst::branch_of(id).map(branch_notice));
        let found = self.found_program(id);
        let latest = self.latest(id);
        let status = self.found.as_ref().map(|_| match found {
            Some(found) if local::is_local(id) => self.local_status(id, found),
            Some(found) if let Some(tool) = self.selection.find_github(id) => {
                self.release_status(id, tool, found)
            }
            Some(found) if let Some(branch) = self.selection.find_branch(id) => {
                branch_status(branch, found)
            }
            found => status(found, latest),
        });
        let previous = found
            .filter(|found| found.can_roll_back)
            .and_then(|found| found.installed.previous.as_ref());
        Row {
            id: id.to_owned(),
            name: name.to_owned(),
            notices,
            selected: self.selection.is_selected(id),
            is_listed: self.selection.contains(id),
            is_custom: self.selection.is_custom(id),
            status,
            needs_confirmation: local::is_local(id) && status == Some(Status::Modified),
            installed: found.map(|found| found.installed.release.version.clone()),
            latest: latest.map(str::to_owned),
            previous: previous.map(|release| release.version.clone()),
            activity: self.activities.get(id).copied(),
            error: self.errors.get(id).cloned(),
            release_files: self.release_files(id),
        }
    }

    fn found_program(&self, id: &str) -> Option<&Found> {
        self.found.as_ref()?.get(id)
    }

    /// Dates can repeat or go back, so only the content decides.
    fn local_status(&self, id: &str, found: &Found) -> Status {
        match self.snapshots.get(id) {
            _ if !found.intact => Status::Modified,
            Some(Ok(snapshot)) if snapshot.files == found.installed.release.files => {
                Status::UpToDate
            }
            Some(Ok(_)) => Status::Outdated,
            Some(Err(_)) | None => Status::Unknown,
        }
    }

    /// Tags have no common format and a file can be published again, so only the content decides.
    fn release_status(&self, id: &str, tool: &GithubTool, found: &Found) -> Status {
        let installed = &found.installed.release;
        match self.release_asset(id, tool) {
            _ if !found.intact => Status::Modified,
            Ok((_, asset, hash))
                if installed.sha256 == hash
                    && (installed.layout == Layout::Folder) == tool.folder(asset).is_some() =>
            {
                Status::UpToDate
            }
            Ok(_) => Status::Outdated,
            Err(_) => Status::Unknown,
        }
    }

    fn latest(&self, id: &str) -> Option<&str> {
        if let Some(branch) = self.selection.find_branch(id) {
            return Some(&branch.version);
        }
        if self.selection.find_github(id).is_some() {
            return self.known_releases.get(id).map(|known| known.latest.version.as_str());
        }
        if local::is_local(id) {
            let snapshot = self.snapshots.get(id)?.as_ref().ok()?;
            let installed = self.found_program(id).map(|found| &found.installed.release);
            let is_same = |release: &&Release| release.files == snapshot.files;
            return Some(installed.filter(is_same).map_or(&snapshot.version, |same| &same.version));
        }
        self.catalog.as_ref()?.find(id).map(|package| package.version.as_str())
    }

    /// Selected programs that are missing or damaged. Outdated ones belong to “Update all”,
    /// so going back to a previous version is not undone here.
    pub fn programs_to_apply(&self) -> Vec<(String, Group)> {
        self.programs_with(|row| {
            row.selected
                && !row.needs_confirmation
                && matches!(row.status, Some(Status::NotInstalled | Status::Modified))
        })
    }

    pub fn programs_to_update(&self) -> Vec<(String, Group)> {
        self.programs_with(|row| row.status == Some(Status::Outdated))
    }

    /// What an interrupted “Apply selection” or “Update all” left to do on the current drive.
    pub fn programs_to_resume(&self) -> Vec<(String, Group)> {
        let Some(job) = &self.interrupted else { return Vec::new() };
        if !self.drive.as_ref().is_some_and(|drive| drive.is_same_volume(&job.drive)) {
            return Vec::new();
        }
        self.programs_with(|row| {
            job.programs.contains(&row.id)
                && !row.needs_confirmation
                && match row.status {
                    Some(Status::NotInstalled | Status::Modified) => row.selected || !row.is_listed,
                    Some(Status::Outdated) => true,
                    Some(Status::UpToDate | Status::Unknown | Status::Imported) | None => false,
                }
        })
    }

    fn programs_with(&self, condition: impl Fn(&Row) -> bool) -> Vec<(String, Group)> {
        let rows = |group| self.rows(group).into_iter().map(move |row| (row, group));
        Group::ALL
            .into_iter()
            .flat_map(rows)
            .filter(|(row, _)| self.catalog.is_some() || is_own_id(&row.id))
            .filter(|(row, _)| condition(row))
            .map(|(row, group)| (row.id, group))
            .collect()
    }

    pub fn apply(&mut self) {
        self.install(self.programs_to_apply());
    }

    pub fn update_all(&mut self) {
        self.install(self.programs_to_update());
    }

    pub fn resume(&mut self) {
        self.install(self.programs_to_resume());
    }

    /// Overwrites what the user changed on the USB, after they confirmed it.
    pub fn replace_changes(&mut self, id: &str) {
        if let Some(tool) = self.selection.find_local(id).cloned() {
            self.run_tasks(vec![Task::Local { id: id.to_owned(), tool, replaces_changes: true }]);
        }
    }

    fn install(&mut self, programs: Vec<(String, Group)>) {
        if self.is_busy {
            return;
        }
        let mut tasks = Vec::new();
        for (id, group) in programs {
            if let Some(tool) = self.selection.find_local(&id).cloned() {
                tasks.push(Task::Local { id, tool, replaces_changes: false });
            } else if let Some(branch) = self.selection.find_branch(&id).cloned() {
                tasks.push(Task::Branch { id, branch });
            } else if let Some(tool) = self.selection.find_github(&id) {
                match self.release_task(&id, tool) {
                    Ok(task) => tasks.push(task),
                    Err(error) => _ = self.errors.insert(id, error.to_string()),
                }
            } else if let Some(version) = self.latest(&id).map(str::to_owned) {
                tasks.push(Task::Package(Request { id, version, group }));
            } else {
                self.errors.insert(id.clone(), Error::NotInIndex(id).to_string());
            }
        }
        self.run_tasks(tasks);
    }

    fn run_tasks(&mut self, tasks: Vec<Task>) {
        if self.is_busy || self.found.is_none() {
            return;
        }
        self.interrupted =
            self.drive.clone().map(|drive| Interrupted { drive, programs: HashSet::new() });
        for task in &tasks {
            self.errors.remove(task.id());
            self.activities.insert(task.id().to_owned(), Activity::Waiting);
        }
        self.run(move |job| tasks.into_iter().for_each(|task| job.install(task)));
    }

    /// `replaces_changes` confirms that changes made on the USB can be lost.
    pub fn roll_back(&mut self, id: &str, replaces_changes: bool) {
        if self.is_busy || self.found.is_none() {
            return;
        }
        self.interrupted = None;
        self.errors.remove(id);
        self.activities.insert(id.to_owned(), Activity::Waiting);
        let id = id.to_owned();
        self.run(move |job| {
            job.run_program(id.clone(), |target, report, cancel| {
                job.engine.roll_back(target, &id, replaces_changes, report, cancel)
            });
        });
    }

    pub fn rebuild_state(&mut self) {
        if self.is_busy {
            return;
        }
        self.found = None;
        self.usb_error = None;
        self.run(|job| {
            let result = job.target.store().set_damaged_state_aside();
            job.send(Event::Inspected(
                result.and_then(|()| job.engine.inspect(&job.target, &job.cancel)),
            ));
        });
    }

    pub fn inspect(&mut self) {
        if self.is_busy {
            return;
        }
        self.found = None;
        self.usb_error = None;
        self.snapshots.clear();
        let tools = self.local_tools(|_| true);
        self.run(move |job| {
            let found = job.engine.inspect(&job.target, &job.cancel);
            let is_usable = found.is_ok();
            job.send(Event::Inspected(found));
            if is_usable {
                job.scan(tools);
            }
        });
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn refresh_index(&mut self) {
        self.refresh(true);
    }

    /// Without `is_forced`, GitHub is not asked again about what it answered a moment ago.
    fn refresh(&mut self, is_forced: bool) {
        if self.is_refreshing {
            return;
        }
        self.is_refreshing = true;
        let needs_cached = self.catalog.is_none();
        let (index, sources) = (self.index.clone(), self.sources.clone());
        let releases = self.releases.clone();
        let repositories: Vec<_> =
            self.selection.github().map(|(_, tool)| tool.repository.clone()).collect();
        let events = self.events();
        thread::spawn(move || {
            let events = EndsWith { events, last: Some(Event::CatalogRefreshed) };
            if needs_cached && let Ok(catalog) = index.load() {
                events.send(Event::Catalog(Ok(catalog)));
            }
            for repository in &repositories {
                refresh_release(&releases, &sources, repository, is_forced, &events);
            }
            let refreshed = index.refresh(&sources.http, &sources.index_url);
            let is_online = refreshed.is_ok();
            events.send(Event::Catalog(refreshed));
            if is_online {
                let result = index.refresh_feeds(&sources.http, &sources.feeds);
                events.send(Event::Catalog(index.load()));
                if let Err(error) = result {
                    events.send(Event::Catalog(Err(error)));
                }
            }
        });
    }

    fn watch_drives(&self) {
        let (events, sources) = (self.events(), self.sources.clone());
        thread::spawn(move || {
            while events.send(Event::Drives((sources.drives)())) {
                thread::sleep(sources.drive_poll);
            }
        });
    }

    fn run(&mut self, work: impl FnOnce(&Job) + Send + 'static) {
        let Some(drive) = self.drive.clone() else { return };
        self.is_busy = true;
        self.cancel = Arc::default();
        let events = EndsWith { events: self.events(), last: Some(Event::JobEnded) };
        let (list, root, file_system) =
            (self.sources.drives.clone(), drive.root.clone(), drive.file_system.clone());
        let is_connected = move || {
            list().is_ok_and(|drives| drives.iter().any(|other| other.is_same_volume(&drive)))
        };
        let job = Job {
            engine: self.engine.clone(),
            target: Target::new(root, file_system).with_connection_check(is_connected),
            cancel: self.cancel.clone(),
            events,
        };
        thread::spawn(move || work(&job));
    }

    fn events(&self) -> Events {
        Events { sender: self.sender.clone(), repaint: self.repaint.clone() }
    }

    pub fn process_events(&mut self) {
        while let Ok(event) = self.receiver.try_recv() {
            self.process(event);
        }
    }

    fn process(&mut self, event: Event) {
        match event {
            Event::Drives(Ok(drives)) => {
                self.drives = drives;
                self.drives_error = None;
                self.follow_drive();
            }
            Event::Drives(Err(error)) => {
                self.drives_error = Some(format!(
                    "Windows could not list the drives: {error}. Reconnect the USB drive or restart the app."
                ));
            }
            Event::Catalog(Ok(catalog)) => {
                self.catalog = Some(catalog);
                self.index_error = None;
            }
            Event::Catalog(Err(error)) => self.index_error = Some(error.to_string()),
            Event::CatalogRefreshed => self.is_refreshing = false,
            Event::Release(id, Ok(known)) => {
                self.release_errors.remove(&id);
                let tool = self.selection.find_github_mut(&id);
                if tool.is_some_and(|tool| tool.choose_only(&known.latest)) {
                    self.save_selection();
                }
                self.known_releases.insert(id, known);
            }
            Event::Release(id, Err(error)) => {
                self.release_errors.insert(id, error.to_string());
            }
            Event::Inspected(Ok(found)) => self.found = Some(found),
            Event::Inspected(Err(Error::Cancelled)) => {
                self.drive = None;
                self.is_auto_select_paused = true;
            }
            Event::Inspected(Err(error)) => self.usb_error = Some(error),
            Event::Progress(id, progress) => {
                self.activities.insert(id, Activity::Running(progress));
            }
            Event::Finished(id, result) => {
                self.activities.remove(&id);
                match result {
                    Ok(found) => _ = self.found.get_or_insert_default().insert(id, found),
                    Err(Error::Cancelled) => self.interrupted = None,
                    Err(error) => {
                        if let (Error::UsbRemoved, Some(job)) = (&error, &mut self.interrupted) {
                            job.programs.insert(id.clone());
                        }
                        // It changed after the last check, and only this offers to replace it.
                        if let (Error::ModifiedOnUsb(_), Some(found)) =
                            (&error, self.found.as_mut().and_then(|found| found.get_mut(&id)))
                        {
                            found.intact = false;
                        }
                        self.errors.insert(id, error.to_string());
                    }
                }
            }
            Event::Scanned(id, result) => {
                self.activities.remove(&id);
                let result = result.map_err(|error| match error {
                    Error::Cancelled => {
                        "Its files on this PC were not checked. Press “Check again”.".into()
                    }
                    error => error.to_string(),
                });
                self.snapshots.insert(id, result);
            }
            Event::Picked(Pick::IntelSetups, sources) => self.check_setups(sources),
            Event::Picked(Pick::File | Pick::Folder, sources) => {
                sources.into_iter().for_each(|source| self.add_local(source));
            }
            Event::SetupChecked(Ok(setup)) => self.import.setups.push(setup),
            Event::Imported(Ok(branch)) => {
                self.errors.remove(&rst::id_of(branch.major));
                self.selection.set_branch(branch);
                self.save_selection();
            }
            Event::SetupChecked(Err(Error::Cancelled)) | Event::Imported(Err(Error::Cancelled)) => {
            }
            Event::SetupChecked(Err(error)) | Event::Imported(Err(error)) => {
                self.import.errors.push(error.to_string());
            }
            Event::ImportStep(step) => self.import.step = Some(step),
            Event::ImportEnded => {
                self.import.step = None;
                self.import.is_cancelling = false;
            }
            Event::PickerClosed => self.is_picking = false,
            Event::SelectionNotSaved(error) => {
                self.notice = Some(format!("The selection was not saved. {error}"));
            }
            Event::JobEnded => self.end_job(),
        }
    }

    fn end_job(&mut self) {
        self.is_busy = false;
        // Whatever is still listed belongs to a job that stopped without reporting it.
        for (id, _) in self.activities.drain() {
            self.errors.insert(id, Error::Internal.to_string());
        }
        if self.drive.is_some() && self.found.is_none() && self.usb_error.is_none() {
            self.usb_error = Some(Error::Internal);
        }
        self.follow_drive();
        self.scan_new_tools();
    }

    fn follow_drive(&mut self) {
        if self.is_busy {
            return;
        }
        if let Some(selected) = &self.drive {
            match self.drives.iter().find(|drive| drive.is_same_volume(selected)) {
                Some(current) => self.drive = Some(current.clone()),
                None => self.forget_removed_drive(),
            }
        } else if self.drives.is_empty() {
            self.is_auto_select_paused = false;
        } else if let [only] = self.drives.as_slice()
            && !self.is_auto_select_paused
        {
            self.use_drive(only.clone());
        }
    }

    fn forget_removed_drive(&mut self) {
        let Some(drive) = self.drive.take() else { return };
        let removed = Error::UsbRemoved.to_string();
        let was_interrupted = self.errors.values().any(|error| *error == removed);
        self.notice = Some(if was_interrupted {
            format!(
                "The USB drive {} was removed before the operation finished. Reconnect it to continue.",
                drive.name()
            )
        } else {
            format!("The USB drive {} was removed.", drive.name())
        });
        self.found = None;
        self.usb_error = None;
        self.errors.clear();
    }
}

fn branch_name(major: u32) -> String {
    format!("Intel RST {major}.x")
}

fn branch_notice(major: u32) -> String {
    let compatible = rst::compatible_with(major).map(|text| format!("For {text}."));
    compatible.unwrap_or_else(|| "This app does not know which PCs this branch is for.".into())
}

/// Another PC can have imported a newer version, and updating must not take it back.
fn branch_status(branch: &Branch, found: &Found) -> Status {
    let installed = &found.installed.release;
    if !found.intact {
        Status::Modified
    } else if installed.sha256 == branch.sha256 {
        Status::Imported
    } else if version::compare(&installed.version, &branch.version).is_gt() {
        Status::Unknown
    } else {
        Status::Outdated
    }
}

fn refresh_release(
    releases: &ReleaseStore,
    sources: &Sources,
    repository: &Repository,
    is_forced: bool,
    events: &Events,
) {
    // The query can fail, and what is already known is still useful.
    if let Some(known) = releases.known(&repository.id()) {
        events.send(Event::Release(repository.id(), Ok(known)));
    }
    let known = releases.refresh(&sources.http, &sources.github_url, repository, is_forced);
    events.send(Event::Release(repository.id(), known));
}

fn save_in_background(file: SelectionFile, events: Events) -> Sender<Selection> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for selection in receiver {
            if let Err(error) = file.save(&selection) {
                events.send(Event::SelectionNotSaved(error));
            }
        }
    });
    sender
}

struct Events {
    sender: Sender<Event>,
    repaint: Repaint,
}

impl Events {
    fn send(&self, event: Event) -> bool {
        let is_open = self.sender.send(event).is_ok();
        (self.repaint)();
        is_open
    }
}

/// Sends the last event even when the thread panics, so the window never waits forever.
struct EndsWith {
    events: Events,
    last: Option<Event>,
}

impl std::ops::Deref for EndsWith {
    type Target = Events;

    fn deref(&self) -> &Events {
        &self.events
    }
}

impl Drop for EndsWith {
    fn drop(&mut self) {
        if let Some(event) = self.last.take() {
            self.events.send(event);
        }
    }
}

struct Job {
    engine: Arc<Engine>,
    target: Target,
    cancel: Arc<AtomicBool>,
    events: EndsWith,
}

impl Job {
    fn send(&self, event: Event) {
        self.events.send(event);
    }

    fn install(&self, task: Task) {
        match task {
            Task::Package(request) => {
                self.run_program(request.id.clone(), |target, report, cancel| {
                    self.engine.install(target, &request, report, cancel)
                });
            }
            Task::Branch { id, branch } => {
                self.run_program(id, |target, report, cancel| {
                    self.engine.install_branch(target, &branch, report, cancel)
                });
            }
            Task::Release { id, published, folder } => {
                self.run_program(id.clone(), |target, report, cancel| {
                    let folder = folder.as_deref();
                    self.engine.install_release(target, &id, &published, folder, report, cancel)
                });
            }
            Task::Local { id, tool, replaces_changes } => {
                self.run_program(id.clone(), |target, report, cancel| {
                    let LocalTool { name, source, .. } = &tool;
                    let found = self.engine.install_local(
                        target,
                        name,
                        source,
                        replaces_changes,
                        report,
                        cancel,
                    )?;
                    let Release { version, files, .. } = found.installed.release.clone();
                    self.send(Event::Scanned(id, Ok(Snapshot { version, files })));
                    Ok(found)
                });
            }
        }
    }

    fn scan(&self, tools: Vec<(String, PathBuf)>) {
        for (id, source) in tools {
            let phase = Phase::ReadingSource;
            let mut report = |done, total| {
                self.send(Event::Progress(
                    id.clone(),
                    Progress { phase, done, total: Some(total) },
                ));
            };
            let scan = || local::scan(&source, self.target.root(), &mut report, &self.cancel);
            let result = catch_unwind(AssertUnwindSafe(scan)).unwrap_or(Err(Error::Internal));
            self.send(Event::Scanned(id, result));
        }
    }

    fn run_program(
        &self,
        id: String,
        work: impl FnOnce(&Target, &mut dyn FnMut(Progress), &AtomicBool) -> Result<Found>,
    ) {
        let result = files::check_cancelled(&self.cancel).and_then(|()| {
            let mut report = |progress| self.send(Event::Progress(id.clone(), progress));
            // A defect that affects one program must not stop the others.
            catch_unwind(AssertUnwindSafe(|| work(&self.target, &mut report, &self.cancel)))
                .unwrap_or(Err(Error::Internal))
        });
        self.send(Event::Finished(id, result));
    }
}
