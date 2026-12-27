use std::path::PathBuf;

use semalume::Lexicon;
use serde_json::{json, Value};

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn project_diagnostic(diagnostic: &Value) -> Value {
    let mut map = serde_json::Map::new();
    for key in [
        "code",
        "severity",
        "message",
        "offset",
        "endOffset",
        "line",
        "column",
        "endLine",
        "endColumn",
        "rule",
    ] {
        if let Some(value) = diagnostic.get(key) {
            if !value.is_null() {
                map.insert(key.to_string(), value.clone());
            }
        }
    }
    Value::Object(map)
}

#[test]
fn token_streams_match_the_shared_conformance_fixture() {
    let root = workspace();
    let fixture_path = root.join("grammars/conformance/token-stream.json");
    if !fixture_path.is_file() {
        eprintln!("skipping token-stream parity: fixture is not present at {fixture_path:?}");
        return;
    }
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(&fixture_path).unwrap()).unwrap();
    assert_eq!(fixture["kind"], "semalume.token-stream-conformance");
    let languages_dir = root.join("build/artifacts/languages");
    for vector in fixture["vectors"].as_array().unwrap() {
        let language = vector["language"].as_str().unwrap();
        let lang_dir = languages_dir.join(language);
        let grammar = lang_dir.join(format!("{language}.parg.json"));
        let classification = lang_dir.join(format!("{language}.smls.json"));
        if !grammar.is_file() || !classification.is_file() {
            eprintln!("skipping {}: artifacts are not present", vector["name"]);
            continue;
        }
        let mut lexicon = Lexicon::new();
        lexicon
            .load_language_with_embedded(language, &grammar, &classification)
            .expect("load language");
        let input = vector["input"].as_str().unwrap();
        let stream = lexicon.tokenize(language, None, input).expect("tokenize");
        let payload = stream.to_value();
        assert_eq!(
            payload["tokens"], vector["tokens"],
            "token parity failed for {}",
            vector["name"]
        );
        let diagnostics: Vec<Value> = payload["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .map(project_diagnostic)
            .collect();
        assert_eq!(
            Value::Array(diagnostics),
            vector["diagnostics"],
            "diagnostic parity failed for {}",
            vector["name"]
        );
        assert_eq!(
            payload["language"],
            json!(language),
            "language mismatch for {}",
            vector["name"]
        );
    }
}
