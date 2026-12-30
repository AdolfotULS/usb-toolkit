mod support;

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use egui_kittest::{Harness, kittest::Queryable};
use sha2::Digest;
use support::{Reply, Server, index_package, zip_entries};
use tempfile::TempDir;
use usb_toolkit::{
    app::App,
    drives::Drive,
    engine::Status,
    error::Error,
    feeds::{Feeds, ORIGINS},
    github::Repository,
    hash::Sha256,
    http::HttpClient,
    rst,
    session::{Row, Session, Sources},
    starter::{Group, PROGRAMS},
};

const CPU_Z: &str = "CPUID.CPU-Z";
const WINRAR: &str = "RARLab.WinRAR";
const EXTRA: &str = "Some.Extra";
/// A drive with this serial makes the whole query fail.
const BROKEN: u32 = 666;

struct Bench {
    server: Server,
    pc: TempDir,
    usb: TempDir,
    drives: Arc<Mutex<Vec<Drive>>>,
}

impl Bench {
    fn new() -> Self {
        let usb = tempfile::tempdir().unwrap();
        let drives = Arc::new(Mutex::new(vec![drive(usb.path(), 1)]));
        let bench = Self { server: Server::start(), pc: tempfile::tempdir().unwrap(), usb, drives };
        bench.publish("1.0");
        for name in ["cpu-z", "hwinfo", "ddu"] {
            bench.publish_portable(name, "1.0");
        }
        bench.publish_amd("1.0");
        bench
    }

    /// Every starter program shares one version; `Some.Extra` is only in the index.
    fn publish(&self, version: &str) {
        let is_winget = |id: &&str| ORIGINS.iter().all(|(other, _)| other != id);
        let ids = PROGRAMS.iter().map(|program| program.id).filter(is_winget).chain([EXTRA]);
        let rows: Vec<_> = ids.clone().map(|id| (id, id, version)).collect();
        self.server.set("index", Reply::File(index_package(&rows)));
        ids.for_each(|id| self.publish_program(id, version, None));
    }

    fn publish_portable(&self, name: &str, version: &str) {
        let content = format!("{name} {version}").into_bytes();
        let hash: Sha256 = <[u8; 32]>::from(sha2::Sha256::digest(&content)).into();
        let file = format!("files/{version}/{name}.zip");
        let url = self.server.url(&file);
        let manifest = format!(r#"{{"version":"{version}","url":"{url}","hash":"{hash}"}}"#);
        self.server.set(&format!("scoop/{name}.json"), Reply::File(manifest.into()));
        self.server.set(&file, Reply::File(content));
    }

    /// A package like the ones on Chocolatey: a description and a script that is only read.
    fn publish_amd(&self, version: &str) {
        let content = format!("amd {version}").into_bytes();
        let hash: Sha256 = <[u8; 32]>::from(sha2::Sha256::digest(&content)).into();
        let file = format!("files/amd-{version}.exe");
        let script = format!(
            "$packageArgs = @{{\n  url64\t = '{}'\n  checksum64 = '{hash}'\n}}",
            self.server.url(&file)
        );
        let name = "amd-software-adrenalin-edition";
        let package = zip_entries(&[
            (&format!("{name}.nuspec"), format!("<version>{version}</version>").as_bytes()),
            ("tools/chocolateyinstall.ps1", script.as_bytes()),
        ]);
        self.server.set(&format!("chocolatey/{name}"), Reply::File(package));
        self.server.set(&file, Reply::File(content));
    }

    fn publish_program(&self, id: &str, version: &str, reply: Option<Reply>) {
        let content = format!("{id} {version}").into_bytes();
        let hash: Sha256 = <[u8; 32]>::from(sha2::Sha256::digest(&content)).into();
        let file = format!("files/{version}/{}.exe", id.replace('+', ""));
        let manifest = format!(
            "PackageIdentifier: {id}\nInstallerType: exe\nInstallers:\n- Architecture: x64\n  \
             InstallerUrl: {}\n  InstallerSha256: {hash}\n",
            self.server.url(&file)
        );
        let id = id.replace('+', "%2B");
        let folder = format!("{}/{}/{version}", id[..1].to_lowercase(), id.replace('.', "/"));
        let path = format!("manifests/{folder}/{id}.installer.yaml");
        self.server.set(&path, Reply::File(manifest.into()));
        self.server.set(&file, reply.unwrap_or(Reply::File(content)));
    }

    fn open(&self) -> Session {
        Session::start(self.pc.path(), self.sources(), Arc::new(|| {}))
    }

    fn sources(&self) -> Sources {
        let drives = self.drives.clone();
        Sources {
            http: HttpClient::for_local_server(),
            index_url: self.server.url("index"),
            manifests_url: self.server.url("manifests/"),
            feeds: Feeds {
                scoop: self.server.url("scoop/"),
                chocolatey: self.server.url("chocolatey/"),
            },
            github_url: self.server.url("github/"),
            drives: Arc::new(move || match drives.lock().unwrap().clone() {
                drives if drives.iter().any(|drive| drive.serial == BROKEN) => {
                    Err(std::io::Error::other("no response"))
                }
                drives => Ok(drives),
            }),
            drive_poll: Duration::from_millis(20),
            picker: Arc::new(|_| Vec::new()),
            rst: rst::Tools::default(),
        }
    }

    fn open_ready(&self) -> Session {
        let mut session = self.open();
        wait(&mut session, |session| {
            !session.is_refreshing() && !session.is_busy() && session.drive().is_some()
        });
        session
    }
}

fn drive(root: &Path, serial: u32) -> Drive {
    Drive {
        root: root.into(),
        label: "WORKSHOP".into(),
        file_system: "exFAT".into(),
        total: 64_000_000_000,
        free: 12_300_000_000,
        serial,
    }
}

#[track_caller]
fn wait(session: &mut Session, condition: impl Fn(&Session) -> bool) {
    let start = Instant::now();
    while !condition(session) {
        assert!(start.elapsed() < Duration::from_secs(20), "the session never got ready");
        thread::sleep(Duration::from_millis(5));
        session.process_events();
    }
}

#[track_caller]
fn finish(session: &mut Session) {
    assert!(session.is_busy());
    wait(session, |session| !session.is_busy());
}

fn status_of(session: &Session, id: &str) -> (Option<Status>, Option<String>) {
    let mut rows = Group::ALL.into_iter().flat_map(|group| session.rows(group));
    let row = rows.find(|row| row.id == id).unwrap();
    (row.status, row.error)
}

#[test]
fn fills_updates_and_rolls_back_a_usb() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    let selected = PROGRAMS.iter().filter(|program| program.selected).count();
    assert_eq!(session.programs_to_apply().len(), selected);
    session.apply();
    finish(&mut session);
    assert!(session.programs_to_apply().is_empty() && session.programs_to_update().is_empty());
    assert_eq!(status_of(&session, CPU_Z), (Some(Status::UpToDate), None));

