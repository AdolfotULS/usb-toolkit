use std::io::{Cursor, Read};

use serde::Deserialize;
use url::Url;

use crate::{
    error::{Error, Result},
    http::HttpClient,
    manifest::{Installer, file_name},
    names::is_valid_version,
};

const SCOOP_URL: &str = "https://raw.githubusercontent.com/ScoopInstaller/Extras/master/bucket/";
const CHOCOLATEY_URL: &str = "https://community.chocolatey.org/api/v2/package/";
/// These packages only describe a download, so both they and their files are tiny.
const MAX_DESCRIPTION_SIZE: u64 = 1024 * 1024;

/// Where the version, address and SHA256 of a program come from when it is not a plain winget one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The portable file listed in the winget manifest of another program.
    WingetPortable(&'static str),
    Scoop(&'static str),
    Chocolatey(&'static str),
    /// The ZIP file of another program, extracted to a folder with this name.
    Extracted {
        archive: &'static str,
        folder: &'static str,
    },
}

pub const ORIGINS: [(&str, Origin); 10] = [
    ("CPUID.CPU-Z.Portable", Origin::Scoop("cpu-z")),
    ("REALiX.HWiNFO.Portable", Origin::Scoop("hwinfo")),
    ("Wagnardsoft.DisplayDriverUninstaller.Portable", Origin::Scoop("ddu")),
    ("SumatraPDF.SumatraPDF.Portable", Origin::WingetPortable("SumatraPDF.SumatraPDF")),
    ("VideoLAN.VLC.Portable", Origin::WingetPortable("VideoLAN.VLC")),
    (
        "CPUID.CPU-Z.Portable.Extracted",
        Origin::Extracted { archive: "CPUID.CPU-Z.Portable", folder: "CPU-Z portable" },
    ),
    (
        "REALiX.HWiNFO.Portable.Extracted",
        Origin::Extracted { archive: "REALiX.HWiNFO.Portable", folder: "HWiNFO portable" },
    ),
    (
        "SumatraPDF.SumatraPDF.Portable.Extracted",
        Origin::Extracted {
            archive: "SumatraPDF.SumatraPDF.Portable",
            folder: "SumatraPDF portable",
        },
    ),
    (
        "VideoLAN.VLC.Portable.Extracted",
        Origin::Extracted { archive: "VideoLAN.VLC.Portable", folder: "VLC portable" },
    ),
    ("AMD.AdrenalinEdition", Origin::Chocolatey("amd-software-adrenalin-edition")),
];

pub fn origin(id: &str) -> Option<Origin> {
    ORIGINS.iter().find(|(known, _)| *known == id).map(|(_, origin)| *origin)
}

/// The ID that describes the download and, when it has to be extracted, the name of the folder.
pub fn archive_of(id: &str) -> (&str, Option<&'static str>) {
    match origin(id) {
        Some(Origin::Extracted { archive, folder }) => (archive, Some(folder)),
        _ => (id, None),
    }
}

pub struct Published {
    pub version: String,
    pub installer: Installer,
}

/// Community catalogs, besides winget, that publish a SHA256 for every file.
#[derive(Clone)]
pub struct Feeds {
    pub scoop: Url,
    pub chocolatey: Url,
}

impl Default for Feeds {
    fn default() -> Self {
        Self {
            scoop: SCOOP_URL.parse().expect("constant URL"),
            chocolatey: CHOCOLATEY_URL.parse().expect("constant URL"),
        }
    }
}

impl Feeds {
    /// `None` when the program is described by winget or by the origin of its ZIP file.
    pub fn fetch(&self, http: &HttpClient, id: &str) -> Option<Result<Published>> {
        match origin(id)? {
            Origin::WingetPortable(_) | Origin::Extracted { .. } => None,
            Origin::Scoop(name) => Some(self.fetch_scoop(http, id, name)),
            Origin::Chocolatey(name) => Some(self.fetch_chocolatey(http, id, name)),
        }
    }

    fn fetch_scoop(&self, http: &HttpClient, id: &str, name: &str) -> Result<Published> {
        let url = self.scoop.join(&format!("{name}.json")).map_err(|error| invalid(id, error))?;
        read_scoop(&http.get_text(&url, MAX_DESCRIPTION_SIZE)?, id)
    }

    fn fetch_chocolatey(&self, http: &HttpClient, id: &str, name: &str) -> Result<Published> {
        let url = self.chocolatey.join(name).map_err(|error| invalid(id, error))?;
        read_chocolatey(http.get_bytes(&url, MAX_DESCRIPTION_SIZE)?, id, name)
    }
}

#[derive(Deserialize)]
struct ScoopManifest {
    version: String,
    #[serde(flatten)]
    file: ScoopFile,
    #[serde(default)]
    architecture: ScoopArchitectures,
}

#[derive(Default, Deserialize)]
struct ScoopArchitectures {
    #[serde(default, rename = "64bit")]
    x64: ScoopFile,
}

#[derive(Default, Deserialize)]
struct ScoopFile {
    url: Option<String>,
    hash: Option<String>,
}

fn read_scoop(json: &str, id: &str) -> Result<Published> {
    let manifest: ScoopManifest = serde_json::from_str(json).map_err(|error| invalid(id, error))?;
    let ScoopArchitectures { x64 } = manifest.architecture;
    published(
        id,
        &manifest.version,
        x64.url.or(manifest.file.url).as_deref(),
        x64.hash.or(manifest.file.hash).as_deref(),
    )
}

fn read_chocolatey(package: Vec<u8>, id: &str, name: &str) -> Result<Published> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(package)).map_err(|error| invalid(id, error))?;
    let mut read = |entry: &str| -> Result<String> {
        let mut text = String::new();
        let entry = archive.by_name(entry).map_err(|error| invalid(id, error))?;
        entry
            .take(MAX_DESCRIPTION_SIZE)
            .read_to_string(&mut text)
            .map_err(|error| invalid(id, error))?;
        Ok(text)
    };
    let description = read(&format!("{name}.nuspec"))?;
    let script = read("tools/chocolateyinstall.ps1")?;
    let version = description
        .split_once("<version>")
        .and_then(|(_, rest)| rest.split_once("</version>"))
        .map(|(version, _)| without_package_date(version.trim()))
        .ok_or_else(|| invalid(id, "the version is missing"))?;
    published(
        id,
        version,
        script_value(&script, "url64").as_deref(),
        script_value(&script, "checksum64").as_deref(),
    )
}

