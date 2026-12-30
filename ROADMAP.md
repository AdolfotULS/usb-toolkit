# Roadmap

| Stage | Scope | State |
| --- | --- | --- |
| 1 | Fill and update a USB drive with programs from public catalogs | Done |
| 2 | Intel RST drivers, your own files and folders, GitHub tools | Done |
| 3 | App self-update and optional Ventoy update | Pending |

"Done" means merged with the local tests passing. The checks on real hardware are listed [below](#pending-manual-checks).

## Stage 1: done

- [x] Detect USB drives by bus, never offering the system disk.
- [x] Download and cache the winget index, and use the last one when offline.
- [x] Initial selection of diagnostic, driver and essential programs, plus a search over the whole index.
- [x] **Apply selection** and **Update all**, with progress per program and cancellation.
- [x] SHA256 verification, safe replacement, recovery after an interruption and restore of the previous version.
- [x] Portable versions and AMD Adrenalin.

## Stage 2: done

- [x] Your own files and folders.
- [x] Tools published in GitHub Releases.
- [x] Assisted import of Intel RST drivers, one program per branch.

## Stage 3: pending

### Self-update

- [ ] Show the current version and check the latest stable release in the background.
- [ ] Download and replace the executable only when the user asks, and never downgrade.
- [ ] Require HTTPS and the SHA256 that GitHub publishes, and check that the file is a 64-bit Windows executable with the version of the release.
- [ ] Leave a runnable version after an interruption at any step.
- [ ] Explain what to do when the folder is not writable, without asking for administrator rights.
- [ ] Publish the first release, v0.2.0.

### Optional Ventoy update

- [ ] Only for USB drives that already have Ventoy. The app never installs it or formats a drive.
- [ ] Detect the installed version without administrator rights, or show it as unknown.
- [ ] Verify the downloaded package before running it.
- [ ] Confirm the drive with the user and check it again just before running.
- [ ] Keep the current Secure Boot setting, show the progress and report success only when Ventoy reports it.

## Pending manual checks

- [ ] Change a local folder on the PC and press **Update all**.
- [ ] Edit that copy on the USB drive: it must show **Modified** and ask before replacing it.
- [ ] Add a GitHub tool, choose a file and install it.
- [ ] Remove the USB drive during a copy, plug it in again and press **Resume**.
- [ ] Import two RST branches, copy them and restore the previous version of one.
- [ ] Load the RST driver in the Windows installer on a computer with VMD enabled.
- [ ] Import real 17.x, 18.x and 19.x setups; only their extracted drivers were tested.

## Out of scope

A launcher for the client's PC, installing Ventoy, managing ISO files, an installer for the app, paid code signing and beta channels.
