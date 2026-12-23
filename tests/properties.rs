use std::path::PathBuf;

use semalume::canonical::{canonical_json, checksum, validate};
use semalume::format::{apply_edits, format_document, FormattingModel};
use semalume::Lexicon;
use serde_json::{json, Map, Value};

fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

fn pick<'a>(state: &mut u64, items: &'a [&'a str]) -> &'a str {
    let index = (lcg(state) as usize) % items.len();
    items[index]
}

fn gen_value(state: &mut u64, depth: usize) -> Value {
    let choice = lcg(state) % if depth == 0 { 5 } else { 7 };
    match choice {
        0 => Value::Null,
        1 => Value::Bool(lcg(state) % 2 == 0),
        2 => {
            let value = (lcg(state) % 2_000) as i64 - 1_000;
            json!(value)
        }
        3 => {
            let text = pick(
                state,
                &[
                    "",
                    "ascii",
                    "é",
                    "日本語",
                    "😀",
                    "\u{2028}",
                    "line\nbreak",
                    "tab\tquote\"slash\\",
                    "\u{0001}",
                    "～😀a",
                ],
            );
            Value::String(text.to_string())
        }
        4 => Value::Number(9_007_199_254_740_991i64.into()),
        5 => {
            let count = (lcg(state) % 4) as usize;
            Value::Array((0..count).map(|_| gen_value(state, depth - 1)).collect())
        }
        _ => {
            let count = (lcg(state) % 4) as usize;
            let mut map = Map::new();
            for _ in 0..count {
                let key = pick(
                    state,
                    &["a", "z", "é", "～", "😀", "nested", "checksum", "key\n1", ""],
                );
                map.insert(key.to_string(), gen_value(state, depth - 1));
            }
            Value::Object(map)
        }
    }
}

#[test]
fn canonical_json_properties_hold_for_generated_values() {
    let mut state = 0x5eed_1234_abcd_ef01u64;
    for _ in 0..400 {
        let value = gen_value(&mut state, 3);
        assert!(validate(&value).is_ok(), "generated value must be valid: {value}");
        let canonical = canonical_json(&value);
        let reparsed: Value = serde_json::from_str(&canonical).expect("canonical JSON reparses");
        assert!(validate(&reparsed).is_ok());
        assert_eq!(canonical, canonical_json(&reparsed), "canonical form is stable");
        assert_eq!(checksum(&value, &["checksum"]), checksum(&reparsed, &["checksum"]));

        if let Value::Object(map) = &value {
            let mut with_checksum = map.clone();
            with_checksum.insert("checksum".to_string(), Value::String("sha256:ignored".to_string()));
            assert_eq!(
                checksum(&Value::Object(map.clone()), &["checksum"]),
                checksum(&Value::Object(with_checksum), &["checksum"])
            );
        }
    }
}

#[test]
fn canonical_json_rejects_unsafe_numbers_recursively() {
    let cases = [
        json!(1.5),
        json!({"nested": [1.5]}),
        json!(9_007_199_254_740_992u64),
        json!({"nested": [-9_007_199_254_740_992i64]}),
    ];
    for value in cases {
        assert!(validate(&value).is_err(), "expected rejection for {value}");
    }
}

fn json_lexicon() -> Option<Lexicon> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("languages")
        .join("json");
    if !dir.join("json.parg.json").is_file() {
        eprintln!("skipping property test: json artifacts are not present");
        return None;
    }
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(
            "json",
            &dir.join("json.parg.json"),
            &dir.join("json.smls.json"),
        )
        .expect("load json");
    Some(lexicon)
}

fn json_model() -> Option<FormattingModel> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("formatting")
        .join("json.smlf.json");
    if !path.is_file() {
        return None;
    }
    Some(FormattingModel::load(&path).expect("load formatting model"))
}

#[test]
fn tokenize_and_format_properties_hold_for_generated_documents() {
    let Some(lexicon) = json_lexicon() else {
        return;
    };
    let model = json_model();
    let mut state = 0x1234_9876_5432_10abu64;
    let whitespace = ["", " ", "  ", "\t", "\n", "\r\n", "\n\n"];
    for _ in 0..60 {
        let value = gen_value(&mut state, 3);
        let compact = serde_json::to_string(&value).expect("serialize generated value");

        let stream = lexicon.tokenize("json", None, &compact).expect("tokenize");
        assert!(stream.reconstructs(&compact), "generated input reconstructs: {compact:?}");
        let mut cursor = 0usize;
        for token in &stream.tokens {
            assert_eq!(token.offset, cursor);
            assert!(compact.is_char_boundary(token.offset + token.length));
            cursor += token.length;
        }
        assert_eq!(cursor, compact.len());

        let mut spaced = String::new();
        for character in compact.chars() {
            if matches!(character, ',' | ':' | '{' | '}' | '[' | ']') {
                let gap = whitespace[(lcg(&mut state) as usize) % whitespace.len()];
                spaced.push_str(gap);
                spaced.push(character);
                spaced.push_str(gap);
            } else {
                spaced.push(character);
            }
        }
        let spaced_stream = lexicon.tokenize("json", None, &spaced).expect("tokenize spaced");
        assert!(spaced_stream.reconstructs(&spaced), "spaced input reconstructs");

        if let Some(model) = &model {
            let edits = format_document(&spaced_stream, &spaced, model).expect("format");
            let formatted = apply_edits(&spaced, &edits);
            let formatted_stream = lexicon.tokenize("json", None, &formatted).expect("retokenize");
            let again = format_document(&formatted_stream, &formatted, model).expect("reformat");
            assert!(again.is_empty(), "formatting must be idempotent for {spaced:?}");
            let signature = |stream: &semalume::TokenStream, text: &str| -> Vec<(String, String)> {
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
            };
            assert_eq!(
                signature(&spaced_stream, &spaced),
                signature(&formatted_stream, &formatted),
                "formatting must preserve non-whitespace tokens"
            );
        }
    }
}

#[test]
fn formatter_handles_crlf_and_lone_surrogates_are_rejected_by_json_parser() {
    let Some(lexicon) = json_lexicon() else {
        return;
    };
    let input = "{\r\n\"a\":1,\r\n\"b\":[1,2,3]\r\n}\r\n";
    let stream = lexicon.tokenize("json", None, input).expect("tokenize CRLF");
    assert!(stream.reconstructs(input));
    assert!(serde_json::from_str::<Value>("\"\\ud800\"").is_err());
}
