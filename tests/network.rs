//! Needs internet: `cargo test --test network -- --ignored`

use std::sync::atomic::AtomicBool;

use usb_toolkit::{
    cache::Cache,
    engine::{Engine, Request, Target},
    feeds::{Feeds, ORIGINS, Origin},
    github::{API_URL, ReleaseStore, Repository},
    http::HttpClient,
    index::{INDEX_URL, IndexStore},
    manifest::{MANIFESTS_URL, Wanted, fetch_installer},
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
        .filter(|program| ORIGINS.iter().all(|(id, _)| *id != program.id))
        .filter_map(|program| {
            let Some(package) = catalog.find(program.id) else {
                return Some(format!("{}: not in the index", program.id));
            };
            match fetch_installer(&http, &base, &package.id, &package.version, Wanted::Installer) {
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
fn every_other_origin_describes_a_file() {
    let folder = tempfile::tempdir().unwrap();
    let http = HttpClient::default();
    let store = IndexStore::new(folder.path().into());
    let catalog = store.refresh(&http, &INDEX_URL.parse().unwrap()).unwrap();
    let base = MANIFESTS_URL.parse().unwrap();
    store.refresh_feeds(&http, &Feeds::default()).unwrap();
    let complete = store.load().unwrap();

    for (id, origin) in ORIGINS {
        let installer = match origin {
            Origin::WingetPortable(program) => {
                let version = &catalog.find(program).unwrap().version;
                fetch_installer(&http, &base, program, version, Wanted::Portable).unwrap()
            }
            // Its ZIP file is checked with its own ID.
            Origin::Extracted { .. } => continue,
            _ => Feeds::default().fetch(&http, id).unwrap().unwrap().installer,
        };
        println!("{id} {} {}", complete.find(id).unwrap().version, installer.url);
    }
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

    // The AMD driver takes 1.7 GB, so its mirror is only checked by hand.
    for mirror in mirrors::known().into_iter().filter(|mirror| !mirror.id.starts_with("AMD.")) {
        let program = PROGRAMS.iter().find(|program| program.id == mirror.id).unwrap();
        let version = catalog.find(program.id).unwrap().version.clone();
        let request = Request { id: mirror.id, version, group: program.group };
        let found = engine
            .install(&target, &request, &mut |_| {}, &AtomicBool::new(false))
            .unwrap_or_else(|error| panic!("{}: {error}", request.id));
        println!("{} {}", request.id, found.installed.release.sha256);
    }
}

#[test]
#[ignore = "uses the internet"]
fn a_release_of_github_has_files_with_a_digest() {
    let folder = tempfile::tempdir().unwrap();
    let store = ReleaseStore::new(folder.path().join("github.json"));
    let repository: Repository = "pbatard/rufus".parse().unwrap();
    let (http, api) = (HttpClient::default(), API_URL.parse().unwrap());
    let known = store.refresh(&http, &api, &repository, false).unwrap();
    let assets = &known.latest.assets;
    println!("{} {:?}", known.latest.version, assets);
    let asset = assets.iter().find(|asset| asset.sha256.is_some()).unwrap();
    http.get(&asset.url().unwrap()).unwrap();
    assert_eq!(store.refresh(&http, &api, &repository, true).unwrap().latest, known.latest);
}
