# semalume-rs
Semalume Rust engine — PARG-backed grammars, compiled semantics packages, semantic token
streams, lossless CST/incremental model, formatting, presentation backends, LSP/SMP adapters, and
native bindings for Ruby/Python/TypeScript. Compiled packages are build outputs (`semalume build`).

## Library

- `artifact` — compiled packages (`*.parg.json` grammar, `*.smls.json` semantics,
  `*.smlt.json` theme, `*.smlf.json` formatting; kinds `semalume.semantics` / `semalume.theme` /
  `semalume.formatting`), checksum/pairing verification, theme resolution (full text style
  property set, named styles, derived themes compiled from `extends`).
- `cache` / `bundle` — shared data cache and bundle resolution (`semalume.bundle`,
  `semalume.collection`, `semalume.lock`): local-only (never network), verifies blob byte sha256
  and canonical artifact checksums, evaluates semver constraints (`*`, exact, `>= <= > < = !=`,
  `^`, `~`), validates `runtime_compat` / `schema_version` / `vocabulary_version`, and reports
  actionable missing-artifact errors suggesting `semalume data install <id>`. Language entries
  may carry an optional `compiled` file role (`semalume.compiled-plan`); its blob digest,
  canonical plan checksum, language membership, and artifact provenance are verified and the
  resolved path is exposed to the compiled backend. Legacy entries without the role remain valid.
- `tokenize` — total-coverage semantic token streams over PARG parse trees, embedded-language
  delegation (`.smls` `embed ... with grammar ...`), recovery gap policy, line/column service.
  `TokenizeBackend::Auto` uses the default `compiled` feature's generic compiled-plan runtime
  (from `semalume-codegen`): registered plans loaded from verified cache/bundle data take
  precedence, `<id>.compiled.json` siblings next to `--classification`/workspace artifacts are
  auto-discovered (an explicit `--compiled-plan PATH` overrides), embedded plans cover `json`,
  `markdown`, `adoc`, `ruby`, `python`, `html`, `css`, and `javascript`, and unsupported
  constructs or parse recovery fall back to the interpreter.
  `TokenizeBackend::Interpreter` and `TokenizeBackend::Compiled` are explicit for testing and
  benchmarking. Receipts: `benchmarks/receipts/2026-12-28-compiled-plan.md`
  and `benchmarks/receipts/2026-12-29-compiled-plan-specialization.md`.
- `fastparse` — direct parsanol portable-parse path + in-arena AST walk (avoids quadratic shape
  JSON materialization); byte-identical to the shape path (verified on all corpora).
- `cst` — lossless concrete syntax tree (grammar node kinds/paths, roles/modifiers, trivia,
  recovery, stable content-addressed ids).
- `incremental` — `IncrementalEngine`: versioned documents, UTF-8-validated edits, Salsa-style
  revision invalidation over a content-addressed memo table, conservative windowed incremental
  tokenization with full-fallback reporting, retained lossless-CST window splicing with stable
  node-id reuse (`cst::splice`), memoized diagnostics, semantic-token full/range/delta.
  `examples/incremental_bench.rs` measures full vs incremental edit/CST/diagnostics/delta
  latency with a tree-sitter-json baseline (receipt: `grammars/receipts/incremental-benchmark.json`).
- `streaming_bench` — streaming latency benchmark (`examples/streaming_bench.rs`,
  `benchmarks/receipts/streaming-benchmark.json`) comparing incremental chunk
  replay against from-scratch prefix tokenization with a blocking CI `--check`
  ratio threshold (<= 1.25).
- `streaming` — chunk-oriented streaming semantic-token sessions
  (`StreamingTokenizer`): `append`, `replace`, and editor-style `replace_range`
  updates reuse the windowed incremental engine and are token-identical to
  full tokenization after every chunk; cooperative cancellation (`cancel`,
  `append_with_cancel`), resumable serializable checkpoints
  (`StreamerCheckpoint`, `checkpoint`, `resume`/`resume_json`), recovery for
  incomplete strings/comments/fences, and UTF-8/UTF-16/UTF-32 semantic-token
  encoding. Exposed through CLI `stream --input FILE [--chunk-size N]`, MCP
  `stream` tool (`chunks`), SMP `smp/stream`, and LSP `semalume/stream`
  (capability under `experimental.semalume.streamingSemanticTokens`); example:
  `examples/streaming_fences.rs` for LLM fences and editor edits, and
  `examples/stream_bench.rs` for the streaming chunk benchmark used by
  `grammars/tools/benchmark_competitive.rb` (stateful `append` vs
  restart-per-chunk latency, TTFT and token parity).
