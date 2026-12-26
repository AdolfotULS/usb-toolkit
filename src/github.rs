//! Programs published in the releases of a public GitHub repository.
//!
//! Both the file and its SHA256 come from GitHub, so the check finds damaged downloads but not a
//! file published by someone who took over the account.

use std::{
    collections::BTreeMap,
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use url::Url;

use crate::{
    error::{Error, Result},
    files,
    hash::Sha256,
    http::HttpClient,
    names::{is_safe_file_name, is_valid_version, own_id},
};

pub const API_URL: &str = "https://api.github.com/";
const DOWNLOAD_HOST: &str = "github.com";
const KIND: &str = "github";
const MAX_ANSWER_SIZE: u64 = 16 * 1024 * 1024;
/// GitHub allows 60 queries per hour without an account.
const FRESH: Duration = Duration::from_secs(60 * 60);
const MAX_WAIT: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Repository {
    owner: String,
    name: String,
}

impl Repository {
    pub fn id(&self) -> String {
        own_id(KIND, &self.to_string())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn api_path(&self) -> String {
        format!("repos/{self}/releases/latest")
    }
}

impl fmt::Display for Repository {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.owner, self.name)
    }
}

impl From<Repository> for String {
    fn from(repository: Repository) -> Self {
        repository.to_string()
    }
}

impl TryFrom<String> for Repository {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl FromStr for Repository {
    type Err = Error;

    /// Accepts `owner/repo` and any address inside the repository.
    fn from_str(text: &str) -> Result<Self> {
        let invalid = || Error::InvalidRepository(text.trim().to_owned());
        let path = text.trim();
        let is_address = path.contains("://") || path.to_lowercase().contains("github.com/");
        let path = if is_address {
            let address = path.split_once("://").map_or(path, |(_, address)| address);
            let (host, path) = address.split_once('/').ok_or_else(invalid)?;
            if !["github.com", "www.github.com"].contains(&host.to_lowercase().as_str()) {
                return Err(invalid());
            }
            path.split(['?', '#']).next().unwrap_or_default()
        } else {
            path
        };
        let mut parts = path.split('/');
        let (owner, name) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let has_more = parts.next().is_some_and(|rest| !rest.is_empty());
        let name = name.strip_suffix(".git").unwrap_or(name);
        let is_word = |text: &str, others: &str| {
            text.chars()
                .all(|character| character.is_ascii_alphanumeric() || others.contains(character))
        };
        let is_valid = (1..=39).contains(&owner.len())
            && is_word(owner, "-_")
            && name.len() <= 100
            && is_word(name, "-_.")
            && is_safe_file_name(name)
            && (is_address || !has_more);
        if !is_valid {
            return Err(invalid());
        }
        Ok(Self { owner: owner.to_owned(), name: name.to_owned() })
    }
}

/// Saved in the selection of this PC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubTool {
    pub repository: Repository,
    /// The name of the chosen file, with the version replaced by a mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pattern: Option<String>,
    #[serde(default)]
    pub extract: bool,
    pub selected: bool,
}

impl GithubTool {
    pub fn new(repository: Repository) -> Self {
        Self { repository, pattern: None, extract: false, selected: true }
    }

    pub fn choose(&mut self, asset: &Asset, version: &str) {
        self.pattern = Some(pattern_of(&asset.name, version));
    }

    /// The first release that has only one file needs no choice, but the next one has to match it.
    pub fn choose_only(&mut self, latest: &Latest) -> bool {
        match latest.assets.as_slice() {
            [only] if self.pattern.is_none() => {
                self.choose(only, &latest.version);
                true
            }
            _ => false,
        }
    }

