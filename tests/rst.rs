//! Intel RST drivers. Intel's files are not public, so these tests replace what runs them.

mod support;

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use support::Server;
use tempfile::TempDir;
use usb_toolkit::{
    cache::Cache,
    engine::{Engine, Found, Target},
    error::{Error, Result},
    http::HttpClient,
    rst::{self, Branch, Tools},
};

static NEVER: AtomicBool = AtomicBool::new(false);
const VMD: &str = "production/Windows10-x64/15063/Drivers/VMD";
const AHCI: &str = "production/Windows10-x64/15063/Drivers/AHCI";

fn inf(name: &str, version: &str) -> String {
    format!(
        "; Intel\n[Version]\nClass=SCSIAdapter\n\
         ClassGuid={{4D36E97B-E325-11CE-BFC1-08002BE10318}}\nCatalogFile={name}.cat\n\
         DriverVer=06/01/2024,{version}\n[Manufacturer]\n%INTEL%=Models,NTamd64.10.0\n\
         [SourceDisksFiles]\n{name}.sys = 1,,\n[SourceDisksFiles.amd64]\nhelper.dll = 1\n"
    )
}

fn write_driver(folder: &Path, name: &str, version: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(folder.join(format!("{name}.inf")), inf(name, version)).unwrap();
    for file in [format!("{name}.sys"), format!("{name}.cat"), "helper.dll".into()] {
        fs::write(folder.join(&file), format!("{file} {version}")).unwrap();
    }
}

type Change = fn(&Path);

/// The content of a fake setup is its version.
fn tools(change: Change) -> Tools {
    Tools {
        inspect: Arc::new(|_, path| Ok(fs::read_to_string(path).unwrap())),
        extract: Arc::new(move |setup, folder, _| {
            let version = fs::read_to_string(setup).unwrap();
            assert!(!folder.exists());
            assert_eq!(fs::read_dir(setup.parent().unwrap()).unwrap().count(), 1);
            assert!(fs::write(setup, "other").is_err(), "nobody can replace it before it runs");
            write_driver(&folder.join(VMD), "iaStorVD", &version);
            write_driver(&folder.join(AHCI), "iaStorAC", &version);
            fs::write(folder.join("readme.txt"), "not a driver").unwrap();
            change(folder);
            Ok(0)
        }),
    }
}

struct Bench {
    pc: TempDir,
    usb: TempDir,
    cache: Cache,
    engine: Engine,
    imported: BTreeMap<u32, String>,
}

impl Bench {
    fn new() -> Self {
        let (pc, usb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let cache = || Cache::new(pc.path().join("cache"));
        let url = Server::start().url("manifests/");
        let engine = Engine::new(HttpClient::for_local_server(), url, cache());
        Self { cache: cache(), pc, usb, engine, imported: BTreeMap::new() }
    }

    fn setup(&self, version: &str) -> PathBuf {
        let path = self.pc.path().join("SetupRST 99.exe");
        fs::write(&path, version).unwrap();
        path
    }

    fn import_with(&mut self, tools: &Tools, version: &str) -> Result<Branch> {
        let branch = tools.import(&self.cache, &self.setup(version), &self.imported, &NEVER)?;
        self.imported.insert(branch.major, branch.version.clone());
        Ok(branch)
    }

    fn import(&mut self, version: &str) -> Branch {
        self.import_with(&tools(|_| {}), version).unwrap()
    }

    fn install(&self, usb: &Path, branch: &Branch) -> Result<Found> {
        let target = Target::new(usb.into(), "exFAT".into());
        self.engine.install_branch(&target, branch, &mut |_| {}, &NEVER)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.usb.path().join("Tools/Drivers/Intel RST").join(path)).unwrap()
    }
}

