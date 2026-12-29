# Compiled-plan specialization receipt — 2026-12-29

Issue: semalume/semalume-rs#115 — profiling-driven compiled plan specialization.

## Method

`examples/compiled_bench` measures canonical plan load, compiled tokenization,
interpreter tokenization, and compiled parse vs shape/binding phases over the
top-language workloads in `benchmarks/inputs/*-small.txt` (2–5 KB each).
Measurements use per-thread CPU time (`CLOCK_THREAD_CPUTIME_ID`) for the
compiled/interpreter/startup samples and for the parse/binding phase breakdown,
so the capture remains meaningful even when the host is busy. Iterations: 10,
warmup: 2. The baseline binary was built from the prior `origin/main` commit
`aa657ff` with the same benchmark example; the optimized binary is issue #115
(binding/embed lookup indexes, precomputed lazy spines, leaf memo bypass,
cached shape-transform key text, single-key leaf fast path, O(1) language
lookup, and CPU-clocked profiling).

Command:

```sh
cargo build --release --example compiled_bench
./target/release/examples/compiled_bench \
  --inputs benchmarks/inputs --input-kind small \
  --plan-dir src/compiled/plans --iterations 10 --warmup 2
```

## Result (CPU p50)

| language | input bytes | tokens | baseline compiled (ms) | optimized compiled (ms) | runtime speedup | interpreter (ms) | vs interpreter | plan load (ms) | parse (ms) | binding (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| json | 3022 | 1446 | 4.1848 | 3.9757 | 1.053× | 4.6792 | 1.177× | 0.2120 | 1.5517 | 2.0193 |
| markdown | 3500 | 760 | 53.0682 | 42.2015 | 1.257× | 43.8124 | 1.038× | 51.6129 | 39.5295 | 1.2425 |
| adoc | 3100 | 640 | 14.2683 | 11.5409 | 1.236× | 14.5085 | 1.257× | 6.6381 | 9.9823 | 1.0676 |
| ruby | 3090 | 1200 | 69.8537 | 46.4380 | 1.504× | 80.9473 | 1.743× | 9.0341 | 45.8573 | 2.5236 |
| python | 2090 | 1000 | 15.7132 | 13.2140 | 1.189× | 15.9763 | 1.209× | 3.7934 | 10.6111 | 1.3121 |
| html | 3134 | 1616 | 9.9926 | 7.6499 | 1.306× | 8.3599 | 1.093× | 8.2826 | 4.6996 | 2.6333 |
| css | 5090 | 2400 | 76.4045 | 49.8291 | 1.533× | 81.8436 | 1.643× | 4.1985 | 46.7518 | 5.2584 |
| javascript | 3380 | 1800 | 34.5863 | 29.9203 | 1.156× | 30.9074 | 1.033× | 3.3420 | 22.1672 | 3.2828 |

## Notes

- The shared runtime is now faster than the baseline runtime on every top
  language and faster than the interpreter on every measured workload. Largest
  gains are on grammar-heavy languages (ruby, css, adoc, html, markdown);
  HTML/JavaScript/markdown gains over the interpreter are modest (1.03–1.09×)
  because most of their cost is parsing rather than binding dispatch.
- Plan load includes canonical JSON parsing, checksum verification, plan
  validation/finalization, and index construction; markdown's 17-language plan
  is intentionally the largest startup cost (~50 ms CPU).
- The host was still under heavy concurrent load during capture
  (`load average ~120` on 10 logical CPUs), so wall-clock figures are omitted
  in favor of thread CPU time; the phase breakdown uses the same CPU clock.
- Parity: `tests/compiled_plans.rs` verifies byte-identical streams and
  diagnostics against the interpreter for all top-language digest vectors
  (plus malformed/unsupported fallback), and `compiled::runtime::tests` pins
  first-match path/rule binding and embed precedence.
