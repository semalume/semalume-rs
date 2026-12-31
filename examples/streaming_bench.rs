//! Streaming semantic-token benchmark: compares incremental chunk replay via
//! `StreamingTokenizer` with from-scratch tokenization of every accumulated
//! prefix (Shiki-style per-chunk recomputation).
//!
//! Usage: streaming_bench [ARTIFACTS_DIR] [ITERATIONS] [--check]
//! Defaults: `../build/artifacts`, 3 iterations, chunk size 2048 bytes.
//! Emits a `semalume.streaming-benchmark` JSON receipt; `--check` exits
//! non-zero when the median streaming/total ratio exceeds 1.25.

use std::path::{Path, PathBuf};
use std::time::Instant;

use semalume::streaming::StreamingTokenizer;
use semalume::Lexicon;
use serde_json::json;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn sample_input() -> String {
    let mut out = String::from("{\n");
    for index in 0..700 {
        if index > 0 {
            out.push_str(",\n");
        }
        out.push_str(&format!(
            "  \"key_{index:04}\": {{\"name\": \"item_{index:04}\", \"active\": {}, \"score\": {index}, \"tags\": [\"alpha\", \"beta\"]}}",
            index % 2 == 0
        ));
    }
    out.push_str("\n}\n");
    out
}

fn chunks(input: &str, size: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (offset, character) in input.char_indices() {
        if offset > start && offset - start >= size {
            out.push(&input[start..offset]);
            start = offset;
        }
        let _ = character;
    }
    if start < input.len() {
        out.push(&input[start..]);
    }
    out
}

fn load(artifacts: &Path, language: &str) -> Option<(String, String)> {
    let dir = artifacts.join("languages").join(language);
    let grammar = std::fs::read_to_string(dir.join(format!("{language}.parg.json"))).ok()?;
    let classification =
        std::fs::read_to_string(dir.join(format!("{language}.smls.json"))).ok()?;
    Some((grammar, classification))
}

fn lexicon(grammar: &str, classification: &str) -> Lexicon {
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_from_json("json", grammar, classification)
        .expect("load json artifacts");
    lexicon
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let len = values.len();
    if len == 0 {
        0.0
    } else if len % 2 == 1 {
        values[len / 2]
    } else {
        (values[len / 2 - 1] + values[len / 2]) / 2.0
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let check = args.iter().any(|arg| arg == "--check");
    let positional: Vec<&String> = args.iter().skip(1).filter(|arg| !arg.starts_with("--")).collect();
    let artifacts = positional
        .first()
        .map(|value| PathBuf::from(value.as_str()))
        .unwrap_or_else(|| root().join("../build/artifacts"));
    let iterations: usize = positional
        .get(1)
        .map(|value| value.parse().expect("iterations"))
        .unwrap_or(3);
    let Some((grammar, classification)) = load(&artifacts, "json") else {
        eprintln!("skipping streaming_bench: json artifacts missing under {}", artifacts.display());
        return;
    };
    let input = sample_input();
    let chunk_list = chunks(&input, 2048);
    let reference = lexicon(&grammar, &classification);
    let mut streaming_samples = Vec::new();
    let mut full_samples = Vec::new();
    let mut incremental_chunks = 0usize;
    let mut fallback_chunks = 0usize;
    for _ in 0..iterations {
        let session_lexicon = lexicon(&grammar, &classification);
        let mut session = StreamingTokenizer::with_uri(
            session_lexicon,
            "json",
            None,
            "file:///streaming-bench.json",
        );
        let mut prefix = String::new();
        let mut stream_ns = 0u128;
        let mut full_ns = 0u128;
        for chunk in &chunk_list {
            let start = Instant::now();
            let update = session.append(chunk).expect("append chunk");
            stream_ns += start.elapsed().as_nanos();
            if update.update == "full" || update.update == "full-fallback" {
                fallback_chunks += 1;
            } else {
                incremental_chunks += 1;
            }
            prefix.push_str(chunk);
            let start = Instant::now();
            let full = reference
                .tokenize("json", None, &prefix)
                .expect("full tokenize");
            full_ns += start.elapsed().as_nanos();
            assert_eq!(
                session.tokens().expect("stream tokens").canonical_json(),
                full.canonical_json(),
                "streaming tokens diverge at {} bytes",
                prefix.len()
            );
        }
        streaming_samples.push(stream_ns as f64 / 1000.0);
        full_samples.push(full_ns as f64 / 1000.0);
    }
    let streaming_us = median(streaming_samples);
    let full_us = median(full_samples);
    let ratio = if full_us > 0.0 { streaming_us / full_us } else { 0.0 };
    let within = ratio <= 1.25;
    let receipt = json!({
        "kind": "semalume.streaming-benchmark",
        "schema_version": "1.0.0",
        "engine_version": semalume::VERSION,
        "workload": {
            "language": "json",
            "input_bytes": input.len(),
            "chunks": chunk_list.len(),
            "chunk_bytes": 2048,
            "iterations": iterations,
        },
        "latency_us": {
            "streaming_median": round2(streaming_us),
            "from_scratch_median": round2(full_us),
            "ratio": ratio,
        },
        "chunk_modes": {
            "incremental_or_memo": incremental_chunks,
            "full": fallback_chunks,
        },
        "threshold": {
            "max_ratio": 1.25,
            "within_threshold": within,
        },
        "reproduce": "cargo run --release --example streaming_bench -- <artifacts_dir> <iterations> [--check]",
        "equivalence": "token streams compared against full tokenization after every chunk",
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&receipt).expect("serialize receipt")
    );
    if check && !within {
        eprintln!("streaming_bench: ratio {ratio:.3} exceeds threshold 1.25");
        std::process::exit(1);
    }
}
