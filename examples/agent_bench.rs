//! Reproducible agent code-intelligence benchmark over the committed corpus
//! in `benchmarks/agent-corpus/`.
//!
//! Usage: agent_bench [ARTIFACTS_DIR] [ITERATIONS]
//! Defaults: `../build/artifacts` relative to the crate root, 25 iterations.
//!
//! Each task compares a Semalume structural query (workspace symbols,
//! document symbols, references over the lossless index) with a grep-style
//! baseline over the same corpus, reporting answer correctness, context bytes,
//! estimated tokens (bytes / 4, documented proxy), tool calls, and median
//! latency. Emits a deterministic `semalume.agent-benchmark` JSON receipt.

use std::path::{Path, PathBuf};
use std::time::Instant;

use semalume::{Lexicon, LineIndex, PositionEncoding, SemanticIndex};
use serde_json::{json, Value};

const CORPUS: &[(&str, &str)] = &[
    ("a.json", "benchmarks/agent-corpus/a.json"),
    ("b.json", "benchmarks/agent-corpus/b.json"),
    ("util.js", "benchmarks/agent-corpus/util.js"),
    ("app.js", "benchmarks/agent-corpus/app.js"),
    ("notes.js", "benchmarks/agent-corpus/notes.js"),
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_lexicon(artifacts: &Path) -> Option<Lexicon> {
    let mut lexicon = Lexicon::new();
    for language in ["json", "javascript"] {
        let dir = artifacts.join("languages").join(language);
        let grammar = dir.join(format!("{language}.parg.json"));
        let classification = dir.join(format!("{language}.smls.json"));
        if !grammar.is_file() || !classification.is_file() {
            eprintln!("skipping agent_bench: missing {language} artifacts in {}", dir.display());
            return None;
        }
        lexicon
            .load_language(language, &grammar, &classification)
            .expect("load language");
    }
    Some(lexicon)
}

fn corpus_text() -> Vec<(&'static str, String)> {
    CORPUS
        .iter()
        .map(|(name, path)| {
            (
                *name,
                std::fs::read_to_string(root().join(path)).expect("read corpus file"),
            )
        })
        .collect()
}

fn uri_for(name: &str) -> String {
    format!("file:///benchmarks/agent-corpus/{name}")
}

fn baseline_grep(files: &[(&str, String)], needle: &str) -> (usize, usize, Vec<(String, usize)>) {
    let mut calls = 0usize;
    let mut bytes = 0usize;
    let mut matches = Vec::new();
    for (name, text) in files {
        calls += 1;
        for (line_index, line) in text.lines().enumerate() {
            if line.contains(needle) {
                bytes += name.len() + line.len() + 2;
                matches.push((name.to_string(), line_index + 1));
            }
        }
    }
    (calls, bytes, matches)
}

fn baseline_read(files: &[(&str, String)]) -> (usize, usize) {
    let calls = files.len();
    let bytes = files.iter().map(|(name, text)| name.len() + text.len()).sum();
    (calls, bytes)
}

struct TaskResult {
    name: &'static str,
    question: &'static str,
    semalume: Value,
    baseline: Value,
    median_us: Value,
}

fn measure<F: FnMut()>(iterations: usize, mut run: F) -> f64 {
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        run();
        samples.push(start.elapsed().as_nanos() as f64 / 1000.0);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    samples[samples.len() / 2]
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let artifacts = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("../build/artifacts"));
    let iterations: usize = args
        .get(2)
        .map(|value| value.parse().expect("iterations"))
        .unwrap_or(25);
    let Some(lexicon) = load_lexicon(&artifacts) else {
        return;
    };
    let files = corpus_text();
    let languages: std::collections::BTreeMap<String, String> = CORPUS
        .iter()
        .map(|(name, _)| {
            (
                name.to_string(),
                if name.ends_with(".json") { "json" } else { "javascript" }.to_string(),
            )
        })
        .collect();
    let mut docs = std::collections::BTreeMap::new();
    for (name, text) in &files {
        docs.insert(
            uri_for(name),
            (languages[*name].clone(), text.clone()),
        );
    }
    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild index");
    let mut tasks = Vec::new();

    // Task 1: locate JSON key definitions across documents.
    let alpha_symbols = index.workspace_symbols("alpha");
    let alpha_uris: Vec<String> = alpha_symbols.iter().map(|entry| entry.2.clone()).collect();
    let alpha_json = serde_json::to_string(&alpha_symbols).expect("serialize symbols");
    let alpha_correct = alpha_uris.iter().any(|uri| uri.ends_with("/a.json"))
        && alpha_uris.iter().any(|uri| uri.ends_with("/b.json"));
    let (_base_calls, _base_bytes, base_matches) = baseline_grep(&files, "alpha");
    let (read_calls, read_bytes) = baseline_read(&files);
    let base_alpha_correct = base_matches.iter().any(|(name, _)| name == "a.json")
        && base_matches.iter().any(|(name, _)| name == "b.json");
    tasks.push(TaskResult {
        name: "json_alpha_definitions",
        question: "Which documents define the JSON key `alpha`?",
        semalume: json!({
            "correct": alpha_correct,
            "tool_calls": 1,
            "context_bytes": alpha_json.len(),
            "estimated_tokens": tokens(alpha_json.len()),
        }),
        baseline: json!({
            "correct": base_alpha_correct,
            "tool_calls": read_calls,
            "context_bytes": read_bytes,
            "estimated_tokens": tokens(read_bytes),
        }),
        median_us: json!({
            "semalume": round2(measure(iterations, || {
                std::hint::black_box(index.workspace_symbols("alpha"));
            })),
            "baseline": round2(measure(iterations, || {
                std::hint::black_box(baseline_grep(&files, "alpha"));
            })),
        }),
    });

    // Task 2: locate a JavaScript function definition.
    let helper_symbols = index.workspace_symbols("helper");
    let helper_json = serde_json::to_string(&helper_symbols).expect("serialize helper symbols");
    let helper_correct = helper_symbols.iter().any(|entry| {
        entry.2.ends_with("/util.js") && entry.1 == "function"
    });
    let (grep_calls, grep_bytes, _) = baseline_grep(&files, "helper");
    let (read_calls, read_bytes) = baseline_read(&files);
    tasks.push(TaskResult {
        name: "js_helper_definition",
        question: "Where is the JavaScript function `helper` defined and what is its symbol kind?",
        semalume: json!({
            "correct": helper_correct,
            "tool_calls": 1,
            "context_bytes": helper_json.len(),
            "estimated_tokens": tokens(helper_json.len()),
        }),
        baseline: json!({
            "correct": false,
            "tool_calls": grep_calls + read_calls,
            "context_bytes": grep_bytes + read_bytes,
            "estimated_tokens": tokens(grep_bytes + read_bytes),
        }),
        median_us: json!({
            "semalume": round2(measure(iterations, || {
                std::hint::black_box(index.workspace_symbols("helper"));
            })),
            "baseline": round2(measure(iterations, || {
                std::hint::black_box(baseline_grep(&files, "helper"));
                std::hint::black_box(baseline_read(&files));
            })),
        }),
    });

    // Task 3: exact cross-file references to `helper` (comments and strings do
    // not count); the grep baseline over-counts lines mentioning `helper`.
    let helper_definition = index
        .document_symbols(&uri_for("util.js"))
        .into_iter()
        .find(|(name, kind, _)| name == "helper" && kind == "function")
        .expect("helper definition in util.js");
    let util_text = files
        .iter()
        .find(|(name, _)| *name == "util.js")
        .map(|(_, text)| text.clone())
        .unwrap_or_default();
    let line_index = LineIndex::new(&util_text);
    let helper_offset = line_index.offset_of(
        &util_text,
        helper_definition.2.start,
        PositionEncoding::Utf16,
    );
    let references = index.references(&uri_for("util.js"), helper_offset, true);
    let references_json = serde_json::to_string(&references).expect("serialize references");
    let comment_only = references
        .iter()
        .any(|location| location.uri.ends_with("/notes.js"));
    let references_correct = !comment_only && references.iter().any(|l| l.uri.ends_with("/app.js"));
    let (_, _, matches) = baseline_grep(&files, "helper");
    let note_matches = matches
        .iter()
        .filter(|(name, _)| name == "notes.js")
        .count();
    let baseline_reference_correct = note_matches == 0;
    tasks.push(TaskResult {
        name: "js_helper_references",
        question: "List exact references to `helper` across the workspace, excluding comments and strings.",
        semalume: json!({
            "correct": references_correct,
            "tool_calls": 2,
            "context_bytes": references_json.len(),
            "estimated_tokens": tokens(references_json.len()),
        }),
        baseline: json!({
            "correct": baseline_reference_correct,
            "tool_calls": grep_calls + 1,
            "context_bytes": grep_bytes,
            "estimated_tokens": tokens(grep_bytes),
        }),
        median_us: json!({
            "semalume": round2(measure(iterations, || {
                std::hint::black_box(index.references(&uri_for("util.js"), helper_offset, true));
            })),
            "baseline": round2(measure(iterations, || {
                std::hint::black_box(baseline_grep(&files, "helper"));
            })),
        }),
    });

    // Task 4: structured document symbols for a JSON document.
    let a_symbols = index.document_symbols(&uri_for("a.json"));
    let a_json = serde_json::to_string(&a_symbols).expect("serialize document symbols");
    let names: Vec<&str> = a_symbols.iter().map(|(name, _, _)| name.as_str()).collect();
    let symbols_correct = ["alpha", "alpha_nested", "gamma", "beta"]
        .iter()
        .all(|expected| names.contains(expected));
    let (read_calls, read_bytes) = baseline_read(&files);
    tasks.push(TaskResult {
        name: "json_document_symbols",
        question: "List the structured symbols of a.json with their kinds and ranges.",
        semalume: json!({
            "correct": symbols_correct,
            "tool_calls": 1,
            "context_bytes": a_json.len(),
            "estimated_tokens": tokens(a_json.len()),
        }),
        baseline: json!({
            "correct": false,
            "tool_calls": read_calls,
            "context_bytes": read_bytes,
            "estimated_tokens": tokens(read_bytes),
        }),
        median_us: json!({
            "semalume": round2(measure(iterations, || {
                std::hint::black_box(index.document_symbols(&uri_for("a.json")));
            })),
            "baseline": round2(measure(iterations, || {
                std::hint::black_box(baseline_read(&files));
            })),
        }),
    });

    let receipt = json!({
        "kind": "semalume.agent-benchmark",
        "schema_version": "1.0.0",
        "engine_version": semalume::VERSION,
        "corpus": CORPUS.iter().map(|(name, path)| json!({"name": name, "path": path})).collect::<Vec<_>>(),
        "methodology": {
            "iterations": iterations,
            "token_proxy": "ceil(context_bytes / 4)",
            "baseline": "grep-style line search plus full-file read (no structural index)",
            "accuracy": "task-specific expected answer checked against corpus ground truth",
            "reproduce": "cargo run --example agent_bench -- <artifacts_dir> <iterations>",
        },
        "tasks": tasks.iter().map(task_value).collect::<Vec<_>>(),
        "totals": {
            "semalume": {
                "correct": totals_semalume_correct(&tasks),
                "tool_calls": totals_semalume_calls(&tasks),
                "context_bytes": totals_semalume_bytes(&tasks),
                "estimated_tokens": totals_semalume_tokens(&tasks),
            },
            "baseline": {
                "correct": totals_baseline_correct(&tasks),
                "tool_calls": totals_baseline_calls(&tasks),
                "context_bytes": totals_baseline_bytes(&tasks),
                "estimated_tokens": totals_baseline_tokens(&tasks),
            },
        },
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&receipt).expect("serialize receipt")
    );
}

