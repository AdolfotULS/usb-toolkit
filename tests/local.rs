//! Tools copied from a file or folder of the PC.

mod support;

use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

use support::Server;
use tempfile::TempDir;
use usb_toolkit::{
    cache::Cache,
    engine::{Engine, Found, Phase, Progress, Target},
    error::{Error, Result},
    http::HttpClient,
    local::{self, LocalTool},
};

const NAME: &str = "My tools";

struct Bench {
    _server: Server,
    pc: TempDir,
    usb: TempDir,
    source: PathBuf,
    engine: Engine,
    target: Target,
    cancel: AtomicBool,
}

impl Bench {
    fn new() -> Self {
        let (server, pc, usb) =
            (Server::start(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let engine = Self::engine(&server, &pc.path().join("cache"));
        let target = Target::new(usb.path().into(), "exFAT".into());
        let source = pc.path().join(NAME);
        let cancel = AtomicBool::new(false);
        let bench = Self { _server: server, pc, usb, source, engine, target, cancel };
        bench.write("run.cmd", "one");
        bench.write("lib/a.dll", "a");
        bench.write("old/b.dll", "b");
        bench.write("tool.ini", "default");
        bench
    }

    fn engine(server: &Server, cache: &Path) -> Engine {
        let http = HttpClient::for_local_server();
        Engine::new(http, server.url("manifests/"), Cache::new(cache.into()))
    }

    fn write(&self, name: &str, content: &str) {
        write(&self.source.join(name), content);
    }

    fn copied(&self, name: &str) -> PathBuf {
        self.usb.path().join("Tools/Custom").join(NAME).join(name)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.copied(name)).unwrap()
    }

    fn install(&self) -> Result<Found> {
        self.install_with(false, &mut |_| {})
    }

    fn install_with(
        &self,
        replaces_changes: bool,
        report: &mut dyn FnMut(Progress),
    ) -> Result<Found> {
        let Self { engine, target, source, cancel, .. } = self;
        engine.install_local(target, NAME, source, replaces_changes, report, cancel)
    }

    fn roll_back(&self, replaces_changes: bool) -> Result<Found> {
        let id = local::id_of(NAME);
        self.engine.roll_back(&self.target, &id, replaces_changes, &mut |_| {}, &self.cancel)
    }

    fn found(&self) -> Found {
        let mut found = self.engine.inspect(&self.target, &self.cancel).unwrap();
        found.remove(&local::id_of(NAME)).unwrap()
    }

    fn state(&self) -> PathBuf {
        self.usb.path().join("Tools/.toolkit/state.json")
    }

    fn assert_nothing_pending(&self) {
        let entries = fs::read_dir(self.state().parent().unwrap()).unwrap();
        let names: Vec<_> = entries.map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["state.json"]);
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn junction(link: &Path, target: &Path) {
    let output = Command::new("cmd").args(["/c", "mklink", "/J"]).args([link, target]).output();
    assert!(output.unwrap().status.success());
}

#[test]
fn copies_updates_and_restores_a_folder() {
    let bench = Bench::new();
    bench.install().unwrap();
    assert_eq!(bench.read("lib/a.dll"), "a");
    write(&bench.copied("notes.txt"), "mine");
    bench.write("run.cmd", "two");
    bench.write("tool.ini", "changed");
    bench.write(".config/new.txt", "new");
    fs::remove_dir_all(bench.source.join("old")).unwrap();

    let found = bench.install().unwrap();
    assert!(found.can_roll_back);
    assert_eq!(bench.read("run.cmd"), "two");
    assert_eq!(bench.read("tool.ini"), "changed", "settings are updated like any other file");
    assert_eq!(bench.read(".config/new.txt"), "new");
    assert!(!bench.copied("old").exists());
    assert_eq!(bench.read("notes.txt"), "mine", "files that are not registered stay");
    bench.assert_nothing_pending();

    bench.roll_back(false).unwrap();
    assert_eq!(bench.read("run.cmd"), "one");
    assert_eq!(bench.read("tool.ini"), "default");
    assert_eq!(bench.read("old/b.dll"), "b");
    assert!(!bench.copied(".config").exists());
    assert!(bench.found().intact);
}

#[test]
fn copies_a_single_file_into_its_own_folder() {
    let bench = Bench::new();
    let file = bench.pc.path().join("clean.cmd");
    write(&file, "clean");
    let tool = LocalTool::new(file).unwrap();
    assert_eq!(tool.name, "clean");
    let report = &mut |_| {};
    let Bench { engine, target, cancel, .. } = &bench;
    engine.install_local(target, &tool.name, &tool.source, false, report, cancel).unwrap();
    let copied = bench.usb.path().join("Tools/Custom/clean/clean.cmd");
    assert_eq!(fs::read_to_string(copied).unwrap(), "clean");
}

#[test]
fn copies_only_what_changed() {
    let bench = Bench::new();
    bench.install().unwrap();
    let unchanged = bench.copied("lib/a.dll");
    let before = fs::metadata(&unchanged).unwrap().created().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    bench.write("run.cmd", "a longer content");
    let mut total = None;
    bench
        .install_with(false, &mut |progress| {
            if progress.phase == Phase::Copying {
                total = progress.total;
            }
        })
        .unwrap();
    assert_eq!(total, Some("a longer content".len() as u64));
    assert_eq!(fs::metadata(unchanged).unwrap().created().unwrap(), before);
    assert!(bench.found().intact);
}

#[test]
fn changes_on_the_usb_are_only_replaced_when_confirmed() {
    let bench = Bench::new();
    bench.install().unwrap();
    bench.write("run.cmd", "two");
    bench.install().unwrap();
    write(&bench.copied("tool.ini"), "edited");
    assert!(!bench.found().intact, "settings count too");
    bench.write("run.cmd", "three");
    assert!(matches!(bench.install(), Err(Error::ModifiedOnUsb(_))));
    assert!(matches!(bench.roll_back(false), Err(Error::ModifiedOnUsb(_))));
    assert_eq!((bench.read("run.cmd"), bench.read("tool.ini")), ("two".into(), "edited".into()));
    bench.assert_nothing_pending();

    bench.install_with(true, &mut |_| {}).unwrap();
    assert_eq!((bench.read("run.cmd"), bench.read("tool.ini")), ("three".into(), "default".into()));
}

#[test]
fn a_change_on_the_usb_during_the_copy_is_not_lost() {
    let bench = Bench::new();
    bench.install().unwrap();
    bench.write("run.cmd", "two");
    let mut edit = |progress: Progress| {
        if progress.phase == Phase::Verifying {
            write(&bench.copied("run.cmd"), "edited");
        }
    };
    let result = bench.install_with(false, &mut edit);
    assert!(matches!(result, Err(Error::ModifiedOnUsb(_))));
    assert_eq!(bench.read("run.cmd"), "edited");
    bench.assert_nothing_pending();
}

#[test]
fn a_removed_file_that_was_edited_on_the_usb_stays() {
    let bench = Bench::new();
    bench.install().unwrap();
    fs::remove_dir_all(bench.source.join("old")).unwrap();
    write(&bench.copied("old/b.dll"), "edited");
    bench.install_with(true, &mut |_| {}).unwrap();
    assert_eq!(bench.read("old/b.dll"), "edited");
    assert!(bench.found().intact, "it is no longer registered");
}

#[test]
fn a_file_that_could_not_be_deleted_is_only_deleted_later_if_it_is_the_same() {
    use std::os::windows::fs::OpenOptionsExt;
    for (content, stays) in [("b", false), ("edited", true)] {
        let bench = Bench::new();
        bench.install().unwrap();
        fs::remove_dir_all(bench.source.join("old")).unwrap();
        let path = bench.copied("old/b.dll");
        // Lets the hash be read, but not the file be deleted.
        let open = fs::OpenOptions::new().read(true).share_mode(3).open(&path).unwrap();
        bench.install().unwrap();
        assert!(path.exists());
        fs::write(&path, content).unwrap();
        drop(open);
        bench.write("run.cmd", "two");
        bench.install().unwrap();
        assert_eq!(path.exists(), stays);
    }
}

#[test]
fn a_missing_source_keeps_the_copy() {
    let bench = Bench::new();
    bench.install().unwrap();
    fs::rename(&bench.source, bench.pc.path().join("moved")).unwrap();
    assert!(matches!(bench.install(), Err(Error::SourceUnavailable { .. })));
    assert!(bench.found().intact);
    let scan = local::scan(&bench.source, bench.usb.path(), &mut |_, _| {}, &bench.cancel);
    assert!(matches!(scan, Err(Error::SourceUnavailable { .. })));
}

#[test]
fn a_source_that_changes_while_it_is_read_is_not_copied() {
    let changes: [fn(&Bench); 4] = [
        |bench| bench.write("lib/a.dll", "longer"),
        |bench| bench.write("tool.ini", "DEFAULT"),
        |bench| bench.write("zzz.txt", "new"),
        |bench| fs::remove_file(bench.source.join("lib/a.dll")).unwrap(),
    ];
    for change in changes {
        let bench = Bench::new();
        bench.install().unwrap();
        bench.write("run.cmd", "two");
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut is_changed = false;
        let mut report = |progress: Progress| {
            if progress.phase == Phase::ReadingSource && !is_changed {
                is_changed = true;
                change(&bench);
            }
        };
        let error = bench.install_with(false, &mut report).unwrap_err();
        assert!(
            matches!(error, Error::SourceChanged(_) | Error::SourceUnavailable { .. }),
            "{error}"
        );
        assert_eq!(bench.read("run.cmd"), "one");
        assert!(bench.found().intact);
        let cached = fs::read_dir(bench.pc.path().join("cache").join(local::id_of(NAME)));
        assert_eq!(cached.unwrap().count(), 1, "an incomplete package is not kept");
    }
}

#[test]
fn links_and_sources_on_the_same_usb_are_rejected() {
    let bench = Bench::new();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    junction(&bench.source.join("link"), outside.path());
    assert!(matches!(bench.install(), Err(Error::SourceIsLink(_))));
    fs::remove_dir(bench.source.join("link")).unwrap();

    let install = |source: &Path| {
        let Bench { engine, target, cancel, .. } = &bench;
        engine.install_local(target, NAME, source, false, &mut |_| {}, cancel)
    };
    let link = bench.pc.path().join("link");
    junction(&link, outside.path());
    assert!(matches!(install(&link), Err(Error::SourceIsLink(_))));

    let on_usb = bench.usb.path().join("mine");
    write(&on_usb.join("a.txt"), "a");
    assert!(matches!(install(&on_usb), Err(Error::SourceOnUsb(_))));
    assert!(matches!(install(bench.usb.path().parent().unwrap()), Err(Error::SourceOnUsb(_))));
    let hidden = bench.pc.path().join("hidden");
    junction(&hidden, bench.usb.path());
    assert!(matches!(install(&hidden.join("mine")), Err(Error::SourceOnUsb(_))));
    assert!(!bench.usb.path().join("Tools/Custom").exists());
}

#[test]
fn an_empty_folder_or_a_whole_drive_is_not_a_tool() {
    let bench = Bench::new();
    fs::remove_dir_all(&bench.source).unwrap();
    fs::create_dir_all(bench.source.join("empty")).unwrap();
    assert!(matches!(bench.install(), Err(Error::InvalidSource { .. })));
    assert!(matches!(LocalTool::new("C:\\".into()), Err(Error::InvalidSource { .. })));
    assert!(matches!(LocalTool::new("C:\\not here".into()), Err(Error::SourceUnavailable { .. })));
}

#[test]
fn never_replaces_a_file_that_was_already_there() {
    let bench = Bench::new();
    write(&bench.copied("tool.ini"), "mine");
    assert!(matches!(bench.install(), Err(Error::ForeignFile(_))));
    assert_eq!(bench.read("tool.ini"), "mine");
    assert!(!bench.copied("run.cmd").exists());
}

#[test]
fn an_interruption_in_any_phase_leaves_a_complete_version() {
    for phase in [Phase::ReadingSource, Phase::Copying, Phase::Verifying] {
        let bench = Bench::new();
        bench.install().unwrap();
        bench.write("run.cmd", "two");
        let mut unplug = |progress: Progress| {
            if progress.phase == phase {
                std::panic::resume_unwind(Box::new("unplugged"));
            }
        };
        let work = || bench.install_with(false, &mut unplug);
        assert!(catch_unwind(AssertUnwindSafe(work)).is_err());
        assert!(bench.found().intact);
        assert_eq!(bench.read("run.cmd"), "one");
        bench.install().unwrap();
        assert_eq!(bench.read("run.cmd"), "two");
        bench.assert_nothing_pending();
    }
}

/// Leaves the USB as it is between the journal and the first move.
fn interrupted_before_moving() -> Bench {
    let bench = Bench::new();
    bench.install().unwrap();
    let before = fs::read(bench.state()).unwrap();
    bench.write("run.cmd", "two");
    fs::remove_dir_all(bench.source.join("old")).unwrap();
    let found = bench.install().unwrap();
    let pending = serde_json::json!({ "id": local::id_of(NAME), "installed": found.installed });
    let system = bench.state().parent().unwrap().to_owned();
    let partial = system.join(format!("{}.partial", found.installed.release.sha256));
    fs::create_dir(&partial).unwrap();
    fs::rename(bench.copied("run.cmd"), partial.join("run.cmd")).unwrap();
    write(&bench.copied("run.cmd"), "one");
    write(&bench.copied("old/b.dll"), "b");
    fs::write(bench.state(), before).unwrap();
    fs::write(system.join("pending.json"), pending.to_string()).unwrap();
    bench
}

#[test]
fn finishes_an_interrupted_update() {
    let bench = interrupted_before_moving();
    assert!(bench.found().intact);
    assert_eq!(bench.read("run.cmd"), "two");
    assert!(!bench.copied("old").exists());
    bench.assert_nothing_pending();
}

#[test]
fn an_interrupted_update_never_replaces_what_was_edited_meanwhile() {
    let bench = interrupted_before_moving();
    write(&bench.copied("run.cmd"), "edited");
    assert!(!bench.found().intact);
    assert_eq!(bench.read("run.cmd"), "edited");
    assert_eq!(bench.read("old/b.dll"), "b");
    bench.assert_nothing_pending();
}

#[test]
fn any_pc_can_save_the_version_that_it_replaces() {
    let mut bench = Bench::new();
    bench.install().unwrap();
    let other_pc = tempfile::tempdir().unwrap();
    bench.engine = Bench::engine(&bench._server, other_pc.path());
    bench.write("run.cmd", "two");
    assert!(bench.install().unwrap().can_roll_back);
    bench.roll_back(false).unwrap();
    assert_eq!(bench.read("run.cmd"), "one");
}

#[test]
fn the_registry_never_mentions_the_folder_on_the_pc() {
    let bench = Bench::new();
    bench.install().unwrap();
    let state = fs::read_to_string(bench.state()).unwrap();
    let folder = bench.pc.path().file_name().unwrap().to_str().unwrap();
    assert!(!state.contains(folder), "{state}");
    assert!(state.contains("\"format\": 3"), "older versions cannot restore it");
}

#[test]
fn a_forged_registry_cannot_delete_outside_the_folder() {
    let bench = Bench::new();
    bench.install().unwrap();
    let state = fs::read_to_string(bench.state()).unwrap();
    for path in ["../../victim.txt", "/victim.txt", "C:/victim.txt", ".toolkit/../../victim.txt"] {
        fs::write(bench.state(), state.replace("old/b.dll", path)).unwrap();
        assert!(matches!(bench.install(), Err(Error::DamagedState(_))), "{path}");
    }
}

#[test]
fn cancelling_while_reading_changes_nothing() {
    let bench = Bench::new();
    let mut cancel = |_: Progress| bench.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(bench.install_with(false, &mut cancel), Err(Error::Cancelled)));
    assert!(!bench.usb.path().join("Tools/Custom").exists());
}

#[test]
fn a_file_that_could_not_be_deleted_and_was_edited_is_not_replaced_when_it_returns() {
    use std::os::windows::fs::OpenOptionsExt;
    let bench = Bench::new();
    bench.install().unwrap();
    fs::remove_dir_all(bench.source.join("old")).unwrap();
    let path = bench.copied("old/b.dll");
    let open = fs::OpenOptions::new().read(true).share_mode(3).open(&path).unwrap();
    bench.install().unwrap();
    fs::write(&path, "edited").unwrap();
    drop(open);
    bench.write("old/b.dll", "b 2");
    assert!(matches!(bench.install(), Err(Error::ForeignFile(_))));
    assert_eq!(bench.read("old/b.dll"), "edited");
    fs::write(&path, "b").unwrap();
    bench.install().unwrap();
    assert_eq!(bench.read("old/b.dll"), "b 2");
}

#[test]
fn a_folder_that_only_contains_another_one_is_copied_as_it_is() {
    let bench = Bench::new();
    fs::remove_dir_all(&bench.source).unwrap();
    bench.write("bin/x64/a.exe", "one");
    bench.install().unwrap();
    assert_eq!(bench.read("bin/x64/a.exe"), "one");
    let scan = local::scan(&bench.source, bench.usb.path(), &mut |_, _| {}, &bench.cancel);
    assert_eq!(scan.unwrap().files, bench.found().installed.release.files);
    bench.write("bin/x64/a.exe", "two");
    bench.install().unwrap();
    bench.roll_back(false).unwrap();
    assert_eq!(bench.read("bin/x64/a.exe"), "one");
}

/// `old` stops being a folder and `lib/a.dll` starts being one.
fn swap_files_and_folders(bench: &Bench) {
    fs::remove_dir_all(bench.source.join("old")).unwrap();
    fs::remove_file(bench.source.join("lib/a.dll")).unwrap();
    bench.write("old", "file");
    bench.write("lib/a.dll/inner/c.dll", "c");
}

#[test]
fn a_file_can_become_a_folder_and_the_opposite() {
    let bench = Bench::new();
    bench.install().unwrap();
    swap_files_and_folders(&bench);
    bench.install().unwrap();
    assert_eq!(
        (bench.read("old"), bench.read("lib/a.dll/inner/c.dll")),
        ("file".into(), "c".into())
    );
    assert!(bench.found().intact);
    let state = fs::read_to_string(bench.state()).unwrap();
    assert!(!state.contains("folder_leftovers"), "{state}");
    bench.roll_back(false).unwrap();
    assert_eq!((bench.read("old/b.dll"), bench.read("lib/a.dll")), ("b".into(), "a".into()));
    assert!(bench.found().intact);
}

#[test]
fn a_folder_with_files_of_the_user_is_never_replaced_by_a_file() {
    let bench = Bench::new();
    bench.install().unwrap();
    swap_files_and_folders(&bench);
    write(&bench.copied("old/notes.txt"), "mine");
    for replaces_changes in [false, true] {
        let error = bench.install_with(replaces_changes, &mut |_| {}).unwrap_err();
        assert!(matches!(&error, Error::Obstructed(path) if path.ends_with("old")), "{error}");
        assert_eq!(bench.read("old/notes.txt"), "mine");
        assert!(bench.found().intact);
        bench.assert_nothing_pending();
    }
    fs::remove_file(bench.copied("old/notes.txt")).unwrap();
    fs::create_dir(bench.copied("old/empty")).unwrap();
    assert!(matches!(bench.install(), Err(Error::Obstructed(_))));
    assert!(bench.copied("old/empty").exists());
}

#[test]
fn finishes_a_swap_of_files_and_folders_interrupted_at_any_point() {
    let finished = Bench::new();
    finished.install().unwrap();
    let before = fs::read(finished.state()).unwrap();
    swap_files_and_folders(&finished);
    let installed = finished.install().unwrap().installed;
    let pending = serde_json::json!({ "id": local::id_of(NAME), "installed": installed });
    for step in 0..6 {
        let bench = Bench::new();
        bench.install().unwrap();
        let system = bench.state().parent().unwrap().to_owned();
        let partial = system.join(format!("{}.partial", installed.release.sha256));
        write(&partial.join("old"), "file");
        write(&partial.join("lib/a.dll/inner/c.dll"), "c");
        fs::write(bench.state(), &before).unwrap();
        fs::write(system.join("pending.json"), pending.to_string()).unwrap();
        let steps: [&dyn Fn(); 5] = [
            &|| fs::remove_file(bench.copied("lib/a.dll")).unwrap(),
            &|| fs::remove_file(bench.copied("old/b.dll")).unwrap(),
            &|| fs::remove_dir(bench.copied("old")).unwrap(),
            &|| {
                fs::create_dir_all(bench.copied("lib/a.dll/inner")).unwrap();
                let name = "lib/a.dll/inner/c.dll";
                fs::rename(partial.join(name), bench.copied(name)).unwrap();
            },
            &|| fs::rename(partial.join("old"), bench.copied("old")).unwrap(),
        ];
        steps[..step].iter().for_each(|step| step());
        assert!(bench.found().intact, "{step}");
        assert_eq!(bench.read("old"), "file", "{step}");
        assert_eq!(bench.read("lib/a.dll/inner/c.dll"), "c", "{step}");
        bench.assert_nothing_pending();
    }
}

#[test]
fn older_versions_cannot_finish_the_first_copy() {
    let bench = Bench::new();
    let system = bench.state().parent().unwrap().to_owned();
    let blocked = bench.copied("run.cmd");
    let mut block = |progress: Progress| {
        if progress.phase == Phase::Verifying && !blocked.parent().unwrap().exists() {
            // The move fails after `pending.json` is written.
            fs::create_dir_all(blocked.parent().unwrap()).unwrap();
            fs::write(blocked.parent().unwrap().join("tool.ini"), "default").unwrap();
            let mut permissions = fs::metadata(bench.copied("tool.ini")).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(bench.copied("tool.ini"), permissions).unwrap();
        }
    };
    assert!(bench.install_with(false, &mut block).is_err());
    let state = fs::read_to_string(system.join("state.json")).unwrap();
    assert!(state.contains("\"format\": 3"), "{state}");
}