#[test]
fn every_branch_is_updated_and_restored_on_its_own() {
    let mut bench = Bench::new();
    let usb = bench.usb.path().to_owned();
    for version in ["19.5.7.1058", "20.2.1.1016"] {
        let branch = bench.import(version);
        assert_eq!(branch.version, version, "it comes from the file, not from its name");
        bench.install(&usb, &branch).unwrap();
    }
    assert_eq!(bench.read("20/VMD/iaStorVD.sys"), "iaStorVD.sys 20.2.1.1016");
    assert_eq!(bench.read("20/Non-VMD/iaStorAC.cat"), "iaStorAC.cat 20.2.1.1016");
    assert!(!usb.join("Tools/Drivers/Intel RST/20/readme.txt").exists());

    let newer = bench.import("20.4.0.1006");
    let found = bench.install(&usb, &newer).unwrap();
    assert!(found.can_roll_back);
    assert_eq!(bench.read("20/VMD/iaStorVD.sys"), "iaStorVD.sys 20.4.0.1006");
    assert_eq!(bench.read("19/VMD/iaStorVD.sys"), "iaStorVD.sys 19.5.7.1058");

    let target = Target::new(usb.clone(), "exFAT".into());
    let id = rst::id_of(20);
    bench.engine.roll_back(&target, &id, false, &mut |_| {}, &NEVER).unwrap();
    assert_eq!(bench.read("20/VMD/iaStorVD.sys"), "iaStorVD.sys 20.2.1.1016");
    let found = bench.engine.inspect(&target, &NEVER).unwrap();
    assert!(found.len() == 2 && found.values().all(|found| found.intact));

    let other = tempfile::tempdir().unwrap();
    bench.install(other.path(), &newer).unwrap();
    assert!(other.path().join("Tools/Drivers/Intel RST/20/VMD/iaStorVD.inf").exists());
}

#[test]
fn an_older_version_does_not_replace_a_newer_one() {
    let mut bench = Bench::new();
    bench.import("20.4.0.1006");
    let error = bench.import_with(&tools(|_| {}), "20.2.1.1016").unwrap_err();
    assert!(matches!(error, Error::OlderSetup { .. }), "{error}");
}

#[test]
fn an_import_never_replaces_a_newer_version_on_the_usb() {
    let mut bench = Bench::new();
    let usb = bench.usb.path().to_owned();
    let newer = bench.import("20.4.0.1006");
    bench.install(&usb, &newer).unwrap();
    let damaged = usb.join("Tools/Drivers/Intel RST/20/VMD/iaStorVD.sys");
    fs::write(&damaged, "damaged").unwrap();
    bench.imported.clear();
    let older = bench.import("20.2.1.1016");
    let error = bench.install(&usb, &older).unwrap_err();
    assert!(matches!(error, Error::NewerOnUsb { .. }), "{error}");
    assert_eq!(fs::read_to_string(&damaged).unwrap(), "damaged");
    bench.install(&usb, &newer).unwrap();
}

#[test]
fn the_last_import_stays_in_the_cache_when_other_versions_are_used() {
    let mut bench = Bench::new();
    let usb = bench.usb.path().to_owned();
    for version in ["20.2.0.1", "20.2.5.1"] {
        let branch = bench.import(version);
        bench.install(&usb, &branch).unwrap();
    }
    let last = bench.import("20.4.0.1006");
    bench.engine.protect(&last);
    bench.imported.clear();
    for version in ["20.3.0.1", "20.3.0.2"] {
        bench.import(version);
    }
    let target = Target::new(usb, "exFAT".into());
    bench.engine.roll_back(&target, &rst::id_of(20), false, &mut |_| {}, &NEVER).unwrap();
    let other = tempfile::tempdir().unwrap();
    bench.install(other.path(), &last).unwrap();
}

#[test]
fn a_file_of_the_user_in_the_place_of_the_folder_is_kept() {
    let mut bench = Bench::new();
    let path = bench.usb.path().join("Tools/Drivers/Intel RST");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "mine").unwrap();
    let branch = bench.import("20.2.1.1016");
    let error = bench.install(bench.usb.path(), &branch).unwrap_err();
    assert!(matches!(&error, Error::Obstructed(path) if path == "Drivers/Intel RST"), "{error}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
}

