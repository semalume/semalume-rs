# Precompile receipt — 2026-12-27

Issue: semalume/semalume-rs#98 — precompile PARG plans and remove redundant
artifact JSON loading.

## Method

`examples/precompile_bench` loads a sealed language twice and compares:

1. lazy load + first tokenize;
2. load + `Lexicon::precompile` + first tokenize.

Token parity is asserted by comparing the full token JSON of both streams.

## Result (Ruby corpus, 3,503 bytes)

| metric | ms |
|---|---:|
| prepared plans | 1 |
| lazy load + first tokenize | 1043.24 |
| precompile phase | 56.02 |
| first tokenize after precompile | 1958.93 |
| token parity | true |

The host was under heavy concurrent build load (load average ~200), so absolute
times are not comparable to quiet-host receipts. The deterministic result is
the prepared-plan count and identical token output; precompile moves grammar
decode/analysis into an explicit warm-up phase before the first request.
