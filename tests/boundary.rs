use std::path::PathBuf;

use semalume::canonical::{canonical_json, checksum, validate};
use serde_json::json;

fn json_lexicon() -> Option<Lexicon> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("languages")
        .join("json");
    if !dir.join("json.parg.json").is_file() {
        eprintln!("skipping boundary test: json artifacts are not present");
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

use semalume::Lexicon;

#[test]
fn canonical_json_is_order_independent_and_compact() {
    let a = json!({"b": 1, "a": [{"z": true, "y": null}], "s": "é😀"});
    let b = json!({"s": "é😀", "a": [{"y": null, "z": true}], "b": 1});
    let ca = canonical_json(&a);
    let cb = canonical_json(&b);
    assert_eq!(ca, cb);
    assert_eq!(ca, r#"{"a":[{"y":null,"z":true}],"b":1,"s":"é😀"}"#);
    assert_eq!(checksum(&a, &["checksum"]), checksum(&b, &["checksum"]));
    assert!(checksum(&a, &["checksum"]).starts_with("sha256:"));
    assert_eq!(checksum(&a, &["checksum"]).len(), 7 + 64);
}

#[test]
fn canonical_json_orders_astral_keys_by_code_point() {
    // U+FF5E is 3 UTF-8 bytes; U+1F600 is 4 UTF-8 bytes with UTF-16 surrogate
    // 0xD83D. Code point / UTF-8 ordering puts U+FF5E first; a UTF-16 sort
    // would put the emoji first.
    let value = json!({ "😀": 1, "\u{ff5e}": 2, "a": 3 });
    assert_eq!(canonical_json(&value), "{\"a\":3,\"\u{ff5e}\":2,\"😀\":1}");
}

#[test]
fn canonical_json_safe_integer_bounds() {
    let safe = json!({ "n": 9007199254740991u64, "negative": -9007199254740991i64 });
    assert_eq!(
        canonical_json(&safe),
        r#"{"n":9007199254740991,"negative":-9007199254740991}"#
    );
    assert!(validate(&safe).is_ok());
    assert!(validate(&json!({ "n": 9007199254740992u64 })).is_err());
    assert!(validate(&json!({ "n": -9007199254740992i64 })).is_err());
    assert!(validate(&json!({ "n": 1.5 })).is_err());
}

#[test]
fn checksum_ignores_excluded_fields() {
    let with = json!({"a": 1, "checksum": "sha256:other"});
    let without = json!({"a": 1});
    assert_eq!(checksum(&with, &["checksum"]), checksum(&without, &["checksum"]));
    assert_ne!(checksum(&with, &[]), checksum(&without, &[]));
}

#[test]
fn tokenize_boundaries_reconstruct_and_stay_contiguous() {
    let Some(lexicon) = json_lexicon() else {
        return;
    };
    let inputs = [
        "",
        "{}",
        "{\"emoji\": \"😀é\"}",
        "{\"a\": 1}\r\n",
        "{\"a\": 1}\n{\"b\": 2}",
        "\u{feff}{\"bom\": true}",
    ];
    for input in inputs {
        let stream = lexicon.tokenize("json", None, input).expect("tokenize");
        assert!(
            stream.reconstructs(input),
            "stream must reconstruct {input:?}: {:?}",
            stream.tokens
        );
        let mut cursor = 0usize;
        for token in &stream.tokens {
            assert_eq!(token.offset, cursor, "contiguous token in {input:?}");
            assert!(
                input.is_char_boundary(token.offset + token.length),
                "token ends on a UTF-8 character boundary in {input:?}"
            );
            cursor += token.length;
        }
        assert_eq!(cursor, input.len(), "bytes covered in {input:?}");
    }
}

#[test]
fn token_stream_canonical_json_matches_canonical_value() {
    use semalume::{Diagnostic, Token, TokenStream};

    let stream = TokenStream {
        language: "json".to_string(),
        entry: "main".to_string(),
        tokens: vec![
            Token {
                offset: 0,
                length: 1,
                line: 1,
                column: 1,
                role: "punctuation".to_string(),
                modifiers: vec!["bold".to_string(), "italic".to_string()],
                language: None,
            },
            Token {
                offset: 1,
                length: 4,
                line: 2,
                column: 3,
                role: "string\t\"\\\u{1f600}".to_string(),
                modifiers: Vec::new(),
                language: Some("embedded\"\\\n".to_string()),
            },
        ],
        diagnostics: vec![
            Diagnostic::default(),
            Diagnostic {
                code: "lint/x".to_string(),
                severity: "error".to_string(),
                message: "msg \" \\ \n \u{0008}\u{000c}\r\t\u{0001} 😀".to_string(),
                offset: Some(4),
                end_offset: Some(8),
                rule: Some("rule".to_string()),
                line: Some(1),
                column: Some(2),
                end_line: Some(1),
                end_column: Some(5),
            },
        ],
    };
    assert_eq!(stream.canonical_json(), canonical_json(&stream.to_value()));
}

#[test]
fn token_stream_write_canonical_json_matches_string_and_handles_flush_boundaries() {
    use semalume::{Diagnostic, Token, TokenStream};

    let mut tokens = Vec::new();
    for index in 0..2_000usize {
        tokens.push(Token {
            offset: index,
            length: 1,
            line: index + 1,
            column: 1,
            role: "string\t\"\\\u{1f600}".to_string(),
            modifiers: vec!["bold".to_string()],
            language: (index % 3 == 0).then(|| "json".to_string()),
        });
    }
    let stream = TokenStream {
        language: "json".to_string(),
        entry: "main".to_string(),
        tokens,
        diagnostics: vec![Diagnostic {
            code: "lint/x".to_string(),
            severity: "error".to_string(),
            message: "msg \u{0001} \" \\ 😀".to_string(),
            offset: Some(4),
            end_offset: Some(8),
            rule: Some("rule".to_string()),
            line: Some(1),
            column: Some(2),
            end_line: Some(1),
            end_column: Some(5),
        }],
    };
    let expected = stream.canonical_json();
    let mut actual = Vec::new();
    stream.write_canonical_json(&mut actual).expect("write canonical");
    assert_eq!(String::from_utf8(actual).unwrap(), expected);
    assert_eq!(expected, canonical_json(&stream.to_value()));
    assert!(expected.len() > 64 * 1024, "test must cross the streaming flush boundary");
}
