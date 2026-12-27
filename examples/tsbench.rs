//! Tree-sitter JSON parse benchmark baseline (dev-dependency example).
//! Usage: tsbench INPUT ITERATIONS [WARMUP]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 || args.len() > 4 {
        eprintln!("usage: tsbench INPUT ITERATIONS [WARMUP]");
        std::process::exit(64);
    }
    let input = std::fs::read(&args[1]).expect("input");
    let iterations: usize = args[2].parse().expect("iterations");
    let warmup: usize = args.get(3).map(|value| value.parse().expect("warmup")).unwrap_or(3);
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_json::LANGUAGE.into())
        .expect("language");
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
        "engine": "tree-sitter-json",
        "kind": "parser",
        "method": "in_process_warm",
        "warmup": warmup,
        "samples_ms": samples,
        "tokens": nodes,
        "input_bytes": input.len(),
    });
    println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
}