    bench.publish("2.0");
    session.refresh_index();
    wait(&mut session, |session| !session.is_refreshing());
    assert_eq!(session.programs_to_update().len(), selected);
    assert!(session.programs_to_apply().is_empty(), "applying does not update");
    session.update_all();
    finish(&mut session);
    assert_eq!(status_of(&session, CPU_Z), (Some(Status::UpToDate), None));

    session.roll_back(CPU_Z, false);
    finish(&mut session);
    assert_eq!(status_of(&session, CPU_Z), (Some(Status::Outdated), None));
    assert_eq!(session.programs_to_update().len(), 1);
}

#[test]
fn installs_and_updates_programs_that_winget_does_not_describe() {
    const PORTABLE: &str = "CPUID.CPU-Z.Portable";
    const AMD: &str = "AMD.AdrenalinEdition";
    let bench = Bench::new();
    let mut session = bench.open_ready();
    assert!(session.index_error().is_none());
    for program in PROGRAMS {
        session.set_selected(program.id, [CPU_Z, PORTABLE, AMD].contains(&program.id));
    }
    session.apply();
    finish(&mut session);
    for id in [CPU_Z, PORTABLE, AMD] {
        assert_eq!(status_of(&session, id), (Some(Status::UpToDate), None), "{id}");
    }
    assert!(bench.usb.path().join("Tools/Diagnostics/cpu-z.zip").exists());
    assert!(bench.usb.path().join("Tools/Drivers/amd-1.0.exe").exists());

    bench.publish_portable("cpu-z", "1.1");
    bench.server.set("chocolatey/amd-software-adrenalin-edition", Reply::Status(503));
    session.refresh_index();
    wait(&mut session, |session| !session.is_refreshing());
    assert!(session.index_error().unwrap().contains("503"));
    assert_eq!(session.programs_to_update(), [(PORTABLE.to_owned(), Group::Diagnostics)]);
    assert_eq!(status_of(&session, AMD).0, Some(Status::UpToDate), "keeps the last version");
    session.update_all();
    finish(&mut session);
    assert_eq!(status_of(&session, PORTABLE), (Some(Status::UpToDate), None));
}

