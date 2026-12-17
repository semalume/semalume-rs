use std::time::Instant;

use semalume::{ClassificationArtifact, Lexicon, LoadedGrammar};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        eprintln!("usage: bench GRAMMAR CLASSIFICATION INPUT ITERATIONS");
        std::process::exit(64);
    }
    let classification = ClassificationArtifact::load(std::path::Path::new(&args[2])).expect("classification");
    let grammar = LoadedGrammar::load(std::path::Path::new(&args[1])).expect("grammar");
    let language = classification.language.clone();
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_from_json(
            &language,
            &std::fs::read_to_string(&args[1]).expect("grammar read"),
            &std::fs::read_to_string(&args[2]).expect("classification read"),
        )
        .expect("load");
    let input = std::fs::read_to_string(&args[3]).expect("input");
    let iterations: usize = args[4].parse().expect("iterations");
    let mut tokens = 0usize;
    for _ in 0..5 {
        let stream = lexicon.tokenize(&language, None, &input).expect("warmup");
        tokens = stream.tokens.len();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        let stream = lexicon.tokenize(&language, None, &input).expect("tokenize");
        tokens = stream.tokens.len();
    }
    let elapsed = start.elapsed().as_nanos();
    println!(
        "{{\"engine\":\"rust\",\"iterations\":{},\"elapsed_ns\":{},\"tokens\":{},\"bytes\":{}}}",
        iterations,
        elapsed,
        tokens,
        input.len()
    );
}
