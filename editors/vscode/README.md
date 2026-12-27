# Semalume for VS Code

Minimal Language Server client for the Semalume LSP adapter.

## Setup

1. Build the server: `cargo build --release` (produces `target/release/semalume-rs`).
2. Install the client dependencies: `npm install` in this directory.
3. Press `F5` in VS Code with this folder open, or package/install the extension.
4. Set these settings:
   - `semalume.serverPath` — path to `semalume-rs`
   - `semalume.grammarPath` — language `.parg.json`
   - `semalume.classificationPath` — language `.smls.json`
   - `semalume.languageId` — VS Code language id (default `semalume`)

The server provides semantic tokens, diagnostics, completion, references,
rename, call hierarchy, formatting, and the rest of the checked LSP surface.