#[test]
fn a_setup_that_fails_is_rejected_even_if_the_drivers_look_complete() {
    let complete = tools(|_| {});
    let extract = complete.extract.clone();
    let failing = Tools {
        extract: Arc::new(move |setup, folder, cancel| extract(setup, folder, cancel).map(|_| 112)),
        ..complete
    };
    let error = Bench::new().import_with(&failing, "20.2.1.1016").unwrap_err();
    assert!(error.to_string().contains("ended with code 112"), "{error}");
}

#[test]
fn the_driver_decides_whether_it_is_for_vmd() {
    let change: Change = |folder| {
        let ahci = folder.join(AHCI).join("iaStorAC.inf");
        let text = format!("; for non-VMD systems\n{}", inf("iaStorAC", "20.2.1.1016"));
        fs::write(ahci, text).unwrap();
        // A package inside the folder of another one.
        write_driver(&folder.join(AHCI).join("Other"), "iaStorVD", "20.2.1.1016");
    };
    let mut bench = Bench::new();
    let branch = bench.import_with(&tools(change), "20.2.1.1016").unwrap();
    let found = bench.install(bench.usb.path(), &branch).unwrap();
    let files = found.installed.release.files.into_keys().map(String::from);
    for file in files {
        let is_vmd = file.starts_with("VMD/");
        assert!(file.ends_with("helper.dll") || file.contains("iaStorVD") == is_vmd, "{file}");
    }
}

#[test]
fn reads_what_a_description_says_about_its_files() {
    let change: Change = |folder| {
        let folder = folder.join(VMD);
        let text = inf("iaStorVD", "20.2.1.1016")
            .replace("CatalogFile=iaStorVD.cat", "CatalogFile=%CAT%\nCatalogFile.NTx86=x86.cat")
            .replace("iaStorVD.sys = 1,,", "iaStorVD.sys = 1,x64")
            + "[SourceDisksFiles]\nhelper.dll = 1,x86\n[SourceDisksFiles.x86]\nold.sys = 1\n[Strings]\nCAT=\"iaStorVD.cat\"\n\
               [SourceDisksNames]\n1 = \"Intel, disk; one\",,,\\bin\n";
        let text = text.replace("helper.dll = 1", "helper.dll = 2");
        // The name of the section is on the first line, after the mark of UTF-8.
        let text = text.trim_start_matches("; Intel\n");
        fs::write(folder.join("iaStorVD.inf"), format!("\u{feff}{text}")).unwrap();
        fs::create_dir_all(folder.join("bin/x64")).unwrap();
        fs::rename(folder.join("iaStorVD.sys"), folder.join("bin/x64/iaStorVD.sys")).unwrap();
    };
    let mut bench = Bench::new();
    let branch = bench.import_with(&tools(change), "20.2.1.1016").unwrap();
    bench.install(bench.usb.path(), &branch).unwrap();
    assert_eq!(bench.read("20/VMD/bin/x64/iaStorVD.sys"), "iaStorVD.sys 20.2.1.1016");
}

