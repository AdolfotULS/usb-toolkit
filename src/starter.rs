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

pub const PROGRAMS: [StarterProgram; 13] = [
    program("CPUID.CPU-Z", "CPU-Z", Group::Diagnostics),
    program("TechPowerUp.GPU-Z", "GPU-Z", Group::Diagnostics),
    program("CrystalDewWorld.CrystalDiskInfo", "CrystalDiskInfo", Group::Diagnostics),
    StarterProgram {
        id: "REALiX.HWiNFO",
        name: "HWiNFO",
        group: Group::Diagnostics,
        selected: false,
        notice: Some("El uso comercial exige una licencia Pro."),
    },
    program("TechPowerUp.NVCleanstall", "NVCleanstall", Group::Drivers),
    program("Wagnardsoft.DisplayDriverUninstaller", "Display Driver Uninstaller", Group::Drivers),
    program("RARLab.WinRAR", "WinRAR", Group::Essentials),
    program("7zip.7zip", "7-Zip", Group::Essentials),
    program("Google.Chrome", "Google Chrome", Group::Essentials),
    program("Mozilla.Firefox", "Mozilla Firefox", Group::Essentials),
    program("SumatraPDF.SumatraPDF", "SumatraPDF", Group::Essentials),
    program("VideoLAN.VLC", "VLC", Group::Essentials),
    program("Microsoft.VCRedist.2015+.x64", "Visual C++ 2015+ (x64)", Group::Essentials),
];