#[test]
fn copies_the_portable_file_of_a_winget_program() {
    const SUMATRA: &str = "SumatraPDF.SumatraPDF";
    const PORTABLE: &str = "SumatraPDF.SumatraPDF.Portable";
    let bench = Bench::new();
    let entry = |kind: &str, file: &str| {
        let hash: Sha256 = <[u8; 32]>::from(sha2::Sha256::digest(file)).into();
        bench.server.set(file, Reply::File(file.into()));
        let url = bench.server.url(file);
        format!("- Architecture: x64\n  {kind}\n  InstallerUrl: {url}\n  InstallerSha256: {hash}\n")
    };
    let manifest = format!(
        "PackageIdentifier: {SUMATRA}\nInstallers:\n{}{}",
        entry("InstallerType: nullsoft", "setup.exe"),
        entry("InstallerType: zip\n  NestedInstallerType: portable", "portable.zip"),
    );
    let path = format!("manifests/s/SumatraPDF/SumatraPDF/1.0/{SUMATRA}.installer.yaml");
    bench.server.set(&path, Reply::File(manifest.into()));

    let mut session = bench.open_ready();
    for program in PROGRAMS {
        session.set_selected(program.id, [SUMATRA, PORTABLE].contains(&program.id));
    }
    session.apply();
    finish(&mut session);
    for (id, file) in [(SUMATRA, "setup.exe"), (PORTABLE, "portable.zip")] {
        assert_eq!(status_of(&session, id), (Some(Status::UpToDate), None), "{id}");
        let copied = fs::read_to_string(bench.usb.path().join("Tools/Essentials").join(file));
        assert_eq!(copied.unwrap(), file);
    }
}

#[test]
fn a_program_without_a_known_latest_version_is_not_called_up_to_date() {
    const AMD: &str = "AMD.AdrenalinEdition";
    let bench = Bench::new();
    let mut session = bench.open_ready();
    session.set_selected(AMD, true);
    session.apply();
    finish(&mut session);
    drop(session);

    fs::remove_file(bench.pc.path().join("index/feeds.json")).unwrap();
    bench.server.set("chocolatey/amd-software-adrenalin-edition", Reply::Status(503));
    let session = bench.open_ready();
    assert_eq!(status_of(&session, AMD), (Some(Status::Unknown), None));
    assert_eq!(status_of(&session, CPU_Z), (Some(Status::UpToDate), None));
}

#[test]
fn one_failure_does_not_stop_the_others() {
    let bench = Bench::new();
    bench.publish_program(CPU_Z, "1.0", Some(Reply::Status(404)));
    let mut session = bench.open_ready();
    session.apply();
    finish(&mut session);
    let (status, error) = status_of(&session, CPU_Z);
    assert_eq!(status, Some(Status::NotInstalled));
    assert!(error.unwrap().contains("404"));
    assert_eq!(status_of(&session, WINRAR), (Some(Status::UpToDate), None));
    assert_eq!(session.programs_to_apply().len(), 1);

    bench.publish_program(CPU_Z, "1.0", None);
    session.apply();
    finish(&mut session);
    assert_eq!(status_of(&session, CPU_Z), (Some(Status::UpToDate), None));
}

#[test]
fn cancelling_stops_the_remaining_programs_without_errors() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    session.apply();
    session.cancel();
    finish(&mut session);
    let rows = Group::ALL.into_iter().flat_map(|group| session.rows(group));
    let failed: Vec<_> = rows.filter_map(|row| row.error).collect();
    assert!(failed.is_empty(), "{failed:?}");
    assert!(!session.programs_to_apply().is_empty());
}

#[test]
fn works_offline_with_the_last_index() {
    let bench = Bench::new();
    drop(bench.open_ready());
    bench.server.set("index", Reply::Status(503));
    let session = bench.open_ready();
    assert!(session.index_error().unwrap().contains("503"));
    assert!(session.catalog().unwrap().find(CPU_Z).is_some());
}

#[test]
fn remembers_programs_added_from_the_search() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    let found = session.search("extra")[0].clone();
    session.add_program(&found.id, &found.name);
    session.set_selected(CPU_Z, false);
    let saved = bench.pc.path().join("selection.json");
    wait(&mut session, |_| fs::read_to_string(&saved).is_ok_and(|text| text.contains(CPU_Z)));
    drop(session);

    let mut session = bench.open_ready();
    let programs = session.programs_to_apply();
    assert!(programs.contains(&(EXTRA.into(), Group::Custom)));
    assert!(!programs.iter().any(|(id, _)| id == CPU_Z));
    session.apply();
    finish(&mut session);
    assert!(bench.usb.path().join("Tools/Custom/Some.Extra.exe").exists());

    session.remove_program(EXTRA);
    assert_eq!(status_of(&session, EXTRA), (Some(Status::UpToDate), None), "still on the USB");
}

#[test]
fn follows_the_drive_that_is_connected() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    let original = std::mem::take(&mut *bench.drives.lock().unwrap());
    wait(&mut session, |session| session.drive().is_none());
    assert!(session.notices().any(|notice| notice.contains("was removed")));
    assert!(session.programs_to_apply().is_empty());

    let other = tempfile::tempdir().unwrap();
    *bench.drives.lock().unwrap() = [original, vec![drive(other.path(), 2)]].concat();
    wait(&mut session, |session| session.drives().len() == 2);
    assert!(session.drive().is_none(), "with several drives the user chooses");
}

