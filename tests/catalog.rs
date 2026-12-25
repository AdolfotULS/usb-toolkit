mod support;

use std::sync::atomic::{AtomicBool, Ordering};

use support::{Reply, Server, index_package, zip_with};
use usb_toolkit::{error::Error, http::HttpClient, index::IndexStore};

const PATH: &str = "source2.msix";

fn version(store: &IndexStore) -> String {
    store.load().unwrap().find("Some.App").unwrap().version.clone()
}

#[test]
fn downloads_the_index_and_only_repeats_it_when_it_changes() {
    let (server, folder) = (Server::start(), tempfile::tempdir().unwrap());
    let (http, store) = (HttpClient::for_local_server(), IndexStore::new(folder.path().into()));
    assert!(matches!(store.load(), Err(Error::MissingIndex)));

    server.set(PATH, Reply::Tagged(index_package(&[("Some.App", "App", "1.0")]), "\"one\""));
    assert!(store.refresh(&http, &server.url(PATH)).unwrap().checked_at.is_some());
    assert_eq!(version(&store), "1.0");

    server.set(PATH, Reply::Tagged(b"not read because the etag matches".to_vec(), "\"one\""));
    store.refresh(&http, &server.url(PATH)).unwrap();
    assert_eq!(version(&store), "1.0");

    server.set(PATH, Reply::Tagged(index_package(&[("Some.App", "App", "2.0")]), "\"two\""));
    store.refresh(&http, &server.url(PATH)).unwrap();
    assert_eq!(version(&store), "2.0");
}

#[test]
fn keeps_the_last_index_when_the_refresh_fails() {
    let (server, folder) = (Server::start(), tempfile::tempdir().unwrap());
    let (http, store) = (HttpClient::for_local_server(), IndexStore::new(folder.path().into()));
    let package = index_package(&[("Some.App", "App", "1.0")]);
    server.set(PATH, Reply::File(package.clone()));
    store.refresh(&http, &server.url(PATH)).unwrap();

    for reply in [
        Reply::Status(503),
        Reply::Truncated(package),
        Reply::File(b"not a zip".to_vec()),
        Reply::File(zip_with("Public/index.db", b"not a database")),
        Reply::File(zip_with("other.db", b"")),
        Reply::File(index_package(&[])),
    ] {
        server.set(PATH, reply);
        assert!(store.refresh(&http, &server.url(PATH)).is_err());
        assert_eq!(version(&store), "1.0");
    }
    let leftovers = std::fs::read_dir(folder.path()).unwrap().count();
    assert_eq!(leftovers, 2, "only the index and its etag remain");
}

#[test]
fn follows_redirects_and_detects_loops() {
    let server = Server::start();
    let http = HttpClient::for_local_server();
    server.set("start", Reply::Redirect("/file".into()));
    server.set("file", Reply::File(b"content".to_vec()));
    server.set("accent", Reply::Redirect("/instalación".into()));
    server.set("instalaci%C3%B3n", Reply::File(b"accented".to_vec()));
    server.set("insecure", Reply::Redirect("ftp://127.0.0.1/x".into()));
    server.set("loop", Reply::Redirect("/loop".into()));
    assert_eq!(http.get_text(&server.url("start"), 100).unwrap(), "content");
    assert_eq!(http.get_text(&server.url("accent"), 100).unwrap(), "accented");
    assert!(matches!(http.get_text(&server.url("insecure"), 100), Err(Error::InsecureUrl(_))));
    assert!(matches!(http.get_text(&server.url("loop"), 100), Err(Error::Network { .. })));
    assert!(matches!(http.get_text(&server.url("file"), 3), Err(Error::ResponseTooLarge { .. })));
    assert!(matches!(
        http.get_text(&server.url("missing"), 100),
        Err(Error::HttpStatus { status: 404, .. })
    ));
}

#[test]
fn reports_truncated_and_cancelled_downloads() {
    let server = Server::start();
    let http = HttpClient::for_local_server();
    server.set("cut", Reply::Truncated(vec![7; 1000]));
    let error = http.get_text(&server.url("cut"), 10_000).unwrap_err();
    assert!(matches!(error, Error::IncompleteDownload { .. }));

    server.set("large", Reply::File(vec![7; 4 * 1024 * 1024]));
    let cancel = AtomicBool::new(false);
    let download = http.get(&server.url("large")).unwrap();
    let error = download
        .save(&mut Vec::new(), u64::MAX, &cancel, &mut |_| cancel.store(true, Ordering::Relaxed))
        .unwrap_err();
    assert!(matches!(error, Error::Cancelled));
}
