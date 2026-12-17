use std::path::PathBuf;

use semalume::format::{
    apply_edits, format_document, format_on_type, format_range, FormattingModel,
};
use semalume::Lexicon;

fn json_model() -> FormattingModel {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("formatting")
        .join("json.smlf.json");
    FormattingModel::load(&path).expect("load formatting model")
}

fn json_lexicon() -> Lexicon {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("languages")
        .join("json");
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(
            "json",
            &dir.join("json.parg.json"),
            &dir.join("json.smls.json"),
        )
        .expect("load json");
    lexicon
}

fn semantic_signature(stream: &semalume::TokenStream, text: &str) -> Vec<(String, String)> {
    stream
        .tokens
        .iter()
        .filter(|token| token.role != "whitespace")
        .map(|token| {
            (
                token.role.clone(),
                text[token.offset..token.offset + token.length].to_string(),
            )
        })
        .collect()
}

#[test]
fn format_document_is_idempotent_minimal_and_token_preserving() {
    let lexicon = json_lexicon();
    let model = json_model();
    let input = "{\n  \"a\": 1,\n\n  \"b\": [1,2,3],\n  \"c\": {\"d\" : 4}\n}\n";
    let stream = lexicon.tokenize("json", None, input).unwrap();
    let edits = format_document(&stream, input, &model).expect("format");
    assert!(!edits.is_empty());
    let formatted = apply_edits(input, &edits);
    assert_eq!(
        formatted,
        "{\n  \"a\": 1,\n\n  \"b\": [1, 2, 3],\n  \"c\": {\"d\": 4}\n}\n"
    );
    // Minimal edit: spans only from the first changed byte to the last.
    assert_eq!(edits.len(), 1);
    let first_diff = input
        .bytes()
        .zip(formatted.bytes())
        .position(|(a, b)| a != b)
        .unwrap();
    assert_eq!(edits[0].start, first_diff);

    // Token preservation: identical non-whitespace role/text sequence.
    let formatted_stream = lexicon.tokenize("json", None, &formatted).unwrap();
    assert_eq!(
        semantic_signature(&stream, input),
        semantic_signature(&formatted_stream, &formatted)
    );

    // Idempotence: formatting formatted text yields no edits.
    let again = format_document(&formatted_stream, &formatted, &model).expect("reformat");
    assert!(again.is_empty(), "expected no edits, got {again:?}");
}

#[test]
fn narrow_width_breaks_groups() {
    let lexicon = json_lexicon();
    let mut model = json_model();
    model.options.line_width = 20;
    let input = "{\"alpha\": [1, 2, 3], \"beta\": {\"gamma\": 4}}\n";
    let stream = lexicon.tokenize("json", None, input).unwrap();
    let edits = format_document(&stream, input, &model).unwrap();
    let formatted = apply_edits(input, &edits);
    assert!(formatted.lines().count() > 2, "expected multiline output: {formatted:?}");
    let stream2 = lexicon.tokenize("json", None, &formatted).unwrap();
    assert!(format_document(&stream2, &formatted, &model).unwrap().is_empty());
    assert_eq!(
        semantic_signature(&stream, input),
        semantic_signature(&stream2, &formatted)
    );
}

#[test]
fn malformed_input_is_left_untouched() {
    let lexicon = json_lexicon();
    let model = json_model();
    for input in ["{\"a\": [1, 2\n", "{\"a\": 1}}", "{\"a\": (1, 2)]}\n"] {
        let Ok(stream) = lexicon.tokenize("json", None, input) else {
            continue;
        };
        let edits = format_document(&stream, input, &model).unwrap_or_default();
        assert!(edits.is_empty(), "malformed input produced edits: {input:?} -> {edits:?}");
    }
}

#[test]
fn range_formatting_only_rewrites_contained_groups() {
    let lexicon = json_lexicon();
    let model = json_model();
    let input = "{\n  \"a\": [1,2,3],\n  \"b\": {\"c\": 5}\n}\n";
    let stream = lexicon.tokenize("json", None, input).unwrap();
    let start = input.find('[').unwrap();
    let end = input.find(']').unwrap() + 1;
    let edits = format_range(&stream, input, &model, start, end).unwrap();
    assert_eq!(edits.len(), 1);
    assert!(edits[0].start >= start && edits[0].end <= end);
    let formatted = apply_edits(input, &edits);
    assert_eq!(formatted, "{\n  \"a\": [1, 2, 3],\n  \"b\": {\"c\": 5}\n}\n");
    // Interior range without a complete group leaves the text alone.
    let key_start = input.find("\"a\"").unwrap();
    let interior = format_range(&stream, input, &model, key_start, key_start + 3).unwrap();
    assert!(interior.is_empty());
    // Result is stable.
    let stream2 = lexicon.tokenize("json", None, &formatted).unwrap();
    assert!(format_range(&stream2, &formatted, &model, start, end).unwrap().is_empty());
}

#[test]
fn on_type_formatting_honours_triggers() {
    let lexicon = json_lexicon();
    let model = json_model();
    let input = "{\n  \"a\": [1,2,3]\n}\n";
    let stream = lexicon.tokenize("json", None, input).unwrap();
    let offset = input.find(']').unwrap() + 1;
    let edits = format_on_type(&stream, input, &model, offset, "]").unwrap();
    assert!(!edits.is_empty());
    let formatted = apply_edits(input, &edits);
    assert!(formatted.contains("[1, 2, 3]"), "{formatted:?}");
    let none = format_on_type(&stream, input, &model, offset, "x").unwrap();
    assert!(none.is_empty());
}