    /// `None` when the user has to choose, because the choice does not fit exactly one file. Any
    /// other file could be for another kind of PC.
    pub fn find<'a>(&self, latest: &'a Latest) -> Option<&'a Asset> {
        let name = fill(self.pattern.as_ref()?, &latest.version);
        let mut matches = latest.assets.iter().filter(|a| a.name.eq_ignore_ascii_case(&name));
        matches.next().filter(|_| matches.next().is_none())
    }

    /// The folder it is extracted to, when it has to be.
    pub fn folder(&self, asset: &Asset) -> Option<&str> {
        (self.extract && asset.is_zip()).then(|| self.repository.name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    url: String,
    /// Files that were published before GitHub calculated it do not have one.
    pub sha256: Option<Sha256>,
}

impl Asset {
    pub fn is_zip(&self) -> bool {
        extension(&self.name) == "zip"
    }

    pub fn url(&self) -> Result<Url> {
        self.url.parse().map_err(|_| Error::InsecureUrl(self.url.clone()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    pub version: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    /// Seconds since 1970.
    checked_at: u64,
    #[serde(default)]
    etag: Option<String>,
    pub latest: Latest,
}

impl Known {
    pub fn checked_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.checked_at)
    }

    fn is_fresh(&self) -> bool {
        // A date in the future means that the clock was changed.
        SystemTime::now().duration_since(self.checked_at()).is_ok_and(|age| age < FRESH)
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    releases: BTreeMap<String, Known>,
    /// Until this moment GitHub rejects every query. Seconds since 1970.
    retry_at: u64,
}

/// The last answer for every repository. Losing it only costs one query for each.
pub struct ReleaseStore {
    file: PathBuf,
    saved: Mutex<Saved>,
}

impl ReleaseStore {
    pub fn new(file: PathBuf) -> Self {
        let saved = fs::read(&file).ok();
        let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
        Self { file, saved: Mutex::new(saved.unwrap_or_default()) }
    }

    pub fn known(&self, id: &str) -> Option<Known> {
        self.lock().releases.get(id).cloned()
    }

    /// Without `is_forced`, a recent answer is used again instead of spending another query.
    pub fn refresh(
        &self,
        http: &HttpClient,
        api: &Url,
        repository: &Repository,
        is_forced: bool,
    ) -> Result<Known> {
        let id = repository.id();
        let known = self.known(&id);
        if let Some(known) = known.as_ref().filter(|known| !is_forced && known.is_fresh()) {
            return Ok(known.clone());
        }
        let retry_at = UNIX_EPOCH + Duration::from_secs(self.lock().retry_at);
        // Further away means that the clock was changed.
        if retry_at.duration_since(SystemTime::now()).is_ok_and(|wait| wait <= MAX_WAIT) {
            return Err(Error::RateLimited { host: host(api), retry_at });
        }
        let result = query(http, api, repository, known);
        let mut saved = self.lock();
        match &result {
            Ok(known) => _ = saved.releases.insert(id, known.clone()),
            Err(Error::RateLimited { retry_at, .. }) => saved.retry_at = seconds(*retry_at),
            Err(_) => return result,
        }
        // Not saving it is harmless: the next session asks again.
        let _ = save(&self.file, &saved);
        result
    }

    fn lock(&self) -> MutexGuard<'_, Saved> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn save(file: &Path, saved: &Saved) -> std::io::Result<()> {
    let folder = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let mut temporary = NamedTempFile::new_in(folder)?;
    temporary.write_all(&serde_json::to_vec_pretty(saved)?)?;
    files::persist(temporary.into_temp_path(), file)
}

fn query(
    http: &HttpClient,
    api: &Url,
    repository: &Repository,
    known: Option<Known>,
) -> Result<Known> {
    let invalid = |detail: String| Error::InvalidManifest { id: repository.to_string(), detail };
    let url = api.join(&repository.api_path()).map_err(|error| invalid(error.to_string()))?;
    let checked_at = seconds(SystemTime::now());
    let sent_etag = known.as_ref().and_then(|known| known.etag.clone());
    let answer = http.get_if_changed(&url, sent_etag.as_deref()).map_err(|error| match error {
        Error::HttpStatus { status: 404, .. } => Error::NoRelease(repository.to_string()),
        error => error,
    })?;
    let Some(answer) = answer else {
        let known = known.ok_or_else(|| invalid("the answer is empty".into()))?;
        return Ok(Known { checked_at, ..known });
    };
    let etag = answer.etag.clone();
    let mut text = Vec::new();
    answer.save(&mut text, MAX_ANSWER_SIZE, &AtomicBool::new(false), &mut |_| {})?;
    let latest = read_release(&text, &[DOWNLOAD_HOST, &host(api)]).map_err(invalid)?;
    if latest.assets.is_empty() {
        return Err(Error::NoRelease(repository.to_string()));
    }
    Ok(Known { checked_at, etag, latest })
}

#[derive(Deserialize)]
struct Answer {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<AnswerAsset>,
}

#[derive(Deserialize)]
struct AnswerAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    state: Option<String>,
    digest: Option<String>,
}

fn read_release(json: &[u8], hosts: &[&str]) -> std::result::Result<Latest, String> {
    let answer: Answer = serde_json::from_slice(json).map_err(|error| error.to_string())?;
    if answer.draft || answer.prerelease {
        return Err("it is not a stable release".into());
    }
    // Tags can be like `app/1.0`, and a version is also shown and saved on the USB.
    let version = answer.tag_name.replace('/', "-");
    if !is_valid_version(&version) {
        return Err("the version is not valid".into());
    }
    let is_usable = |asset: &AnswerAsset| {
        let url = asset.browser_download_url.parse::<Url>();
        asset.state.as_deref().is_none_or(|state| state == "uploaded")
            && is_safe_file_name(&asset.name)
            && url.is_ok_and(|url| url.host_str().is_some_and(|host| hosts.contains(&host)))
    };
    let assets = answer.assets.into_iter().filter(is_usable).map(|asset| Asset {
        name: asset.name,
        size: asset.size,
        url: asset.browser_download_url,
        sha256: asset.digest.and_then(|digest| digest.strip_prefix("sha256:")?.parse().ok()),
    });
    Ok(Latest { version, assets: assets.collect() })
}

type Spelling = (&'static str, fn(&str) -> String);

/// The ways of writing `1.2` in a file name: `1.2`, `12`, `1_2` and `1-2`.
const SPELLINGS: [Spelling; 4] = [
    ("{version}", |version| version.to_owned()),
    ("{version:}", |version| version.replace('.', "")),
    ("{version:_}", |version| version.replace('.', "_")),
    ("{version:-}", |version| version.replace('.', "-")),
];

fn pattern_of(name: &str, version: &str) -> String {
    let Some(number) = number_of(version) else { return name.to_owned() };
    // The spellings only differ when there is a dot.
    let count = if number.contains('.') { SPELLINGS.len() } else { 1 };
    SPELLINGS[..count]
        .iter()
        .map(|(mark, spell)| replace_whole(name, &spell(number), mark))
        .find(|pattern| pattern != name)
        .unwrap_or_else(|| name.to_owned())
}

fn fill(pattern: &str, version: &str) -> String {
    let number = number_of(version).unwrap_or_default();
    SPELLINGS
        .iter()
        .fold(pattern.to_owned(), |name, (mark, spell)| name.replace(mark, &spell(number)))
}

/// `v1.2` and `app-1.2` are both 1.2.
fn number_of(version: &str) -> Option<&str> {
    version.find(|character: char| character.is_ascii_digit()).map(|start| &version[start..])
}

/// Skips a match that is only a part of a longer number, like the 1.2 of `1.2.3`, or that can be
/// something else: `win10` is not version 1.0. The user is asked when the version is not found.
fn replace_whole(name: &str, number: &str, mark: &str) -> String {
    let is_digit = |character: char| character.is_ascii_digit();
    let is_letter = |character: char| character.is_alphabetic();
    let digits = number.chars().filter(|character| is_digit(*character)).count();
    let is_clear = digits >= 4 || number.matches(['.', '_', '-']).count() >= 2;
    let is_compact = digits == number.len() && mark != SPELLINGS[0].0;
    if is_compact && digits < 3 {
        return name.to_owned();
    }
    let mut replaced = String::new();
    let mut rest = 0;
    for (start, _) in name.match_indices(number) {
        let (before, after) = (&name[..start], &name[start + number.len()..]);
        let continues = before.ends_with(is_digit)
            || before.strip_suffix('.').is_some_and(|before| before.ends_with(is_digit))
            || after.starts_with(is_digit)
            || after.strip_prefix('.').is_some_and(|after| after.starts_with(is_digit));
        let before_v = before.strip_suffix(['v', 'V']).unwrap_or(before);
        if !continues && (is_clear || !before_v.ends_with(is_letter)) {
            replaced.push_str(&name[rest..start]);
            replaced.push_str(mark);
            rest = start + number.len();
        }
    }
    replaced + &name[rest..]
}

fn extension(name: &str) -> String {
    name.rsplit_once('.').map(|(_, extension)| extension.to_lowercase()).unwrap_or_default()
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn host(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latest(version: &str, names: &[&str]) -> Latest {
        let asset = |name: &&str| Asset {
            name: (*name).to_owned(),
            size: 1,
            url: format!("https://github.com/a/b/{name}"),
            sha256: None,
        };
        Latest { version: version.into(), assets: names.iter().map(asset).collect() }
    }

    fn tool() -> GithubTool {
        GithubTool::new("pbatard/rufus".parse().unwrap())
    }

    #[test]
    fn reads_repositories_and_addresses() {
        for text in [
            "pbatard/rufus",
            " https://github.com/pbatard/rufus ",
            "https://www.github.com/pbatard/rufus.git",
            "github.com/pbatard/rufus/releases/tag/v4.9?x=1#top",
            "http://GitHub.com/pbatard/rufus/",
        ] {
            assert_eq!(text.parse::<Repository>().unwrap().to_string(), "pbatard/rufus", "{text}");
        }
        for text in [
            "",
            "rufus",
            "a/b/c",
            "a/..",
            "../b",
            "a/b c",
            "a/.github",
            "https://github.com/a",
            "https://github.com.evil.com/a/b",
            "https://evil.com/github.com/b",
            "a/b?per_page=1",
            "a/b%2f..",
        ] {
            assert!(text.parse::<Repository>().is_err(), "{text}");
        }
    }

    #[test]
    fn a_choice_survives_new_versions() {
        for (old, chosen, new, expected) in [
            ("v4.9", "rufus-4.9.exe", "v4.10", "rufus-4.10.exe"),
            ("v4.9", "rufus-4.9p.exe", "v4.10", "rufus-4.10p.exe"),
            ("26.05", "7z2605-x64.exe", "26.06", "7z2606-x64.exe"),
            ("v1.2.3", "app_1_2_3.zip", "v1.3.0", "app_1_3_0.zip"),
            ("app-1.2", "app-1-2.zip", "app-1.3", "app-1-3.zip"),
            ("v4", "app-4-x64.exe", "v5", "app-5-x64.exe"),
            ("nightly", "app.exe", "stable", "app.exe"),
        ] {
            let mut tool = tool();
            let before = latest(old, &[chosen, "other.exe"]);
            assert!(tool.find(&before).is_none(), "nothing was chosen");
            tool.choose(&before.assets[0], old);
            assert_eq!(tool.find(&before).unwrap().name, chosen);
            let after = latest(new, &["other.exe", expected, "app-x86.exe"]);
            assert_eq!(tool.find(&after).map(|asset| asset.name.as_str()), Some(expected));
        }
    }

    #[test]
    fn asks_again_when_the_choice_no_longer_fits_one_file() {
        let mut tool = tool();
        let before = latest("v1.0", &["app-1.0.zip", "app-1.0.exe"]);
        tool.choose(&before.assets[0], "v1.0");
        for names in [
            &["app-win-2.0.zip", "app-linux-2.0.zip"][..],
            &["app-2.0.zip", "APP-2.0.zip"],
            &["app-2.0.exe"],
            &["renamed.zip"],
            &["app-2.0-arm64.zip"],
            &[],
        ] {
            assert!(tool.find(&latest("v2.0", names)).is_none(), "{names:?}");
        }
    }

    #[test]
    fn never_confuses_a_platform_with_the_version() {
        for (old, chosen, new, other) in [
            ("v1.0", "app-win10.exe", "v1.1", "app-win11.exe"),
            ("v1.0", "app-windows-10.exe", "v1.1", "app-windows-11.exe"),
            ("v3.2", "app-win32.exe", "v6.4", "app-win64.exe"),
            ("v2", "tool-2-py2.exe", "v3", "tool-3-py3.exe"),
            ("v8.0", "app-dotnet8.0.exe", "v9.0", "app-dotnet9.0.exe"),
        ] {
            let mut tool = tool();
            let before = latest(old, &[chosen]);
            assert!(tool.choose_only(&before) && !tool.choose_only(&before));
            assert_eq!(tool.find(&before).unwrap().name, chosen);
            assert!(tool.find(&latest(new, &[other])).is_none(), "{chosen}");
        }
    }

    #[test]
    fn only_replaces_the_whole_version() {
        assert_eq!(pattern_of("app-1.2.3-1.2.zip", "v1.2"), "app-1.2.3-{version}.zip");
        assert_eq!(pattern_of("app-11.2.zip", "1.2"), "app-11.2.zip");
        assert_eq!(pattern_of("x64.zip", "v4"), "x64.zip");
        assert_eq!(pattern_of("app_v2.zip", "v2"), "app_v{version}.zip");
        assert_eq!(pattern_of("tool-2-py2.exe", "v2"), "tool-{version}-py2.exe");
    }

    #[test]
    fn reads_only_safe_files_of_stable_releases() {
        let hash = "ab".repeat(32);
        let asset = |name: &str, url: &str, digest: &str| {
            format!(
                r#"{{"name":"{name}","size":5,"browser_download_url":"{url}","digest":{digest}}}"#
            )
        };
        let good = "https://github.com/a/b/releases/download/v1/a.exe";
        let json = |flags: &str| {
            let assets = [
                asset("a.exe", good, &format!("\"sha256:{hash}\"")),
                asset("old.exe", good, "null"),
                asset("sha1.exe", good, "\"sha1:abcd\""),
                asset("..\\\\evil.exe", good, "null"),
                asset("evil.exe", "https://evil.com/a.exe", "null"),
            ];
            format!(r#"{{"tag_name":"app/v1",{flags}"assets":[{}]}}"#, assets.join(","))
        };
        let read = |text: &str| read_release(text.as_bytes(), &[DOWNLOAD_HOST]);
        let latest = read(&json("")).unwrap();
        assert_eq!(latest.version, "app-v1");
        let names: Vec<_> = latest.assets.iter().map(|asset| asset.name.as_str()).collect();
        assert_eq!(names, ["a.exe", "old.exe", "sha1.exe"]);
        let hashes: Vec<_> = latest.assets.iter().map(|asset| asset.sha256.is_some()).collect();
        assert_eq!(hashes, [true, false, false]);
        for flags in [r#""prerelease":true,"#, r#""draft":true,"#] {
            assert!(read(&json(flags)).is_err());
        }
        assert!(read("[]").is_err());
    }
}
