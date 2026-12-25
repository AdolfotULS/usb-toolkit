# usb-toolkit

Windows desktop app (Rust + egui) that fills and updates maintenance USB drives. Single crate.

## Conventions

- Code, identifiers, files, branches and commits in English. UI, README, issues and PRs in Spanish.
- Every visible error says what happened and what the user can do.
- Network and disk work never runs on the UI thread.
- The winget index, the manifests and `state.json` are untrusted: validate names and paths, HTTPS only.
- Never touch anything outside `<USB>\Tools\` nor files missing from `state.json`.
- Tests use temporary folders and a local HTTP server, never a real USB drive.

## Before each PR

There is no CI and GitHub Actions must not be used. Run locally:

```text
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```
