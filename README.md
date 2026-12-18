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
  actionable missing-artifact errors suggesting `semalume data install <id>`.
- `tokenize` — total-coverage semantic token streams over PARG parse trees, embedded-language
  delegation (`.smls` `embed ... with grammar ...`), recovery gap policy, line/column service.
- `fastparse` — direct parsanol portable-parse path + in-arena AST walk (avoids quadratic shape
  JSON materialization); byte-identical to the shape path (verified on all corpora).
- `cst` — lossless concrete syntax tree (grammar node kinds/paths, roles/modifiers, trivia,
  recovery, stable content-addressed ids).
- `incremental` — `IncrementalEngine`: versioned documents, UTF-8-validated edits, Salsa-style
  revision invalidation over a content-addressed memo table, conservative windowed incremental
  tokenization with full-fallback reporting, semantic-token full/range/delta.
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
- `lsp` — LSP 3.18 stdio adapter (capability negotiation, incremental sync, push/pull diagnostics,
  semantic tokens full/delta/range, hover/completion/definition/declaration/references/rename/
  highlight/symbols/folding/selection/inlay hints/code actions/links/lenses,
  inline completion, folding-range refresh, completion `itemDefaults`/`applyKind`,
  formatting/range/ranges/on-type, cancellation, UTF-8/16/32, capability-gated LSP 3.19).
- `mcp` — Model Context Protocol stdio NDJSON server: `initialize`, `ping`, `tools/list`, and
  `tools/call` for `tokenize`, `semantic_tokens`, `diagnostics`, `format`, `cst`, and `hover`.
- `smp` — Semalume Model Protocol: native stdio NDJSON JSON-RPC surface (model graph queries,
  documents, CST queries, semantic tokens, diagnostics, hover/symbols, format, diff, subscribe
  push streams, transactional batch, cancellation, invalidation).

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
lint      --grammar G --classification C --lint L [--entry E] --input FILE
lsp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--vocabulary V] [--model FILE]
mcp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--model FILE]
smp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--vocabulary V] [--theme T] [--profile P] [--model FILE]
validate  --classification C --grammar G [--theme T] [--lint L]
```

Commands that take `--grammar G --classification C` also accept
`--bundle <semalume.bundle.json> --language <id>` or
`--cache <cache-dir> --language <id>` (with optional `--collection <file> [--lockfile <file>]`)
to resolve and verify artifacts from a shared bundle/cache instead of explicit paths. Existing
`--grammar`/`--classification` invocations are unchanged.

`--lint L` loads a compiled `semalume.semantic-lint` profile (`*.smll.json`) and wires its rule
diagnostics into `lint`, LSP push/pull diagnostics, and SMP `smp/diagnostics`/`smp/open` responses.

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

## Tests and receipts

```sh
cargo test --offline            # unit + platform integration tests
cargo build --release
ruby ../grammars/tools/lsp_conformance.rb   # LSP 3.18/3.19 conformance (72 checks)
ruby ../grammars/tools/smp_conformance.rb   # SMP conformance (39 checks)
```

Benchmark and conformance receipts live in `../grammars/receipts/`.