/// Chocolatey adds a date as a fourth part when it fixes a package without a new program version.
fn without_package_date(version: &str) -> &str {
    match version.rsplit_once('.') {
        Some((program, date))
            if program.matches('.').count() == 2
                && date.len() == 8
                && date.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            program
        }
        _ => version,
    }
}

/// Reads `key = 'value'`. The script is never run.
fn script_value(script: &str, key: &str) -> Option<String> {
    script.lines().find_map(|line| {
        let value = line.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?.trim();
        value.strip_prefix('\'')?.split_once('\'').map(|(value, _)| value.to_owned())
    })
}

fn published(id: &str, version: &str, url: Option<&str>, hash: Option<&str>) -> Result<Published> {
    if !is_valid_version(version) {
        return Err(invalid(id, "the version is not valid"));
    }
    let url = url.ok_or_else(|| invalid(id, "the address is missing"))?;
    let mut url: Url = url.parse().map_err(|error| invalid(id, error))?;
    // Scoop adds the name it saves the file with as a fragment.
    url.set_fragment(None);
    let hash = hash.ok_or_else(|| invalid(id, "the SHA256 is missing"))?;
    let sha256 = hash.parse().map_err(|error| invalid(id, error))?;
    let file_name = file_name(&url, "exe", id, version)
        .ok_or_else(|| invalid(id, "the file name is not safe"))?;
    Ok(Published { version: version.to_owned(), installer: Installer { url, sha256, file_name } })
}

fn invalid(id: &str, detail: impl ToString) -> Error {
    Error::InvalidManifest { id: id.to_owned(), detail: detail.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::starter::PROGRAMS;

    const HASH: &str = "ee46f1ab5a4165bb64a9a51c51cfae579ac1c2f869f976efee245aef11e10000";

    #[test]
    fn every_origin_belongs_to_a_starter_program() {
        for (id, _) in ORIGINS {
            assert!(PROGRAMS.iter().any(|program| program.id == id), "{id}");
        }
    }

    #[test]
    fn reads_scoop_manifests() {
        let plain = format!(
            r#"{{"version":"18.1","url":"https://e.com/DDU%20v18.exe#/dl.7z","hash":"{HASH}","architecture":{{"64bit":{{"bin":"a"}}}}}}"#
        );
        let published = read_scoop(&plain, "Some.App").unwrap();
        assert_eq!(published.version, "18.1");
        assert_eq!(published.installer.file_name, "DDU v18.exe");
        assert_eq!(published.installer.url.as_str(), "https://e.com/DDU%20v18.exe");

        let by_architecture = format!(
            r#"{{"version":"1","architecture":{{"64bit":{{"url":"https://e.com/64.zip","hash":"{HASH}"}}}}}}"#
        );
        let published = read_scoop(&by_architecture, "Some.App").unwrap();
        assert_eq!(published.installer.file_name, "64.zip");

        for broken in [
            plain.replace(HASH, "sha1:5fb7185e760c6797a38e95fc5b0b68f1d34d22f0"),
            plain.replace("18.1", "../1"),
            plain.replace("https://e.com", "e.com"),
            plain.replace("\"hash\"", "\"other\""),
            "[]".to_owned(),
        ] {
            let result = read_scoop(&broken, "Some.App");
            assert!(matches!(result, Err(Error::InvalidManifest { .. })), "{broken}");
        }
    }

    #[test]
    fn ignores_the_date_of_a_package_fix() {
        for (version, expected) in
            [("26.12.1.20261220", "26.12.1"), ("26.12.1", "26.12.1"), ("18.1.6.4", "18.1.6.4")]
        {
            assert_eq!(without_package_date(version), expected);
        }
    }

    #[test]
    fn reads_script_values_without_running_the_script() {
        let script =
            "  url64\t\t = 'https://e.com/a.exe'\n checksumType64 = 'sha256'\n checksum64 = $sum\n";
        assert_eq!(script_value(script, "url64").as_deref(), Some("https://e.com/a.exe"));
        assert_eq!(script_value(script, "checksum64"), None);
    }
}
