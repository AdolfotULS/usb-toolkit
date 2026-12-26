mod support;

use std::{
    fs, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use sha2::Digest;
use support::{Reply, Server, zip_entries, zip_with};
use tempfile::TempDir;
use usb_toolkit::{
    cache::Cache,
    engine::{Engine, Found, Phase, Progress, Request, Status, Target, status},
    error::{Error, Result},
    feeds::Feeds,
    hash::Sha256,
    http::HttpClient,
    mirrors::Mirror,
    starter::Group,
};

const ID: &str = "Some.App";
const SIZE: usize = 3 * 1024 * 1024 + 17;

struct Bench {
    server: Server,
    pc: TempDir,
    usb: TempDir,
    engine: Engine,
    target: Target,
    cancel: AtomicBool,
}

fn content(seed: u8) -> Vec<u8> {
    (0..SIZE).map(|index| (index % 253) as u8 ^ seed).collect()
}

fn sha256(content: &[u8]) -> Sha256 {
    <[u8; 32]>::from(sha2::Sha256::digest(content)).into()
}

impl Bench {
    fn new() -> Self {
        let (server, pc, usb) =
            (Server::start(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let engine = Self::engine(&server, pc.path());
        let target = Target::new(usb.path().into(), "exFAT".into());
        Self { server, pc, usb, engine, target, cancel: AtomicBool::new(false) }
    }

    fn engine(server: &Server, cache: &Path) -> Engine {
        let manifests = server.url("manifests/");
        Engine::new(HttpClient::for_local_server(), manifests, Cache::new(cache.into()))
    }

    fn publish(&self, id: &str, version: &str, file_name: &str, content: Vec<u8>) {
        self.publish_with_hash(id, version, file_name, sha256(&content), Reply::File(content));
    }

    fn publish_with_hash(
        &self,
        id: &str,
        version: &str,
        file_name: &str,
        hash: Sha256,
        reply: Reply,
    ) {
        let file = format!("files/{id}/{version}/{file_name}");
        let manifest = format!(
            "PackageIdentifier: {id}\nInstallerType: exe\nInstallers:\n- Architecture: x64\n  \
             InstallerUrl: {}\n  InstallerSha256: {hash}\n",
            self.server.url(&file)
        );
        let folder =
            format!("manifests/{}/{}/{version}", id[..1].to_lowercase(), id.replace('.', "/"));
        self.server.set(&format!("{folder}/{id}.installer.yaml"), Reply::File(manifest.into()));
        self.server.set(&file, reply);
    }

    fn install(&self, id: &str, version: &str) -> Result<()> {
        self.install_reporting(id, version, &mut |_| {})
    }

    fn install_reporting(
        &self,
        id: &str,
        version: &str,
        report: &mut dyn FnMut(Progress),
    ) -> Result<()> {
        let request = Request { id: id.into(), version: version.into(), group: Group::Essentials };
        self.engine.install(&self.target, &request, report, &self.cancel).map(drop)
    }

    fn roll_back(&self) -> Result<()> {
        self.engine.roll_back(&self.target, ID, false, &mut |_| {}, &self.cancel).map(drop)
    }

    fn found(&self, id: &str) -> Option<Found> {
        self.engine.inspect(&self.target, &self.cancel).unwrap().remove(id)
    }

    fn usb_path(&self, path: &str) -> PathBuf {
        self.usb.path().join("Tools").join(path)
    }

    fn installed_files(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.usb_path("Essentials"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn assert_complete(&self, version: &str, content: &[u8]) {
        let found = self.found(ID).unwrap();
        assert!(found.intact);
        assert_eq!(found.installed.release.version, version);
        let path = self.usb_path(&found.installed.release.path.to_string());
        assert!(fs::read(path).unwrap() == content, "wrong content for {version}");
        assert_eq!(self.installed_files().len(), 1);
        let system: Vec<_> = fs::read_dir(self.usb_path(".toolkit"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(system, ["state.json"]);
    }
}

#[test]
fn installs_updates_and_rolls_back() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app-1.exe", content(1));
    bench.publish(ID, "2.0", "app-2.exe", content(2));
    assert_eq!(status(None, Some("1.0")), Status::NotInstalled);

    let mut phases = Vec::new();
    bench
        .install_reporting(ID, "1.0", &mut |progress| {
            if phases.last() != Some(&progress.phase) {
                phases.push(progress.phase);
            }
        })
        .unwrap();
    use Phase::*;
    assert_eq!(phases, [ReadingManifest, Downloading, Copying, Verifying]);
    bench.assert_complete("1.0", &content(1));
    let found = bench.found(ID).unwrap();
    assert_eq!(status(Some(&found), Some("1.0")), Status::UpToDate);
    assert_eq!(status(Some(&found), None), Status::Unknown);
    assert_eq!(status(Some(&found), Some("2.0")), Status::Outdated);
    assert!(!found.can_roll_back);

    bench.install(ID, "2.0").unwrap();
    bench.assert_complete("2.0", &content(2));
    assert_eq!(bench.installed_files(), ["app-2.exe"], "the old version never stays on the USB");
    assert!(bench.found(ID).unwrap().can_roll_back);

    bench.roll_back().unwrap();
    bench.assert_complete("1.0", &content(1));
    bench.roll_back().unwrap();
    bench.assert_complete("2.0", &content(2));
    assert_eq!(bench.server.requests("files/Some.App/2.0/app-2.exe"), 1);
}

#[test]
fn saves_the_previous_version_from_a_usb_filled_on_another_pc() {
    let mut bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.publish(ID, "2.0", "app.exe", content(2));
    bench.install(ID, "1.0").unwrap();
    let other_pc = tempfile::tempdir().unwrap();
    bench.engine = Bench::engine(&bench.server, other_pc.path());
    bench.install(ID, "2.0").unwrap();
    bench.assert_complete("2.0", &content(2));
    bench.roll_back().unwrap();
    bench.assert_complete("1.0", &content(1));

    let empty_pc = tempfile::tempdir().unwrap();
    bench.engine = Bench::engine(&bench.server, empty_pc.path());
    assert!(matches!(bench.roll_back(), Err(Error::PreviousNotCached(_))));
    bench.assert_complete("1.0", &content(1));
}

#[test]
fn failed_downloads_keep_the_installed_version() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.install(ID, "1.0").unwrap();
    let hash = sha256(&content(2));
    type Check = fn(&Error) -> bool;
    let cases: [(Reply, Check); 3] = [
        (Reply::File(content(3)), |error| matches!(error, Error::HashMismatch(_))),
        (Reply::Truncated(content(2)), |error| matches!(error, Error::IncompleteDownload { .. })),
        (Reply::Status(403), |error| matches!(error, Error::HttpStatus { status: 403, .. })),
    ];
    for (reply, is_expected) in cases {
        bench.publish_with_hash(ID, "2.0", "app.exe", hash, reply);
        let error = bench.install(ID, "2.0").unwrap_err();
        assert!(is_expected(&error), "{error}");
        bench.assert_complete("1.0", &content(1));
        let cached = fs::read_dir(bench.pc.path().join("some.app")).unwrap().count();
        assert_eq!(cached, 1, "nothing unverified stays in the cache");
    }
}

fn bench_with_mirror(entry: Option<&str>) -> Bench {
    let mut bench = Bench::new();
    let url = format!("{}mirror/{{version}}/{{file}}", bench.server.base);
    let mirror = Mirror { id: ID.into(), url, entry: entry.map(str::to_owned) };
    bench.engine = Bench::engine(&bench.server, bench.pc.path()).with_mirrors(vec![mirror]);
    bench
}

#[test]
fn a_mirror_replaces_a_vendor_that_does_not_deliver() {
    let packaged = zip_with("tools/app.exe", &content(1));
    for (entry, reply) in [(None, content(1)), (Some("tools/{file}"), packaged)] {
        let bench = bench_with_mirror(entry);
        bench.publish_with_hash(ID, "1.0", "app.exe", sha256(&content(1)), Reply::Status(404));
        bench.server.set("mirror/1.0/app.exe", Reply::File(reply));
        bench.install(ID, "1.0").unwrap();
        bench.assert_complete("1.0", &content(1));
    }
}

#[test]
fn only_the_packaged_file_has_to_fit_in_the_usb() {
    let mut bench = bench_with_mirror(Some("tools/{file}"));
    let mut package = content(9);
    package.extend(zip_with("tools/app.exe", &content(1)));
    bench.publish_with_hash(ID, "1.0", "app.exe", sha256(&content(1)), Reply::Status(404));
    bench.server.set("mirror/1.0/app.exe", Reply::File(package));
    bench.target = bench.target.with_free_space(|_| Ok(SIZE as u64));
    bench.install(ID, "1.0").unwrap();
    bench.assert_complete("1.0", &content(1));
}

#[test]
fn a_package_that_declares_a_huge_file_is_rejected() {
    let bench = bench_with_mirror(Some("tools/{file}"));
    let huge = zip_with("tools/app.exe", &vec![0; 257 * 1024 * 1024]);
    bench.publish_with_hash(ID, "1.0", "app.exe", sha256(&content(1)), Reply::Status(404));
    bench.server.set("mirror/1.0/app.exe", Reply::File(huge));
    let error = bench.install(ID, "1.0").unwrap_err();
    assert!(error.to_string().contains("declares a file"), "{error}");
}

#[test]
fn a_vendor_that_answers_with_a_web_page_did_not_deliver() {
    let bench = bench_with_mirror(None);
    bench.publish_with_hash(ID, "1.0", "app.exe", sha256(&content(1)), Reply::WebPage);
    let error = bench.install(ID, "1.0").unwrap_err();
    assert!(error.to_string().contains("sent a web page"), "{error}");

    bench.server.set("mirror/1.0/app.exe", Reply::File(content(1)));
    bench.install(ID, "1.0").unwrap();
    assert_eq!(bench.installed_files(), ["app.exe"]);
}

#[test]
fn the_vendor_is_preferred_over_the_mirror() {
    let bench = bench_with_mirror(None);
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.install(ID, "1.0").unwrap();
    assert_eq!(bench.server.requests("mirror/1.0/app.exe"), 0);
}

#[test]
fn a_mirror_with_another_file_installs_nothing() {
    let cases = [
        (None, Reply::File(content(2))),
        (None, Reply::Status(404)),
        (Some("tools/{file}"), Reply::File(zip_with("tools/app.exe", &content(2)))),
        (Some("tools/{file}"), Reply::File(zip_with("tools/other.exe", &content(1)))),
        (Some("tools/{file}"), Reply::File(content(1))),
    ];
    for (entry, reply) in cases {
        let bench = bench_with_mirror(entry);
        bench.publish_with_hash(ID, "1.0", "app.exe", sha256(&content(1)), Reply::Status(404));
        bench.server.set("mirror/1.0/app.exe", reply);
        let error = bench.install(ID, "1.0").unwrap_err();
        assert!(matches!(error, Error::MirrorFailed { .. }), "{error}");
        assert!(error.to_string().contains("404"), "the vendor's answer is explained too");
        assert!(bench.found(ID).is_none());
        let cached = fs::read_dir(bench.pc.path().join("some.app")).unwrap().count();
        assert_eq!(cached, 0, "nothing unverified stays in the cache");
    }
}

#[test]
fn an_interruption_in_any_phase_leaves_a_complete_version() {
    for phase in [Phase::Downloading, Phase::SavingPrevious, Phase::Copying, Phase::Verifying] {
        for cancels in [true, false] {
            let bench = Bench::new();
            bench.publish(ID, "1.0", "app-1.exe", content(1));
            bench.publish(ID, "2.0", "app-2.exe", content(2));
            bench.install(ID, "1.0").unwrap();
            fs::remove_dir_all(bench.pc.path().join("some.app")).unwrap();

            // A panic stops the work at once, without any cleanup, as unplugging the drive does.
            let mut interrupt = |progress: Progress| {
                if progress.phase == phase && cancels {
                    bench.cancel.store(true, Ordering::Relaxed);
                } else if progress.phase == phase {
                    std::panic::resume_unwind(Box::new("unplugged"));
                }
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                bench.install_reporting(ID, "2.0", &mut interrupt)
            }));
            bench.cancel.store(false, Ordering::Relaxed);
            match result {
                Ok(result) => assert!(matches!(result, Err(Error::Cancelled)), "{phase:?}"),
                Err(_) => assert!(!cancels),
            }
            bench.assert_complete("1.0", &content(1));
            bench.install(ID, "2.0").unwrap();
            bench.assert_complete("2.0", &content(2));
        }
    }
}

struct Interrupted {
    bench: Bench,
    partial: PathBuf,
}

/// Leaves the USB as it is right after the journal is written and before the final rename.
fn interrupted_before_the_rename() -> Interrupted {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app-1.exe", content(1));
    bench.publish(ID, "2.0", "app-2.exe", content(2));
    bench.install(ID, "1.0").unwrap();
    let old_state = fs::read(bench.usb_path(".toolkit/state.json")).unwrap();
    bench.install(ID, "2.0").unwrap();
    let new_state = fs::read(bench.usb_path(".toolkit/state.json")).unwrap();
    let new_state: serde_json::Value = serde_json::from_slice(&new_state).unwrap();
    let pending = serde_json::json!({ "id": ID, "installed": new_state["programs"][ID] });

    let partial = bench.usb_path(&format!(".toolkit/{}.partial", sha256(&content(2))));
    fs::rename(bench.usb_path("Essentials/app-2.exe"), &partial).unwrap();
    fs::write(bench.usb_path("Essentials/app-1.exe"), content(1)).unwrap();
    fs::write(bench.usb_path(".toolkit/state.json"), old_state).unwrap();
    fs::write(bench.usb_path(".toolkit/pending.json"), pending.to_string()).unwrap();
    Interrupted { bench, partial }
}

#[test]
fn completes_a_replacement_interrupted_before_the_rename() {
    let Interrupted { bench, .. } = interrupted_before_the_rename();
    bench.assert_complete("2.0", &content(2));
}

#[test]
fn completes_a_replacement_interrupted_after_the_rename() {
    let Interrupted { bench, partial } = interrupted_before_the_rename();
    fs::rename(partial, bench.usb_path("Essentials/app-2.exe")).unwrap();
    bench.assert_complete("2.0", &content(2));
}

#[test]
fn discards_an_interrupted_replacement_with_a_damaged_copy() {
    let Interrupted { bench, partial } = interrupted_before_the_rename();
    fs::write(partial, b"cut").unwrap();
    bench.assert_complete("1.0", &content(1));

    let Interrupted { bench, .. } = interrupted_before_the_rename();
    fs::write(bench.usb_path(".toolkit/pending.json"), b"{ cut").unwrap();
    bench.assert_complete("1.0", &content(1));
}

#[test]
fn an_interrupted_replacement_never_overwrites_a_foreign_file() {
    let Interrupted { bench, .. } = interrupted_before_the_rename();
    let foreign = bench.usb_path("Essentials/app-2.exe");
    fs::write(&foreign, b"mine").unwrap();
    assert_eq!(bench.found(ID).unwrap().installed.release.version, "1.0");
    assert_eq!(fs::read(foreign).unwrap(), b"mine");
}

#[test]
fn checks_space_and_fat32_limit_before_writing() {
    fn almost_full(_: &Path) -> io::Result<u64> {
        Ok(1000)
    }
    let mut bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    let roomy = bench.target.clone();
    bench.target = roomy.clone().with_free_space(almost_full);
    let error = bench.install(ID, "1.0").unwrap_err();
    assert!(matches!(error, Error::NoSpace { free: 1000, .. }), "{error}");
    assert!(!bench.usb_path("").exists());

    bench.target = roomy;
    bench.install(ID, "1.0").unwrap();
    bench.publish(ID, "2.0", "app.exe", content(2));
    bench.target = bench.target.clone().with_free_space(almost_full);
    assert!(matches!(bench.install(ID, "2.0"), Err(Error::NoSpace { .. })));
    bench.assert_complete("1.0", &content(1));
}

#[test]
fn never_touches_files_it_did_not_create() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    let foreign = bench.usb_path("Essentials/APP.exe");
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(&foreign, b"mine").unwrap();
    assert!(matches!(bench.install(ID, "1.0"), Err(Error::ForeignFile(_))));
    assert_eq!(fs::read(&foreign).unwrap(), b"mine");
    assert_eq!(bench.server.requests("files/Some.App/1.0/app.exe"), 0);

    fs::write(&foreign, content(1)).unwrap();
    bench.install(ID, "1.0").unwrap();
    assert!(bench.found(ID).unwrap().intact, "an identical file is adopted");
}

#[test]
fn detects_and_repairs_modified_or_missing_files() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.install(ID, "1.0").unwrap();
    let path = bench.usb_path("Essentials/app.exe");
    let mut infected = content(1);
    infected[100] ^= 1;
    fs::write(&path, infected).unwrap();
    assert_eq!(status(bench.found(ID).as_ref(), Some("2.0")), Status::Modified);
    fs::remove_file(&path).unwrap();
    assert_eq!(status(bench.found(ID).as_ref(), Some("1.0")), Status::Modified);
    bench.install(ID, "1.0").unwrap();
    bench.assert_complete("1.0", &content(1));
}

#[test]
fn programs_with_the_same_file_name_do_not_collide() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "setup.exe", content(1));
    bench.publish("Other.App", "1.0", "Setup.exe", content(2));
    bench.install(ID, "1.0").unwrap();
    bench.install("Other.App", "1.0").unwrap();
    assert_eq!(bench.installed_files(), ["Setup (Other.App).exe", "setup.exe"]);
    assert!(bench.found(ID).unwrap().intact && bench.found("Other.App").unwrap().intact);
}

