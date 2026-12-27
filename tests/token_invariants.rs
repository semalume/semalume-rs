use std::path::PathBuf;

use semalume::Lexicon;

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn json_lexicon() -> Option<Lexicon> {
    let dir = workspace().join("build/artifacts/languages/json");
    let grammar = dir.join("json.parg.json");
    let classification = dir.join("json.smls.json");
    if !grammar.is_file() || !classification.is_file() {
        eprintln!("skipping token invariants: json artifacts are not present");
        return None;
    }
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language("json", &grammar, &classification)
        .expect("load json");
    Some(lexicon)
}

fn assert_stream_invariants(lexicon: &Lexicon, input: &str) {
    let first = lexicon.tokenize("json", None, input).expect("tokenize");
    let second = lexicon.tokenize("json", None, input).expect("tokenize again");
    assert_eq!(first.to_value(), second.to_value(), "tokenization must be deterministic");
    let mut cursor = 0usize;
    for token in &first.tokens {
        assert!(token.offset >= cursor, "token overlap at {}", token.offset);
        assert!(input.get(token.offset..token.offset + token.length).is_some(), "token out of bounds");
        cursor = token.offset + token.length;
    }
    assert_eq!(cursor, input.len(), "tokens must cover the input exactly");
    for diagnostic in &first.diagnostics {
        if let Some(offset) = diagnostic.offset {
            assert!(offset <= input.len(), "diagnostic offset out of bounds");
        }
    }
}

fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state
}

#[test]
fn generated_json_inputs_reconstruct_and_are_deterministic() {
    let Some(lexicon) = json_lexicon() else {
        return;
    };
    let seeds = [
        "{}",
        "[]",
        " \t\r\n",
        "{\"a\":1}",
        "{\"unicode\":\"é😀\",\"nested\":{\"x\":[true,false,null]}}",
        "{\"broken\":[1,2,}",
        "{\"a\":\n\u{feff}",
    ];
    for input in seeds {
        assert_stream_invariants(&lexicon, input);
    }
    let mut state = 0x9e3779b97f4a7c15u64;
    let fragments = [
        "{", "}", "[", "]", ",", ":", "\"x\"", "1", "true", "false", "null", " ", "\n", "é",
    ];
    for _ in 0..64 {
        let length = (lcg(&mut state) % 80) as usize;
        let mut input = String::new();
        for _ in 0..length {
            let index = (lcg(&mut state) as usize) % fragments.len();
            input.push_str(fragments[index]);
        }
        assert_stream_invariants(&lexicon, &input);
    }
}

#[test]
fn generated_batch_inputs_match_sequential_output() {
    let Some(lexicon) = json_lexicon() else {
        return;
    };
    let inputs = [
        "{\"a\": [1, 2, 3]}",
        "{\"unicode\": \"é😀\"}",
        "{\"broken\": [1, }",
        "{}",
    ];
    let requests: Vec<(&str, Option<&str>, &str)> = inputs
        .iter()
        .map(|input| ("json", None, *input))
        .collect();
    let sequential: Vec<_> = requests
        .iter()
        .map(|(language, entry, input)| lexicon.tokenize(language, *entry, input).unwrap())
        .collect();
    let batch = lexicon.tokenize_batch(&requests);
    assert_eq!(batch.len(), sequential.len());
    for (index, result) in batch.into_iter().enumerate() {
        assert_eq!(result.unwrap().to_value(), sequential[index].to_value(), "batch {index}");
    }
}
