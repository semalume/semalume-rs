//! Load-budget benchmark: measures the cold artifact-load path for a set of
//! languages from a build-artifacts directory (or shared object layout).
//!
//! Usage: load_budget [ARTIFACTS_DIR] [ITERATIONS] [LANGUAGE ...]
//! Defaults: `../build/artifacts` relative to this crate, 7 iterations,
//! languages `json` and `express`.
//!
//! Reports artifact file bytes plus min/median CPU wall-clock ms for:
//! - JSON parse (grammar + semantics via serde_json::Value)
//! - classification load (ClassificationArtifact::from_json)
//! - PARG artifact load (parsanol::PargArtifact::from_json, checksum verified)
//! - grammar build (PargArtifact::grammar(entry) portable Grammar decode)
//! - ParserAnalysis warm (ParserAnalysis::compute)
//! - LoadedGrammar load (end-to-end artifact load: parse + verify + decode)
//! - fast-path cache warm (first parse through LoadedGrammar::parse_leaves_fast)

use std::path::{Path, PathBuf};
use std::time::Instant;

use parsanol::portable::parser_analysis::ParserAnalysis;
use parsanol::PargArtifact;
use semalume::{ClassificationArtifact, LoadedGrammar};

struct Metric {
    samples: Vec<f64>,
}

impl Metric {
    fn new() -> Self {
        Self {
            samples: Vec::new(),
        }
    }

    fn record(&mut self, elapsed_ns: u128) {
        self.samples.push(elapsed_ns as f64 / 1_000_000.0);
    }

    fn min(&self) -> f64 {
        self.samples.iter().cloned().fold(f64::INFINITY, f64::min)
    }

    fn median(&self) -> f64 {
        let mut sorted = self.samples.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let len = sorted.len();
        if len == 0 {
            0.0
        } else if len % 2 == 1 {
            sorted[len / 2]
        } else {
            (sorted[len / 2 - 1] + sorted[len / 2]) / 2.0
        }
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "min": round3(self.min()),
            "median": round3(self.median()),
            "samples": self.samples.iter().map(|value| round3(*value)).collect::<Vec<_>>(),
        })
    }
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

fn sample_input(language: &str) -> &'static str {
    match language {
        "json" => "{\"a\": 1, \"b\": [true, null]}",
        "express" => "SCHEMA s;\nENTITY e;\nEND_ENTITY;\nEND_SCHEMA;",
        _ => "",
    }
}

