# Semalume for VS Code

Minimal Language Server client for the Semalume LSP adapter.

## Setup

1. Build the server: `cargo build --release` (produces `target/release/semalume-rs`).
2. Install the client dependencies: `npm install` in this directory.
3. Press `F5` in VS Code with this folder open, or package/install the extension.
4. Set these settings:
   - `semalume.workspaceManifestPath` — path to a `semalume.workspace` manifest (multi-language workspaces; overrides grammar/classification settings)
   - `semalume.serverPath` — path to `semalume-rs`
   - `semalume.grammarPath` — language `.parg.json`
   - `semalume.classificationPath` — language `.smls.json`
   - `semalume.languageId` — VS Code language id (default `semalume`)

With a workspace manifest the client starts `semalume-rs lsp --workspace <manifest>` and derives its document selector from the manifest's extensions/filenames. It also watches matching workspace files and forwards file events, so the server indexes unopened files and applies created/changed/deleted updates. The single-language `grammarPath`/`classificationPath` mode remains available when no manifest is set.

The server provides semantic tokens, diagnostics, completion, references,
rename, call hierarchy, formatting, and the rest of the checked LSP surface.
An optional `index_cache` path in the workspace manifest persists per-language
semantic index snapshots between sessions.
