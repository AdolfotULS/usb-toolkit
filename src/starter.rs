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

const PORTABLE_ZIP: &str = "Extract it on the PC, then run it without installing.";
const PORTABLE_FOLDER: &str = "Runs from the USB drive without installing.";

pub const PROGRAMS: [StarterProgram; 42] = [
    program("CPUID.CPU-Z", "CPU-Z", Group::Diagnostics),
    optional("CPUID.CPU-Z.Portable", "CPU-Z (portable, ZIP)", Group::Diagnostics, PORTABLE_ZIP),
    optional(
        "CPUID.CPU-Z.Portable.Extracted",
        "CPU-Z (portable, folder)",
        Group::Diagnostics,
        PORTABLE_FOLDER,
    ),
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
        "HWiNFO (portable, ZIP)",
        Group::Diagnostics,
        "Extract it on the PC, then run it. Commercial use requires a Pro license too.",
    ),
    optional(
        "REALiX.HWiNFO.Portable.Extracted",
        "HWiNFO (portable, folder)",
        Group::Diagnostics,
        "Runs from the USB drive. Commercial use requires a Pro license too.",
    ),
    optional(
        "CrystalDewWorld.CrystalDiskMark",
        "CrystalDiskMark",
        Group::Diagnostics,
        "Measures the speed of a disk.",
    ),
    optional(
        "Victoria.Victoria",
        "Victoria",
        Group::Diagnostics,
        "Finds bad sectors. Its write tests erase the disk. Extract it on the PC.",
    ),
    optional(
        "OCBase.OCCT.Personal",
        "OCCT",
        Group::Diagnostics,
        "Tests the stability of CPU, memory, graphics card and power supply. Only for personal use.",
    ),
    optional(
        "NirSoft.BlueScreenView",
        "BlueScreenView",
        Group::Diagnostics,
        "Shows what caused the blue screens. Extract it on the PC.",
    ),
    optional(
        "Microsoft.Sysinternals.Autoruns",
        "Autoruns",
        Group::Diagnostics,
        "Shows everything that starts with Windows. Extract it on the PC.",
    ),
    optional(
        "Microsoft.Sysinternals.ProcessMonitor",
        "Process Monitor",
        Group::Diagnostics,
        "Records what each process does with files and the registry. Extract it on the PC.",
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
    optional(
        "lostindark.DriverStoreExplorer",
        "DriverStore Explorer",
        Group::Drivers,
        "Lists, adds and deletes the drivers that Windows keeps. Extract it on the PC.",
    ),
    optional(
        "GlennDelahoy.SnappyDriverInstallerOrigin",
        "Snappy Driver Installer Origin",
        Group::Drivers,
        "Finds missing drivers. It downloads them itself, so it needs internet. Extract it on the PC.",
    ),
    program("RARLab.WinRAR", "WinRAR", Group::Essentials),
    program("7zip.7zip", "7-Zip", Group::Essentials),
    program("Google.Chrome", "Google Chrome", Group::Essentials),
    program("Mozilla.Firefox", "Mozilla Firefox", Group::Essentials),
    program("SumatraPDF.SumatraPDF", "SumatraPDF", Group::Essentials),
    optional(
        "SumatraPDF.SumatraPDF.Portable",
        "SumatraPDF (portable, ZIP)",
        Group::Essentials,
        PORTABLE_ZIP,
    ),
    optional(
        "SumatraPDF.SumatraPDF.Portable.Extracted",
        "SumatraPDF (portable, folder)",
        Group::Essentials,
        PORTABLE_FOLDER,
    ),
    program("VideoLAN.VLC", "VLC", Group::Essentials),
    optional("VideoLAN.VLC.Portable", "VLC (portable, ZIP)", Group::Essentials, PORTABLE_ZIP),
    optional(
        "VideoLAN.VLC.Portable.Extracted",
        "VLC (portable, folder)",
        Group::Essentials,
        PORTABLE_FOLDER,
    ),
    program("Microsoft.VCRedist.2015+.x64", "Visual C++ 2015+ (x64)", Group::Essentials),
    optional(
        "Rufus.Rufus",
        "Rufus",
        Group::Essentials,
        "Creates bootable USB drives. It erases the drive that you choose.",
    ),
    optional(
        "CGSecurity.TestDisk",
        "TestDisk and PhotoRec",
        Group::Essentials,
        "Recovers partitions and deleted files. Extract it on the PC.",
    ),
    optional(
        "DMDE.DataRecovery.GUI",
        "DMDE",
        Group::Essentials,
        "Recovers data from damaged disks. The free edition has limits. Extract it on the PC.",
    ),
    optional(
        "Piriform.Recuva",
        "Recuva",
        Group::Essentials,
        "Recovers deleted files. Do not install it on the disk that you want to recover.",
    ),
    optional(
        "Eassos.DiskGenius",
        "DiskGenius",
        Group::Essentials,
        "Manages partitions and recovers data. The free edition has limits.",
    ),
    optional(
        "ChuyuTeam.DISM++",
        "Dism++",
        Group::Essentials,
        "Cleans and repairs Windows images. Extract it on the PC.",
    ),
    optional(
        "Malwarebytes.AdwCleaner",
        "AdwCleaner",
        Group::Essentials,
        "Removes adware without installing. It needs internet to update its definitions.",
    ),
    optional("voidtools.Everything", "Everything", Group::Essentials, "Finds files by name."),
    optional(
        "WinDirStat.WinDirStat",
        "WinDirStat",
        Group::Essentials,
        "Shows which files fill a disk.",
    ),
    optional("Notepad++.Notepad++", "Notepad++", Group::Essentials, "Edits text files."),
    optional(
        "AnyDesk.AnyDesk",
        "AnyDesk",
        Group::Essentials,
        "Remote control that runs without installing. Commercial use requires a license.",
    ),
];