fn bench_language(dir: &Path, language: &str, iterations: usize) -> Option<serde_json::Value> {
    let lang_dir = dir.join("languages").join(language);
    let grammar_path = lang_dir.join(format!("{language}.parg.json"));
    let semantics_path = lang_dir.join(format!("{language}.smls.json"));
    let package_path = lang_dir.join(format!("{language}.package.json"));
    if !grammar_path.is_file() || !semantics_path.is_file() {
        eprintln!(
            "skipping {language}: missing artifacts in {}",
            lang_dir.display()
        );
        return None;
    }
    let grammar_text = std::fs::read_to_string(&grammar_path).expect("read grammar");
    let semantics_text = std::fs::read_to_string(&semantics_path).expect("read semantics");

    // Untimed setup: entry name and grammar lint section size.
    let classification =
        ClassificationArtifact::from_json(&semantics_text).expect("classification");
    let entry = classification.grammar.entry.clone();
    let grammar_value: serde_json::Value =
        serde_json::from_str(&grammar_text).expect("grammar value");
    let lint_bytes = grammar_value
        .get("lint")
        .map(|value| {
            serde_json::to_string(value)
                .map(|text| text.len())
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let input = sample_input(language);

    let package_bytes = file_bytes(&package_path);
    let grammar_bytes = grammar_text.len() as u64;
    let semantics_bytes = semantics_text.len() as u64;

    let mut json_parse = Metric::new();
    let mut classification_load = Metric::new();
    let mut parg_artifact = Metric::new();
    let mut grammar_build = Metric::new();
    let mut analysis_warm = Metric::new();
    let mut loaded_grammar = Metric::new();
    let mut first_parse_warm = Metric::new();
    let mut fastpath_supported = true;

    for _ in 0..iterations {
        // 1. Plain JSON parse of both artifact files.
        let start = Instant::now();
        let parsed_grammar: serde_json::Value =
            serde_json::from_str(&grammar_text).expect("parse grammar json");
        let parsed_semantics: serde_json::Value =
            serde_json::from_str(&semantics_text).expect("parse semantics json");
        std::hint::black_box((&parsed_grammar, &parsed_semantics));
        json_parse.record(start.elapsed().as_nanos());

        // 2. Classification (semantics) artifact load + envelope verify.
        let start = Instant::now();
        let loaded = ClassificationArtifact::from_json(&semantics_text).expect("classification");
        std::hint::black_box(&loaded);
        classification_load.record(start.elapsed().as_nanos());

        // 3. PARG artifact load (JSON parse + envelope checksum verification).
        let start = Instant::now();
        let artifact = PargArtifact::from_json(&grammar_text).expect("parg artifact");
        std::hint::black_box(&artifact);
        parg_artifact.record(start.elapsed().as_nanos());

        // 4. Portable grammar build for the default entry.
        let start = Instant::now();
        let grammar = artifact.grammar(&entry).expect("grammar build");
        std::hint::black_box(&grammar);
        grammar_build.record(start.elapsed().as_nanos());

        // 5. ParserAnalysis warm (what ParseCache computes on first use).
        let start = Instant::now();
        let analysis = ParserAnalysis::compute(&grammar);
        std::hint::black_box(&analysis);
        analysis_warm.record(start.elapsed().as_nanos());

        // 6. End-to-end LoadedGrammar load.
        let start = Instant::now();
        let loaded_grammar_value =
            LoadedGrammar::from_text(&grammar_text, grammar_path.clone()).expect("loaded grammar");
        std::hint::black_box(&loaded_grammar_value);
        loaded_grammar.record(start.elapsed().as_nanos());

        // 7. Fast-path cache warm: first parse through a fresh LoadedGrammar
        //    (decodes the grammar + computes ParserAnalysis + parses).
        let start = Instant::now();
        let fresh =
            LoadedGrammar::from_text(&grammar_text, grammar_path.clone()).expect("fresh grammar");
        match fresh.parse_leaves_fast(&entry, input) {
            Some(_) => {}
            None => fastpath_supported = false,
        }
        first_parse_warm.record(start.elapsed().as_nanos());
    }

    let metrics = serde_json::json!({
        "json_parse_ms": json_parse.to_json(),
        "classification_load_ms": classification_load.to_json(),
        "parg_artifact_ms": parg_artifact.to_json(),
        "grammar_build_ms": grammar_build.to_json(),
        "analysis_warm_ms": analysis_warm.to_json(),
        "loaded_grammar_ms": loaded_grammar.to_json(),
        "first_parse_warm_ms": first_parse_warm.to_json(),
    });

    Some(serde_json::json!({
        "language": language,
        "entry": entry,
        "iterations": iterations,
        "artifacts": {
            "package_bytes": package_bytes,
            "grammar_bytes": grammar_bytes,
            "semantics_bytes": semantics_bytes,
            "total_bytes": package_bytes + grammar_bytes + semantics_bytes,
            "grammar_lint_bytes": lint_bytes,
        },
        "fastpath_supported": fastpath_supported,
        "metrics_ms": metrics,
    }))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let default_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts");
    let dir = args.first().map(PathBuf::from).unwrap_or(default_dir);
    let iterations: usize = args
        .get(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(7);
    let languages: Vec<String> = if args.len() > 2 {
        args[2..].to_vec()
    } else {
        vec!["json".to_string(), "express".to_string()]
    };

    let mut results = Vec::new();
    for language in &languages {
        if let Some(result) = bench_language(&dir, language, iterations) {
            results.push(result);
        }
    }
    let report = serde_json::json!({
        "kind": "semalume.load-budget",
        "engine": "semalume-rs",
        "runtime_version": env!("CARGO_PKG_VERSION"),
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "target": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "artifacts_dir": dir.display().to_string(),
        "iterations": iterations,
        "languages": results,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("serialize report")
    );
}