#[test]
fn an_open_old_file_is_deleted_later() {
    use std::os::windows::fs::OpenOptionsExt;
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app-1.exe", content(1));
    bench.publish(ID, "2.0", "app-2.exe", content(2));
    bench.publish(ID, "3.0", "app-3.exe", content(3));
    bench.install(ID, "1.0").unwrap();
    const SHARE_READ: u32 = 1;
    let open = fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(bench.usb_path("Essentials/app-1.exe"))
        .unwrap();
    bench.install(ID, "2.0").unwrap();
    assert_eq!(bench.installed_files(), ["app-1.exe", "app-2.exe"]);
    drop(open);
    bench.install(ID, "3.0").unwrap();
    bench.assert_complete("3.0", &content(3));
}

#[test]
fn a_damaged_state_blocks_changes_until_it_is_set_aside() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.install(ID, "1.0").unwrap();
    fs::write(bench.usb_path(".toolkit/state.json"), b"broken").unwrap();
    assert!(matches!(bench.install(ID, "1.0"), Err(Error::DamagedState(_))));
    bench.target.store().set_damaged_state_aside().unwrap();
    bench.install(ID, "1.0").unwrap();
    assert!(bench.found(ID).unwrap().intact, "the existing file is registered again");
}

#[test]
fn a_corrupt_cache_is_downloaded_again() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    let cached = bench.pc.path().join("some.app").join(sha256(&content(1)).to_string());
    fs::create_dir_all(cached.parent().unwrap()).unwrap();
    fs::write(&cached, b"corrupt").unwrap();
    bench.install(ID, "1.0").unwrap();
    bench.assert_complete("1.0", &content(1));
}