#[test]
fn explains_a_usb_removed_during_a_job_even_if_another_takes_its_place() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    let other = tempfile::tempdir().unwrap();
    session.apply();
    *bench.drives.lock().unwrap() = vec![drive(other.path(), 2)];
    wait(&mut session, |session| {
        !session.is_busy() && session.drive().is_some_and(|drive| drive.serial == 2)
    });
    assert!(session.notices().any(|notice| notice.contains("before the operation finished")));
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0, "nothing reaches the other USB");
}

#[test]
fn resumes_only_what_the_removed_usb_left_unfinished() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    session.apply();
    let original = std::mem::take(&mut *bench.drives.lock().unwrap());
    wait(&mut session, |session| !session.is_busy() && session.drive().is_none());
    assert!(session.programs_to_resume().is_empty(), "there is no drive to resume on");
    session.add_program(EXTRA, EXTRA);

    let other = tempfile::tempdir().unwrap();
    *bench.drives.lock().unwrap() = vec![drive(other.path(), 2)];
    wait(&mut session, |session| !session.is_busy() && session.drive().is_some());
    assert!(session.programs_to_resume().is_empty(), "another USB is never resumed");

    bench.drives.lock().unwrap().clear();
    wait(&mut session, |session| session.drive().is_none());
    *bench.drives.lock().unwrap() = original;
    wait(&mut session, |session| !session.is_busy() && session.drive().is_some());
    let unfinished = session.programs_to_resume();
    assert!(!unfinished.is_empty());
    assert!(!unfinished.iter().any(|(id, _)| id == EXTRA));
    assert!(session.notices().next().is_none(), "the removal notice is out of date");

    session.resume();
    finish(&mut session);
    assert!(session.programs_to_resume().is_empty());
    assert_eq!(session.programs_to_apply(), [(EXTRA.to_owned(), Group::Custom)]);
}

#[test]
fn neither_a_cancelled_job_nor_a_restore_is_resumed() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    let reconnect = |session: &mut Session| {
        let original = std::mem::take(&mut *bench.drives.lock().unwrap());
        wait(session, |session| !session.is_busy() && session.drive().is_none());
        *bench.drives.lock().unwrap() = original;
        wait(session, |session| !session.is_busy() && session.drive().is_some());
    };
    session.apply();
    session.cancel();
    reconnect(&mut session);
    assert!(session.programs_to_resume().is_empty());

    session.apply();
    finish(&mut session);
    bench.publish("2.0");
    session.refresh_index();
    wait(&mut session, |session| !session.is_refreshing());
    session.update_all();
    finish(&mut session);
    session.roll_back(CPU_Z, false);
    reconnect(&mut session);
    assert!(session.programs_to_resume().is_empty());
}

#[test]
fn a_failed_drive_query_is_reported_only_while_it_lasts() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    let original = bench.drives.lock().unwrap().clone();
    *bench.drives.lock().unwrap() = vec![drive(bench.usb.path(), BROKEN)];
    wait(&mut session, |session| session.notices().any(|notice| notice.contains("no response")));
    *bench.drives.lock().unwrap() = original;
    wait(&mut session, |session| session.notices().next().is_none());
}

#[test]
fn nothing_can_be_applied_without_an_index() {
    let bench = Bench::new();
    bench.server.set("index", Reply::Status(503));
    let session = bench.open_ready();
    assert!(session.catalog().is_none() && session.programs_to_apply().is_empty());
}

#[test]
fn an_unreadable_selection_is_never_overwritten() {
    use std::os::windows::fs::OpenOptionsExt;
    let bench = Bench::new();
    let path = bench.pc.path().join("selection.json");
    fs::write(&path, r#"{"custom":{"Some.Extra":{"name":"Extra","selected":true}}}"#).unwrap();
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    let mut session = bench.open_ready();
    drop(lock);
    assert!(session.notices().any(|notice| notice.contains("will not be saved")));
    session.set_selected(CPU_Z, false);
    drop(session);
    let session = bench.open_ready();
    assert!(session.is_listed(EXTRA));
}

#[test]
fn rebuilds_a_damaged_registry_on_request() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    session.apply();
    finish(&mut session);
    fs::write(bench.usb.path().join("Tools/.toolkit/state.json"), "broken").unwrap();
    session.inspect();
    finish(&mut session);
    assert!(session.usb_error().is_some());
    session.apply();
    assert!(!session.is_busy(), "nothing is written while the registry is damaged");
    session.rebuild_state();
    finish(&mut session);
    assert!(session.usb_error().is_none());
    session.apply();
    finish(&mut session);
    assert_eq!(status_of(&session, CPU_Z), (Some(Status::UpToDate), None));
}

