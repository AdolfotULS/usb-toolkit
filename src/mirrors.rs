use percent_encoding::utf8_percent_encode;
use url::Url;

use crate::{
    hash::Sha256,
    manifest::{Installer, PATH_SEGMENT},
};

pub struct Source {
    pub url: Url,
    /// Always the one in the package catalog, never one given by a mirror.
    pub sha256: Sha256,
    /// The file inside the downloaded ZIP package, when the source does not serve it directly.
    pub entry: Option<String>,
}

/// Used when the vendor does not deliver the file to this app.
pub struct Mirror {
    pub id: String,
    /// `{version}` and `{file}` are replaced with the values of the installer.
    pub url: String,
    pub entry: Option<String>,
}

impl Mirror {
    pub fn source(&self, installer: &Installer, version: &str) -> Option<Source> {
        let encode = |text: &str| utf8_percent_encode(text, PATH_SEGMENT).to_string();
        let url = self
            .url
            .replace("{version}", &encode(version))
            .replace("{file}", &encode(&installer.file_name));
        let entry = self.entry.as_ref().map(|entry| entry.replace("{file}", &installer.file_name));
        Some(Source { url: url.parse().ok()?, sha256: installer.sha256, entry })
    }
}

pub fn known() -> Vec<Mirror> {
    vec![
        Mirror {
            id: "TechPowerUp.GPU-Z".into(),
            url: "https://community.chocolatey.org/api/v2/package/gpu-z/{version}".into(),
            entry: Some("tools/{file}".into()),
        },
        Mirror {
            id: "TechPowerUp.NVCleanstall".into(),
            url: "https://sourceforge.net/projects/nvcleanstall/files/{file}/download".into(),
            entry: None,
        },
        Mirror {
            id: "AMD.AdrenalinEdition".into(),
            url: "https://github.com/nunodxxd/AMD-Software-Adrenalin/releases/download/{version}/{file}"
                .into(),
            entry: None,
        },
    ]
}
