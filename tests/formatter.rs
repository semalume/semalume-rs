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
        .filter(|token| &*token.role != "whitespace")
        .map(|token| {
            (
                token.role.to_string(),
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
fn string_tokens_stay_contiguous_and_blank_lines_are_idempotent() {
    let lexicon = json_lexicon();
    let model = json_model();
    let input = "{\"a\":\"x\",\"b\":\"line\\nbreak\"}\n";
    let stream = lexicon.tokenize("json", None, input).unwrap();
    let edits = format_document(&stream, input, &model).unwrap();
    let formatted = apply_edits(input, &edits);
    assert_eq!(formatted, "{\"a\": \"x\", \"b\": \"line\\nbreak\"}\n");
    let formatted_stream = lexicon.tokenize("json", None, &formatted).unwrap();
    assert!(format_document(&formatted_stream, &formatted, &model).unwrap().is_empty());

    let spaced = "\n\n{\n\n\"z\"\t:\t-524\n,\n\"～\"\n\n:\n\n9007199254740991\r\n}\r\n";
    let first_stream = lexicon.tokenize("json", None, spaced).unwrap();
    let first_edits = format_document(&first_stream, spaced, &model).unwrap();
    let first = apply_edits(spaced, &first_edits);
    let second_stream = lexicon.tokenize("json", None, &first).unwrap();
    let second_edits = format_document(&second_stream, &first, &model).unwrap();
    assert!(second_edits.is_empty(), "expected idempotence, got {second_edits:?} for {first:?}");
    assert_eq!(
        semantic_signature(&first_stream, spaced),
        semantic_signature(&second_stream, &first)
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

// ---------------------------------------------------------------------------
// SML4 block formatting (markdown / adoc)
// ---------------------------------------------------------------------------

fn block_model(language: &str) -> FormattingModel {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("formatting")
        .join(format!("{language}.smlf.json"));
    FormattingModel::load(&path).expect("load block formatting model")
}

fn block_lexicon(language: &str) -> Lexicon {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("languages")
        .join(language);
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(
            language,
            &dir.join(format!("{language}.parg.json")),
            &dir.join(format!("{language}.smls.json")),
        )
        .expect("load language");
    lexicon
}

fn non_whitespace_signature(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn markdown_block_formatting_normalizes_blocks() {
    let lexicon = block_lexicon("markdown");
    let model = block_model("markdown");
    let input = "#   Title  \n\n\n\n-    one\n    continued\n- two\n\n| a | bb |\n| --- | :---: |\n| 1 | 222 |\n\n```rust\n  x = 1   \n```\n";
    let stream = lexicon.tokenize("markdown", None, input).unwrap();
    let edits = format_document(&stream, input, &model).unwrap();
    assert_eq!(edits.len(), 1, "expected one minimal edit: {edits:?}");
    let formatted = apply_edits(input, &edits);
    let expected = "# Title\n\n- one\n  continued\n- two\n\n| a   |  bb   |\n| --- | :---: |\n| 1   |  222  |\n\n```rust\n  x = 1   \n```\n";
    assert_eq!(formatted, expected);
    // token/trivia preservation: only whitespace changed
    assert_eq!(non_whitespace_signature(input), non_whitespace_signature(&formatted));
    // idempotent
    let stream2 = lexicon.tokenize("markdown", None, &formatted).unwrap();
    assert!(format_document(&stream2, &formatted, &model).unwrap().is_empty());
}

#[test]
fn markdown_malformed_input_is_left_untouched() {
    let lexicon = block_lexicon("markdown");
    let model = block_model("markdown");
    let input = "#   Title  \n\n`unclosed code\n\n[a](x\n\n**unclosed bold\n";
    let stream = lexicon.tokenize("markdown", None, input).unwrap();
    assert!(stream.tokens.iter().any(|token| &*token.role == "invalid"));
    let edits = format_document(&stream, input, &model).unwrap();
    assert!(edits.is_empty(), "malformed markdown was rewritten: {edits:?}");
}

#[test]
fn adoc_block_formatting_normalizes_blocks_and_callouts() {
    let lexicon = block_lexicon("adoc");
    let model = block_model("adoc");
    let input = "=   Title  \n\n* item one\n    continuation\n* item two\n\n----\nx = 1 <1>\nlonger = 22 <2>\n----\n";
    let stream = lexicon.tokenize("adoc", None, input).unwrap();
    let edits = format_document(&stream, input, &model).unwrap();
    assert_eq!(edits.len(), 1, "expected one minimal edit: {edits:?}");
    let formatted = apply_edits(input, &edits);
    let expected = format!(
        "= Title\n\n* item one\n  continuation\n* item two\n\n----\nx = 1{} <1>\nlonger = 22 <2>\n----\n",
        " ".repeat(6)
    );
    assert_eq!(formatted, expected);
    assert_eq!(non_whitespace_signature(input), non_whitespace_signature(&formatted));
    let stream2 = lexicon.tokenize("adoc", None, &formatted).unwrap();
    assert!(format_document(&stream2, &formatted, &model).unwrap().is_empty());
}

#[test]
fn block_range_formatting_only_rewrites_selected_lines() {
    let model = block_model("markdown");
    let lexicon = block_lexicon("markdown");
    let input = "#   One  \n#   Two  \n";
    let stream = lexicon.tokenize("markdown", None, input).unwrap();
    let first_end = input.find('\n').unwrap() + 1;
    let edits = format_range(&stream, input, &model, 0, first_end).unwrap();
    assert_eq!(edits.len(), 1);
    let formatted = apply_edits(input, &edits);
    assert_eq!(formatted, "# One\n#   Two  \n");

    let adoc_model = block_model("adoc");
    let adoc_lexicon = block_lexicon("adoc");
    let adoc_input = "=   A  \n=   B  \n";
    let adoc_stream = adoc_lexicon.tokenize("adoc", None, adoc_input).unwrap();
    let second_start = adoc_input.find('\n').unwrap() + 1;
    let adoc_edits = format_range(
        &adoc_stream,
        adoc_input,
        &adoc_model,
        second_start,
        adoc_input.len(),
    )
    .unwrap();
    assert_eq!(adoc_edits.len(), 1);
    let adoc_formatted = apply_edits(adoc_input, &adoc_edits);
    assert_eq!(adoc_formatted, "=   A  \n= B\n");
}

#[test]
fn block_on_type_formatting_honours_newline_trigger() {
    let model = block_model("markdown");
    let lexicon = block_lexicon("markdown");
    let input = "intro\n#   Title  \n";
    let stream = lexicon.tokenize("markdown", None, input).unwrap();
    let offset = input.find('\n').unwrap() + 1 + "#   Title  ".len() + 1;
    let edits = format_on_type(&stream, input, &model, offset, "\n").unwrap();
    assert_eq!(edits.len(), 1);
    let formatted = apply_edits(input, &edits);
    assert_eq!(formatted, "intro\n# Title\n");
    assert!(format_on_type(&stream, input, &model, offset, "x").unwrap().is_empty());

    let adoc_model = block_model("adoc");
    let adoc_lexicon = block_lexicon("adoc");
    let adoc_input = "intro\n=   Title  \n";
    let adoc_stream = adoc_lexicon.tokenize("adoc", None, adoc_input).unwrap();
    let adoc_offset = adoc_input.find('\n').unwrap() + 1 + "=   Title  ".len() + 1;
    let adoc_edits = format_on_type(&adoc_stream, adoc_input, &adoc_model, adoc_offset, "\n").unwrap();
    assert_eq!(adoc_edits.len(), 1);
    assert_eq!(apply_edits(adoc_input, &adoc_edits), "intro\n= Title\n");
}

#[test]
fn block_formatting_corpus_fixtures() {
    let corpus_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("grammars")
        .join("formatting")
        .join("corpus");
    for language in [
        "markdown",
        "adoc",
        "javascript",
        "typescript",
        "css",
        "java",
        "c",
        "cpp",
        "go",
        "rust",
        "php",
    ] {
        let fixture_path = corpus_dir.join(format!("{language}.json"));
        let fixture_text = std::fs::read_to_string(&fixture_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", fixture_path.display()));
        let fixture: serde_json::Value = serde_json::from_str(&fixture_text).expect("fixture json");
        let lexicon = block_lexicon(language);
        let model = block_model(language);
        for case in fixture["document_cases"].as_array().expect("document_cases") {
            let input = case["input"].as_str().unwrap();
            let expected = case["formatted"].as_str().unwrap();
            let stream = lexicon.tokenize(language, None, input).unwrap();
            let edits = format_document(&stream, input, &model).unwrap();
            let formatted = apply_edits(input, &edits);
            assert_eq!(formatted, expected, "{language}/{}", case["name"]);
            if formatted != input {
                assert_eq!(edits.len(), 1);
                assert_eq!(non_whitespace_signature(input), non_whitespace_signature(&formatted));
                let again = lexicon.tokenize(language, None, &formatted).unwrap();
                assert!(format_document(&again, &formatted, &model).unwrap().is_empty());
            }
        }
        for case in fixture["range_cases"].as_array().expect("range_cases") {
            let input = case["input"].as_str().unwrap();
            let expected = case["formatted"].as_str().unwrap();
            let start = case["start"].as_u64().unwrap() as usize;
            let end = case["end"].as_u64().unwrap() as usize;
            let stream = lexicon.tokenize(language, None, input).unwrap();
            let edits = format_range(&stream, input, &model, start, end).unwrap();
            let formatted = apply_edits(input, &edits);
            assert_eq!(formatted, expected, "{language}/range/{}", case["name"]);
        }
        for case in fixture["on_type_cases"].as_array().expect("on_type_cases") {
            let input = case["input"].as_str().unwrap();
            let expected = case["formatted"].as_str().unwrap();
            let offset = case["offset"].as_u64().unwrap() as usize;
            let typed = case["typed"].as_str().unwrap();
            let stream = lexicon.tokenize(language, None, input).unwrap();
            let edits = format_on_type(&stream, input, &model, offset, typed).unwrap();
            let formatted = apply_edits(input, &edits);
            assert_eq!(formatted, expected, "{language}/on_type/{}", case["name"]);
        }
    }
}

#[test]
fn whitespace_only_tokens_of_text_role_are_trivia() {
    // Some grammars classify spaces as `text` rather than `whitespace`; the
    // formatter must treat whitespace-only tokens as trivia under either role.
    let lexicon = block_lexicon("javascript");
    let model = block_model("javascript");
    let input = "const a=[1,2,3];\n";
    let stream = lexicon.tokenize("javascript", None, input).unwrap();
    assert!(
        stream.tokens.iter().any(|token| {
            (&*token.role == "text" || &*token.role == "whitespace")
                && token.length > 0
                && input[token.offset..token.offset + token.length]
                    .chars()
                    .all(char::is_whitespace)
        }),
        "expected whitespace-only tokens classified as text or whitespace"
    );
    let edits = format_document(&stream, input, &model).unwrap();
    assert_eq!(edits.len(), 1);
    let formatted = apply_edits(input, &edits);
    assert_eq!(formatted, "const a = [1, 2, 3];\n");
    assert_eq!(
        non_whitespace_signature(input),
        non_whitespace_signature(&formatted)
    );
    let again = lexicon.tokenize("javascript", None, &formatted).unwrap();
    assert!(format_document(&again, &formatted, &model).unwrap().is_empty());
}
