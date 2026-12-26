use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use url::Url;

use crate::{
    error::{Error, Result},
    hash::Sha256,
    http::HttpClient,
    names::is_safe_file_name,
};

pub const MANIFESTS_URL: &str =
    "https://raw.githubusercontent.com/microsoft/winget-pkgs/master/manifests/";
const MAX_MANIFEST_SIZE: u64 = 8 * 1024 * 1024;
pub(crate) const PATH_SEGMENT: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
const INSTALLER_EXTENSIONS: [&str; 7] =
    ["exe", "msi", "zip", "msix", "msixbundle", "appx", "appxbundle"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Installer,
    Portable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installer {
    pub url: Url,
    pub sha256: Sha256,
    pub file_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Manifest {
    package_identifier: String,
    installer_type: Option<String>,
    nested_installer_type: Option<String>,
    installer_locale: Option<String>,
    installers: Vec<ManifestInstaller>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ManifestInstaller {
    architecture: String,
    installer_type: Option<String>,
    nested_installer_type: Option<String>,
    installer_locale: Option<String>,
    installer_url: Option<String>,
    installer_sha256: Option<String>,
}

pub fn fetch_installer(
    http: &HttpClient,
    base: &Url,
    id: &str,
    version: &str,
    wanted: Wanted,
) -> Result<Installer> {
    let text = http.get_text(&manifest_url(base, id, version)?, MAX_MANIFEST_SIZE)?;
    choose_installer(&text, id, version, wanted)
}

pub fn manifest_url(base: &Url, id: &str, version: &str) -> Result<Url> {
    let encode = |text: &str| utf8_percent_encode(text, PATH_SEGMENT).to_string();
    let initial = id.chars().take(1).flat_map(char::to_lowercase).collect::<String>();
    let folders = id.split('.').map(encode).collect::<Vec<_>>().join("/");
    let path =
        format!("{}/{folders}/{}/{}.installer.yaml", encode(&initial), encode(version), encode(id));
    base.join(&path).map_err(|error| invalid(id, error))
}

pub fn choose_installer(yaml: &str, id: &str, version: &str, wanted: Wanted) -> Result<Installer> {
    let manifest: Manifest = serde_saphyr::from_str(yaml).map_err(|error| invalid(id, error))?;
    if !manifest.package_identifier.eq_ignore_ascii_case(id) {
        return Err(invalid(id, "it describes another program"));
    }
    let (_, kind, chosen) = manifest
        .installers
        .iter()
        .filter_map(|installer| {
            let kind = installer.installer_type.as_ref().or(manifest.installer_type.as_ref());
            let kind = kind.map(|kind| kind.to_lowercase()).unwrap_or_default();
            let nested = installer.nested_installer_type.as_ref();
            let nested = nested.or(manifest.nested_installer_type.as_ref());
            let is_portable = kind == "portable"
                || nested.is_some_and(|nested| nested.eq_ignore_ascii_case("portable"));
            if wanted == Wanted::Portable && !is_portable {
                return None;
            }
            let locale = installer.installer_locale.as_ref().or(manifest.installer_locale.as_ref());
            let language = language_rank(locale.map(String::as_str));
            let rank = (
                language == FOREIGN_LANGUAGE,
                architecture_rank(&installer.architecture)?,
                language,
                kind_rank(&kind)?,
            );
            Some((rank, kind, installer))
        })
        .min_by_key(|(rank, ..)| *rank)
        .ok_or_else(|| Error::NoCompatibleInstaller(id.to_owned()))?;

    let url =
        chosen.installer_url.as_deref().ok_or_else(|| invalid(id, "the address is missing"))?;
    let url: Url = url.parse().map_err(|error| invalid(id, error))?;
    let sha256 =
        chosen.installer_sha256.as_deref().ok_or_else(|| invalid(id, "the SHA256 is missing"))?;
    let sha256 = sha256.parse().map_err(|error| invalid(id, error))?;
    let file_name = file_name(&url, &kind, id, version)
        .ok_or_else(|| invalid(id, "the file name is not safe"))?;
    Ok(Installer { url, sha256, file_name })
}

fn architecture_rank(architecture: &str) -> Option<u8> {
    match architecture.to_ascii_lowercase().as_str() {
        "x64" => Some(0),
        "neutral" => Some(1),
        "x86" => Some(2),
        _ => None,
    }
}

const FOREIGN_LANGUAGE: u8 = 3;

fn language_rank(locale: Option<&str>) -> u8 {
    let Some(locale) = locale else { return 2 };
    let locale = locale.to_ascii_lowercase();
    match locale.split('-').next().unwrap_or_default() {
        "en" if matches!(locale.as_str(), "en" | "en-us") => 0,
        "en" => 1,
        "" | "neutral" => 2,
        _ => FOREIGN_LANGUAGE,
    }
}

fn kind_rank(kind: &str) -> Option<u8> {
    match kind {
        "exe" | "inno" | "nullsoft" | "burn" | "msi" | "wix" => Some(0),
        "portable" => Some(1),
        "zip" => Some(2),
        "msix" | "appx" => Some(3),
        _ => None,
    }
}

/// Some hosts append a segment after the file, like SourceForge with `setup.exe/download`.
pub(crate) fn file_name(url: &Url, kind: &str, id: &str, version: &str) -> Option<String> {
    let from_url = url.path_segments()?.rev().find_map(|segment| {
        let name = percent_decode_str(segment).decode_utf8().ok()?.into_owned();
        let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
        INSTALLER_EXTENSIONS.contains(&extension.as_str()).then_some(name)
    });
    let extension = match kind {
        "msi" | "wix" => "msi",
        "zip" | "msix" | "appx" => kind,
        _ => "exe",
    };
    from_url
        .filter(|name| is_safe_file_name(name))
        .or_else(|| Some(format!("{id}-{version}.{extension}")))
        .filter(|name| is_safe_file_name(name))
}

fn invalid(id: &str, detail: impl ToString) -> Error {
    Error::InvalidManifest { id: id.to_owned(), detail: detail.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "ee46f1ab5a4165bb64a9a51c51cfae579ac1c2f869f976efee245aef11e10000";

    fn manifest(header: &str, installers: &[&str]) -> String {
        let entries: String = installers
            .iter()
            .enumerate()
            .map(|(index, fields)| {
                let url = format!("https://example.com/{index}.exe");
                format!("- InstallerUrl: {url}\n  InstallerSha256: {HASH}\n  {fields}\n")
            })
            .collect();
        format!(
            "PackageIdentifier: Some.App\nPackageVersion: 8.70\n{header}\nInstallers:\n{entries}"
        )
    }

    const EXE: &str = "InstallerType: exe";

    #[test]
    fn prefers_x64_and_english() {
        let name = chosen_name(
            EXE,
            &[
                "{Architecture: x64, InstallerLocale: es}",
                "{Architecture: x86, InstallerLocale: en-US}",
                "{Architecture: x64, InstallerLocale: en-GB}",
                "{Architecture: x64, InstallerLocale: en-US}",
            ],
        );
        assert_eq!(name, "3.exe");
    }

    fn flat(fields: &str) -> String {
        fields.trim_matches(['{', '}']).replace(", ", "\n  ")
    }

    fn chosen_name(header: &str, installers: &[&str]) -> String {
        let installers: Vec<_> = installers.iter().map(|fields| flat(fields)).collect();
        let installers: Vec<_> = installers.iter().map(String::as_str).collect();
        let yaml = manifest(header, &installers);
        choose_installer(&yaml, "Some.App", "8.70", Wanted::Installer).unwrap().file_name
    }

    #[test]
    fn avoids_other_languages_when_english_or_neutral_exists() {
        let spanish = "{Architecture: x64, InstallerLocale: es}";
        let english = "{Architecture: x86, InstallerLocale: en-US}";
        assert_eq!(chosen_name(EXE, &[spanish, english]), "1.exe");
        assert_eq!(chosen_name(EXE, &[spanish, "Architecture: x64"]), "1.exe");
        assert_eq!(chosen_name(EXE, &[spanish]), "0.exe");
    }

    #[test]
    fn prefers_installers_over_archives_and_ignores_arm() {
        let name = chosen_name(
            "",
            &[
                "{Architecture: arm64, InstallerType: exe}",
                "{Architecture: x64, InstallerType: zip}",
                "{Architecture: x64, InstallerType: wix}",
            ],
        );
        assert_eq!(name, "2.exe");
        let only_arm = manifest(EXE, &["Architecture: arm64"]);
        let error = choose_installer(&only_arm, "Some.App", "1", Wanted::Installer).unwrap_err();
        assert!(matches!(error, Error::NoCompatibleInstaller(_)));
    }

    #[test]
    fn finds_the_portable_file_only_when_asked() {
        let entries = [
            "Architecture: x64\n  InstallerType: nullsoft",
            "Architecture: x86\n  InstallerType: zip\n  NestedInstallerType: portable",
            "Architecture: x64\n  InstallerType: zip\n  NestedInstallerType: portable",
        ];
        let choose = |entries: &[&str], wanted| {
            choose_installer(&manifest("", entries), "Some.App", "1", wanted)
                .map(|installer| installer.file_name)
        };
        assert_eq!(choose(&entries, Wanted::Installer).unwrap(), "0.exe");
        assert_eq!(choose(&entries, Wanted::Portable).unwrap(), "2.exe");
        let error = choose(&entries[..1], Wanted::Portable).unwrap_err();
        assert!(matches!(error, Error::NoCompatibleInstaller(_)));
    }

    #[test]
    fn rejects_incomplete_or_foreign_manifests() {
        let valid = manifest(EXE, &["Architecture: x64"]);
        for broken in [
            valid.replace(HASH, "1234"),
            valid.replace("InstallerSha256", "Other"),
            valid.replace("Some.App", "Another.App"),
            "- not a manifest".to_owned(),
        ] {
            let error = choose_installer(&broken, "Some.App", "1", Wanted::Installer).unwrap_err();
            assert!(matches!(error, Error::InvalidManifest { .. }), "{error}");
        }
    }

    #[test]
    fn encodes_special_characters_in_the_manifest_url() {
        let base = MANIFESTS_URL.parse().unwrap();
        let url = manifest_url(&base, "Microsoft.VCRedist.2015+.x64", "14.52 #1").unwrap();
        assert!(url.as_str().ends_with(
            "/manifests/m/Microsoft/VCRedist/2015%2B/x64/14.52%20%231/Microsoft.VCRedist.2015%2B.x64.installer.yaml"
        ));
    }

    #[test]
    fn takes_a_safe_file_name_from_the_url() {
        let name = |url: &str| file_name(&url.parse().unwrap(), "wix", "Some.App", "1.0").unwrap();
        assert_eq!(name("https://e.com/DDU%20v18_setup.exe"), "DDU v18_setup.exe");
        assert_eq!(name("https://e.com/files/9.9.6/Info9_9_6.exe/download"), "Info9_9_6.exe");
        assert_eq!(name("https://e.com/latest?os=win"), "Some.App-1.0.msi");
        assert_eq!(name("https://e.com/..%5C..%5Cevil.exe"), "Some.App-1.0.msi");
        assert_eq!(name("https://e.com/a%2F..%2Fevil.exe"), "Some.App-1.0.msi");
        assert_eq!(name("https://e.com/nul.exe"), "Some.App-1.0.msi");
    }
}
