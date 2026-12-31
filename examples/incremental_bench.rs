//! Incremental reparse benchmark: measures full tokenization/open vs
//! single-edit incremental change, retained-CST reuse, diagnostics memo,
//! semantic-token delta, and a tree-sitter incremental parse baseline on the
//! same input and edit.

use std::fs;
use std::time::Instant;

use semalume::{IncrementalEngine, Lexicon, PositionEncoding, TextChange};
use serde_json::json;

fn arg(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("--{name}");
    args.iter()
        .position(|value| value == &prefix)
        .and_then(|index| args.get(index + 1).cloned())
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if values.is_empty() {
        return 0.0;
    }
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        values[middle]
    } else {
        (values[middle - 1] + values[middle]) / 2.0
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round4(value: f64) -> f64 {
    (value * 10000.0).round() / 10000.0
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((fraction * (sorted.len() - 1) as f64).round() as usize).min(sorted.len() - 1);
    sorted[rank]
}

fn latency_percentiles(values: &mut [f64]) -> serde_json::Value {
    let median_value = median(values);
    json!({
        "p50": round4(median_value),
        "p95": round4(percentile(values, 0.95)),
        "p99": round4(percentile(values, 0.99)),
        "min": round4(values.first().copied().unwrap_or(0.0)),
        "max": round4(values.last().copied().unwrap_or(0.0)),
    })
}

fn load_lexicon(grammar: &str, classification: &str, language: &str) -> Lexicon {
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(language, std::path::Path::new(grammar), std::path::Path::new(classification))
        .expect("load language");
    lexicon
}

fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.bytes().filter(|byte| *byte == b'\n').count();
    let column = before
        .rfind('\n')
        .map(|index| before.len() - index - 1)
        .unwrap_or(before.len());
    (line, column)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let grammar = arg(&args, "grammar").expect("--grammar PATH");
    let classification = arg(&args, "classification").expect("--classification PATH");
    let language = arg(&args, "language").unwrap_or_else(|| "json".to_string());
    let input_path = arg(&args, "input").expect("--input FILE");
    let trials: usize = arg(&args, "trials")
        .and_then(|value| value.parse().ok())
        .unwrap_or(15);
    let text = fs::read_to_string(&input_path).expect("read input");

    let lexicon = load_lexicon(&grammar, &classification, &language);

    // Full tokenization baseline.
    let mut full_tokenize = Vec::new();
    for _ in 0..trials.min(7) {
        let start = Instant::now();
        let stream = lexicon.tokenize(&language, None, &text).expect("tokenize");
        std::hint::black_box(stream.tokens.len());
        full_tokenize.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    // Pick a deterministic edit inside the document (replace a quoted value).
    // Prefer a value that the shared corpus actually contains so the edit
    // produces a valid document instead of mutating arbitrary bytes.
    let needle = ["\"value-299\"", "\"x\\n\"", "\"a\""]
        .into_iter()
        .find(|candidate| text.contains(candidate))
        .unwrap_or("\"a\"");
    let midpoint = text.len() / 2;
    let edit_start = text
        .match_indices(needle)
        .map(|(index, _)| index)
        .min_by_key(|&index| index.abs_diff(midpoint))
        .unwrap_or(midpoint);
    let edit_end = edit_start + needle.len().min(text.len().saturating_sub(edit_start));
    let replacement = "\"value-EDIT\"";
    let mut edited_text = text.clone();
    edited_text.replace_range(edit_start..edit_end, replacement);
    let change = TextChange {
        start: edit_start,
        end: edit_end,
        text: replacement.to_string(),
    };

    // Full open pipeline (tokenize + CST shape parse) baseline.
    let mut full_open = Vec::new();
    for _ in 0..trials.min(7) {
        let start = Instant::now();
        let mut engine = IncrementalEngine::new(load_lexicon(&grammar, &classification, &language), &language, None);
        let snapshot = engine.open("file:///bench.json", 1, &text).expect("open");
        std::hint::black_box(snapshot.stream.tokens.len());
        full_open.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    // Incremental single-edit change (windowed tokenization + retained CST).
    let mut incremental_change = Vec::new();
    let mut incremental_cst = Vec::new();
    let mut stats_after_change = None;
    for _ in 0..trials {
        let mut engine = IncrementalEngine::new(load_lexicon(&grammar, &classification, &language), &language, None);
        engine.open("file:///bench.json", 1, &text).expect("open");
        let start = Instant::now();
        let snapshot = engine
            .change("file:///bench.json", 2, std::slice::from_ref(&change))
            .expect("change");
        std::hint::black_box(snapshot.stream.tokens.len());
        incremental_change.push(start.elapsed().as_secs_f64() * 1000.0);
        let cst_start = Instant::now();
        let cst = engine.ensure_cst("file:///bench.json").expect("cst");
        std::hint::black_box(cst.nodes.len());
        incremental_cst.push(cst_start.elapsed().as_secs_f64() * 1000.0);
        stats_after_change = Some(engine.stats().clone());
    }

    // Diagnostics query: memo miss then memo hit.
    let mut engine = IncrementalEngine::new(load_lexicon(&grammar, &classification, &language), &language, None);
    engine.open("file:///bench.json", 1, &text).expect("open");
    let before_tokens = engine
        .semantic_tokens_full("file:///bench.json", PositionEncoding::Utf16)
        .expect("full tokens");
    let diag_start = Instant::now();
    let diagnostics = engine.diagnostics("file:///bench.json");
    std::hint::black_box(diagnostics.len());
    let diagnostics_miss_ms = diag_start.elapsed().as_secs_f64() * 1000.0;
    let diag_start = Instant::now();
    let diagnostics = engine.diagnostics("file:///bench.json");
    std::hint::black_box(diagnostics.len());
    let diagnostics_hit_ms = diag_start.elapsed().as_secs_f64() * 1000.0;

    // Semantic-token delta after the edit.
    let mut delta_times = Vec::new();
    for _ in 0..trials {
        let mut engine = IncrementalEngine::new(load_lexicon(&grammar, &classification, &language), &language, None);
        engine.open("file:///bench.json", 1, &text).expect("open");
        engine
            .change("file:///bench.json", 2, std::slice::from_ref(&change))
            .expect("change");
        let start = Instant::now();
        let delta = engine
            .semantic_tokens_delta("file:///bench.json", PositionEncoding::Utf16, &before_tokens)
            .expect("delta");
        std::hint::black_box(delta.len());
        delta_times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let stats = stats_after_change.unwrap_or_else(|| engine.stats().clone());

    // tree-sitter incremental reparse baseline on the same text/edit.
    let mut tree_sitter_baseline = serde_json::Value::Null;
    {
        use tree_sitter::{InputEdit, Parser, Point};
        let mut parser = Parser::new();
        let ts_language: tree_sitter::Language = tree_sitter_json::LANGUAGE.into();
        if parser.set_language(&ts_language).is_ok() {
            let mut full_parse = Vec::new();
            for _ in 0..trials.min(7) {
                let start = Instant::now();
                let tree = parser.parse(&text, None).expect("ts full parse");
                std::hint::black_box(tree.root_node().end_byte());
                full_parse.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            let (start_row, start_col) = line_col(&text, edit_start);
            let (old_end_row, old_end_col) = line_col(&text, edit_end);
            let (new_end_row, new_end_col) = line_col(&edited_text, edit_start + replacement.len());
            let mut incremental_parse = Vec::new();
            for _ in 0..trials {
                let mut tree = parser.parse(&text, None).expect("ts initial parse");
                let input_edit = InputEdit {
                    start_byte: edit_start,
                    old_end_byte: edit_end,
                    new_end_byte: edit_start + replacement.len(),
                    start_position: Point::new(start_row, start_col),
                    old_end_position: Point::new(old_end_row, old_end_col),
                    new_end_position: Point::new(new_end_row, new_end_col),
                };
                tree.edit(&input_edit);
                let start = Instant::now();
                let reparsed = parser.parse(&edited_text, Some(&tree)).expect("ts reparse");
                std::hint::black_box(reparsed.root_node().end_byte());
                incremental_parse.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            tree_sitter_baseline = json!({
                "full_parse_ms": round4(median(&mut full_parse)),
                "incremental_parse_ms": round4(median(&mut incremental_parse)),
            });
        }
    }

    let full_tokenize_ms = median(&mut full_tokenize);
    let full_open_ms = median(&mut full_open);
    let incremental_change_ms = median(&mut incremental_change);
    let incremental_cst_ms = median(&mut incremental_cst);
    let semantic_delta_ms = median(&mut delta_times);
    let latency_ms = json!({
        "full_tokenize": latency_percentiles(&mut full_tokenize),
        "full_open": latency_percentiles(&mut full_open),
        "incremental_change": latency_percentiles(&mut incremental_change),
        "incremental_cst": latency_percentiles(&mut incremental_cst),
        "semantic_delta": latency_percentiles(&mut delta_times),
    });
    let output = json!({
        "language": language,
        "input_bytes": text.len(),
        "input_lines": text.lines().count(),
        "trials": trials,
        "full_tokenize_ms": round4(full_tokenize_ms),
        "full_open_ms": round4(full_open_ms),
        "incremental_change_ms": round4(incremental_change_ms),
        "incremental_cst_ms": round4(incremental_cst_ms),
        "change_speedup_vs_full_tokenize": round2(full_tokenize_ms / incremental_change_ms.max(0.000001)),
        "change_speedup_vs_full_open": round2(full_open_ms / incremental_change_ms.max(0.000001)),
        "diagnostics_miss_ms": round4(diagnostics_miss_ms),
        "diagnostics_hit_ms": round4(diagnostics_hit_ms),
        "semantic_delta_ms": round4(semantic_delta_ms),
        "latency_ms": latency_ms,
        "engine_stats": stats,
        "tree_sitter_baseline": tree_sitter_baseline,
    });
    println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
}