#[test]
fn an_incomplete_extraction_is_rejected() {
    let changes: [Change; 9] = [
        |folder| fs::write(folder.join(VMD).join("iaStorVD.sys"), "").unwrap(),
        |folder| {
            let text = inf("iaStorVD", "20.2.1.1016").replace("= 1,,", "= 1,x64");
            fs::write(folder.join(VMD).join("iaStorVD.inf"), text).unwrap();
        },
        |folder| fs::remove_dir_all(folder).unwrap(),
        |folder| fs::remove_file(folder.join(VMD).join("iaStorVD.sys")).unwrap(),
        |folder| fs::remove_file(folder.join(AHCI).join("iaStorAC.cat")).unwrap(),
        |folder| fs::remove_file(folder.join(AHCI).join("helper.dll")).unwrap(),
        |folder| {
            for name in ["VMD/iaStorVD.inf", "AHCI/iaStorAC.inf"] {
                fs::remove_file(folder.join(VMD).parent().unwrap().join(name)).unwrap();
            }
        },
        |folder| {
            let text = inf("iaStorVD", "20.2.1.1016").replace("CatalogFile", ";");
            fs::write(folder.join(VMD).join("iaStorVD.inf"), text).unwrap();
        },
        |folder| {
            let text = inf("iaStorVD", "../1");
            fs::write(folder.join(VMD).join("iaStorVD.inf"), text).unwrap();
        },
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let mut bench = Bench::new();
        let error = bench.import_with(&tools(change), "20.2.1.1016").unwrap_err();
        assert!(matches!(error, Error::InvalidDrivers(_)), "{index}: {error}");
        assert!(!bench.pc.path().join("cache").join(rst::id_of(20)).exists());
    }
}

#[test]
fn reads_other_shapes_of_the_extracted_folder() {
    let change: Change = |folder| {
        // Drivers for 32 bits, in UTF-16, and for something that is not storage.
        let x86 = folder.join("production/Windows10-x86/VMD");
        write_driver(&x86, "iaStorVD", "20.2.1.1016");
        let text = inf("iaStorVD", "20.2.1.1016").replace("NTamd64", "NTx86");
        let text: Vec<u8> = "\u{feff}"
            .encode_utf16()
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(x86.join("iaStorVD.inf"), text).unwrap();
        let other = folder.join("production/Windows10-x64/15063/Drivers/HSA");
        write_driver(&other, "iaStorHsa", "20.2.1.1016");
        let text = inf("iaStorHsa", "20.2.1.1016").replace("4D36E97B", "5C4C3332");
        fs::write(other.join("iaStorHsa.inf"), text).unwrap();
        // The same driver for a newer Windows.
        write_driver(&folder.join(VMD.replace("15063", "22000")), "iaStorVD", "20.2.1.1020");
    };
    let mut bench = Bench::new();
    // The version of the setup is not the one of the drivers.
    let own_version = Tools { inspect: Arc::new(|_, _| Ok("20.0.0.21".into())), ..tools(change) };
    let branch = bench.import_with(&own_version, "20.2.1.1016").unwrap();
    assert_eq!((branch.major, branch.version.as_str()), (20, "20.2.1.1020"));
    let found = bench.install(bench.usb.path(), &branch).unwrap();
    let files = found.installed.release.files.into_keys().map(String::from);
    let infs: Vec<_> = files.filter(|file| file.ends_with(".inf")).collect();
    assert_eq!(
        infs,
        [
            "Non-VMD/iaStorAC.inf",
            "VMD/15063/Drivers/VMD/iaStorVD.inf",
            "VMD/22000/Drivers/VMD/iaStorVD.inf",
        ]
    );
}

#[test]
fn a_file_that_intel_did_not_sign_never_runs() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = runs.clone();
    let tools = Tools {
        extract: Arc::new(move |_, _, _| {
            counter.fetch_add(1, Ordering::Relaxed);
            Ok(0)
        }),
        ..Tools::default()
    };
    let mut bench = Bench::new();
    let unsigned = env::current_exe().unwrap();
    assert!(matches!(tools.check(&unsigned), Err(Error::InvalidSignature { .. })));
    let error = bench.import_with(&tools, "text").unwrap_err();
    let path = "SetupRST 99.exe";
    assert!(matches!(&error, Error::InvalidSignature { path: named, .. } if named.ends_with(path)));
    let edge = ["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(env::var_os)
        .map(|folder| Path::new(&folder).join(r"Microsoft\Edge\Application\msedge.exe"))
        .find(|path| path.exists())
        .expect("this test needs Microsoft Edge");
    assert!(matches!(tools.check(&edge), Err(Error::OtherSigner { .. })));
    let error = tools.import(&bench.cache, &edge, &bench.imported, &NEVER).unwrap_err();
    assert!(matches!(error, Error::OtherSigner { .. }));
    assert_eq!(runs.load(Ordering::Relaxed), 0);
}

