//! Needs internet: `cargo test --test network -- --ignored`

use usb_toolkit::{
    http::HttpClient,
    index::{INDEX_URL, IndexStore},
    manifest::{MANIFESTS_URL, fetch_installer},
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
