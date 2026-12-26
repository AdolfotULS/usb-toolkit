use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Group {
    Diagnostics,
    Drivers,
    Essentials,
    Custom,
}

impl Group {
    pub const ALL: [Self; 4] = [Self::Diagnostics, Self::Drivers, Self::Essentials, Self::Custom];

    pub fn folder(self) -> &'static str {
        match self {
            Self::Diagnostics => "Diagnostics",
            Self::Drivers => "Drivers",
            Self::Essentials => "Essentials",
            Self::Custom => "Custom",
        }
    }

    pub fn from_folder(folder: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.folder() == folder)
    }
}

pub struct StarterProgram {
    pub id: &'static str,
    pub name: &'static str,
    pub group: Group,
    pub selected: bool,
    pub notice: Option<&'static str>,
}

const fn program(id: &'static str, name: &'static str, group: Group) -> StarterProgram {
    StarterProgram { id, name, group, selected: true, notice: None }
}

const fn optional(
    id: &'static str,
    name: &'static str,
    group: Group,
    notice: &'static str,
) -> StarterProgram {
    StarterProgram { id, name, group, selected: false, notice: Some(notice) }
}

const PORTABLE_ZIP: &str = "ZIP file: extract it, then run the program without installing it.";

pub const PROGRAMS: [StarterProgram; 19] = [
    program("CPUID.CPU-Z", "CPU-Z", Group::Diagnostics),
    optional("CPUID.CPU-Z.Portable", "CPU-Z (portable)", Group::Diagnostics, PORTABLE_ZIP),
    program("TechPowerUp.GPU-Z", "GPU-Z", Group::Diagnostics),
    program("CrystalDewWorld.CrystalDiskInfo", "CrystalDiskInfo", Group::Diagnostics),
    optional(
        "REALiX.HWiNFO",
        "HWiNFO",
        Group::Diagnostics,
        "Commercial use requires a Pro license.",
    ),
    optional(
        "REALiX.HWiNFO.Portable",
        "HWiNFO (portable)",
        Group::Diagnostics,
        "ZIP file: extract it, then run it. Commercial use requires a Pro license too.",
    ),
    optional(
        "AMD.AdrenalinEdition",
        "AMD Adrenalin",
        Group::Drivers,
        "Full offline installer for Windows 11, about 1.7 GB.",
    ),
    program("TechPowerUp.NVCleanstall", "NVCleanstall", Group::Drivers),
    program("Wagnardsoft.DisplayDriverUninstaller", "Display Driver Uninstaller", Group::Drivers),
    optional(
        "Wagnardsoft.DisplayDriverUninstaller.Portable",
        "Display Driver Uninstaller (portable)",
        Group::Drivers,
        "Extracts itself to a folder and runs from there.",
    ),
    program("RARLab.WinRAR", "WinRAR", Group::Essentials),
    program("7zip.7zip", "7-Zip", Group::Essentials),
    program("Google.Chrome", "Google Chrome", Group::Essentials),
    program("Mozilla.Firefox", "Mozilla Firefox", Group::Essentials),
    program("SumatraPDF.SumatraPDF", "SumatraPDF", Group::Essentials),
    optional(
        "SumatraPDF.SumatraPDF.Portable",
        "SumatraPDF (portable)",
        Group::Essentials,
        PORTABLE_ZIP,
    ),
    program("VideoLAN.VLC", "VLC", Group::Essentials),
    optional("VideoLAN.VLC.Portable", "VLC (portable)", Group::Essentials, PORTABLE_ZIP),
    program("Microsoft.VCRedist.2015+.x64", "Visual C++ 2015+ (x64)", Group::Essentials),
];
