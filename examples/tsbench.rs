//! Tree-sitter JSON parse benchmark baseline (dev-dependency example).
//! Usage: tsbench INPUT ITERATIONS

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: tsbench INPUT ITERATIONS");
        std::process::exit(64);
    }
    let input = std::fs::read(&args[1]).expect("input");
    let iterations: usize = args[2].parse().expect("iterations");
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_json::LANGUAGE.into())
        .expect("language");
    // Warm up.
    for _ in 0..3 {
        let tree = parser.parse(&input, None).expect("parse");
        std::hint::black_box(tree.root_node());
    }
    let mut nodes = 0usize;
    let start = std::time::Instant::now();
    for _ in 0..iterations {
        let tree = parser.parse(&input, None).expect("parse");
        let root = tree.root_node();
        nodes = root.descendant_count();
        std::hint::black_box(root.has_error());
    }
    let elapsed = start.elapsed().as_nanos();
    println!(
        "{{\"engine\":\"tree-sitter-json\",\"iterations\":{},\"elapsed_ns\":{},\"tokens\":{},\"bytes\":{}}}",
        iterations,
        elapsed,
        nodes,
        input.len()
    );
}
