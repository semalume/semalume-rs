//! Precompile benchmark: compares load + first tokenize with and without
//! eagerly preparing the compiled fast-parse plans.
//! Usage: precompile_bench GRAMMAR CLASSIFICATION LANGUAGE INPUT

use std::fs;
use std::path::Path;
use std::time::Instant;

use semalume::Lexicon;
use serde_json::json;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        eprintln!("usage: precompile_bench GRAMMAR CLASSIFICATION LANGUAGE INPUT");
        std::process::exit(64);
    }
    let grammar = Path::new(&args[1]);
    let classification = Path::new(&args[2]);
    let language = &args[3];
    let input = fs::read_to_string(&args[4]).expect("read input");

    let lazy_start = Instant::now();
    let mut lazy = Lexicon::new();
    lazy.load_language(language, grammar, classification).expect("load");
    let lazy_stream = lazy.tokenize(language, None, &input).expect("tokenize");
    let lazy_ms = lazy_start.elapsed().as_secs_f64() * 1000.0;

    let precompiled_start = Instant::now();
    let mut precompiled = Lexicon::new();
    precompiled.load_language(language, grammar, classification).expect("load");
    let prepared = precompiled.precompile();
    let precompile_ms = precompiled_start.elapsed().as_secs_f64() * 1000.0;
    let first_start = Instant::now();
    let precompiled_stream = precompiled.tokenize(language, None, &input).expect("tokenize");
    let first_after_precompile_ms = first_start.elapsed().as_secs_f64() * 1000.0;
    let precompiled_total_ms = precompiled_start.elapsed().as_secs_f64() * 1000.0;

    let parity = lazy_stream.to_value() == precompiled_stream.to_value();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "engine": "semalume-rs",
            "language": language,
            "input_bytes": input.len(),
            "prepared_plans": prepared,
            "lazy_load_and_first_tokenize_ms": lazy_ms,
            "precompile_phase_ms": precompile_ms,
            "first_tokenize_after_precompile_ms": first_after_precompile_ms,
            "precompiled_total_ms": precompiled_total_ms,
            "token_parity": parity,
        }))
        .unwrap_or_default()
    );
}
