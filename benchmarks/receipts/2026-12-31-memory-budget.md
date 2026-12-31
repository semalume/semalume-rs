# Memory budget receipt — 2026-12-31

Issue: semalume/semalume-rs#144 (bounded runtime memory).

## Published ceilings

| Runtime | Ceiling | Source |
| --- | ---: | --- |
| CLI `tokenize` on ~50 KB JSON (one loaded language) | 20 MiB peak RSS | `CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES` |
| In-process library (per loaded language pair) | 32 MiB resident | `IN_PROCESS_PER_LANGUAGE_BUDGET_BYTES` |
| WASM instance linear memory (one loaded language) | 32 MiB | `WASM_LINEAR_MEMORY_BUDGET_BYTES` |
| Complete runtime artifact bundle (732 languages) | 48 MiB | `ARTIFACT_BUNDLE_BUDGET_BYTES` |

## Measurement

- Host: Apple M1 Max (arm64), macOS 14.1.1 (Darwin 23.1.0)
- Binary: official release `semalume-0.1.42-aarch64-apple-darwin` (`semalume-rs`)
- Workload: generated JSON object with 700 keys (~57.6 KB, nested objects/arrays/booleans/strings)
- Command:
  `/usr/bin/time -l semalume-rs tokenize --grammar json.parg.json --classification json.smls.json --input /tmp/json50k.json`
- Observed peak RSS: **12,976,128 bytes (12.38 MiB)** — within the 20 MiB budget
  (35% headroom), with 10,667,008 bytes peak memory footprint reported by macOS.

## CI gate

`scripts/check_memory_budget.sh BINARY [ARTIFACTS_DIR]` reproduces the workload,
reads peak RSS via `/usr/bin/time` (`-l` on macOS, `%M` on Linux), emits a
`semalume.memory-budget-gate` JSON report, and exits non-zero above 20 MiB. The
Rust CI workflow runs it against the release binary after `cargo build --release`.

## Opt-in allocation stats

Enable the `memory-stats` cargo feature to install `CountingAllocator` in the
CLI; setting `SEMALUME_MEMORY_STATS=1` prints a `semalume.memory-stats` JSON
line on stderr (`allocated_bytes`, `peak_allocated_bytes`, allocations,
deallocations, reallocations). Library consumers can install the same
allocator and call `semalume::memory::snapshot()` / `reset_peak()`.

## Budget check command

```sh
scripts/check_memory_budget.sh target/release/semalume-rs ../build/artifacts
```
