# usb-toolkit

> [!WARNING]
> **Work in progress.** There are no published releases yet, and some features have not been tested on real hardware. Keep a copy of the data on your USB drive. See the [roadmap](ROADMAP.md).

A Windows desktop app that fills and updates maintenance USB drives. You choose a USB drive, tick programs, and the app downloads them from the vendor, checks their SHA256 and copies them without running them. The only exception is the Intel RST setup, which runs to extract its drivers if you confirm it.

It needs no server, account or administrator rights. It reads the public winget index itself to learn the latest version of each program. The interface is in English.

## Usage

1. Plug in the USB drive and choose it at the top. Only drives connected by USB are listed, external SSDs included; the system disk is never offered.
2. Tick the programs you want. With **Add program** you can search for any other one in the index; the selection is saved on the PC.
3. Press **Apply selection** to copy the missing ones and repair the modified ones.
4. Press **Update all** to update the outdated programs on the USB drive.

### Rescue and repair tools

These programs, most of them also in Hiren's BootCD PE, start unticked:

| Folder | Programs |
| --- | --- |
| Diagnostics | CrystalDiskMark, Victoria, OCCT, BlueScreenView, Autoruns, Process Monitor |
| Drivers | DriverStore Explorer, Snappy Driver Installer Origin |
| Essentials | Rufus, TestDisk and PhotoRec, DMDE, Recuva, DiskGenius, Dism++, AdwCleaner, Everything, WinDirStat, Notepad++, AnyDesk |

They run on a working Windows: the app does not make the USB drive bootable. OCCT is only for personal use, and AnyDesk requires a license for commercial use.

### Portable versions

Programs with a portable version have their own checkboxes, which start unticked. You can combine them with each other and with the installer:

- **(portable, ZIP)**: the archive as the vendor publishes it. It has to be extracted on the PC.
- **(portable, folder)**: already extracted into its own folder, for example `Tools\Diagnostics\CPU-Z portable`. It runs directly from the USB drive.

| Program | Portable |
| --- | --- |
| CPU-Z, HWiNFO, SumatraPDF, VLC | ZIP or folder |
| Display Driver Uninstaller | EXE that is extracted into a folder |
| GPU-Z, NVCleanstall | The regular file already runs without installing |

When it updates a folder, the app only changes the files that it copied. Files that you add and the program's settings (`.ini`) are kept. Restoring the previous version of a folder needs its ZIP in the PC cache: if you copied it from another PC, it cannot be restored. VLC has almost 600 files, so its folder takes longer to copy than the ZIP.

### Your own files and folders

With **File…** or **Folder…** you add a file or a folder from your PC. It is copied to `Tools\Custom\<name>` and **Update all** keeps it up to date:

- Changes are detected by content and only the changed files are copied. If you edit the original while the app is open, press **Check again**.
- If you delete a file from the original, it is deleted from the USB drive too, unless you modified it there. Files that you add to the folder on the USB drive are kept.
- If you change the copy on the USB drive, it shows as **Modified** and the app asks before replacing it.
- `.ini` files are updated like any other file.
- If the original is not available, the copy on the USB drive is kept.
- Links are not supported, nor is an original on the same USB drive. Empty folders are not copied.

The path of the original is saved only on the PC. The version shown is the date of the most recent file. Each saved version takes as much space in the PC cache as the folder. If two PCs have a tool with the same name, it is the same tool for the app: each one copies its own content.

### GitHub tools

In **Add from GitHub** type `owner/repo` or paste the repository address. The app copies its latest stable release to `Tools\Custom`:

- Only public repositories that publish Releases are supported.
- If the release has several files, choose one in its row. The app remembers the choice even if the name includes the version. If no new file matches it, it asks you to choose again instead of guessing.
- A ZIP can be copied as it is, or you can tick **Extract** to extract it into its own folder. The `.ini` files in that folder are kept on update.
- If GitHub does not publish the SHA256 of the file, it is not installed.
- GitHub allows 60 queries per hour without an account. When the limit is reached, the app uses the last known data and shows from what time you can retry.

### Intel RST drivers

They are for **Load driver** when the Windows installer does not show the disk. Intel rejects downloads from this app, so you download the file yourself:

1. In **Drivers**, press **Download 20.x**, or the branch of your PC in the table below. Intel's page opens in your browser: download `SetupRST.exe` there. Intel may ask you to accept its license.
2. Press **Import SetupRST.exe…**, which opens your Downloads folder, and choose one or several. The app only accepts Intel RST setups with a valid Intel signature, and the version of each branch is that of the extracted drivers.
3. Press **Extract drivers**. The app runs Intel's setup only to extract the drivers into a temporary folder on the PC, and Windows asks for administrator rights. Nothing is installed.
4. Tick the branches you want and press **Apply selection**.

Each branch (17, 18, 19, 20, 21…) is a separate program with its own rollback. Importing 20.4 replaces 20.2 and does not touch 19.5. What you import stays in the PC cache, so it works for other USB drives and needs no USB drive connected.

| Branch | Computers |
| --- | --- |
| 17.x | 100, 200 and 300 series chipsets |
| 18.x | 11th generation and some 10th generation computers |
| 19.x | 11th to 13th generation (19.2, only up to 12th) |
| 20.x | 12th to 15th generation |
| 21.x | Core Ultra Series 3 |