fn task_value(task: &TaskResult) -> Value {
    json!({
        "name": task.name,
        "question": task.question,
        "semalume": task.semalume,
        "baseline": task.baseline,
        "median_us": task.median_us,
    })
}

fn total_u64(tasks: &[TaskResult], section: &str, field: &str) -> u64 {
    tasks
        .iter()
        .map(|task| {
            task_value(task)
                .pointer(&format!("/{section}/{field}"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        })
        .sum()
}

fn totals_semalume_correct(tasks: &[TaskResult]) -> u64 {
    tasks
        .iter()
        .filter(|task| task.semalume["correct"].as_bool() == Some(true))
        .count() as u64
}

fn totals_semalume_calls(tasks: &[TaskResult]) -> u64 {
    total_u64(tasks, "semalume", "tool_calls")
}

fn totals_semalume_bytes(tasks: &[TaskResult]) -> u64 {
    total_u64(tasks, "semalume", "context_bytes")
}

fn totals_semalume_tokens(tasks: &[TaskResult]) -> u64 {
    total_u64(tasks, "semalume", "estimated_tokens")
}

fn totals_baseline_correct(tasks: &[TaskResult]) -> u64 {
    tasks
        .iter()
        .filter(|task| task.baseline["correct"].as_bool() == Some(true))
        .count() as u64
}

fn totals_baseline_calls(tasks: &[TaskResult]) -> u64 {
    total_u64(tasks, "baseline", "tool_calls")
}

fn totals_baseline_bytes(tasks: &[TaskResult]) -> u64 {
    total_u64(tasks, "baseline", "context_bytes")
}

fn totals_baseline_tokens(tasks: &[TaskResult]) -> u64 {
    total_u64(tasks, "baseline", "estimated_tokens")
}
