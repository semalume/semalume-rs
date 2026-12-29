//! Compiled-plan vs interpreter benchmark with startup and phase breakdown.
//!
//! Single-language mode:
//!   cargo run --release --example compiled_bench -- --language json \
//!     --grammar PATH --classification PATH --input FILE [--plan FILE]
//!
//! Top-language mode (default when no explicit input paths are given):
//!   cargo run --release --example compiled_bench -- \
//!     --artifacts ../build/artifacts --inputs ../grammars/benchmarks/competitive \
//!     --plan-dir src/compiled/plans --iterations 10 --warmup 2
//!
//! Emits JSON with p50/p95/p99 latency for plan load (startup), compiled
//! tokenization, interpreter tokenization, and compiled parse vs binding phases.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use semalume::compiled::CompiledPlan;
use semalume::{Lexicon, TokenizeBackend};
use serde_json::json;

#[cfg(unix)]
mod cpu_clock {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    #[cfg(target_os = "macos")]
    const CLOCK_THREAD_CPUTIME_ID: i32 = 16;
    #[cfg(not(target_os = "macos"))]
    const CLOCK_THREAD_CPUTIME_ID: i32 = 3;

    extern "C" {
        fn clock_gettime(clock_id: i32, tp: *mut Timespec) -> i32;
    }

    pub fn now_seconds() -> Option<f64> {
        let mut value = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let status = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut value) };
        (status == 0).then(|| value.tv_sec as f64 + value.tv_nsec as f64 / 1_000_000_000.0)
    }
}

#[cfg(not(unix))]
mod cpu_clock {
    pub fn now_seconds() -> Option<f64> {
        None
    }
}

fn cpu_elapsed_ms(start: Option<f64>) -> Option<f64> {
    Some((cpu_clock::now_seconds()? - start?) * 1000.0)
}

const TOP_LANGUAGES: &[&str] = &[
    "json",
    "markdown",
    "adoc",
    "ruby",
    "python",
    "html",
    "css",
    "javascript",
];

fn arg(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("--{name}");
    args.iter()
        .position(|value| value == &prefix)
        .and_then(|index| args.get(index + 1).cloned())
}

fn percentile(values: &[f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let index = ((sorted.len() - 1) as f64 * fraction).round() as usize;
    sorted[index]
}

fn round4(value: f64) -> f64 {
    (value * 10000.0).round() / 10000.0
}

fn summarize(samples: &[f64]) -> serde_json::Value {
    json!({
        "p50_ms": round4(percentile(samples, 0.50)),
        "p95_ms": round4(percentile(samples, 0.95)),
        "p99_ms": round4(percentile(samples, 0.99)),
        "samples_ms": samples.iter().map(|value| round4(*value)).collect::<Vec<_>>(),
    })
}

fn default_competitive_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .join("grammars")
        .join("benchmarks")
        .join("competitive")
}

fn resolve_input(inputs_dir: &Path, language: &str, kind: &str) -> PathBuf {
    let preferred = inputs_dir.join(format!("{language}-{kind}.txt"));
    if preferred.is_file() {
        return preferred;
    }
    inputs_dir.join(format!("{language}-corpus.txt"))
}

