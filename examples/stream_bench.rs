//! Streaming chunk benchmark: compares Semalume's stateful
//! `StreamingTokenizer::append` against restart-per-chunk full-prefix
//! tokenization (the Shiki-style baseline) on an LLM-fence style growing code
//! body fed in fixed-size chunks.
//!
//! Usage: stream_bench --grammar PATH --classification PATH --language LANG \
//!   --input FILE [--chunk-bytes N] [--rounds N] [--warmup N]
//!
//! Token equivalence between the stateful session and full-prefix
//! tokenization is verified after every chunk of the first (warmup) round.
//! Output is a JSON document consumed by grammars/tools/benchmark_competitive.rb.

use std::fs;
use std::time::Instant;

use semalume::streaming::StreamingTokenizer;
use semalume::Lexicon;
use serde_json::json;

fn arg(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("--{name}");
    args.iter()
        .position(|value| value == &prefix)
        .and_then(|index| args.get(index + 1).cloned())
}

fn chunks(input: &str, size: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (offset, _character) in input.char_indices() {
        if offset > start && offset - start >= size {
            out.push(&input[start..offset]);
            start = offset;
        }
    }
    if start < input.len() {
        out.push(&input[start..]);
    }
    out
}

fn load_lexicon(grammar: &str, classification: &str, language: &str) -> Lexicon {
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_from_json(language, grammar, classification)
        .expect("load language artifacts");
    lexicon
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let grammar = arg(&args, "grammar").expect("--grammar PATH");
    let classification = arg(&args, "classification").expect("--classification PATH");
    let language = arg(&args, "language").unwrap_or_else(|| "json".to_string());
    let input_path = arg(&args, "input").expect("--input FILE");
    let chunk_bytes: usize = arg(&args, "chunk-bytes")
        .and_then(|value| value.parse().ok())
        .filter(|value: &usize| *value > 0)
        .unwrap_or(512);
    let rounds: usize = arg(&args, "rounds")
        .and_then(|value| value.parse().ok())
        .filter(|value: &usize| *value > 0)
        .unwrap_or(3);
    let warmup: usize = arg(&args, "warmup")
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);

    let grammar_text = fs::read_to_string(&grammar).expect("read grammar");
    let classification_text = fs::read_to_string(&classification).expect("read classification");
    let input = fs::read_to_string(&input_path).expect("read input");
    let chunk_list = chunks(&input, chunk_bytes);
    let reference = load_lexicon(&grammar_text, &classification_text, &language);

    // Stateful append: one StreamingTokenizer session per round, chunks appended
    // with lexer state carried between chunks.
    let mut parity_verified = true;
    let mut parity_checks = 0usize;
    let mut stateful_chunk = Vec::new();
    let mut stateful_totals = Vec::new();
    let mut stateful_ttfts = Vec::new();
    let mut stateful_tokens = 0usize;
    for round in 0..(warmup + rounds) {
        let record = round >= warmup;
        let mut session = StreamingTokenizer::new(
            load_lexicon(&grammar_text, &classification_text, &language),
            &language,
            None,
        );
        let verify = round == 0;
        let mut prefix = String::new();
        let mut total = 0.0f64;
        let mut ttft: Option<f64> = None;
        let mut count = 0usize;
        for chunk in &chunk_list {
            let start = Instant::now();
            session.append(chunk).expect("append chunk");
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            total += elapsed;
            if ttft.is_none() {
                ttft = Some(total);
            }
            if record {
                stateful_chunk.push(round4(elapsed));
            }
            prefix.push_str(chunk);
            count = session
                .tokens()
                .map(|stream| stream.tokens.len())
                .unwrap_or(0);
            if verify {
                let full = reference
                    .tokenize(&language, None, &prefix)
                    .expect("full prefix tokenize");
                let streamed = session.tokens().map(|stream| stream.canonical_json());
                if streamed != Some(full.canonical_json()) {
                    parity_verified = false;
                }
                parity_checks += 1;
            }
        }
        if record {
            stateful_totals.push(round4(total));
            stateful_ttfts.push(round4(ttft.unwrap_or(total)));
        }
        stateful_tokens = count;
    }

    // Restart per chunk: re-tokenize the whole growing prefix every chunk.
    let mut restart_chunk = Vec::new();
    let mut restart_totals = Vec::new();
    let mut restart_ttfts = Vec::new();
    let mut restart_tokens = 0usize;
    for round in 0..(warmup + rounds) {
        let record = round >= warmup;
        let mut prefix = String::new();
        let mut total = 0.0f64;
        let mut ttft: Option<f64> = None;
        let mut count = 0usize;
        for chunk in &chunk_list {
            prefix.push_str(chunk);
            let start = Instant::now();
            let stream = reference
                .tokenize(&language, None, &prefix)
                .expect("restart tokenize");
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            total += elapsed;
            if ttft.is_none() {
                ttft = Some(total);
            }
            if record {
                restart_chunk.push(round4(elapsed));
            }
            count = stream.tokens.len();
        }
        if record {
            restart_totals.push(round4(total));
            restart_ttfts.push(round4(ttft.unwrap_or(total)));
        }
        restart_tokens = count;
    }

    let output = json!({
        "engine": "semalume-rs-streaming",
        "kind": "streaming_tokenizer",
        "language": language,
        "chunk_bytes": chunk_bytes,
        "chunks": chunk_list.len(),
        "rounds": rounds,
        "warmup": warmup,
        "input_bytes": input.len(),
        "parity_verified": parity_verified,
        "parity_checks": parity_checks,
        "stateful_append": {
            "chunk_samples_ms": stateful_chunk,
            "round_total_ms": stateful_totals,
            "ttft_samples_ms": stateful_ttfts,
            "tokens": stateful_tokens
        },
        "restart_per_chunk": {
            "chunk_samples_ms": restart_chunk,
            "round_total_ms": restart_totals,
            "ttft_samples_ms": restart_ttfts,
            "tokens": restart_tokens
        }
    });
    println!("{}", serde_json::to_string(&output).unwrap_or_default());
}