#[test]
fn local_tools_work_offline_and_ask_before_replacing_changes() {
    let bench = Bench::new();
    bench.server.set("index", Reply::Status(503));
    let source = bench.pc.path().join("My tools");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("run.cmd"), "one").unwrap();
    let copied = bench.usb.path().join("Tools/Custom/My tools/run.cmd");
    let id = usb_toolkit::local::id_of("My tools");
    let mut session = bench.open_ready();
    session.add_local(source.clone());
    finish(&mut session);
    assert_eq!(session.programs_to_apply(), [(id.clone(), Group::Custom)]);
    session.apply();
    finish(&mut session);
    assert_eq!(status_of(&session, &id), (Some(Status::UpToDate), None));

    fs::write(source.join("run.cmd"), "two").unwrap();
    session.inspect();
    finish(&mut session);
    assert_eq!(session.programs_to_update(), [(id.clone(), Group::Custom)]);
    session.update_all();
    finish(&mut session);
    assert_eq!(fs::read_to_string(&copied).unwrap(), "two");
    session.roll_back(&id, false);
    finish(&mut session);
    assert_eq!(status_of(&session, &id), (Some(Status::Outdated), None));

    fs::write(&copied, "edited").unwrap();
    session.update_all();
    finish(&mut session);
    let (status, error) = status_of(&session, &id);
    assert_eq!(status, Some(Status::Modified), "it was edited after the last check");
    assert!(error.is_some());
    session.inspect();
    finish(&mut session);
    assert_eq!(status_of(&session, &id).0, Some(Status::Modified));
    assert!(session.programs_to_apply().is_empty() && session.programs_to_update().is_empty());

    let mut window = window(session);
    window.step();
    window.get_by_label("Replace…").click();
    window.step();
    window.step();
    assert_eq!(fs::read_to_string(&copied).unwrap(), "edited", "it only asks");
    window.get_by_label("Replace").click();
    window.step();
    wait_for_label(&mut window, "Up to date");
    assert_eq!(fs::read_to_string(&copied).unwrap(), "two");
}

#[test]
fn a_local_tool_without_its_source_is_kept_and_explained() {
    let bench = Bench::new();
    let source = bench.pc.path().join("clean.cmd");
    fs::write(&source, "clean").unwrap();
    let id = usb_toolkit::local::id_of("clean");
    let mut session = bench.open_ready();
    session.add_local(source.clone());
    finish(&mut session);
    session.apply();
    finish(&mut session);
    fs::remove_file(source).unwrap();
    drop(session);

    let session = bench.open_ready();
    assert_eq!(status_of(&session, &id), (Some(Status::Unknown), None));
    let row = session.rows(Group::Custom).into_iter().find(|row| row.id == id).unwrap();
    assert!(row.notices.iter().any(|notice| notice.contains("is kept")), "{:?}", row.notices);
    assert!(session.programs_to_update().is_empty());
}

#[test]
fn the_window_adds_a_folder_chosen_by_the_user() {
    let bench = Bench::new();
    let source = bench.pc.path().join("Picked");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a.txt"), "a").unwrap();
    let mut sources = bench.sources();
    sources.picker = Arc::new(move |_| vec![source.clone()]);
    let mut window = window(Session::start(bench.pc.path(), sources, Arc::new(|| {})));
    window.step();
    window.get_by_label("Folder…").click();
    window.step();
    wait_for_label(&mut window, "Picked");
}

const REPOSITORY: &str = "someone/tool";

/// Files as (name, content, whether GitHub publishes its SHA256).
fn publish_release(bench: &Bench, tag: &str, files: &[(&str, &[u8], bool)]) {
    let assets = files.iter().map(|(name, content, has_digest)| {
        let hash: Sha256 = <[u8; 32]>::from(sha2::Sha256::digest(content)).into();
        let path = format!("download/{tag}/{name}");
        bench.server.set(&path, Reply::File(content.to_vec()));
        serde_json::json!({
            "name": name,
            "size": content.len(),
            "state": "uploaded",
            "browser_download_url": bench.server.url(&path).as_str(),
            "digest": has_digest.then(|| format!("sha256:{hash}")),
        })
    });
    let release = serde_json::json!({ "tag_name": tag, "assets": assets.collect::<Vec<_>>() });
    bench.server.set(LATEST, Reply::File(release.to_string().into()));
}

const LATEST: &str = "github/repos/someone/tool/releases/latest";

fn add_release(session: &mut Session, text: &str) -> String {
    assert!(session.add_github(text));
    let id = REPOSITORY.parse::<Repository>().unwrap().id();
    wait_for_row(session, &id, |row| row.notices.len() > 1 || row.latest.is_some());
    id
}