fn lock_file(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
}

#[test]
fn recovery_never_discards_the_only_complete_copy() {
    // FAT can lose the replaced file when the power goes in the middle of the rename.
    let Interrupted { bench, partial } = interrupted_before_the_rename();
    fs::remove_file(bench.usb_path("Essentials/app-1.exe")).unwrap();
    let lock = lock_file(&partial);
    assert!(matches!(bench.engine.inspect(&bench.target, &bench.cancel), Err(Error::UsbIo(_))));
    bench.cancel.store(true, Ordering::Relaxed);
    drop(lock);
    assert!(matches!(bench.engine.inspect(&bench.target, &bench.cancel), Err(Error::Cancelled)));
    bench.cancel.store(false, Ordering::Relaxed);
    bench.assert_complete("2.0", &content(2));
}

#[test]
fn a_file_in_use_is_reported_and_kept() {
    use std::os::windows::fs::OpenOptionsExt;
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.publish(ID, "2.0", "app.exe", content(2));
    bench.install(ID, "1.0").unwrap();
    const SHARE_READ: u32 = 1;
    let path = bench.usb_path("Essentials/app.exe");
    let open = fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(path).unwrap();
    assert!(matches!(bench.install(ID, "2.0"), Err(Error::FileInUse(_))));
    bench.assert_complete("1.0", &content(1));
    drop(open);
    bench.install(ID, "2.0").unwrap();
    bench.assert_complete("2.0", &content(2));
}

