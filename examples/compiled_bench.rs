//! Compiled-vs-interpreter tokenize benchmark for the JSON fast path.

use std::fs;
use std::time::Instant;

use semalume::{Lexicon, TokenizeBackend};
use serde_json::json;

fn arg(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("--{name}");
    args.iter()
        .position(|value| value == &prefix)
        .and_then(|index| args.get(index + 1).cloned())
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let length = values.len();
    if length % 2 == 1 {
        values[length / 2]
    } else {
        (values[length / 2 - 1] + values[length / 2]) / 2.0
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let grammar = arg(&args, "grammar").expect("--grammar PATH");
    let classification = arg(&args, "classification").expect("--classification PATH");
    let input_path = arg(&args, "input").expect("--input FILE");
    let iterations: usize = arg(&args, "iterations")
        .and_then(|value| value.parse().ok())
        .unwrap_or(10);
    let warmup: usize = arg(&args, "warmup")
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);
    let input = fs::read_to_string(&input_path).expect("read input");

    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(
            "json",
            std::path::Path::new(&grammar),
            std::path::Path::new(&classification),
        )
        .expect("load language");
    let compiled = lexicon
        .tokenize_with_backend("json", None, &input, TokenizeBackend::Compiled)
        .expect("compiled backend must cover the JSON benchmark input");
    let interpreter = lexicon
        .tokenize_with_backend("json", None, &input, TokenizeBackend::Interpreter)
        .expect("interpreter tokenize");
    assert_eq!(
        compiled.to_value(),
        interpreter.to_value(),
        "compiled and interpreter streams must match"
    );

    for _ in 0..warmup {
        let _ = lexicon
            .tokenize_with_backend("json", None, &input, TokenizeBackend::Compiled)
            .unwrap();
        let _ = lexicon
            .tokenize_with_backend("json", None, &input, TokenizeBackend::Interpreter)
            .unwrap();
    }

    let mut compiled_samples = Vec::with_capacity(iterations);
    let mut interpreter_samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let stream = lexicon
            .tokenize_with_backend("json", None, &input, TokenizeBackend::Compiled)
            .expect("compiled tokenize");
        std::hint::black_box(stream.tokens.len());
        compiled_samples.push(start.elapsed().as_secs_f64() * 1000.0);

        let start = Instant::now();
        let stream = lexicon
            .tokenize_with_backend("json", None, &input, TokenizeBackend::Interpreter)
            .expect("interpreter tokenize");
        std::hint::black_box(stream.tokens.len());
        interpreter_samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    let compiled_median = median(&mut compiled_samples);
    let interpreter_median = median(&mut interpreter_samples);
    let output = json!({
        "language": "json",
        "input_bytes": input.len(),
        "tokens": compiled.tokens.len(),
        "iterations": iterations,
        "warmup": warmup,
        "compiled_median_ms": (compiled_median * 10000.0).round() / 10000.0,
        "interpreter_median_ms": (interpreter_median * 10000.0).round() / 10000.0,
        "speedup": ((interpreter_median / compiled_median) * 1000.0).round() / 1000.0,
        "compiled_samples_ms": compiled_samples.iter().map(|value| (value * 10000.0).round() / 10000.0).collect::<Vec<_>>(),
        "interpreter_samples_ms": interpreter_samples.iter().map(|value| (value * 10000.0).round() / 10000.0).collect::<Vec<_>>(),
    });
    println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
}