/// It is saved in the background.
fn wait_for_selection(bench: &Bench, id: &str) {
    let start = Instant::now();
    let is_saved = || {
        fs::read_to_string(bench.pc.path().join("selection.json"))
            .is_ok_and(|selection| selection.contains(id))
    };
    while !is_saved() {
        assert!(start.elapsed() < Duration::from_secs(20), "the selection was never saved");
        thread::sleep(Duration::from_millis(5));
    }
}

fn row_of(session: &Session, id: &str) -> Row {
    session.rows(Group::Custom).into_iter().find(|row| row.id == id).unwrap()
}

fn wait_for_row(session: &mut Session, id: &str, condition: impl Fn(&Row) -> bool) {
    wait(session, |session| condition(&row_of(session, id)));
}

fn refresh(session: &mut Session) {
    session.refresh_index();
    wait(session, |session| !session.is_refreshing());
}

fn update(session: &mut Session, id: &str) {
    assert_eq!(session.programs_to_update(), [(id.to_owned(), Group::Custom)]);
    session.update_all();
    finish(session);
    assert_eq!(status_of(session, id), (Some(Status::UpToDate), None));
}

fn install_only(session: &mut Session, id: &str) {
    for program in PROGRAMS {
        session.set_selected(program.id, false);
    }
    assert_eq!(session.programs_to_apply(), [(id.to_owned(), Group::Custom)]);
    session.apply();
    finish(session);
}

#[test]
fn a_release_is_chosen_once_updated_and_restored() {
    let bench = Bench::new();
    let custom = bench.usb.path().join("Tools/Custom");
    publish_release(&bench, "v1.0", &[("tool-1.0.exe", b"1", true), ("tool-1.0.txt", b"t", true)]);
    let mut session = bench.open_ready();
    let id = add_release(&mut session, "https://github.com/someone/tool/releases");
    assert!(row_of(&session, &id).notices.iter().any(|notice| notice.contains("Choose one")));
    install_only(&mut session, &id);
    assert!(status_of(&session, &id).1.unwrap().contains("Choose one"));
    session.choose_file(&id, "tool-1.0.exe");
    session.apply();
    finish(&mut session);
    assert_eq!(status_of(&session, &id), (Some(Status::UpToDate), None));
    assert_eq!(fs::read(custom.join("tool-1.0.exe")).unwrap(), b"1");

    publish_release(&bench, "v1.1", &[("tool-1.1.txt", b"t", true), ("tool-1.1.exe", b"2", true)]);
    refresh(&mut session);
    update(&mut session, &id);
    assert_eq!(fs::read(custom.join("tool-1.1.exe")).unwrap(), b"2");
    assert!(!custom.join("tool-1.0.exe").exists());
    session.roll_back(&id, false);
    finish(&mut session);
    assert_eq!(fs::read(custom.join("tool-1.0.exe")).unwrap(), b"1");
    assert_eq!(status_of(&session, &id).0, Some(Status::Outdated));

    publish_release(&bench, "v2", &[("a.exe", b"a", true), ("b.exe", b"b", true)]);
    refresh(&mut session);
    assert_eq!(status_of(&session, &id).0, Some(Status::Unknown), "it has to be chosen again");
    assert!(session.programs_to_update().is_empty());
}

#[test]
fn a_zip_file_can_be_extracted_and_the_opposite() {
    let bench = Bench::new();
    let custom = bench.usb.path().join("Tools/Custom");
    let zip = |content: &[u8]| {
        zip_entries(&[("tool-x/tool.exe", content), ("tool-x/tool.ini", b"default")])
    };
    publish_release(&bench, "v1", &[("tool.zip", &zip(b"1"), true)]);
    let mut session = bench.open_ready();
    let id = add_release(&mut session, REPOSITORY);
    install_only(&mut session, &id);
    assert!(custom.join("tool.zip").exists());

    session.set_extracted(&id, true);
    update(&mut session, &id);
    assert_eq!(fs::read(custom.join("tool/tool.exe")).unwrap(), b"1");
    assert!(!custom.join("tool.zip").exists());
    fs::write(custom.join("tool/tool.ini"), "mine").unwrap();
    publish_release(&bench, "v2", &[("tool.zip", &zip(b"2"), true)]);
    refresh(&mut session);
    update(&mut session, &id);
    assert_eq!(fs::read(custom.join("tool/tool.exe")).unwrap(), b"2");
    assert_eq!(fs::read(custom.join("tool/tool.ini")).unwrap(), b"mine");

    session.set_extracted(&id, false);
    update(&mut session, &id);
    assert!(custom.join("tool.zip").exists() && !custom.join("tool/tool.exe").exists());
}