#[test]
fn a_locked_old_version_is_never_lost() {
    let mut bench = Bench::new();
    bench.publish(ID, "1.0", "app-1.exe", content(1));
    bench.publish(ID, "2.0", "app-2.exe", content(2));
    bench.install(ID, "1.0").unwrap();
    let other_pc = tempfile::tempdir().unwrap();
    bench.engine = Bench::engine(&bench.server, other_pc.path());
    let lock = lock_file(&bench.usb_path("Essentials/app-1.exe"));
    assert!(matches!(bench.install(ID, "2.0"), Err(Error::UsbIo(_))));
    drop(lock);
    bench.assert_complete("1.0", &content(1));
}

#[test]
fn a_usb_swapped_during_the_download_keeps_its_own_state() {
    static IS_CONNECTED: AtomicBool = AtomicBool::new(true);
    let mut bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.publish("Other.App", "1.0", "other.exe", content(2));
    bench.install("Other.App", "1.0").unwrap();
    let (tools, other_usb) = (bench.usb_path(""), bench.usb.path().join("other"));
    let is_connected = || IS_CONNECTED.load(Ordering::Relaxed);
    for reports_the_swap in [false, true] {
        bench.target = Target::new(bench.usb.path().into(), "exFAT".into())
            .with_connection_check(is_connected);
        fs::rename(&tools, &other_usb).unwrap();
        fs::remove_dir_all(bench.pc.path().join("some.app")).ok();
        let mut swap = |progress: Progress| {
            if progress.phase == Phase::Downloading && other_usb.exists() {
                fs::rename(&other_usb, &tools).unwrap();
                IS_CONNECTED.store(!reports_the_swap, Ordering::Relaxed);
            }
        };
        let result = bench.install_reporting(ID, "1.0", &mut swap);
        IS_CONNECTED.store(true, Ordering::Relaxed);
        assert_eq!(matches!(result, Err(Error::UsbRemoved)), reports_the_swap);
        assert!(bench.found("Other.App").unwrap().intact);
    }
}

