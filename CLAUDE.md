# usb-toolkit

Windows desktop app (Rust + egui) that fills and updates maintenance USB drives. Single crate; the logic is tested without windows.

## Structure

- `http`, `index`, `manifest`, `version`: read the winget index and choose an installer.
- `feeds`: programs that winget does not describe (portable versions and AMD), read from Scoop and Chocolatey.
- `local`: the user's own files and folders, packed into the cache and copied like any other folder.
- `github`: the latest stable release of a public repository and which of its files the user chose.
- `rst`: Intel RST drivers from the setup files that the user downloads. `signature`: who signed a file and its version. `elevated`: runs a program as administrator.
- `drives`: finds USB volumes by bus. Win32 calls live here and in `clock`, `signature` and `elevated`.
- `state`: `state.json`, validated paths and durable writes. `files`: copies and uncached hashes. `cache`: installers kept on the PC.
- `engine`: installs, rolls back and recovers. `session`: background jobs and what the window shows. `app`: only draws.

## Decisions

- Replacing a program: partial copy, uncached check, `pending.json`, rename, `state.json`, delete the old file. `finish_interrupted` completes or discards it; a temporary failure never discards the partial copy, because it can be the only complete one.
- A locked or unreadable file is an error, not a damaged file. See `files::usable_hash`.
- The state is read again after each download: another USB can have taken the letter.
- `inspect` can write (it recovers), so `Session` runs one USB job at a time.
- After an interruption the app offers “Resume” but never continues by itself. An interrupted restore is not resumed, because resuming would install the latest version.
- “Apply selection” does not update outdated programs, so it does not undo a rollback.
- The HTTP client identifies itself as `usb-toolkit`. Do not imitate other clients to avoid a vendor's block.
- `mirrors` lists other sources for files a vendor does not deliver. The vendor is tried first and the SHA256 always comes from the package catalog (winget, Scoop or Chocolatey), never from the mirror.
- A portable version is a separate program with its own ID, so it has its own state, cache and rollback, and can be next to the installer. The ZIP and the extracted folder are separate programs too.
- `folders`: an extracted program is moved, checked and deleted file by file, using the list in `state.json`, so other files in its folder stay. `pending.json` keeps the list too, and an interrupted move is completed or taken back. `.ini` files are created once and then belong to the user.
- `Layout` in `state.json` says how a file ends up on the USB. `Mirror` treats every file the same, `.ini` included; `Folder` keeps the user's `.ini`. The extracted programs of stage 1 have no layout and are recognized by `feeds::archive_of`.
- Programs without a catalog have an ID that starts with `usb-toolkit.`, which the winget index can never provide. They use format 3 of `state.json`; the other formats still work and are still written when nothing needs the newer one.
- Every folder on the PC becomes one ZIP file whose SHA256 only depends on names and content. So the cache, the copy, the rollback and the recovery are the same as for a download.
- A change on the USB in a local tool is work of the user. The engine refuses to overwrite it without `replaces_changes`, and an interrupted copy is discarded if the USB was edited meanwhile.
- A registered file that has to become a folder, or the opposite, is deleted before the moves, only while its content is the copied one. `Obstructed` protects everything else. The cut is safe because `pending.json` and the partial copy are already complete.
- The path of a local tool is saved only in `selection.json` on the PC, never on the USB.
- In `github` the SHA256 and the file both come from GitHub. It protects against a damaged download, not against a compromised account. Without a `digest` nothing is installed.
- GitHub allows 60 queries per hour: one per tool, kept in `github.json`. A recent answer is used again except on “Refresh index”, installing never asks again, and after the limit nothing is asked until the time that GitHub gives.
- The chosen file is remembered as a name with a mark in place of the version. When no file matches exactly, the user chooses again: a guess could install the file of another platform, and `win10` is never taken for version 1.0.
- Release tags have no common format, so the status compares the SHA256 and the layout, not the version.
- Intel answers 403 to this app, so the user downloads `SetupRST.exe` in the browser, from the page of each branch in `rst::BRANCHES`. No unofficial copies are used, and the setups are never added to this repository or its releases: the license of Intel restricts distribution.
- `SetupRST.exe -extractdrivers` is the only program that this app runs, because no way to extract it without running it is known. It needs a valid signature of Intel Corporation, the product or original file name of the RST setup, and the confirmation of the user. A copy alone in a new folder is checked and stays open without write sharing until it ends, so it cannot be replaced in between. The app itself never needs administrator.
- A revoked certificate is rejected. When the revocation cannot be checked, for example without internet, the signature is accepted as Windows does.
- An import only needs the PC. Every storage `.inf` for 64 bits has to have its `.cat` and all its `SourceDisksFiles`; one incomplete driver rejects the whole import. Drivers for other devices are left out. A setup that ends with an error code is rejected too, because what it wrote can look complete.
- Every RST branch is a program (`usb-toolkit.rst.<major>`) in `Drivers/Intel RST/<major>`, the only path with two levels. Its status is `Imported`, never `UpToDate`, because the app cannot know what Intel published. An import never replaces a newer version on the USB, even a damaged one, and the last import of each branch is never pruned from the cache, because it cannot be downloaded again.
- The version of a branch is always the newest `DriverVer` that was extracted. The setup has its own: the file version of 20.4.0.1009.1 is 20.0.0.21, lower than older drivers.
- Chocolatey scripts are only read as text, never run.

## Conventions

- Code, identifiers, files, branches, commits, the UI (errors included), README, issues and PRs in English.
- Every visible error says what happened and what the user can do.
- Network and disk work never runs on the UI thread.
- The index, the manifests and the JSON files on the USB are untrusted: validate names and paths, HTTPS only.
- Never touch anything outside `<USB>\Tools\` nor files missing from `state.json`.
- Tests use temporary folders and a local HTTP server, never a real USB drive.

## Before each PR

There is no CI and GitHub Actions must not be used. Run locally:

```text
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
cargo test --test network -- --ignored
```
