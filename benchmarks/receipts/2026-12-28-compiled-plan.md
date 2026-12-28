# Shared compiled-plan receipt — 2026-12-28

Issue: semalume/semalume-rs#111 — shared compiled-plan runtime and generic compiled backend for top languages.

## Method

`examples/compiled_bench` loads sealed artifacts and the canonical plan for each
top language (embedded plan files also shipped in `src/compiled/plans`), registers
the plan through `Lexicon::load_compiled_plan`, verifies byte-identical compiled
vs interpreter streams, then measures `plan_load` (startup: canonical JSON parse
plus validation/finalization), compiled tokenization, interpreter tokenization,
and the compiled runtime's parse vs shape/binding phase breakdown
(`CompiledPlan::profile_tokenize`). Iterations: 3, warmup: 1.
Each language used a small strict-parsable benchmark document (2–5 KB) under
`benchmarks/inputs/`.

Command:

```sh
cargo build --release --example compiled_bench
./target/release/examples/compiled_bench \
  --artifacts ../build/artifacts \
  --inputs benchmarks/inputs --input-kind small \
  --plan-dir src/compiled/plans --iterations 3 --warmup 1
```

## Result

| language | input bytes | tokens | plan load p50 (ms) | compiled p50 (ms) | interpreter p50 (ms) | speedup p50 | compiled parse p50 (ms) | compiled binding p50 (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| json | 3022 | 1446 | 0.2347 | 104.0074 | 91.6228 | 0.881× | 1.7531 | 34.4916 |
| markdown | 3500 | 760 | 789.3273 | 1264.6352 | 697.9473 | 0.552× | 1609.5088 | 1.6405 |
| adoc | 3100 | 640 | 67.8638 | 352.5519 | 187.9368 | 0.533× | 338.6671 | 1.3720 |
| ruby | 3090 | 1200 | 191.5935 | 1770.1631 | 1568.9857 | 0.886× | 1488.6216 | 2.0532 |
| python | 2090 | 1000 | 9.7915 | 361.9657 | 239.3727 | 0.661× | 230.2269 | 1.4626 |
| html | 3134 | 1616 | 175.6956 | 178.1104 | 176.5391 | 0.991× | 48.7230 | 27.7115 |
| css | 5090 | 2400 | 53.5752 | 1408.5709 | 1178.8619 | 0.837× | 1146.5849 | 113.5304 |
| javascript | 3380 | 1800 | 3.3162 | 668.4888 | 593.7179 | 0.888× | 819.1087 | 192.4555 |

## Host note

The host was running under heavy concurrent load during this capture
(`load average ~300` on 10 logical CPUs), so wall-clock absolute values are
upper bounds and noisier than a quiet-host run; the compiled and interpreter
paths were measured interleaved in the same process on identical inputs, and
all streams matched byte-for-byte. Re-run the command above on a quiet host
before using absolute latencies for release budgets.

## Correctness coverage

- `tests/compiled_plans.rs`: full-registry digest parity for top languages
  (embedded plans plus optional cache/bundle loading), malformed-plan rejection,
  and embedded-plan smoke coverage without artifacts.
- `tests/compiled_backend.rs`: shared runtime JSON parity and malformed fallback.
- `tests/cache_bundle.rs`: optional `compiled` role resolution, digest/provenance
  validation, and script execution for cache and bundle inputs.
- `semalume-codegen/differential-tests`: fixture corpus and synthetic construct
  differential checks against the interpreter.