- `semantic_lint` — declarative semantic-lint profiles (`*.smll.json`, kind
  `semalume.semantic-lint`): data-driven rules over CST capture/path selectors with generic
  analysis kinds (`duplicate-declaration`, `unresolved-reference`, `cycle`, `label-pattern`,
  `duplicate-label`, `extended-type`, `relation-reference`). `IncrementalEngine::diagnostics`
  merges stream and semantic diagnostics; LSP/SMP adapters serialize them with no per-language
  logic.
- `semtokens` / `position` — semantic-token legends, line-split relative encoding, minimal delta
  edits, UTF-8/UTF-16/UTF-32 position conversion (astral, combining, CRLF, EOF tested).
- `format` — typed layout IR (Wadler/Prettier-style `Doc` algebra + renderer) and declarative
  `semalume.formatting` full/range/on-type formatters (idempotent, token-preserving,
  trivial-preserving, malformed-safe).
- `present` — medium-neutral `semalume.presentation` expression + HTML/CSS, ANSI, LaTeX, PDF
  (deterministic PDF 1.4, Courier family, decorations, pagination), DOCX (OOXML WordprocessingML
  and stored-ZIP `.docx`), editor semantic-token descriptor.
- `semantic_index` — scope-aware workspace semantic index over `uri -> (language, text)`
  documents tokenized with the shared `Lexicon`: lexical scopes from delimiter pairs (default
  `{}`, declarative `SemanticOverlay` JSON for scope pairs, extra definition/reference/import/
  export role prefixes, role-prefix symbol-kind overrides, and lossless-CST selector rules
  with `capture`/`path`/`kind`/`role`/`exclude_paths`), innermost-visible definition resolution
  (shadowing, sibling-scope isolation, cross-document fallback), cross-document symbol identity
  for same-name/same-depth definitions, scope-aware `definition`/`references`/`rename`/
  `rename_edits`, workspace `symbols`, SCIP-style JSON export (distinct ids for shadowed
  symbols) and LSIF 0.4 producer graph export (`export_lsif`; CLI `index --format scip|lsif`).
- `semantic_overlay` — sealed semantic-overlay artifacts (`*.smlo.json`, kind
  `semalume.semantic-overlay`, schema `1.0.0`) carrying a `SemanticOverlay` paired with
  `grammar_checksum` and `semantics_checksum`. `Lexicon::load_semantic_overlay` /
  `load_semantic_overlay_from_json` verify the envelope checksum and artifact pairing;
  `<id>.smlo.json` siblings next to the classification artifact are auto-discovered by
  `Lexicon::load_language_with_embedded`, and `SemanticIndex::new` inherits every overlay
  attached to the lexicon (LSP/SMP/MCP/index). Initial priority-language overlays live in
  `examples/overlays/{json,javascript,python,ruby}.smlo.json`; `--overlay O` (CLI) and the
  workspace manifest `overlay` field attach an overlay explicitly, and `validate --overlay O`
  checks the artifact.
- `lsp_bridge` — deterministic SMLS-role/modifier -> LSP semantic-token legend
  bridge (`LegendMapping`, `map_role`, `map_role_with_vocabulary`,
  `legend_metadata`, `unmapped_modifiers`): maps every SML/6 role to the
  advertised legend with documented `text` fallbacks, resolves custom roles
  through vocabulary `lsp_type` metadata, and publishes the LSP 3.18/3.19
  standard type/modifier lists. SCIP/LSIF export contracts live in
  `tests/fixtures/{scip,lsif}-contract.json`; compatibility matrix in
  `docs/LSP-COMPATIBILITY.md`.
- `memory` — explicit runtime memory ceilings
  (`CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES` 20 MiB, per-language in-process and
  WASM linear-memory 32 MiB, artifact bundle 48 MiB), opt-in
  `CountingAllocator` allocation statistics (`memory-stats` cargo feature,
  `SEMALUME_MEMORY_STATS=1`, `memory::snapshot`), `check_cli_json_budget`, and
  the CI gate `scripts/check_memory_budget.sh` (receipt
  `benchmarks/receipts/memory-budget.json`; measured 12.38 MiB peak RSS for
  the ~57.6 KB JSON CLI workload on 0.1.42).
