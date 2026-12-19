//! Warm in-process tokenize benchmark: loads the lexicon once, warms up, and
//! times repeated `Lexicon::tokenize` calls on an input file (no process
//! startup or artifact load in the samples).

use std::fs;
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
    let input_path = arg(&args, "input").expect("--input FILE");
    let iterations: usize = arg(&args, "iterations")
        .and_then(|value| value.parse().ok())
        .unwrap_or(15);
    let warmup: usize = arg(&args, "warmup")
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);
    let input = fs::read_to_string(&input_path).expect("read input");

    let init_start = Instant::now();
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(
            &language,
            std::path::Path::new(&grammar),
            std::path::Path::new(&classification),
        )
        .expect("load language");
    let runtime_init_ms = init_start.elapsed().as_secs_f64() * 1000.0;

    let first_start = Instant::now();
    let first = lexicon
        .tokenize(&language, None, &input)
        .expect("first tokenize");
    let first_tokenize_ms = first_start.elapsed().as_secs_f64() * 1000.0;
    let tokens = first.tokens.len();

    for _ in 0..warmup {
        let stream = lexicon
            .tokenize(&language, None, &input)
            .expect("warmup tokenize");
        std::hint::black_box(stream.tokens.len());
    }
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let stream = lexicon
            .tokenize(&language, None, &input)
            .expect("tokenize");
        std::hint::black_box(stream.tokens.len());
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    let output = json!({
        "engine": "rust-native",
        "kind": "highlighter",
        "method": "in_process_warm",
        "runtime": format!("rustc {}", env!("CARGO_PKG_VERSION")),
        "language": language,
        "runtime_init_ms": (runtime_init_ms * 10000.0).round() / 10000.0,
        "first_tokenize_ms": (first_tokenize_ms * 10000.0).round() / 10000.0,
        "samples_ms": samples.iter().map(|value| (value * 10000.0).round() / 10000.0).collect::<Vec<_>>(),
        "tokens": tokens,
        "input_bytes": input.len(),
    });
    println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
}
