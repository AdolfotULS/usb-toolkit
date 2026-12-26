#![allow(dead_code)]

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

use url::Url;

#[derive(Clone)]
pub enum Reply {
    File(Vec<u8>),
    Tagged(Vec<u8>, &'static str),
    Truncated(Vec<u8>),
    WebPage,
    Redirect(String),
    Status(u16),
    /// The queries of the hour ran out until this moment, in seconds since 1970.
    Limited(u64),
}

type Routes = Arc<Mutex<HashMap<String, Reply>>>;

pub struct Server {
    pub base: Url,
    routes: Routes,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let server = Self { base, routes: Routes::default(), requests: Arc::default() };
        let (routes, requests) = (server.routes.clone(), server.requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                // A client that cancels closes the connection early.
                let _ = answer(stream, &routes, &requests);
            }
        });
        server
    }

    pub fn url(&self, path: &str) -> Url {
        self.base.join(path).unwrap()
    }

    pub fn set(&self, path: &str, reply: Reply) {
        self.routes.lock().unwrap().insert(format!("/{path}"), reply);
    }

    pub fn requests(&self, path: &str) -> usize {
        let path = format!("/{path}");
        self.requests.lock().unwrap().iter().filter(|request| **request == path).count()
    }
}

fn answer(
    mut stream: TcpStream,
    routes: &Routes,
    requests: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().unwrap_or_else(|| Ok(String::new()))?;
    let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
    let mut sent_etag = None;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(": ")
            && name.eq_ignore_ascii_case("if-none-match")
        {
            sent_etag = Some(value.to_owned());
        }
    }
    let reply = routes.lock().unwrap().get(&path).cloned().unwrap_or(Reply::Status(404));
    requests.lock().unwrap().push(path);
    let (status, header, length, body) = match reply {
        Reply::File(body) => (200, String::new(), body.len(), body),
        Reply::Tagged(_, etag) if sent_etag.as_deref() == Some(etag) => {
            (304, String::new(), 0, Vec::new())
        }
        Reply::Tagged(body, etag) => (200, format!("ETag: {etag}\r\n"), body.len(), body),
        Reply::Truncated(body) => (200, String::new(), body.len() * 2, body),
        Reply::WebPage => {
            (200, "Content-Type: text/html; charset=UTF-8\r\n".into(), 4, b"page".to_vec())
        }
        Reply::Redirect(target) => (302, format!("Location: {target}\r\n"), 0, Vec::new()),
        Reply::Status(status) => (status, String::new(), 0, Vec::new()),
        Reply::Limited(reset) => {
            let header = format!("X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: {reset}\r\n");
            (403, header, 0, Vec::new())
        }
    };
    write!(
        stream,
        "HTTP/1.1 {status} Test\r\n{header}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    )?;
    stream.write_all(&body)
}

pub fn index_package(rows: &[(&str, &str, &str)]) -> Vec<u8> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("index.db");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE packages(id TEXT, name TEXT, moniker TEXT, latest_version TEXT)",
        )
        .unwrap();
    for (id, name, version) in rows {
        connection
            .execute("INSERT INTO packages VALUES (?, ?, NULL, ?)", [id, name, version])
            .unwrap();
    }
    drop(connection);
    zip_with("Public/index.db", &std::fs::read(path).unwrap())
}

pub fn zip_with(entry: &str, content: &[u8]) -> Vec<u8> {
    zip_entries(&[(entry, content)])
}

pub fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in entries {
        writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}