- `agent integrations` — MCP/LSP/SMP recipes for Claude Code, Cursor, VS Code,
  and other harnesses plus token-budget context recipes in
  `docs/agent-integrations.md`, example configs in `examples/agent-configs/`,
  and the reproducible `semalume.agent-benchmark` harness
  (`examples/agent_bench.rs`, `scripts/reproduce_agent_bench.sh`).
- `lsp` — LSP 3.18 stdio adapter (capability negotiation, incremental sync, push/pull diagnostics,
  semantic tokens full/delta/range, hover/completion/definition/declaration/references/rename/
  highlight/symbols/folding/selection/inlay hints/code actions/links/lenses,
  model-aware inline completion with `selectedCompletionInfo`, folding-range refresh,
  completion `itemDefaults`/`applyKind`/`snippetSupport` pair snippets, `SnippetTextEdit`
  workspace edits (`refactor.rewrite.semalume` wrap actions), code action kind
  documentation, `workspace/textDocumentContent`, cross-document workspace-index
  definition/references/rename/symbols, formatting/range/ranges/on-type, cancellation,
  UTF-8/16/32, capability-gated LSP 3.19).
- `mcp` — Model Context Protocol stdio NDJSON server: `initialize`, `ping`, `tools/list`, and
  `tools/call` for `tokenize`, `semantic_tokens`, `diagnostics`, `format`, `cst`, `stream`, `hover`,
  `symbols`, `context` (byte-exact budgeted context windows with CST node paths), and `diff`
  (minimal changed span plus semantic-token delta edits).
- `smp` — Semalume Model Protocol: native stdio NDJSON JSON-RPC surface (model graph queries,
  documents, CST queries, semantic tokens, diagnostics, hover/symbols, workspace semantic-index
  queries `smp/workspaceSymbols`/`smp/definition`/`smp/references`/`smp/rename`, format, diff, subscribe
  push streams, transactional batch, cancellation, invalidation).
- `tailor` — deterministically extract a Semalume tokenizer grammar from a deep PARG grammar
  and its `.smls` appearance bindings: parse the deep grammar, validate every rule/path/embed
  selector against its captures, preserve the selected captures and structural capture
  ancestors verbatim, inline unselected capture wrappers, and emit the projected grammar
  plus `semalume.lite-extraction-report`. The `.smls` bindings are an input; no corpus
  alignment, heuristics or generated capture names are used.
- `validate` — validation parity with semalume-ruby's `ArtifactValidator` and
  `LanguageValidator`: compiled semantics artifact checks (kind/schema/checksum, vocabulary
  version, binding roles/modifiers, paired grammar checksum/source_hash/entry, selector
  resolution against grammar captures, embeds, delegate declarations, source hash) and
  language directory checks (manifest contract/provenance, DSL source references + hashes,
  `grammar_source` pin, build-tree compiled packages, semantic-lint package, corpus
  invariants). Diagnostics carry the same severity/code/file/message as the Ruby validator.

## CLI (`semalume-rs`)

```
tokenize  --grammar G --classification C [--entry E] --input FILE
semantic-stream --grammar G --classification C [--entry E] --input FILE
render-html --grammar G --classification C --theme T --input FILE
css       --theme T --vocabulary V [--profile P]
ansi      --grammar G --classification C --theme T --vocabulary V --input FILE [--mode M] [--profile P]
present   --grammar G --classification C --theme T --vocabulary V --input FILE [--profile P]
latex | pdf | docx ... [--profile P]
editor-tokens --grammar G --classification C --input FILE [--encoding utf-16]
format    --grammar G --classification C --input FILE [--model FILE] [--range A:B] [--on-type CH --offset N]
incremental --grammar G --classification C --input FILE --edits FILE
stream    --grammar G --classification C --input FILE [--entry E] [--chunk-size N]
index     --grammar G --classification C [--language L] (--file URI=FILE ... | --input FILE ... | --dir DIR) [--output FILE]
lint      --grammar G --classification C --lint L [--entry E] --input FILE
lsp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--vocabulary V] [--model FILE] [--index-cache FILE]
        | --workspace FILE [--vocabulary V] [--model FILE]
mcp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--model FILE]
smp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--vocabulary V] [--theme T] [--profile P] [--model FILE]
tailor    --language ID --deep-grammar FILE --smls FILE [--out-dir DIR] [--grammar-name NAME]
validate  --language-dir DIR --vocabulary V [--build-dir D]
        | --classification C --grammar G [--vocabulary V] [--theme T] [--lint L]
```