#[allow(clippy::too_many_arguments)]
fn benchmark_language(
    language: &str,
    grammar: &Path,
    classification: &Path,
    plan_path: &Path,
    input_path: &Path,
    iterations: usize,
    warmup: usize,
) -> serde_json::Value {
    let input = fs::read_to_string(input_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", input_path.display()));
    let plan_text = fs::read_to_string(plan_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", plan_path.display()));

    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_with_embedded(language, grammar, classification)
        .unwrap_or_else(|error| panic!("load interpreter {language}: {error}"));
    lexicon
        .load_compiled_plan(plan_path)
        .unwrap_or_else(|error| panic!("load compiled plan {}: {error}", plan_path.display()));
    let plan = CompiledPlan::from_json(&plan_text)
        .unwrap_or_else(|error| panic!("parse compiled plan {}: {error}", plan_path.display()));

    let compiled = lexicon
        .tokenize_with_backend(language, None, &input, TokenizeBackend::Compiled)
        .unwrap_or_else(|error| panic!("compiled tokenize {language}: {error}"));
    let interpreter = lexicon
        .tokenize_with_backend(language, None, &input, TokenizeBackend::Interpreter)
        .unwrap_or_else(|error| panic!("interpreter tokenize {language}: {error}"));
    assert_eq!(
        compiled.canonical_json(),
        interpreter.canonical_json(),
        "compiled and interpreter streams must match for {language}"
    );

    for _ in 0..warmup {
        let _ = lexicon
            .tokenize_with_backend(language, None, &input, TokenizeBackend::Compiled)
            .expect("compiled warmup");
        let _ = lexicon
            .tokenize_with_backend(language, None, &input, TokenizeBackend::Interpreter)
            .expect("interpreter warmup");
        let _ = plan
            .profile_tokenize(language, None, &input)
            .expect("profile warmup");
    }

    let mut plan_load_samples = Vec::with_capacity(iterations);
    let mut compiled_samples = Vec::with_capacity(iterations);
    let mut interpreter_samples = Vec::with_capacity(iterations);
    let mut plan_load_cpu = Vec::with_capacity(iterations);
    let mut compiled_cpu = Vec::with_capacity(iterations);
    let mut interpreter_cpu = Vec::with_capacity(iterations);
    let mut parse_samples = Vec::with_capacity(iterations);
    let mut binding_samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let cpu = cpu_clock::now_seconds();
        let loaded = CompiledPlan::from_json(&plan_text).expect("plan load");
        std::hint::black_box(loaded.language(language).is_some());
        plan_load_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        if let Some(value) = cpu_elapsed_ms(cpu) {
            plan_load_cpu.push(value);
        }

        let start = Instant::now();
        let cpu = cpu_clock::now_seconds();
        let stream = lexicon
            .tokenize_with_backend(language, None, &input, TokenizeBackend::Compiled)
            .expect("compiled tokenize");
        std::hint::black_box(stream.tokens.len());
        compiled_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        if let Some(value) = cpu_elapsed_ms(cpu) {
            compiled_cpu.push(value);
        }

        let start = Instant::now();
        let cpu = cpu_clock::now_seconds();
        let stream = lexicon
            .tokenize_with_backend(language, None, &input, TokenizeBackend::Interpreter)
            .expect("interpreter tokenize");
        std::hint::black_box(stream.tokens.len());
        interpreter_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        if let Some(value) = cpu_elapsed_ms(cpu) {
            interpreter_cpu.push(value);
        }

        let (_, profile) = plan
            .profile_tokenize(language, None, &input)
            .expect("profile tokenize");
        parse_samples.push(profile.parse_ms);
        binding_samples.push(profile.binding_ms);
    }

    let compiled_p50 = percentile(&compiled_samples, 0.50);
    let interpreter_p50 = percentile(&interpreter_samples, 0.50);
    let mut output = json!({
        "language": language,
        "input_bytes": input.len(),
        "tokens": compiled.tokens.len(),
        "diagnostics": compiled.diagnostics.len(),
        "iterations": iterations,
        "warmup": warmup,
        "plan_load": summarize(&plan_load_samples),
        "compiled_tokenize": summarize(&compiled_samples),
        "interpreter_tokenize": summarize(&interpreter_samples),
        "compiled_parse_phase": summarize(&parse_samples),
        "compiled_binding_phase": summarize(&binding_samples),
        "speedup_p50": round4(interpreter_p50 / compiled_p50),
        "grammar": grammar.display().to_string(),
        "classification": classification.display().to_string(),
        "plan": plan_path.display().to_string(),
        "input": input_path.display().to_string(),
    });
    if !compiled_cpu.is_empty() && !interpreter_cpu.is_empty() {
        output["plan_load_cpu"] = summarize(&plan_load_cpu);
        output["compiled_tokenize_cpu"] = summarize(&compiled_cpu);
        output["interpreter_tokenize_cpu"] = summarize(&interpreter_cpu);
        output["speedup_cpu_p50"] = json!(round4(
            percentile(&interpreter_cpu, 0.50) / percentile(&compiled_cpu, 0.50)
        ));
    }
    output
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let iterations: usize = arg(&args, "iterations")
        .and_then(|value| value.parse().ok())
        .unwrap_or(10);
    let warmup: usize = arg(&args, "warmup")
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);
    let uses_explicit_paths = arg(&args, "grammar").is_some()
        || arg(&args, "classification").is_some()
        || arg(&args, "input").is_some()
        || arg(&args, "plan").is_some();

    let plan_dir = arg(&args, "plan-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/compiled/plans"));
    let artifacts_dir = arg(&args, "artifacts")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("repository root")
                .join("build/artifacts")
        });
    let inputs_dir = arg(&args, "inputs")
        .map(PathBuf::from)
        .unwrap_or_else(default_competitive_dir);
    let input_kind = arg(&args, "input-kind").unwrap_or_else(|| "large".to_string());

    if uses_explicit_paths {
        let language = arg(&args, "language").unwrap_or_else(|| "json".to_string());
        let grammar = PathBuf::from(arg(&args, "grammar").expect("--grammar PATH"));
        let classification =
            PathBuf::from(arg(&args, "classification").expect("--classification PATH"));
        let input_path = PathBuf::from(arg(&args, "input").expect("--input FILE"));
        let plan_path = arg(&args, "plan")
            .map(PathBuf::from)
            .unwrap_or_else(|| plan_dir.join(format!("{language}.json")));
        let result = benchmark_language(
            &language,
            &grammar,
            &classification,
            &plan_path,
            &input_path,
            iterations,
            warmup,
        );
        println!(
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_default()
        );
        return;
    }

    let languages: Vec<String> = arg(&args, "languages")
        .map(|value| {
            value
                .split(',')
                .map(|item| item.trim().to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_else(|| {
            TOP_LANGUAGES
                .iter()
                .map(|value| (*value).to_string())
                .collect()
        });
    let mut results = Vec::with_capacity(languages.len());
    for language in &languages {
        let dir = artifacts_dir.join("languages").join(language);
        let grammar = dir.join(format!("{language}.parg.json"));
        let classification = dir.join(format!("{language}.smls.json"));
        let plan_path = plan_dir.join(format!("{language}.json"));
        let input_path = resolve_input(&inputs_dir, language, &input_kind);
        results.push(benchmark_language(
            language,
            &grammar,
            &classification,
            &plan_path,
            &input_path,
            iterations,
            warmup,
        ));
    }
    let output = json!({
        "iterations": iterations,
        "warmup": warmup,
        "results": results,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&output).unwrap_or_default()
    );
}
