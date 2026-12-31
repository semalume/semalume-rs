//! Streaming semantic-token example for LLM output fences and live edits.
//!
//! Usage: streaming_fences GRAMMAR_JSON CLASSIFICATION_JSON INPUT_FILE
//!
//! Appends the input in small line chunks, checks token equivalence against a
//! full tokenize after every chunk, then applies one editor-style identifier
//! replacement and prints the final checkpoint.

use semalume::streaming::StreamingTokenizer;
use semalume::Lexicon;

fn load(grammar: &str, classification: &str, language: &str) -> Lexicon {
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_from_json(
            language,
            &std::fs::read_to_string(grammar).expect("read grammar"),
            &std::fs::read_to_string(classification).expect("read classification"),
        )
        .expect("load language");
    lexicon
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: streaming_fences GRAMMAR_JSON CLASSIFICATION_JSON INPUT_FILE");
        std::process::exit(64);
    }
    let language = serde_json::from_str::<serde_json::Value>(
        &std::fs::read_to_string(&args[2]).expect("read classification"),
    )
    .ok()
    .and_then(|value| value.get("language").and_then(|item| item.as_str()).map(str::to_string))
    .unwrap_or_else(|| "language".to_string());
    let input = std::fs::read_to_string(&args[3]).expect("read input");
    let mut session = StreamingTokenizer::new(
        load(&args[1], &args[2], &language),
        &language,
        None,
    );
    let reference = load(&args[1], &args[2], &language);
    for line in input.split_inclusive('\n') {
        session.append(line).expect("append chunk");
        let full = reference
            .tokenize(&language, None, session.text())
            .expect("full tokenize");
        assert_eq!(
            session.tokens().expect("stream").canonical_json(),
            full.canonical_json(),
            "streaming tokens diverge from full tokenization"
        );
    }
    if let Some(offset) = session.text().find("name") {
        session
            .replace_range(offset, offset + 4, "label")
            .expect("editor replacement");
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&session.state_value()).expect("serialize state")
    );
}