#[test]
fn a_locked_program_can_still_run() {
    let mut bench = Bench::new();
    let tools = Tools {
        inspect: Arc::new(|_, _| Ok("20.0.0.1".into())),
        extract: Arc::new(|setup, folder, _| {
            assert!(std::process::Command::new(setup).arg("/?").output().unwrap().status.success());
            write_driver(folder, "iaStorVD", "20.0.0.1");
            Ok(0)
        }),
    };
    let program = Path::new(&env::var_os("SystemRoot").unwrap()).join(r"System32\where.exe");
    let branch = tools.import(&bench.cache, &program, &bench.imported, &NEVER).unwrap();
    assert_eq!(branch.major, 20);
    bench.imported.clear();
}

/// Runs Intel's own setup, so Windows asks for administrator permission once for each file:
/// `cargo test --test rst extracts_the_real_setups -- --ignored --nocapture`
#[test]
#[ignore = "needs setups of Intel in the folder RST_SETUPS and the permission of the user"]
fn extracts_the_real_setups() {
    let folder = PathBuf::from(env::var_os("RST_SETUPS").expect("set RST_SETUPS to a folder"));
    let setups: Vec<_> = fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "exe"))
        .collect();
    assert!(!setups.is_empty(), "put at least one SetupRST.exe in {}", folder.display());
    let bench = Bench::new();
    for path in setups {
        let tools = Tools::default();
        let setup = tools.check(&path).unwrap();
        let branch = tools.import(&bench.cache, &path, &BTreeMap::new(), &NEVER).unwrap();
        println!("{}: setup {}, drivers {}", path.display(), setup.version, branch.version);
        let usb = tempfile::tempdir().unwrap();
        let found = bench.install(usb.path(), &branch).unwrap();
        for file in found.installed.release.files.keys() {
            println!("  {file}");
        }
    }
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn programs(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
    entries
        .flat_map(|path| if path.is_dir() { programs(&path) } else { vec![path] })
        .filter(|path| path.extension().is_some_and(|extension| extension == "exe"))
        .collect()
}

/// Each folder inside `RST_DRIVERS` has what one setup extracted. It is only read:
/// `cargo test --test rst reads_the_real_drivers -- --ignored --nocapture`
#[test]
#[ignore = "needs drivers of Intel that were already extracted, in the folder RST_DRIVERS"]
fn reads_the_real_drivers() {
    let root = PathBuf::from(env::var_os("RST_DRIVERS").expect("set RST_DRIVERS to a folder"));
    let mut bench = Bench::new();
    let mut majors = Vec::new();
    for entry in fs::read_dir(&root).unwrap() {
        let source = entry.unwrap().path();
        println!("{}", source.display());
        for program in programs(&source) {
            let error = Tools::default().check(&program).unwrap_err();
            assert!(matches!(error, Error::InvalidSetup { .. }), "{error}");
        }
        let tools = Tools {
            inspect: Arc::new(|_, _| Ok("1.0.0.0".into())),
            extract: Arc::new(move |_, folder, _| {
                copy_folder(&source, folder);
                Ok(0)
            }),
        };
        let branch = bench.import_with(&tools, "real").unwrap();
        let found = bench.install(bench.usb.path(), &branch).unwrap();
        println!("  {}", branch.version);
        for file in found.installed.release.files.keys() {
            println!("  {file}");
        }
        majors.push(branch.major);
    }
    assert!(!majors.is_empty(), "{} has no folders", root.display());
    let target = Target::new(bench.usb.path().into(), "exFAT".into());
    let found = bench.engine.inspect(&target, &NEVER).unwrap();
    assert_eq!(found.len(), majors.len());
    assert!(found.values().all(|found| found.intact));
}