#[test]
fn a_release_without_a_digest_or_with_other_content_is_not_installed() {
    let bench = Bench::new();
    publish_release(&bench, "v1", &[("tool.exe", b"1", false)]);
    let mut session = bench.open_ready();
    let id = add_release(&mut session, REPOSITORY);
    install_only(&mut session, &id);
    let (status, error) = status_of(&session, &id);
    assert_eq!(status, Some(Status::NotInstalled));
    assert!(error.unwrap().contains("does not publish the SHA256"));

    publish_release(&bench, "v1", &[("tool.exe", b"1", true)]);
    bench.server.set("download/v1/tool.exe", Reply::File(b"other".to_vec()));
    refresh(&mut session);
    session.apply();
    finish(&mut session);
    assert!(status_of(&session, &id).1.unwrap().contains("does not match"));
    assert!(!bench.usb.path().join("Tools/Custom/tool.exe").exists());
}

#[test]
fn the_limit_of_queries_keeps_the_last_release() {
    let bench = Bench::new();
    publish_release(&bench, "v1", &[("tool.exe", b"1", true)]);
    let mut session = bench.open_ready();
    let id = add_release(&mut session, REPOSITORY);
    assert_eq!(bench.server.requests(LATEST), 1);
    drop(session);
    wait_for_selection(&bench, &id);
    let mut session = bench.open_ready();
    assert_eq!(bench.server.requests(LATEST), 1, "a recent answer is used again");

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    bench.server.set(LATEST, Reply::Limited(now + 1800));
    refresh(&mut session);
    let notice = row_of(&session, &id).notices.join(" ");
    assert!(notice.contains("Try again after") && notice.contains("last known"), "{notice}");
    refresh(&mut session);
    assert_eq!(bench.server.requests(LATEST), 2, "it does not insist before the limit ends");
    install_only(&mut session, &id);
    assert_eq!(status_of(&session, &id), (Some(Status::UpToDate), None));

    drop(session);
    let mut session = bench.open_ready();
    refresh(&mut session);
    assert_eq!(bench.server.requests(LATEST), 2, "restarting does not forget the limit");
}

#[test]
fn explains_a_repository_that_cannot_be_used() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    assert!(!session.add_github("https://example.com/a/b"));
    assert!(session.notices().any(|notice| notice.contains("owner/repo")));
    let id = add_release(&mut session, REPOSITORY);
    assert!(row_of(&session, &id).notices.iter().any(|notice| notice.contains("is private")));
    session.remove_program(&id);
    assert!(!session.is_listed(&id));
}

#[test]
fn the_window_adds_a_repository() {
    let bench = Bench::new();
    publish_release(&bench, "v1", &[("tool.zip", b"1", true), ("tool.exe", b"1", true)]);
    let mut window = window(bench.open_ready());
    window.step();
    window.get_by_label("Add from GitHub").focus();
    window.step();
    window.get_by_label("Add from GitHub").type_text(REPOSITORY);
    window.step();
    window.get_by_label("Add release").click();
    window.step();
    wait_for_label(&mut window, REPOSITORY);
    wait_for_label(&mut window, "File");
}

#[test]
fn the_window_shows_both_versions_of_an_outdated_program() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    session.apply();
    finish(&mut session);
    bench.publish("2.0");
    refresh(&mut session);
    let mut window = window(session);
    window.step();
    assert!(window.query_all_by_label("1.0 to 2.0").count() > 0);
}

fn write_rst_driver(folder: &Path, version: &str) {
    let inf = format!(
        "[Version]\nClassGuid={{4D36E97B-E325-11CE-BFC1-08002BE10318}}\nCatalogFile=a.cat\n\
         DriverVer=06/01/2024,{version}\n[Manufacturer]\nx=x,NTamd64\n[SourceDisksFiles]\na.sys=1\n"
    );
    fs::create_dir_all(folder).unwrap();
    for (name, content) in [("iaStorVD.inf", inf.as_str()), ("a.cat", "cat"), ("a.sys", version)] {
        fs::write(folder.join(name), content).unwrap();
    }
}