Commands that take `--grammar G --classification C` also accept
`--bundle <semalume.bundle.json> --language <id>` or
`--cache <cache-dir> --language <id>` (with optional `--collection <file> [--lockfile <file>]`)
to resolve and verify artifacts from a shared bundle/cache instead of explicit paths. Existing
`--grammar`/`--classification` invocations are unchanged.

`lsp --workspace FILE` serves multiple languages from one JSON manifest
(`kind: semalume.workspace`): each entry names `id`, `grammar`,
`classification`, optional `entry`, `lint`, `overlay`, `extensions`, and `filenames`.
Requests are routed by document URI/language across per-language engines, with
workspace symbol aggregation and optional per-language semantic-index cache
snapshots via the manifest's `index_cache` path. The workspace server scans
configured `workspaceFolders`/`rootUri` roots for matching files, indexes
unopened files into those snapshots, and applies `workspace/didChangeWatchedFiles`
and `workspace/didChangeWorkspaceFolders` updates. `--index-cache FILE` enables
the same persistence for the single-language mode.

`--lint L` loads a compiled `semalume.semantic-lint` profile (`*.smll.json`) and wires its rule
diagnostics into `lint`, LSP push/pull diagnostics, and SMP `smp/diagnostics`/`smp/open` responses.
`--overlay O` loads a sealed `semalume.semantic-overlay` artifact (`*.smlo.json`) paired with the
loaded grammar/semantics checksums and attaches it to `Lexicon`, `SemanticIndex`, LSP/SMP/MCP.

Embedded languages declared in a compiled semantics package are auto-loaded from sibling language
directories next to `--classification` (the compiled `*.smls.json` semantics package).

DSL sources are authored in `*.parg` (grammar), `*.smls` (`semalume_semantics`), `*.slt`
(`semalume_theme`, including derived flavor themes with `extends "<base>"`), `*.smlf`
(`semalume_formatting`), and `*.smll` (`semalume_semantic_lint`, compiled by
`grammars/tools/compile_semantic_lint.rb`). `semalume-ruby`'s `semalume build` compiles the
language/theme/formatting sources into
`build/artifacts/languages/<id>/{<id>.parg.json,<id>.smls.json,<id>.package.json}`,
`build/artifacts/themes/<id>.smlt.json`, and `build/artifacts/formatting/<id>.smlf.json`.

## Semantic stream

`semstream` implements the presentation-neutral `semalume.semantic-stream` model
(SML 6): token spans with source identity (UTF-8 byte length + SHA-256) and
provenance pins (grammar/semantics checksums and source hashes, vocabulary
version, engine identity), plus a canonical-JSON `id` digest. The
`semalume-rs semantic-stream` CLI prints the canonical JSON serialization.

## Semantic index and SCIP-style export

`SemanticIndex` indexes `uri -> (language, text)` documents with the shared
`Lexicon` (`rebuild`, `update_document`, `remove_document`, `stats`,
`document_symbols`, `workspace_symbols`, `definition`, `references`, `rename`,
`export_scip`). Definitions come from declaration-like token roles/modifiers and
from `keyword.declaration` (or declaration keyword) tokens paired with the
following identifier; occurrences are identifier-like tokens grouped by
normalized name. Lookups are scope-insensitive with document-local
definitions/references preferred first. Ranges are 0-based line/character under
UTF-16; quoted labels (e.g. JSON keys) are normalized by stripping quotes and
their ranges cover the identifier itself so renames keep the quotes.

