//! Needs internet: `cargo test --test network -- --ignored`

use std::sync::atomic::AtomicBool;

use usb_toolkit::{
    cache::Cache,
    engine::{Engine, Request, Target},
    http::HttpClient,
    index::{INDEX_URL, IndexStore},
    manifest::{MANIFESTS_URL, fetch_installer},
    mirrors,
    starter::PROGRAMS,
};

#[test]
#[ignore = "uses the internet"]
fn every_starter_program_has_a_usable_manifest() {
    let folder = tempfile::tempdir().unwrap();
    let http = HttpClient::default();
    let store = IndexStore::new(folder.path().into());
    let catalog = store.refresh(&http, &INDEX_URL.parse().unwrap()).unwrap();
    let base = MANIFESTS_URL.parse().unwrap();

    let failures: Vec<_> = PROGRAMS
        .iter()
        .filter_map(|program| {
            let Some(package) = catalog.find(program.id) else {
                return Some(format!("{}: not in the index", program.id));
            };
            match fetch_installer(&http, &base, &package.id, &package.version) {
                Ok(installer) => {
                    println!("{} {} {}", package.id, package.version, installer.url);
                    None
                }
                Err(error) => Some(format!("{}: {error}", program.id)),
            }
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
#[ignore = "uses the internet"]
fn programs_with_a_mirror_can_be_installed() {
    let (pc, usb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let http = HttpClient::default();
    let store = IndexStore::new(pc.path().join("index"));
    let catalog = store.refresh(&http, &INDEX_URL.parse().unwrap()).unwrap();
    let cache = Cache::new(pc.path().join("cache"));
    let engine = Engine::new(http, MANIFESTS_URL.parse().unwrap(), cache);
    let target = Target::new(usb.path().into(), "exFAT".into());

    for mirror in mirrors::known() {
        let program = PROGRAMS.iter().find(|program| program.id == mirror.id).unwrap();
        let version = catalog.find(program.id).unwrap().version.clone();
        let request = Request { id: mirror.id, version, group: program.group };
        let found = engine
            .install(&target, &request, &mut |_| {}, &AtomicBool::new(false))
            .unwrap_or_else(|error| panic!("{}: {error}", request.id));
        println!("{} {}", request.id, found.installed.release.sha256);
    }
}
