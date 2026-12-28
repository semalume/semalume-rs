//! Tree-sitter parse benchmark baseline (dev-dependency example).
//! Usage: tsbench [--language LANG] INPUT ITERATIONS [WARMUP]
//!
//! The legacy positional form defaults to JSON so existing callers keep
//! working; the competitive benchmark passes `--language` explicitly and
//! records unsupported languages as skips.

fn language_for(name: &str) -> Option<tree_sitter::Language> {
    match name {
        "json" => Some(tree_sitter_json::LANGUAGE.into()),
        "javascript" => Some(tree_sitter_javascript::LANGUAGE.into()),
        "python" => Some(tree_sitter_python::LANGUAGE.into()),
        "ruby" => Some(tree_sitter_ruby::LANGUAGE.into()),
        "html" => Some(tree_sitter_html::LANGUAGE.into()),
        "css" => Some(tree_sitter_css::LANGUAGE.into()),
        "markdown" => Some(tree_sitter_md_025::LANGUAGE.into()),
        _ => None,
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut language = "json".to_string();
    let first = args.next().unwrap_or_default();
    let input_path = if first == "--language" {
        language = args.next().expect("--language LANG");
        args.next().expect("INPUT")
    } else {
        first
    };
    if input_path.is_empty() {
        eprintln!("usage: tsbench [--language LANG] INPUT ITERATIONS [WARMUP]");
        std::process::exit(64);
    }
    let input = std::fs::read(&input_path).unwrap_or_else(|error| {
        eprintln!("tsbench: cannot read {input_path}: {error}");
        std::process::exit(65);
    });
    let iterations: usize = args
        .next()
        .expect("ITERATIONS")
        .parse()
        .expect("iterations must be an integer");
    let warmup: usize = args
        .next()
        .map(|value| value.parse().expect("warmup must be an integer"))
        .unwrap_or(3);
    let Some(tree_sitter_language) = language_for(&language) else {
        eprintln!("tsbench: unsupported language: {language}");
        std::process::exit(66);
    };

    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_language)
        .expect("set tree-sitter language");
    for _ in 0..warmup {
        let tree = parser.parse(&input, None).expect("parse");
        std::hint::black_box(tree.root_node());
    }
    let mut nodes = 0usize;
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = std::time::Instant::now();
        let tree = parser.parse(&input, None).expect("parse");
        let root = tree.root_node();
        nodes = root.descendant_count();
        std::hint::black_box(root.has_error());
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let output = serde_json::json!({
        "engine": format!("tree-sitter-{language}"),
        "kind": "parser",
        "method": "in_process_warm",
        "language": language,
        "warmup": warmup,
        "samples_ms": samples,
        "tokens": nodes,
        "input_bytes": input.len(),
    });
    println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
}
