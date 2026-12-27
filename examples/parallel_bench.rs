//! Parallel batch tokenization benchmark: times N independent copies of an
//! input sequentially and via Lexicon::tokenize_batch on the same process.
//! Usage: parallel_bench --grammar PATH --classification PATH --language ID --input FILE [--documents N] [--iterations N]

use std::fs;
use std::path::Path;
use std::time::Instant;

use semalume::Lexicon;
use serde_json::json;

fn arg(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("--{name}");
    args.iter()
        .position(|value| value == &prefix)
        .and_then(|index| args.get(index + 1).cloned())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let grammar = arg(&args, "grammar").expect("--grammar PATH");
    let classification = arg(&args, "classification").expect("--classification PATH");
    let language = arg(&args, "language").unwrap_or_else(|| "json".to_string());
    let input = fs::read_to_string(arg(&args, "input").expect("--input FILE")).expect("read input");
    let documents: usize = arg(&args, "documents")
        .and_then(|value| value.parse().ok())
        .unwrap_or(8);
    let iterations: usize = arg(&args, "iterations")
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(&language, Path::new(&grammar), Path::new(&classification))
        .expect("load language");
    let requests: Vec<(&str, Option<&str>, &str)> = (0..documents)
        .map(|_| (language.as_str(), None, input.as_str()))
        .collect();
    for _ in 0..1 {
        let sequential = lexicon.tokenize_batch(&requests[..1]);
        std::hint::black_box(sequential.len());
    }
    let mut sequential_ms = Vec::with_capacity(iterations);
    let mut parallel_ms = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let sequential: Vec<_> = requests
            .iter()
            .map(|(lang, entry, text)| lexicon.tokenize(lang, *entry, text).expect("tokenize"))
            .collect();
        std::hint::black_box(sequential.len());
        sequential_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let start = Instant::now();
        let parallel = lexicon.tokenize_batch(&requests);
        std::hint::black_box(parallel.len());
        parallel_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let median = |values: &mut Vec<f64>| {
        values.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
        values[values.len() / 2]
    };
    let sequential_median = median(&mut sequential_ms);
    let parallel_median = median(&mut parallel_ms);
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "engine": "semalume-rs",
            "documents": documents,
            "iterations": iterations,
            "input_bytes": input.len(),
            "sequential_ms": sequential_ms,
            "parallel_ms": parallel_ms,
            "sequential_median_ms": sequential_median,
            "parallel_median_ms": parallel_median,
            "speedup": sequential_median / parallel_median.max(f64::EPSILON),
        }))
        .unwrap_or_default()
    );
}
