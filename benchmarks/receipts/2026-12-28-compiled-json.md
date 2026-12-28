# Compiled JSON backend receipt — 2026-12-28

Issue: semalume/semalume-rs#105 — integrate the semalume-codegen compiled fast path with interpreter fallback.

## Method

`examples/compiled_bench` loads the sealed JSON artifacts once and alternates timed
`Lexicon::tokenize_with_backend` calls with `TokenizeBackend::Compiled` and
`TokenizeBackend::Interpreter` on the 51,206-byte competitive JSON input
(35,113 tokens). The first call asserts byte-identical token/diagnostic values.

Command:

```sh
cargo build --release --example compiled_bench
./target/release/examples/compiled_bench \
  --grammar ../build/artifacts/languages/json/json.parg.json \
  --classification ../build/artifacts/languages/json/json.smls.json \
  --input ../grammars/benchmarks/competitive/json-large.txt \
  --iterations 12 --warmup 3
```

## Result

| metric | value |
|---|---:|
| input bytes | 51,206 |
| tokens | 35,113 |
| compiled median | 844.50 ms |
| interpreter median | 867.04 ms |
| speedup | 1.027× |

The host was under concurrent load during the run; the compiled and interpreter
paths were measured in the same process and produced identical token/diagnostic
records. `tests/compiled_backend.rs` verifies parity across the shared JSON
fixture, including interpreter fallback for malformed inputs.
