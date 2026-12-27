//! Classification binding lookup microbenchmark: compares the precompiled
//! path/rule index with a linear scan over the same binding list.
//! Usage: binding_bench CLASSIFICATION_JSON [ITERATIONS]

use std::path::Path;
use std::time::Instant;

use semalume::artifact::ClassificationArtifact;
use serde_json::json;

fn linear_bind(
    artifact: &ClassificationArtifact,
    path: &str,
    capture: &str,
) -> (String, Vec<String>) {
    let mut chosen: Option<(&semalume::artifact::Binding, u8)> = None;
    for binding in &artifact.bindings {
        let score = if binding.kind == "path" && binding.selector == path {
            2
        } else if binding.kind == "rule" && binding.selector == capture {
            1
        } else {
            0
        };
        if score == 0 {
            continue;
        }
        match chosen {
            Some((_, best)) if best >= score => {}
            _ => chosen = Some((binding, score)),
        }
    }
    match chosen {
        Some((binding, _)) => {
            let mut modifiers = binding.modifiers.clone();
            modifiers.sort();
            modifiers.dedup();
            (binding.role.clone(), modifiers)
        }
        None => {
            let mut modifiers = artifact.defaults.modifiers.clone();
            modifiers.sort();
            modifiers.dedup();
            (artifact.defaults.role.clone(), modifiers)
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 || args.len() > 3 {
        eprintln!("usage: binding_bench CLASSIFICATION_JSON [ITERATIONS]");
        std::process::exit(64);
    }
    let artifact = ClassificationArtifact::load(Path::new(&args[1])).expect("load classification");
    let iterations: usize = args.get(2).and_then(|value| value.parse().ok()).unwrap_or(200_000);
    let mut queries: Vec<(String, String)> = artifact
        .bindings
        .iter()
        .map(|binding| {
            if binding.kind == "path" {
                (binding.selector.clone(), String::new())
            } else {
                (String::new(), binding.selector.clone())
            }
        })
        .collect();
    queries.push(("__missing_path__".to_string(), "__missing_capture__".to_string()));

    let indexed_start = Instant::now();
    for _ in 0..iterations {
        for (path, capture) in &queries {
            std::hint::black_box(artifact.bind_role(path, capture));
        }
    }
    let indexed_ms = indexed_start.elapsed().as_secs_f64() * 1000.0;

    let linear_start = Instant::now();
    for _ in 0..iterations {
        for (path, capture) in &queries {
            std::hint::black_box(linear_bind(&artifact, path, capture));
        }
    }
    let linear_ms = linear_start.elapsed().as_secs_f64() * 1000.0;

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "engine": "semalume-rs",
            "bindings": artifact.bindings.len(),
            "queries_per_iteration": queries.len(),
            "iterations": iterations,
            "indexed_ms": indexed_ms,
            "linear_ms": linear_ms,
            "speedup": linear_ms / indexed_ms.max(f64::EPSILON),
        }))
        .unwrap_or_default()
    );
}