This repository does not include the drivers, because Intel's license restricts who can distribute them.

In the Windows installer choose the branch folder in `Tools\Drivers\Intel RST` and, inside it, `VMD` if the computer has VMD enabled in the BIOS, or `Non-VMD` if not.

The app cannot know whether Intel published another version. That is why these drivers show as **Last imported** and never as **Up to date**.

## Statuses

| Status | Meaning |
| --- | --- |
| Not installed | It is not on the USB drive |
| Up to date | It matches the latest version in the index |
| Last imported | It is the latest Intel RST version that you imported; there may be a newer one |
| Newer | The USB drive has a newer Intel RST than the one you imported on this PC, and it is kept |
| Outdated | There is a newer version |
| Unknown | The file is intact, but the latest version is not known; refresh the index or check that the original is available |
| Modified | The file is missing, cannot be read or changed since it was copied |
| Error | The last operation failed; below it you find why and what to do |

**Restore** brings back the previous version if it is saved on that PC. **Apply selection** does not update it again, but **Update all** does.

Unticking a program does not delete it from the USB drive.

## What it stores and where

| Place | Content |
| --- | --- |
| `<USB>\Tools\Diagnostics`, `Drivers`, `Essentials`, `Custom` | The files as the vendor delivers them |
| `<USB>\Tools\.toolkit\state.json` | Version, path and SHA256 of each program |
| `%LOCALAPPDATA%\usb-toolkit` | Index, selection, paths of your own tools and a cache with the previous versions |

The app touches nothing outside `Tools\` and no file that is not in its records. If you remove the USB drive during a copy, either the previous version or the new one stays complete, and the operation is finished or discarded when you plug it in again. If some programs were not copied or updated, reconnecting the same USB drive shows **Resume** to continue with only those; the app does not continue by itself and forgets them if you close it.

The cache keeps up to three versions per program. You can delete it with the app closed, but then you cannot go back to previous versions.

## Where the data comes from

The version and the SHA256 come from a public catalog and not from the server that delivers the file, except for GitHub tools:

| Programs | Catalog |
| --- | --- |
| Most of them, and the portable SumatraPDF and VLC | winget |
| Portable CPU-Z, HWiNFO and Display Driver Uninstaller | Scoop (Extras) |
| AMD Adrenalin | Chocolatey |
| Those you add from GitHub | GitHub Releases |
| Intel RST | None: the Intel signature is checked on the file that you download |

For GitHub tools, the file and its SHA256 come from the same place. The check detects a damaged download, but not a file published by someone who took over the account. Add only repositories that you trust.

The download address also comes from the catalog. It is usually the vendor's; HWiNFO, for example, is downloaded from `sac.sk`.

## Limits

- Some vendors block automated downloads. TechPowerUp answers this app with a 404 error, so GPU-Z is taken from the Chocolatey package and NVCleanstall from SourceForge. These are not official sources: the file is only accepted if its SHA256 is the one that winget publishes for the vendor's file. They can be late with a new version; meanwhile the one already on the USB drive is kept.
- AMD does not allow direct downloads either. The Adrenalin installer is taken from an unofficial copy on GitHub and is only accepted if its SHA256 is the one that Chocolatey publishes. Each version takes about 1.7 GB, in the PC cache too, and it is the package for Windows 11.
- CrystalDiskInfo has no portable checkbox because none of the catalogs used publishes its SHA256.
- The winget community maintains the index and the manifests, and they can lag behind. If the vendor's file already changed, the SHA256 does not match and it is not installed.
- The 64-bit installer in English is chosen; if there is none, the neutral one. Another language is only used when the vendor offers neither. A program already copied in another language changes to English when its next version comes out.
- FAT32 does not support files larger than 4 GB. Use exFAT or NTFS if you need them.
- During an update the USB drive needs room for both the new and the old version.
- The license of each program is the responsibility of whoever uses it. HWiNFO requires a Pro license for commercial use.
- Ventoy is optional: the app works with any USB drive and never installs it or formats the drive.

## Building

It needs 64-bit Windows 10 or 11 and stable Rust with the MSVC toolchain.

```powershell
cargo build --release
```

The executable is at `target\release\usb-toolkit.exe`.

## Tests

There is no continuous integration; the pipeline runs locally before each PR:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

The network tests validate the catalogs of all the initial programs, a GitHub release and the alternative sources, except the full AMD download:

```powershell
cargo test --test network -- --ignored
```

The test with real Intel installers uses the `SetupRST.exe` files in the folder that you give, and Windows asks for administrator rights for each one:

```powershell
$env:RST_SETUPS = 'C:\path\to\installers'
cargo test --test rst extracts_the_real_setups -- --ignored
```

The one for already extracted drivers only reads the given folder, with one subfolder per version:

```powershell
$env:RST_DRIVERS = 'C:\path\to\drivers'
cargo test --test rst reads_the_real_drivers -- --ignored
```

## Roadmap

See [ROADMAP.md](ROADMAP.md) for what is done and what is left.

## License

The usb-toolkit code is published under the [MIT license](LICENSE). The programs that it downloads keep their vendor's license.
