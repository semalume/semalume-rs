#![cfg(feature = "compiled")]

use std::path::PathBuf;

use semalume::{Lexicon, TokenizeBackend};
use serde_json::Value;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn load_json() -> Option<Lexicon> {
    let dir = root().join("build/artifacts/languages/json");
    let grammar = dir.join("json.parg.json");
    let classification = dir.join("json.smls.json");
    if !grammar.is_file() || !classification.is_file() {
        return None;
    }
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language("json", &grammar, &classification)
        .expect("load json");
    Some(lexicon)
}

#[test]
fn compiled_json_matches_interpreter_with_fallback() {
    let Some(lexicon) = load_json() else {
        eprintln!("skipping compiled backend test: json artifacts are not present");
        return;
    };
    let fixture_path = root().join("grammars/conformance/token-stream.json");
    if !fixture_path.is_file() {
        eprintln!("skipping compiled backend test: shared fixture is not present");
        return;
    }
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path).unwrap()).unwrap();
    let mut compiled_ok = 0;
    let mut fallback = 0;
    for vector in fixture["vectors"].as_array().unwrap() {
        if vector["language"] != "json" {
            continue;
        }
        let input = vector["input"].as_str().unwrap();
        let auto = lexicon
            .tokenize_with_backend("json", None, input, TokenizeBackend::Auto)
            .expect("auto tokenize");
        let interpreter = lexicon
            .tokenize_with_backend("json", None, input, TokenizeBackend::Interpreter)
            .expect("interpreter tokenize");
        assert_eq!(
            auto.to_value(),
            interpreter.to_value(),
            "auto/interpreter mismatch for {}",
            vector["name"]
        );
        match lexicon.tokenize_with_backend("json", None, input, TokenizeBackend::Compiled) {
            Ok(compiled) => {
                assert_eq!(
                    compiled.to_value(),
                    interpreter.to_value(),
                    "compiled/interpreter mismatch for {}",
                    vector["name"]
                );
                compiled_ok += 1;
            }
            Err(_) => fallback += 1,
        }
    }
    assert!(compiled_ok > 0, "compiled backend never engaged");
    assert!(
        fallback > 0,
        "expected at least one malformed fallback vector"
    );
}
