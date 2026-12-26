use std::{
    collections::{BTreeMap, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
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
    engine::{Engine, Found, Progress, Request, Status, Target, status},
    error::{Error, Result},
    feeds::Feeds,
    files,
    http::HttpClient,
    index::{Catalog, INDEX_URL, IndexStore, Package},
    manifest::MANIFESTS_URL,
    selection::{Selection, SelectionFile},
    starter::{Group, PROGRAMS},
};

const SEARCH_LIMIT: usize = 30;

pub type Repaint = Arc<dyn Fn() + Send + Sync>;
pub type DriveList = Arc<dyn Fn() -> std::io::Result<Vec<Drive>> + Send + Sync>;

/// Where the session gets its data from; tests replace every part.
pub struct Sources {
    pub http: HttpClient,
    pub index_url: Url,
    pub manifests_url: Url,
    pub feeds: Feeds,
    pub drives: DriveList,
    pub drive_poll: Duration,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            http: HttpClient::default(),
            index_url: INDEX_URL.parse().expect("constant URL"),
            manifests_url: MANIFESTS_URL.parse().expect("constant URL"),
            feeds: Feeds::default(),
            drives: Arc::new(usb_drives),
            drive_poll: Duration::from_secs(3),
        }
    }
}

enum Event {
    Drives(std::io::Result<Vec<Drive>>),
    Catalog(Result<Catalog>),
    CatalogRefreshed,
    Inspected(Result<BTreeMap<String, Found>>),
    Progress(String, Progress),
    Finished(String, Result<Found>),
    SelectionNotSaved(Error),
    JobEnded,
}

pub struct Row {
    pub id: String,
    pub name: String,
    pub notice: Option<&'static str>,
    pub selected: bool,
    pub is_listed: bool,
    pub is_custom: bool,
    pub status: Option<Status>,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub previous: Option<String>,
    pub activity: Option<Activity>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Waiting,
    Running(Progress),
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
    interrupted: Option<Interrupted>,
    index_error: Option<String>,
    usb_error: Option<Error>,
    drives_error: Option<String>,
    notice: Option<String>,
    is_refreshing: bool,
    is_busy: bool,
    is_auto_select_paused: bool,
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
        let mut session = Self {
            engine: Arc::new(engine),
            index: Arc::new(IndexStore::new(data_folder.join("index"))),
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
            interrupted: None,
            index_error: None,
            usb_error: None,
            drives_error: None,
            notice,
            is_refreshing: false,
            is_busy: false,
            is_auto_select_paused: false,
        };
        session.watch_drives();
        session.refresh_index();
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
        let starters = PROGRAMS
            .iter()
            .filter(|program| program.group == group)
            .map(|program| self.row(program.id, program.name, program.notice));
        let custom = self
            .selection
            .custom()
            .filter(|_| group == Group::Custom)
            .map(|(id, program)| self.row(id, &program.name, None));
        let unlisted = self
            .found
            .iter()
            .flatten()
            .filter(|(id, found)| {
                found.installed.release.path.group == group && !self.selection.contains(id)
            })
            .map(|(id, _)| {
                let package = self.catalog.as_ref().and_then(|catalog| catalog.find(id));
                self.row(id, package.map_or(id, |package| &package.name), None)
            });
        starters.chain(custom).chain(unlisted).collect()
    }

    fn row(&self, id: &str, name: &str, notice: Option<&'static str>) -> Row {
        let found = self.found_program(id);
        let latest = self.latest(id);
        let previous = found
            .filter(|found| found.can_roll_back)
            .and_then(|found| found.installed.previous.as_ref());
        Row {
            id: id.to_owned(),
            name: name.to_owned(),
            notice,
            selected: self.selection.is_selected(id),
            is_listed: self.selection.contains(id),
            is_custom: self.selection.custom().any(|(custom, _)| custom == id),
            status: self.found.as_ref().map(|_| status(found, latest)),
            installed: found.map(|found| found.installed.release.version.clone()),
            latest: latest.map(str::to_owned),
            previous: previous.map(|release| release.version.clone()),
            activity: self.activities.get(id).copied(),
            error: self.errors.get(id).cloned(),
        }
    }

    fn found_program(&self, id: &str) -> Option<&Found> {
        self.found.as_ref()?.get(id)
    }

    fn latest(&self, id: &str) -> Option<&str> {
        self.catalog.as_ref()?.find(id).map(|package| package.version.as_str())
    }

    /// Selected programs that are missing or damaged. Outdated ones belong to “Update all”,
    /// so going back to a previous version is not undone here.
    pub fn programs_to_apply(&self) -> Vec<(String, Group)> {
        self.programs_with(|row| {
            row.selected && matches!(row.status, Some(Status::NotInstalled | Status::Modified))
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
                && match row.status {
                    Some(Status::NotInstalled | Status::Modified) => row.selected || !row.is_listed,
                    Some(Status::Outdated) => true,
                    Some(Status::UpToDate | Status::Unknown) | None => false,
                }
        })
    }

    fn programs_with(&self, condition: impl Fn(&Row) -> bool) -> Vec<(String, Group)> {
        if self.catalog.is_none() {
            return Vec::new();
        }
        let rows = |group| self.rows(group).into_iter().map(move |row| (row, group));
        Group::ALL
            .into_iter()
            .flat_map(rows)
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

    fn install(&mut self, programs: Vec<(String, Group)>) {
        if self.is_busy || self.found.is_none() {
            return;
        }
        self.interrupted =
            self.drive.clone().map(|drive| Interrupted { drive, programs: HashSet::new() });
        let mut requests = Vec::new();
        for (id, group) in programs {
            self.errors.remove(&id);
            let Some(version) = self.latest(&id).map(str::to_owned) else {
                self.errors.insert(id.clone(), Error::NotInIndex(id).to_string());
                continue;
            };
            requests.push(Request { id, version, group });
        }
        for request in &requests {
            self.activities.insert(request.id.clone(), Activity::Waiting);
        }
        self.run(move |job| {
            for Request { id, version, group } in requests {
                let request = Request { id: id.clone(), version, group };
                job.run_program(id, |target, report, cancel| {
                    job.engine.install(target, &request, report, cancel)
                });
            }
        });
    }

    pub fn roll_back(&mut self, id: &str) {
        if self.is_busy || self.found.is_none() {
            return;
        }
        self.interrupted = None;
        self.errors.remove(id);
        self.activities.insert(id.to_owned(), Activity::Waiting);
        let id = id.to_owned();
        self.run(move |job| {
            job.run_program(id.clone(), |target, report, cancel| {
                job.engine.roll_back(target, &id, report, cancel)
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
        self.run(|job| job.send(Event::Inspected(job.engine.inspect(&job.target, &job.cancel))));
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn refresh_index(&mut self) {
        if self.is_refreshing {
            return;
        }
        self.is_refreshing = true;
        let needs_cached = self.catalog.is_none();
        let (index, sources) = (self.index.clone(), self.sources.clone());
        let events = self.events();
        thread::spawn(move || {
            let events = EndsWith { events, last: Some(Event::CatalogRefreshed) };
            if needs_cached && let Ok(catalog) = index.load() {
                events.send(Event::Catalog(Ok(catalog)));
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
                        self.errors.insert(id, error.to_string());
                    }
                }
            }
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
