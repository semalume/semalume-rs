# Parallel batch tokenize receipt — 2026-12-27

Issue: semalume/semalume-rs#95 — profile-guided parallel lexing.

## Method

`examples/parallel_bench` loads the sealed JSON artifacts once and times eight
independent copies of the 51,206-byte competitive JSON input, sequentially
versus `Lexicon::tokenize_batch`, in the same process.

Command:

```sh
target/release/examples/parallel_bench \
  --grammar ../build/artifacts/languages/json/json.parg.json \
  --classification ../build/artifacts/languages/json/json.smls.json \
  --language json \
  --input ../grammars/benchmarks/competitive/json-large.txt \
  --documents 8 --iterations 3
```

## Result

| metric | ms |
|---|---:|
| sequential median | 5342.99 |
| parallel median | 1146.06 |
| speedup | 4.66× |

The host was under heavy concurrent build load (load average ~200), and both
paths were measured in the same process so the ratio remains meaningful; token
outputs were verified identical by `tests/token_stream_parity.rs`.
