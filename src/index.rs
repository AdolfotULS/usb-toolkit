use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::SystemTime,
};

use rusqlite::{Connection, OpenFlags};
use tempfile::NamedTempFile;
use url::Url;

use crate::{
    error::{Error, Result},
    feeds::{Feeds, ORIGINS, Origin},
    files,
    http::HttpClient,
    names::{is_own_id, is_valid_package_id, is_valid_version},
    starter::PROGRAMS,
};

pub const INDEX_URL: &str = "https://cdn.winget.microsoft.com/cache/source2.msix";
const INDEX_ENTRY: &str = "Public/index.db";
const MAX_PACKAGE_SIZE: u64 = 100 * 1024 * 1024;
const MAX_INDEX_SIZE: u64 = 400 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub id: String,
    pub name: String,
    pub version: String,
    search_text: String,
}

#[derive(Debug)]
pub struct Catalog {
    packages: Vec<Package>,
    positions: HashMap<String, usize>,
    pub checked_at: Option<SystemTime>,
}

pub struct IndexStore {
    folder: PathBuf,
}

impl IndexStore {
    pub fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    pub fn load(&self) -> Result<Catalog> {
        let database = self.database();
        if !database.exists() {
            return Err(Error::MissingIndex);
        }
        let checked_at = fs::metadata(self.etag()).and_then(|metadata| metadata.modified()).ok();
        Ok(Catalog::read(&database, checked_at)?.with_other_origins(&self.feed_versions()))
    }

    /// Updates the programs that winget does not describe. One that fails keeps its last version.
    pub fn refresh_feeds(&self, http: &HttpClient, feeds: &Feeds) -> Result<()> {
        let mut versions = self.feed_versions();
        let mut result = Ok(());
        for (id, _) in ORIGINS {
            match feeds.fetch(http, id) {
                Some(Ok(published)) => _ = versions.insert(id.to_owned(), published.version),
                Some(Err(error)) => result = result.and(Err(error)),
                None => {}
            }
        }
        let content =
            serde_json::to_vec_pretty(&versions).map_err(|error| Error::LocalIo(error.into()))?;
        let mut file = NamedTempFile::new_in(&self.folder).map_err(Error::LocalIo)?;
        file.write_all(&content).map_err(Error::LocalIo)?;
        files::persist(file.into_temp_path(), &self.feeds_file()).map_err(Error::LocalIo)?;
        result
    }

    /// Losing these versions is harmless: the next refresh writes them again.
    fn feed_versions(&self) -> BTreeMap<String, String> {
        let saved = fs::read(self.feeds_file()).unwrap_or_default();
        let mut versions: BTreeMap<String, String> =
            serde_json::from_slice(&saved).unwrap_or_default();
        versions.retain(|_, version| is_valid_version(version));
        versions
    }

    fn feeds_file(&self) -> PathBuf {
        self.folder.join("feeds.json")
    }

    pub fn refresh(&self, http: &HttpClient, url: &Url) -> Result<Catalog> {
        fs::create_dir_all(&self.folder).map_err(Error::LocalIo)?;
        let current = self.load().ok();
        let known_etag = current
            .as_ref()
            .and_then(|_| fs::read_to_string(self.etag()).ok())
            .filter(|etag| !etag.is_empty());
        let Some(download) = http.get_if_changed(url, known_etag.as_deref())? else {
            fs::write(self.etag(), known_etag.unwrap_or_default()).map_err(Error::LocalIo)?;
            return self.load();
        };
        let etag = download.etag.clone().unwrap_or_default();
        let mut package = tempfile::tempfile_in(&self.folder).map_err(Error::LocalIo)?;
        download.save(&mut package, MAX_PACKAGE_SIZE, &AtomicBool::new(false), &mut |_| {})?;
        package.rewind().map_err(Error::LocalIo)?;

        let mut database = NamedTempFile::new_in(&self.folder).map_err(Error::LocalIo)?;
        extract_index(package, database.as_file_mut())?;
        let database = database.into_temp_path();
        Catalog::read(&database, None)?;

        // Without its etag the next refresh downloads again, so an interruption here is harmless.
        let _ = fs::remove_file(self.etag());
        files::persist(database, &self.database()).map_err(Error::LocalIo)?;
        fs::write(self.etag(), etag).map_err(Error::LocalIo)?;
        self.load()
    }

    fn database(&self) -> PathBuf {
        self.folder.join("index.db")
    }

    fn etag(&self) -> PathBuf {
        self.folder.join("index.etag")
    }
}

impl Catalog {
    fn read(database: &Path, checked_at: Option<SystemTime>) -> Result<Self> {
        let packages =
            read_packages(database).map_err(|error| Error::InvalidIndex(error.to_string()))?;
        if packages.is_empty() {
            return Err(Error::InvalidIndex("it contains no programs".into()));
        }
        Ok(Self::new(packages, checked_at))
    }

    fn new(packages: Vec<Package>, checked_at: Option<SystemTime>) -> Self {
        let positions = packages
            .iter()
            .enumerate()
            .map(|(position, package)| (package.id.to_lowercase(), position))
            .collect();
        Self { packages, positions, checked_at }
    }

