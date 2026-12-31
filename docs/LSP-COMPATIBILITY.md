# LSP, SCIP, and LSIF compatibility

## LSP protocol gating

`semalume-rs lsp` speaks LSP 3.18 by default. LSP 3.19 draft extensions are
capability-gated behind client opt-in (`capabilities.experimental.semalume.lsp319`
or `initializationOptions.lspVersion` starting with `3.19`):

| Surface | 3.18 default | 3.19 opt-in |
| --- | --- | --- |
| Semantic tokens full / delta / range | yes | yes |
| `semanticTokensLanguageMetadata` | no | yes |
| `semalume/experimental/augmentedSemanticTokens` | gated off | yes |
| `multiRangeFormatting` | no | yes |
| `inlineCompletion` | yes | yes |
| `foldingRangeRefresh` | no | yes |
| `completionApplyKind` | no | yes |
| `streamingSemanticTokens` metadata (custom `semalume/stream` request works in both) | no | yes |

Conformance is exercised by `tests/protocol_conformance.rs`,
`tests/streaming_protocols.rs`, `grammars/tools/lsp_conformance.rb`, and the
engine unit tests in `src/lsp.rs`.

## SMLS role/modifier -> LSP legend bridge

The LSP server advertises the portable 16-type / 11-modifier legend
(`semtokens::TOKEN_TYPES`, `semtokens::TOKEN_MODIFIERS`). `src/lsp_bridge.rs`
exposes the deterministic mapping used by full, delta, and range semantic
tokens as data:

- `map_role(role, modifiers)` returns `LegendMapping { role, token_type,
  token_type_index, modifiers, modifier_mask, fallback, lsp_type }`. The
  mapping matches `semtokens::token_type_index` / `modifier_mask` exactly.
- `map_role_with_vocabulary(vocabulary, role, modifiers)` keeps heuristic
  parity for known roles and, when the heuristic would fall back to `text`,
  resolves the role's declared `lsp_type` (walking the vocabulary role chain).
  The declared LSP standard token type is reported as optional client metadata.
- `legend_metadata(vocabulary)` publishes `semalume.lsp-legend-bridge` JSON:
  advertised legend, LSP 3.18/3.19 standard token type/modifier lists, and one
  mapping per vocabulary role.
- Unknown roles fall back to `text` with `fallback: true`; unknown modifiers
  do not set a bit in `modifier_mask` and are reported by
  `unmapped_modifiers()`.

## SCIP and LSIF exports

`SemanticIndex::export_scip()` emits the `semalume.scip` schema (`1.0.0`):
metadata (`tool`, `version`, `schema_version`, `position_encoding`,
`languages`, `documents`, `symbols`), documents with occurrences
(`symbol`, `range`, `role` = `definition`|`reference`, `enclosing_range`,
`syntax_kind`, `scope_depth`), and symbols (`symbol`, `name`, `kind`,
`language`, `definitions`, `references`). `SemanticIndex::export_lsif()` emits
the `semalume.lsif` producer graph (`lsif_version` `0.4.0`) with project,
document, range, resultSet, definitionResult, and referenceResult vertices and
contains/next/definition/references/item edges. Contract fixtures live in
`tests/fixtures/scip-contract.json` and `tests/fixtures/lsif-contract.json`
and are checked by `tests/export_contracts.rs`.

Known limitations: SCIP symbol IDs are name/scope-depth based (not a full SCIP
protobuf PackageManager scheme), and LSIF hover/moniker vertices are not
emitted; both exports use the workspace index's UTF-16 position encoding and
cover only languages tokenized with loaded artifacts.