#[test]
fn the_window_imports_intel_drivers_only_after_asking() {
    let bench = Bench::new();
    let folder = tempfile::tempdir().unwrap();
    let setups: Vec<_> = ["19.5.7.1058", "20.2.1.1016", "bad"]
        .into_iter()
        .map(|version| {
            let path = folder.path().join(format!("{version}.exe"));
            fs::write(&path, version).unwrap();
            path
        })
        .collect();
    let runs = Arc::new(Mutex::new(0));
    let counter = runs.clone();
    let mut sources = bench.sources();
    sources.picker = Arc::new(move |_| setups.clone());
    sources.rst = rst::Tools {
        inspect: Arc::new(|_, path| match fs::read_to_string(path).unwrap().as_str() {
            "bad" => Err(Error::OtherSigner { path: "bad.exe".into(), signer: "Other".into() }),
            version => Ok(version.to_owned()),
        }),
        extract: Arc::new(move |setup, folder, _| {
            *counter.lock().unwrap() += 1;
            write_rst_driver(folder, &fs::read_to_string(setup).unwrap());
            Ok(0)
        }),
    };
    bench.drives.lock().unwrap().clear();
    let mut window = window(Session::start(bench.pc.path(), sources, Arc::new(|| {})));
    window.step();
    window.get_by_label("Download 20.x").click();
    window.step();
    let opened = window.output().platform_output.commands.iter().any(|command| {
        matches!(command, eframe::egui::OutputCommand::OpenUrl(url) if url.url.contains("/download/849936/"))
    });
    assert!(opened, "it opens the page of the branch in the browser");
    window.get_by_label("Import SetupRST.exe…").click();
    window.step();
    wait_for_label(&mut window, "Extract drivers");
    assert!(window.query_by_label_contains("administrator permission").is_some());
    assert!(window.query_by_label_contains("signed by Other").is_some());
    assert_eq!(*runs.lock().unwrap(), 0, "it only asks");
    window.get_by_label("Extract drivers").click();
    window.step();
    wait_for_label(&mut window, "Intel RST 20.x");
    wait_for_label(&mut window, "Intel RST 19.x");
    assert_eq!(*runs.lock().unwrap(), 2);
    drop(window);

    let (id, usb) = (rst::id_of(20), bench.usb.path().join("Tools/Drivers/Intel RST/20"));
    wait_for_selection(&bench, &id);
    bench.drives.lock().unwrap().push(drive(bench.usb.path(), 1));
    let mut session = bench.open_ready();
    for program in PROGRAMS {
        session.set_selected(program.id, false);
    }
    assert_eq!(session.programs_to_apply().len(), 2);
    session.apply();
    finish(&mut session);
    assert_eq!(status_of(&session, &id), (Some(Status::Imported), None), "never up to date");
    assert!(session.programs_to_update().is_empty());
    assert_eq!(fs::read_to_string(usb.join("VMD/a.sys")).unwrap(), "20.2.1.1016");
    assert_eq!(session.imported_version(20), Some("20.2.1.1016"));
    assert_eq!(session.imported_version(21), None);
    fs::remove_dir_all(bench.pc.path().join("cache")).unwrap();
    fs::remove_file(usb.join("VMD/a.sys")).unwrap();
    session.inspect();
    finish(&mut session);
    session.apply();
    finish(&mut session);
    assert!(status_of(&session, &id).1.unwrap().contains("Import its SetupRST.exe again"));
}

fn window(session: Session) -> Harness<'static, App> {
    // Tall enough for every group, because a click outside the visible area does nothing.
    Harness::builder().with_size([960.0, 4800.0]).build_eframe(|_| App::new(session))
}

fn wait_for_label(window: &mut Harness<App>, label: &str) {
    let start = Instant::now();
    while window.query_by_label(label).is_none() {
        assert!(start.elapsed() < Duration::from_secs(20), "never appeared: {label}");
        thread::sleep(Duration::from_millis(5));
        window.step();
    }
}

#[test]
fn the_window_offers_to_resume() {
    let bench = Bench::new();
    let mut session = bench.open_ready();
    session.apply();
    let original = std::mem::take(&mut *bench.drives.lock().unwrap());
    wait(&mut session, |session| !session.is_busy() && session.drive().is_none());
    *bench.drives.lock().unwrap() = original;
    wait(&mut session, |session| !session.is_busy() && session.drive().is_some());
    let resume = format!("Resume ({})", session.programs_to_resume().len());
    let mut window = window(session);
    window.step();
    window.get_by_label(&resume).click();
    window.step();
    wait_for_label(&mut window, "Apply selection (0)");
    assert!(window.query_by_label(&resume).is_none());
}

#[test]
fn the_window_drives_the_whole_flow() {
    let bench = Bench::new();
    bench.publish_program(CPU_Z, "1.0", Some(Reply::Status(404)));
    let mut window = window(bench.open_ready());
    window.step();
    window.get_by_label("Commercial use requires a Pro license.");
    window.get_by_label("Apply selection (12)").click();
    window.step();
    wait_for_label(&mut window, "Apply selection (1)");
    window.get_by_label("Error");
    window.get_by_label_contains("responded with code 404");

    window.get_by_label("Add program").focus();
    window.step();
    window.get_by_label("Add program").type_text("extra");
    window.step();
    window.step();
    window.get_by_label("Add Some.Extra").click();
    window.step();
    wait_for_label(&mut window, "Apply selection (2)");
}