    fn with_other_origins(mut self, versions: &BTreeMap<String, String>) -> Self {
        for (id, origin) in ORIGINS {
            let version = match origin {
                Origin::WingetPortable(base) | Origin::Extracted { archive: base, .. } => {
                    self.find(base).map(|package| &package.version)
                }
                _ => versions.get(id),
            };
            let program = PROGRAMS.iter().find(|program| program.id == id);
            if let (Some(version), Some(program)) = (version.cloned(), program) {
                let search_text = format!("{id}\n{}\n", program.name).to_lowercase();
                self.positions.insert(id.to_lowercase(), self.packages.len());
                self.packages.push(Package {
                    id: id.to_owned(),
                    name: program.name.to_owned(),
                    version,
                    search_text,
                });
            }
        }
        self
    }

    pub fn find(&self, id: &str) -> Option<&Package> {
        self.positions.get(&id.to_lowercase()).map(|position| &self.packages[*position])
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<&Package> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let mut matches: Vec<_> = self
            .packages
            .iter()
            .filter(|package| {
                query.split_whitespace().all(|word| package.search_text.contains(word))
            })
            .map(|package| (relevance(package, &query), package))
            .collect();
        matches.sort_by(|(left_rank, left), (right_rank, right)| {
            (left_rank, left.name.len(), &left.id).cmp(&(right_rank, right.name.len(), &right.id))
        });
        matches.into_iter().take(limit).map(|(_, package)| package).collect()
    }
}

fn relevance(package: &Package, query: &str) -> u8 {
    let mut fields = package.search_text.split('\n');
    if fields.clone().any(|field| field == query) {
        0
    } else if fields.any(|field| field.starts_with(query)) {
        1
    } else {
        2
    }
}

fn extract_index(package: File, target: &mut File) -> Result<()> {
    let invalid = |error: zip::result::ZipError| Error::InvalidIndex(error.to_string());
    let mut archive = zip::ZipArchive::new(package).map_err(invalid)?;
    let entry = archive.by_name(INDEX_ENTRY).map_err(invalid)?;
    let mut entry = entry.take(MAX_INDEX_SIZE + 1);
    let mut buffer = vec![0; 256 * 1024];
    let mut copied = 0;
    loop {
        let count =
            entry.read(&mut buffer).map_err(|error| Error::InvalidIndex(error.to_string()))?;
        if count == 0 {
            break;
        }
        copied += count as u64;
        target.write_all(&buffer[..count]).map_err(Error::LocalIo)?;
    }
    if copied > MAX_INDEX_SIZE {
        return Err(Error::InvalidIndex("it is too large".into()));
    }
    Ok(())
}

fn read_packages(database: &Path) -> rusqlite::Result<Vec<Package>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(database, flags)?;
    connection.pragma_update(None, "trusted_schema", false)?;
    // A view could run an endless query, so only a plain table is accepted.
    connection.query_row(
        "SELECT 1 FROM sqlite_schema WHERE name = 'packages' AND type = 'table'
         AND sql NOT LIKE 'CREATE VIRTUAL%'",
        [],
        |_| Ok(()),
    )?;
    let mut statement =
        connection.prepare("SELECT id, name, moniker, latest_version FROM packages")?;
    let rows = statement.query_map([], |row| {
        let (id, name): (String, String) = (row.get(0)?, row.get(1)?);
        let moniker = row.get::<_, Option<String>>(2)?.unwrap_or_default();
        let search_text = format!("{id}\n{name}\n{moniker}").to_lowercase();
        Ok(Package { id, name, version: row.get(3)?, search_text })
    })?;
    let is_valid = |package: &Package| {
        is_valid_package_id(&package.id)
            && !is_own_id(&package.id)
            && is_valid_version(&package.version)
    };
    rows.filter(|row| row.as_ref().map_or(true, is_valid)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(rows: &[(&str, &str, &str)]) -> Catalog {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("index.db");
        let connection = Connection::open(&path).unwrap();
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
        Catalog::read(&path, None).unwrap()
    }

    #[test]
    fn skips_rows_with_malicious_names() {
        let catalog = catalog(&[
            ("Good.App", "Good", "1.0"),
            ("..\\..\\evil", "Evil", "1.0"),
            ("USB-toolkit.local.1", "Evil", "1.0"),
            ("Evil.Version", "Evil", "1/../../x"),
        ]);
        assert_eq!(catalog.packages.len(), 1);
        assert_eq!(catalog.find("good.app").unwrap().version, "1.0");
    }

    #[test]
    fn rejects_a_view_instead_of_a_table() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("index.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE VIEW packages AS WITH RECURSIVE endless(n) AS
                 (SELECT 1 UNION ALL SELECT n + 1 FROM endless)
                 SELECT 'a.b' id, 'x' name, NULL moniker, '1' latest_version FROM endless",
            )
            .unwrap();
        assert!(matches!(Catalog::read(&path, None), Err(Error::InvalidIndex(_))));
    }

    #[test]
    fn search_puts_exact_matches_first() {
        let catalog = catalog(&[
            ("Other.VLCRemote", "Remote for VLC", "1"),
            ("VideoLAN.VLC.Nightly", "VLC media player nightly", "1"),
            ("Some.Player", "VLC", "1"),
        ]);
        let found: Vec<_> = catalog.search("vlc", 10).iter().map(|p| p.id.as_str()).collect();
        assert_eq!(found, ["Some.Player", "VideoLAN.VLC.Nightly", "Other.VLCRemote"]);
        assert_eq!(catalog.search("media vlc", 10).len(), 1);
        assert_eq!(catalog.search("vlc", 1).len(), 1);
        assert!(catalog.search("  ", 10).is_empty());
    }
}
