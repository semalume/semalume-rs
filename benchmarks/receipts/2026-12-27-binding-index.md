# Binding lookup receipt — 2026-12-27

Issue: semalume/semalume-rs#94 — compiled/memoized hot path.

## Method

`examples/binding_bench` loads a sealed classification artifact and compares
the precompiled path/rule lookup index (`ClassificationArtifact::bind_role`)
against a linear scan over the same binding list, for every binding selector
plus one missing-selector fallback.

Command:

```sh
target/release/examples/binding_bench \
  ../build/artifacts/languages/ruby/ruby.smls.json 20000
```

## Result (Ruby classification, 97 bindings)

| metric | ms |
|---|---:|
| indexed | 106.86 |
| linear scan | 340.03 |
| speedup | 3.18× |

Python's 35-binding artifact measured 1.06× (same-process ratio); JSON's
14-binding artifact is dominated by lookup overhead and measured ~0.93×. The
index wins when binding lists grow, which is the Ruby/Python hot path.
