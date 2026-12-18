# Load-budget receipt — 2026-12-18

Issue: semalume/semalume-rs#24 — shared Semalume data cache/bundles and artifact
load-budget benchmarks.

## Environment

- Host: Apple M1 Max (arm64), macOS 14.1.1 (Darwin 23.1.0), 10 logical cores
- Rust toolchain: rustc 1.98.0 (88d9e12ae 2026-08-18), cargo 1.98.0 (Homebrew)
- Engine: semalume-rs 0.1.4 (target `macos-aarch64`)
- Build profile: release (`cargo build --offline --release --example load_budget`)
- Benchmark source: `examples/load_budget.rs`
- Artifacts dir: `/Users/mulgogi/src/semalume/build/artifacts`
  - `json` artifacts built 2026-12-17 11:56
  - `express` artifacts built 2026-12-18 17:01
- Iterations: 9 per metric; values are wall-clock ms on a single-threaded
  CPU-bound path (median and min reported).
- Command:
  `target/release/examples/load_budget /Users/mulgogi/src/semalume/build/artifacts 9 json express`
- Host note: the machine was under heavy concurrent build load (load average
  ~480 from parallel work on the shared host), so individual wall-clock samples
  are noisy; `min` is the cleanest signal and `median` is reported as requested.

## Artifact sizes (bytes)

| language | package | grammar | semantics | total | grammar `lint` section (compact JSON) |
|---|---:|---:|---:|---:|---:|
| json    | 1,809 | 12,188 | 2,495 | 16,492 | 120 |
| express | 2,223 | 192,422 | 22,539 | 217,184 | 1,530 |

Note: `express.parg.json` currently carries the compile-time `lint` section
(1,530 bytes compact JSON; 17 order-dependency warnings + validated metadata)
inside the grammar artifact. A parallel lane moves the lint section to a
sidecar; this receipt is measured against the current artifact.

## Results (ms)

Metrics:

- `json_parse`: plain `serde_json::Value` parse of both artifact files
  (grammar + semantics).
- `classification_load`: `ClassificationArtifact::from_json` (parse + envelope
  checksum verify).
- `parg_artifact`: `parsanol::PargArtifact::from_json` (JSON parse + PARG
  canonical checksum verification).
- `grammar_build`: `PargArtifact::grammar(entry)` — portable `Grammar` decode
  for the default entry.
- `analysis_warm`: `ParserAnalysis::compute(&grammar)` — what the fast-path
  `ParseCache` computes on first use.
- `loaded_grammar`: end-to-end `LoadedGrammar::from_text` (raw `Value` +
  `PargArtifact` + metadata decode).
- `first_parse_warm`: fresh `LoadedGrammar::from_text` + first
  `parse_leaves_fast` parse (grammar decode + `ParserAnalysis` + parse).

### json (entry `main`)

| metric | min | median |
|---|---:|---:|
| json_parse | 0.086 | 0.106 |
| classification_load | 0.036 | 0.042 |
| parg_artifact | 0.093 | 0.099 |
| grammar_build | 0.063 | 0.068 |
| analysis_warm | 0.005 | 0.006 |
| loaded_grammar | 0.169 | 0.195 |
| first_parse_warm | 0.320 | 0.420 |

### express (entry `syntax`)

| metric | min | median |
|---|---:|---:|
| json_parse | 1.531 | 1.571 |
| classification_load | 0.287 | 0.314 |
| parg_artifact | 2.352 | 6.191 |
| grammar_build | 1.969 | 2.096 |
| analysis_warm | 0.116 | 0.123 |
| loaded_grammar | 3.457 | 12.945 |
| first_parse_warm | 5.777 | 22.412 |

## Notes

- The engine stays network-free and side-effect free; `load_budget` only reads
  the local artifacts directory.
- `express` is ~13x larger than `json` by artifact bytes (217,184 vs 16,492)
  and its dominant cold-load costs are the PARG artifact parse/checksum and
  the portable grammar decode (`grammar_build`), with `first_parse_warm`
  including the one-time `ParserAnalysis` computation on top.
