use std::path::PathBuf;

use semalume::canonical::{canonical_json, checksum, validate};
use semalume::format::{apply_edits, format_document, FormattingModel};
use semalume::smp::SmpServer;
use semalume::{IncrementalEngine, Lexicon};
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

#[test]
fn canonical_json_invalid_large_integer_still_reparses() {
    let value: Value =
        serde_json::from_str("666666000000000001692314756768").expect("parse large integer");
    assert!(validate(&value).is_err(), "out-of-safe-range number must be rejected");
    let canonical = canonical_json(&value);
    let _reparsed: Value = serde_json::from_str(&canonical).expect("canonical JSON must reparse");
    assert_eq!(checksum(&value, &["checksum"]).len(), 7 + 64);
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
                    .filter(|token| &*token.role != "whitespace")
                    .map(|token| {
                        (
                            token.role.to_string(),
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


fn embedded_json_lexicon() -> Lexicon {
    let mut lexicon = Lexicon::new();
    lexicon
        .load_compiled_plan_json(include_str!("../src/compiled/plans/json.json"))
        .expect("load embedded json compiled plan");
    lexicon
}

fn non_whitespace_signature(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

fn gen_text(state: &mut u64, alphabet: &[&str], max_tokens: usize) -> String {
    let count = (lcg(state) as usize) % (max_tokens + 1);
    let mut out = String::new();
    for _ in 0..count {
        out.push_str(pick(state, alphabet));
    }
    out
}

#[test]
fn formatter_edits_are_safe_and_idempotent_without_artifacts() {
    let lexicon = embedded_json_lexicon();
    let model = FormattingModel::generic("json");
    let mut state = 0x0f0f_1234_abcd_9876u64;
    let whitespace = ["", " ", "  ", "\t", "\n", "\r\n", "\n\n"];
    for _ in 0..120 {
        let value = gen_value(&mut state, 3);
        let compact = serde_json::to_string(&value).expect("serialize generated value");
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
        let stream = lexicon.tokenize("json", None, &spaced).expect("tokenize");
        let edits = format_document(&stream, &spaced, &model).expect("format");
        for edit in &edits {
            assert!(
                edit.start <= edit.end,
                "inverted edit {edit:?} for {spaced:?}"
            );
            assert!(
                edit.end <= spaced.len(),
                "out-of-bounds edit {edit:?} for {spaced:?}"
            );
            assert!(
                spaced.is_char_boundary(edit.start) && spaced.is_char_boundary(edit.end),
                "edit splits a UTF-8 character: {edit:?} for {spaced:?}"
            );
        }
        let formatted = apply_edits(&spaced, &edits);
        assert_eq!(
            non_whitespace_signature(&spaced),
            non_whitespace_signature(&formatted),
            "formatter changed non-whitespace content"
        );
        let formatted_stream = lexicon
            .tokenize("json", None, &formatted)
            .expect("retokenize");
        assert!(formatted_stream.reconstructs(&formatted));
        let again = format_document(&formatted_stream, &formatted, &model).expect("reformat");
        assert!(
            again.is_empty(),
            "formatting must be idempotent: {spaced:?} -> {formatted:?} -> {again:?}"
        );
    }
}

#[test]
fn formatter_edits_stay_in_bounds_for_generated_token_soup() {
    let lexicon = embedded_json_lexicon();
    let model = FormattingModel::generic("json");
    let alphabet = [
        "{", "}", "[", "]", ",", ":", "\"a\"", "1", "true", "null", " ", "\n", "\t", "\r\n", "é",
        "😀", "\\", "\"", "//", "/*", "*/",
    ];
    let mut state = 0x1dea_face_5eed_cafeu64;
    for _ in 0..160 {
        let input = gen_text(&mut state, &alphabet, 28);
        let Ok(stream) = lexicon.tokenize("json", None, &input) else {
            continue;
        };
        let Ok(edits) = format_document(&stream, &input, &model) else {
            continue;
        };
        for edit in &edits {
            assert!(
                edit.start <= edit.end,
                "inverted edit {edit:?} for {input:?}"
            );
            assert!(
                edit.end <= input.len(),
                "out-of-bounds edit {edit:?} for {input:?}"
            );
            assert!(
                input.is_char_boundary(edit.start) && input.is_char_boundary(edit.end),
                "edit splits a UTF-8 character: {edit:?} for {input:?}"
            );
        }
        let formatted = apply_edits(&input, &edits);
        if !edits.is_empty() {
            assert_eq!(
                non_whitespace_signature(&input),
                non_whitespace_signature(&formatted),
                "formatter changed non-whitespace content"
            );
        }
    }
}

fn assert_jsonrpc_response_valid(message: &Value) {
    assert!(message.is_object(), "response must be an object: {message}");
    assert_eq!(message.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
    let has_result = message.get("result").is_some();
    let has_error = message.get("error").is_some();
    if message.get("method").is_some() && !has_result && !has_error {
        return;
    }
    assert!(
        message.get("id").is_some(),
        "response without method must carry an id: {message}"
    );
    assert!(
        has_result ^ has_error,
        "response must carry exactly one of result/error: {message}"
    );
    if let Some(error) = message.get("error") {
        assert!(error.is_object(), "error must be an object: {message}");
        assert!(
            error.get("code").and_then(Value::as_i64).is_some(),
            "error code: {message}"
        );
        assert!(
            error.get("message").and_then(Value::as_str).is_some(),
            "error message: {message}"
        );
    }
}

const SMP_METHODS: &[&str] = &[
    "smp/initialize",
    "smp/model",
    "smp/queries",
    "smp/invalidate",
    "smp/open",
    "smp/change",
    "smp/close",
    "smp/tokens",
    "smp/semanticTokens",
    "smp/cst",
    "smp/diagnostics",
    "smp/hover",
    "smp/symbols",
    "smp/workspaceSymbols",
    "smp/definition",
    "smp/references",
    "smp/rename",
    "smp/format",
    "smp/diff",
    "smp/subscribe",
    "smp/unsubscribe",
    "smp/cancel",
    "smp/batch",
    "smp/shutdown",
    "smp/unknown",
    "",
];

fn smp_server() -> SmpServer {
    let engine = IncrementalEngine::new(embedded_json_lexicon(), "json", None);
    SmpServer::new(
        engine,
        "json",
        None,
        None,
        None,
        Some(FormattingModel::generic("json")),
    )
}

#[test]
fn smp_message_handling_properties_hold_for_generated_messages() {
    let mut server = smp_server();
    let mut state = 0x51a7_7e57_1234_9876u64;
    let uris = [
        "file:///fuzz.json",
        "file:///other.json",
        "",
        "file:///é😀.json",
    ];
    let tokens = [
        "{", "}", "[", "]", ",", ":", "\"a\"", "1", "true", "null", " ", "\n", "\t", "é", "😀",
        "\\", "\"", "/*", "*/",
    ];
    for iteration in 0..80u64 {
        let uri = uris[(lcg(&mut state) as usize) % uris.len()];
        let text = gen_text(&mut state, &tokens, 24);
        let method = pick(&mut state, SMP_METHODS);
        let notification = lcg(&mut state) % 3 == 0;
        let params = match method {
            "smp/open" => json!({"uri": uri, "text": text, "version": iteration + 1}),
            "smp/change" => {
                let start = (lcg(&mut state) as usize) % (text.len() + 8);
                let end = start + (lcg(&mut state) as usize) % 8;
                json!({
                    "uri": uri,
                    "version": iteration + 2,
                    "changes": [{"start": start, "end": end, "text": text}],
                })
            }
            "smp/format" => json!({
                "uri": uri,
                "mode": pick(&mut state, &["full", "range", "on-type", "unknown"]),
                "start": (lcg(&mut state) as usize) % 64,
                "end": (lcg(&mut state) as usize) % 128,
                "offset": (lcg(&mut state) as usize) % 64,
                "typed": pick(&mut state, &["", "\n", "}", "]", "x"]),
            }),
            "smp/hover" | "smp/definition" | "smp/references" | "smp/rename" | "smp/tokens"
            | "smp/semanticTokens" | "smp/cst" | "smp/diagnostics" | "smp/symbols" => json!({
                "uri": uri,
                "offset": (lcg(&mut state) as usize) % 64,
                "line": (lcg(&mut state) as u64) % 8,
                "column": (lcg(&mut state) as u64) % 8,
                "encoding": pick(&mut state, &["utf-8", "utf-16", "utf-32", "bad"]),
            }),
            _ => gen_value(&mut state, 2),
        };
        let mut message = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        if !notification {
            let id = json!(iteration + 1);
            message["id"] = id.clone();
            let responses = server.handle(&message);
            let mut matching = 0usize;
            for response in &responses {
                assert_jsonrpc_response_valid(response);
                if response.get("id") == Some(&id) {
                    matching += 1;
                }
            }
            assert_eq!(
                matching, 1,
                "request {method} must produce exactly one response with its id: {responses:?}"
            );
        } else {
            let responses = server.handle(&message);
            for response in &responses {
                assert_jsonrpc_response_valid(response);
                assert!(
                    response.get("id").is_none(),
                    "notifications must not produce id responses: {response}"
                );
            }
        }
    }
}
