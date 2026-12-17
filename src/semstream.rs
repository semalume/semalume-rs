//! Semantic stream model (SML 6): derived, presentation-neutral classification
//! output with source identity and provenance pins.

use serde_json::{json, Map, Value};

use crate::artifact::{ClassificationArtifact, LoadedGrammar};
use crate::canonical;
use crate::tokenize::TokenStream;

pub const KIND: &str = "semalume.semantic-stream";
pub const SCHEMA_VERSION: &str = "1.0.0";
pub const ENGINE_NAME: &str = "semalume-rs";
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

fn sha256_prefixed(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(8 + digest.len() * 2);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Builds the semantic stream model value for a tokenized source together with
/// the loaded semantics/grammar provenance pins (SML 6).
pub fn semantic_stream_value(
    stream: &TokenStream,
    input: &str,
    classification: &ClassificationArtifact,
    grammar: &LoadedGrammar,
) -> Value {
    let tokens: Vec<Value> = stream
        .tokens
        .iter()
        .map(|token| {
            let mut map = Map::new();
            map.insert("offset".into(), Value::from(token.offset as u64));
            map.insert("length".into(), Value::from(token.length as u64));
            map.insert("line".into(), Value::from(token.line as u64));
            map.insert("column".into(), Value::from(token.column as u64));
            map.insert("role".into(), Value::String(token.role.clone()));
            map.insert(
                "modifiers".into(),
                Value::Array(
                    token
                        .modifiers
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
            if let Some(language) = &token.language {
                map.insert("language".into(), Value::String(language.clone()));
            }
            Value::Object(map)
        })
        .collect();
    let diagnostics: Vec<Value> = stream
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.to_value())
        .collect();
    let mut content = Map::new();
    content.insert("kind".into(), Value::String(KIND.into()));
    content.insert(
        "schema_version".into(),
        Value::String(SCHEMA_VERSION.into()),
    );
    content.insert("language".into(), Value::String(stream.language.clone()));
    content.insert("entry".into(), Value::String(stream.entry.clone()));
    content.insert(
        "source".into(),
        json!({
            "encoding": "utf-8",
            "byte_length": input.len() as u64,
            "sha256": sha256_prefixed(input.as_bytes()),
        }),
    );
    content.insert(
        "provenance".into(),
        json!({
            "grammar_checksum": grammar.checksum.clone(),
            "grammar_source_hash": grammar.source_hash.clone(),
            "semantics_checksum": classification.checksum.clone(),
            "semantics_source_hash": classification.source.hash.clone(),
            "vocabulary_version": classification.vocabulary_version.clone(),
            "engine_name": ENGINE_NAME,
            "engine_version": ENGINE_VERSION,
        }),
    );
    content.insert("tokens".into(), Value::Array(tokens));
    content.insert("diagnostics".into(), Value::Array(diagnostics));
    let mut value = Value::Object(content);
    let id = canonical::checksum(&value, &["id"]);
    if let Value::Object(map) = &mut value {
        map.insert("id".into(), Value::String(id));
    }
    value
}

pub fn semantic_stream_canonical_json(
    stream: &TokenStream,
    input: &str,
    classification: &ClassificationArtifact,
    grammar: &LoadedGrammar,
) -> String {
    canonical::canonical_json(&semantic_stream_value(
        stream,
        input,
        classification,
        grammar,
    ))
}
