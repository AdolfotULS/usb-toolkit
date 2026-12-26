# usb-toolkit

Windows desktop app (Rust + egui) that fills and updates maintenance USB drives. Single crate; the logic is tested without windows.

## Structure

- `http`, `index`, `manifest`, `version`: read the winget index and choose an installer.
- `feeds`: programs that winget does not describe (portable versions and AMD), read from Scoop and Chocolatey.
- `drives`: finds USB volumes by bus. All Win32 calls live here.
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
- Chocolatey scripts are only read as text, never run.

## Conventions

- Code, identifiers, files, branches, commits and the UI (errors included) in English. README, issues and PRs in Spanish.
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