Updates are incremental: `update_document` re-tokenizes only the changed
document into reusable occurrence slots and `remove_document` frees a
document's slots, and both re-resolve only the names that document touched
(resolution is name-local). `stats()` reports `tokenized_documents`,
`incremental_updates`, `resolution_passes`, and slot counts so callers can
verify that no full rebuild happened. Incremental state is observably
identical to a `rebuild` over the same documents: definition, reference,
rename, and SCIP/LSIF exports are ordered by document/range, and symbol IDs
are disambiguated by content order rather than internal slot allocation.

`export_scip()` and `semalume-rs index` emit our SCIP-inspired JSON schema:

```
{
  "kind": "semalume.scip",
  "schema_version": "1.0.0",
  "metadata": { "tool", "version", "position_encoding", "languages", "documents", "symbols" },
  "documents": [
    { "uri", "language",
      "occurrences": [
        { "symbol": "semalume:<normalized-name>", "range", "role": "definition" | "reference",
          "enclosing_range", "syntax_kind": "<token role>" }
      ] }
  ],
  "symbols": [
    { "symbol", "name", "kind", "language", "definitions": [{"uri", "range"}], "references" }
  ]
}
```

`enclosing_range` is the smallest definition range enclosing the occurrence,
else the definition's own range, else the whole document range for free
references. Symbol IDs are name-based; distinct symbol roots that share a
normalized name (for example shadowed definitions) are disambiguated as
`semalume:<name>#N` in document/range order, and the symbol table aggregates
definitions and reference counts per symbol identity.

## Release verification and reproducible builds

Every GitHub release publishes the precompiled archives, `SHA256SUMS`, and an
SPDX SBOM when the dependency graph is available. Each release asset is
attested with a GitHub artifact attestation (Sigstore bundle, SLSA build
provenance predicate `https://slsa.dev/provenance/v1`) by the release workflow;
the packaged `.crate` is attested by `publish.yml` before it is pushed to
crates.io. Verify a download before installing:

```sh
sha256sum -c SHA256SUMS --ignore-missing
gh attestation verify semalume-<version>-x86_64-unknown-linux-gnu.tar.gz --repo semalume/semalume-rs
gh attestation verify SHA256SUMS --repo semalume/semalume-rs
gh attestation verify semalume-<version>.crate --repo semalume/semalume-rs
```

Release builds are reproducible on the pinned toolchain: Rust 1.100.1,
`--locked`, `SOURCE_DATE_EPOCH=0`, `CARGO_INCREMENTAL=0`, absolute
workspace/registry paths remapped with `--remap-path-prefix`, and archives
written by `scripts/package_release.py` with sorted entries, fixed mtimes,
uid/gid 0 and normalized metadata (both `tar.gz` and `zip`). The release
workflow's `reproduce` job rebuilds the `x86_64-unknown-linux-gnu` and
`x86_64-apple-darwin` archives in fresh jobs and fails the release unless the
rebuilt archive is byte-identical. Rebuild locally from the release tag:

```sh
git checkout v<version>
rustup toolchain install 1.100.1 --profile minimal --target x86_64-unknown-linux-gnu
export SOURCE_DATE_EPOCH=0 CARGO_INCREMENTAL=0
export RUSTFLAGS="--remap-path-prefix=$PWD=/src --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=${RUNNER_TEMP:-/tmp}=/tmp"
cargo build --release --locked --target x86_64-unknown-linux-gnu
python3 scripts/package_release.py \
  --name "semalume-<version>-x86_64-unknown-linux-gnu" \
  --binary target/x86_64-unknown-linux-gnu/release/semalume-rs \
  --readme README.md --archive tar.gz \
  --out "semalume-<version>-x86_64-unknown-linux-gnu.tar.gz" --source-date-epoch 0
sha256sum "semalume-<version>-x86_64-unknown-linux-gnu.tar.gz"
```

Bit-for-bit reproduction is verified on the pinned GitHub-hosted runner images
and toolchain; a different distribution or glibc version may produce a
different binary. See `semalume/.github/PROVENANCE.md` for the organization
policy, the release provenance gate, and the documented SLSA limitations.

## Tests and receipts

```sh
cargo test --offline            # unit + platform integration tests
cargo build --release
ruby ../grammars/tools/lsp_conformance.rb   # LSP 3.18/3.19 conformance (72 checks)
ruby ../grammars/tools/smp_conformance.rb   # SMP conformance (39 checks)
```

Benchmark and conformance receipts live in `../grammars/receipts/`.
