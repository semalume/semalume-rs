use std::path::PathBuf;

use semalume::{canonical, semstream, Lexicon};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn lexicon() -> Lexicon {
    let dir = root().join("build/artifacts/languages/json");
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(
            "json",
            &dir.join("json.parg.json"),
            &dir.join("json.smls.json"),
        )
        .unwrap();
    lexicon
}

#[test]
fn semantic_stream_has_source_identity_and_provenance() {
    let lexicon = lexicon();
    let input = r#"{"a": 1}"#;
    let stream = lexicon.tokenize("json", None, input).unwrap();
    let loaded = lexicon.language("json").unwrap();
    let value = semstream::semantic_stream_value(
        &stream,
        input,
        &loaded.classification,
        &loaded.grammar,
    );
    assert_eq!(value["kind"], semstream::KIND);
    assert_eq!(value["schema_version"], "1.0.0");
    assert_eq!(value["language"], "json");
    assert_eq!(value["entry"], "main");
    assert_eq!(value["source"]["encoding"], "utf-8");
    assert_eq!(value["source"]["byte_length"], input.len() as u64);
    assert_eq!(value["provenance"]["grammar_checksum"], loaded.grammar.checksum);
    assert_eq!(
        value["provenance"]["grammar_source_hash"],
        loaded.grammar.source_hash
    );
    assert_eq!(
        value["provenance"]["semantics_checksum"],
        loaded.classification.checksum
    );
    assert_eq!(
        value["provenance"]["semantics_source_hash"],
        loaded.classification.source.hash
    );
    assert_eq!(
        value["provenance"]["vocabulary_version"],
        loaded.classification.vocabulary_version
    );
    assert_eq!(value["provenance"]["engine_name"], "semalume-rs");
    let id = value["id"].as_str().unwrap();
    assert!(id.starts_with("sha256:"));
    assert_eq!(id, canonical::checksum(&value, &["id"]));
    let tokens = value["tokens"].as_array().unwrap();
    let mut cursor = 0usize;
    for token in tokens {
        assert_eq!(token["offset"].as_u64().unwrap() as usize, cursor);
        let length = token["length"].as_u64().unwrap() as usize;
        assert!(length > 0);
        cursor += length;
    }
    assert_eq!(cursor, input.len());
    let canonical_json = semstream::semantic_stream_canonical_json(
        &stream,
        input,
        &loaded.classification,
        &loaded.grammar,
    );
    assert!(canonical_json.starts_with("{\"diagnostics\":["));
    assert!(canonical_json.contains("\"kind\":\"semalume.semantic-stream\""));
}