#[test]
fn a_foreign_file_added_during_the_download_survives() {
    for phase in [Phase::Downloading, Phase::Verifying] {
        let bench = Bench::new();
        bench.publish(ID, "1.0", "app.exe", content(1));
        let foreign = bench.usb_path("Essentials/app.exe");
        let mut add = |progress: Progress| {
            if progress.phase == phase {
                fs::create_dir_all(foreign.parent().unwrap()).unwrap();
                fs::write(&foreign, b"mine").unwrap();
            }
        };
        let result = bench.install_reporting(ID, "1.0", &mut add);
        assert!(matches!(result, Err(Error::ForeignFile(_))));
        assert_eq!(fs::read(&foreign).unwrap(), b"mine");
    }
}

#[test]
fn a_journal_for_a_file_of_another_program_is_discarded() {
    let bench = Bench::new();
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.install(ID, "1.0").unwrap();
    let state = fs::read(bench.usb_path(".toolkit/state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_slice(&state).unwrap();
    let pending = serde_json::json!({ "id": "Evil.App", "installed": state["programs"][ID] });
    fs::write(bench.usb_path(".toolkit/pending.json"), pending.to_string()).unwrap();
    bench.assert_complete("1.0", &content(1));
    assert!(bench.found("Evil.App").is_none());
}

const FOLDER_ID: &str = "CPUID.CPU-Z.Portable.Extracted";
const FOLDER: &str = "Essentials/CPU-Z portable";
type Entries<'a> = &'a [(&'a str, &'a [u8])];
const FIRST: Entries =
    &[("app.exe", b"app 1"), ("lib/a.dll", b"a"), ("old/b.dll", b"b"), ("app.ini", b"default")];
const SECOND: Entries =
    &[("app.exe", b"app 2"), ("lib/a.dll", b"a"), ("new/c.dll", b"c"), ("app.ini", b"default 2")];

fn folder_bench() -> Bench {
    let mut bench = Bench::new();
    let feeds =
        Feeds { scoop: bench.server.url("scoop/"), chocolatey: bench.server.url("chocolatey/") };
    bench.engine = Bench::engine(&bench.server, bench.pc.path()).with_feeds(feeds);
    bench
}

impl Bench {
    fn publish_folder(&self, version: &str, entries: Entries) -> Sha256 {
        let package = zip_entries(entries);
        let hash = sha256(&package);
        let url = self.server.url(&format!("files/{version}.zip"));
        let manifest = format!(r#"{{"version":"{version}","url":"{url}","hash":"{hash}"}}"#);
        self.server.set(&format!("files/{version}.zip"), Reply::File(package));
        self.server.set("scoop/cpu-z.json", Reply::File(manifest.into()));
        hash
    }

    fn install_folder(&self, version: &str, entries: Entries) -> Sha256 {
        let hash = self.publish_folder(version, entries);
        self.install(FOLDER_ID, version).unwrap();
        hash
    }

    fn inner(&self, file: &str) -> PathBuf {
        self.usb_path(FOLDER).join(file)
    }

    fn read_inner(&self, file: &str) -> String {
        fs::read_to_string(self.inner(file)).unwrap()
    }

    /// Leaves the USB as if it had been removed while the second version was being moved.
    fn interrupt_second_version(&self, moved: &[&str], lost: &[&str]) {
        let first = self.usb_path(".toolkit/state.json");
        let before = fs::read(&first).unwrap();
        let other = tempfile::tempdir().unwrap();
        let hash = self.publish_folder("2.0", SECOND);
        let target = Target::new(other.path().into(), "exFAT".into());
        let request =
            Request { id: FOLDER_ID.into(), version: "2.0".into(), group: Group::Essentials };
        self.engine.install(&target, &request, &mut |_| {}, &self.cancel).unwrap();
        let state = fs::read(other.path().join("Tools/.toolkit/state.json")).unwrap();
        let state: serde_json::Value = serde_json::from_slice(&state).unwrap();
        let old: serde_json::Value = serde_json::from_slice(&before).unwrap();
        let mut installed = state["programs"][FOLDER_ID].clone();
        let mut previous = old["programs"][FOLDER_ID].clone();
        previous.as_object_mut().unwrap().remove("files");
        installed["previous"] = previous;
        let pending = serde_json::json!({ "id": FOLDER_ID, "installed": installed });
        fs::write(self.usb_path(".toolkit/pending.json"), pending.to_string()).unwrap();
        let partial = self.usb_path(&format!(".toolkit/{hash}.partial"));
        for (name, content) in SECOND.iter().filter(|(name, _)| !lost.contains(name)) {
            let folder = if moved.contains(name) { self.usb_path(FOLDER) } else { partial.clone() };
            fs::create_dir_all(folder.join(name).parent().unwrap()).unwrap();
            fs::write(folder.join(name), content).unwrap();
        }
    }

    fn assert_nothing_pending(&self) {
        let names: Vec<_> = fs::read_dir(self.usb_path(".toolkit"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["state.json"]);
    }
}

#[test]
fn extracts_updates_and_restores_a_folder_without_touching_other_files() {
    let bench = folder_bench();
    bench.install_folder("1.0", FIRST);
    assert_eq!(bench.read_inner("app.exe"), "app 1");
    assert_eq!(bench.read_inner("old/b.dll"), "b");
    fs::write(bench.inner("app.ini"), "mine").unwrap();
    fs::write(bench.inner("notes.txt"), "mine").unwrap();
    assert!(bench.found(FOLDER_ID).unwrap().intact, "changed settings are not damage");

    bench.install_folder("2.0", SECOND);
    assert_eq!(bench.read_inner("app.exe"), "app 2");
    assert_eq!(bench.read_inner("new/c.dll"), "c");
    assert!(!bench.inner("old").exists(), "files that the new version lacks are deleted");
    assert_eq!(bench.read_inner("app.ini"), "mine");
    assert_eq!(bench.read_inner("notes.txt"), "mine");
    bench.assert_nothing_pending();

    let found = bench.found(FOLDER_ID).unwrap();
    assert!(found.intact && found.can_roll_back);
    bench.engine.roll_back(&bench.target, FOLDER_ID, false, &mut |_| {}, &bench.cancel).unwrap();
    assert_eq!(bench.read_inner("app.exe"), "app 1");
    assert_eq!(bench.read_inner("old/b.dll"), "b");
    assert!(!bench.inner("new").exists());
    assert_eq!(bench.found(FOLDER_ID).unwrap().installed.release.version, "1.0");
}

#[test]
fn repairs_a_folder_with_missing_or_changed_files() {
    let bench = folder_bench();
    bench.install_folder("1.0", FIRST);
    fs::remove_file(bench.inner("lib/a.dll")).unwrap();
    fs::write(bench.inner("app.exe"), "broken").unwrap();
    assert!(!bench.found(FOLDER_ID).unwrap().intact);
    bench.install(FOLDER_ID, "1.0").unwrap();
    assert!(bench.found(FOLDER_ID).unwrap().intact);
    assert_eq!(bench.read_inner("app.exe"), "app 1");
}

#[test]
fn finishes_a_folder_that_was_being_moved() {
    for moved in [&[][..], &["app.exe", "new/c.dll"], &["app.exe", "lib/a.dll", "new/c.dll"]] {
        let bench = folder_bench();
        bench.install_folder("1.0", FIRST);
        bench.interrupt_second_version(moved, &[]);
        let found = bench.found(FOLDER_ID).unwrap();
        assert_eq!(found.installed.release.version, "2.0", "{moved:?}");
        assert!(found.intact);
        assert_eq!(bench.read_inner("app.exe"), "app 2");
        assert!(!bench.inner("old").exists());
        bench.assert_nothing_pending();
    }
}

#[test]
fn discards_a_folder_that_cannot_be_finished() {
    let bench = folder_bench();
    bench.install_folder("1.0", FIRST);
    bench.interrupt_second_version(&["new/c.dll"], &["app.exe"]);
    let found = bench.found(FOLDER_ID).unwrap();
    assert_eq!(found.installed.release.version, "1.0");
    assert!(found.intact);
    assert!(!bench.inner("new").exists(), "what had been moved is taken back");
    bench.assert_nothing_pending();
}

#[test]
fn a_running_program_stops_the_update_before_the_first_move() {
    use std::os::windows::fs::OpenOptionsExt;
    let bench = folder_bench();
    bench.install_folder("1.0", FIRST);
    bench.publish_folder("2.0", SECOND);
    let running =
        fs::OpenOptions::new().read(true).share_mode(1).open(bench.inner("lib/a.dll")).unwrap();
    let error = bench.install(FOLDER_ID, "2.0").unwrap_err();
    assert!(matches!(error, Error::FileInUse(_)), "{error}");
    let found = bench.found(FOLDER_ID).unwrap();
    assert!(found.intact && found.installed.release.version == "1.0");
    assert!(!bench.inner("new").exists());
    drop(running);
    bench.install(FOLDER_ID, "2.0").unwrap();
    assert_eq!(bench.read_inner("app.exe"), "app 2");
}

#[test]
fn never_replaces_a_file_that_was_already_in_the_folder() {
    let bench = folder_bench();
    fs::create_dir_all(bench.inner("lib")).unwrap();
    fs::write(bench.inner("app.exe"), "mine").unwrap();
    fs::write(bench.inner("lib/a.dll"), "a").unwrap();
    bench.publish_folder("1.0", FIRST);
    let error = bench.install(FOLDER_ID, "1.0").unwrap_err();
    assert!(matches!(error, Error::ForeignFile(_)), "{error}");
    assert_eq!(bench.read_inner("app.exe"), "mine");
    assert_eq!(bench.read_inner("lib/a.dll"), "a", "an equal file is not ours to delete");
    assert!(!bench.inner("old").exists());
}

#[test]
fn never_follows_a_link_inside_the_folder() {
    let (bench, outside) = (folder_bench(), tempfile::tempdir().unwrap());
    bench.install_folder("1.0", FIRST);
    bench.publish_folder("2.0", SECOND);
    fs::write(outside.path().join("b.dll"), "b").unwrap();
    fs::remove_dir_all(bench.inner("old")).unwrap();
    let link = |name: &str| {
        let output = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([bench.inner(name), outside.path().to_owned()])
            .output();
        assert!(output.unwrap().status.success());
    };
    link("old");
    bench.install(FOLDER_ID, "2.0").unwrap();
    assert!(outside.path().join("b.dll").exists(), "nothing is deleted through the link");

    link("other");
    bench.publish_folder("3.0", &[("app.exe", b"app 3"), ("other/d.dll", b"d")]);
    let error = bench.install(FOLDER_ID, "3.0").unwrap_err();
    assert!(matches!(error, Error::LinkedFolder(_)), "{error}");
    assert!(!outside.path().join("d.dll").exists());
}

#[test]
fn a_cancelled_extraction_leaves_nothing_behind() {
    let bench = folder_bench();
    bench.publish_folder("1.0", FIRST);
    let error = bench
        .install_reporting(FOLDER_ID, "1.0", &mut |progress| {
            if progress.phase == Phase::Verifying {
                bench.cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap_err();
    assert!(matches!(error, Error::Cancelled));
    assert!(!bench.usb_path(FOLDER).exists());
    assert_eq!(fs::read_dir(bench.usb_path(".toolkit")).unwrap().count(), 0);
}

#[test]
fn a_file_in_the_way_of_a_folder_does_not_block_the_drive() {
    let bench = folder_bench();
    bench.install_folder("1.0", FIRST);
    fs::write(bench.inner("new"), "mine").unwrap();
    bench.publish_folder("2.0", SECOND);
    let error = bench.install(FOLDER_ID, "2.0").unwrap_err();
    assert!(matches!(&error, Error::Obstructed(path) if path.ends_with("portable/new")), "{error}");
    let found = bench.found(FOLDER_ID).unwrap();
    assert!(found.intact && found.installed.release.version == "1.0");
    assert_eq!(bench.read_inner("new"), "mine");
    bench.assert_nothing_pending();

    bench.interrupt_second_version(&["app.exe"], &[]);
    assert_eq!(bench.found(FOLDER_ID).unwrap().installed.release.version, "1.0");
    fs::remove_file(bench.inner("new")).unwrap();
    bench.install(FOLDER_ID, "2.0").unwrap();
    assert_eq!(bench.read_inner("new/c.dll"), "c");
}

#[test]
fn a_folder_in_the_way_of_a_file_is_reported() {
    let bench = folder_bench();
    bench.install_folder("1.0", &[("app.exe", b"app 1"), ("data/x.bin", b"x")]);
    bench.publish_folder("2.0", &[("app.exe", b"app 2"), ("data", b"file")]);
    let error = bench.install(FOLDER_ID, "2.0").unwrap_err();
    assert!(
        matches!(&error, Error::Obstructed(path) if path.ends_with("portable/data")),
        "{error}"
    );
    assert!(bench.found(FOLDER_ID).unwrap().intact);
    fs::remove_dir_all(bench.inner("data")).unwrap();
    bench.install(FOLDER_ID, "2.0").unwrap();
    assert_eq!(bench.read_inner("data"), "file");
}

#[test]
fn settings_are_moved_before_the_files_that_mark_a_folder_as_complete() {
    use std::os::windows::fs::OpenOptionsExt;
    let bench = folder_bench();
    bench.install_folder("1.0", FIRST);
    fs::remove_file(bench.inner("app.ini")).unwrap();
    bench.interrupt_second_version(&["app.exe"], &[]);
    let hash = sha256(&zip_entries(SECOND));
    let blocked = bench.usb_path(&format!(".toolkit/{hash}.partial/lib/a.dll"));
    let reader = fs::OpenOptions::new().read(true).share_mode(1).open(blocked).unwrap();
    assert!(bench.engine.inspect(&bench.target, &bench.cancel).is_err());
    assert_eq!(bench.read_inner("app.ini"), "default 2");
    assert!(!bench.inner("new/c.dll").exists());
    drop(reader);
    assert_eq!(bench.found(FOLDER_ID).unwrap().installed.release.version, "2.0");
}

#[test]
fn restoring_without_the_newer_package_does_not_offer_the_same_version_again() {
    let bench = folder_bench();
    bench.install_folder("1.0", FIRST);
    let second = bench.install_folder("2.0", SECOND);
    let cached = bench.pc.path().join(FOLDER_ID).join(second.to_string());
    fs::remove_file(cached).unwrap();
    bench.engine.roll_back(&bench.target, FOLDER_ID, false, &mut |_| {}, &bench.cancel).unwrap();
    let found = bench.found(FOLDER_ID).unwrap();
    assert_eq!(found.installed.release.version, "1.0");
    assert!(found.installed.previous.is_none() && !found.can_roll_back);
}

#[test]
fn only_a_state_with_folders_uses_the_newer_format() {
    let bench = folder_bench();
    let format = || {
        let state = fs::read(bench.usb_path(".toolkit/state.json")).unwrap();
        serde_json::from_slice::<serde_json::Value>(&state).unwrap()["format"].clone()
    };
    bench.publish(ID, "1.0", "app.exe", content(1));
    bench.install(ID, "1.0").unwrap();
    assert_eq!(format(), 1);
    bench.install_folder("1.0", FIRST);
    assert_eq!(format(), 2);
    assert!(bench.found(ID).unwrap().intact);
}
