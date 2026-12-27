//! Syntect baseline benchmark example (dev-dependency).
//! Usage: syntect_bench INPUT LANGUAGE ITERATIONS [WARMUP]

use std::fs;
use std::time::Instant;

use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 || args.len() > 5 {
        eprintln!("usage: syntect_bench INPUT LANGUAGE ITERATIONS [WARMUP]");
        std::process::exit(64);
    }
    let input = fs::read_to_string(&args[1]).expect("input");
    let language = &args[2];
    let iterations: usize = args[3].parse().expect("iterations");
    let warmup: usize = args.get(4).map(|value| value.parse().expect("warmup")).unwrap_or(3);
    let syntax_set = SyntaxSet::load_defaults_newlines();
    let syntax = syntax_set
        .find_syntax_by_token(language)
        .or_else(|| syntax_set.find_syntax_by_extension(language))
        .expect("syntax");
    let theme_set = ThemeSet::load_defaults();
    let theme = theme_set.themes.values().next().expect("theme");
    let run = || {
        let mut highlighter = HighlightLines::new(syntax, theme);
        let mut tokens = 0usize;
        for line in LinesWithEndings::from(&input) {
            let ranges = highlighter.highlight_line(line, &syntax_set).expect("highlight");
            tokens += ranges.len();
        }
        tokens
    };
    for _ in 0..warmup {
        std::hint::black_box(run());
    }
    let mut tokens = 0usize;
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        tokens = run();
        std::hint::black_box(tokens);
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let output = serde_json::json!({
        "engine": "syntect",
        "kind": "highlighter",
        "method": "in_process_warm",
        "warmup": warmup,
        "samples_ms": samples,
        "tokens": tokens,
        "input_bytes": input.len(),
    });
    println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
}
