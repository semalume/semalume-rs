//! Incremental parity suite: every incremental update must produce the same
//! token stream, diagnostics, semantic tokens, and CST reconstruction as a
//! fresh full recomputation across representative language shapes (plain,
//! embedded, delegate/literate), CRLF, astral Unicode, and malformed input.

use std::path::PathBuf;

use semalume::{semtokens, IncrementalEngine, Lexicon, PositionEncoding, TextChange};

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("languages")
}

fn lexicon_for(language: &str) -> Lexicon {
    let dir = workspace().join(language);
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_with_embedded(
            language,
            &dir.join(format!("{language}.parg.json")),
            &dir.join(format!("{language}.smls.json")),
        )
        .expect("load language");
    lexicon
}

/// Scripted single edits applied sequentially; each edit replaces the first
/// occurrence of `needle` in the current text.
fn scripted_changes(
    engine: &mut IncrementalEngine,
    language: &str,
    uri: &str,
    doc: &str,
    script: &[(&str, &str)],
) -> usize {
    let mut text = doc.to_string();
    let mut previous_tokens: Option<Vec<u32>> = None;
    let mut incremental_updates = 0usize;
    for (index, (needle, replacement)) in script.iter().enumerate() {
        let start = text
            .find(needle)
            .unwrap_or_else(|| panic!("{language}: missing needle {needle:?} in {text:?}"));
        let end = start + needle.len();
        let change = TextChange {
            start,
            end,
            text: (*replacement).to_string(),
        };
        text.replace_range(start..end, replacement);
        let snapshot = engine
            .change(uri, (index + 2) as i64, std::slice::from_ref(&change))
            .expect("change");
        if snapshot.last_update == "incremental" {
            incremental_updates += 1;
        }
        assert_eq!(snapshot.text, text, "{language}: text after {needle:?}");
        assert!(
            snapshot.stream.reconstructs(&snapshot.text),
            "{language}: stream reconstructs after {needle:?}"
        );
        let full_stream = engine
            .lexicon()
            .tokenize(language, None, &text)
            .expect("full recompute");
        assert_eq!(
            snapshot.stream.canonical_json(),
            full_stream.canonical_json(),
            "{language}: incremental token stream differs from full after {needle:?}"
        );
        assert_eq!(
            engine.diagnostics(uri),
            full_stream.diagnostics.clone(),
            "{language}: incremental diagnostics differ from full after {needle:?}"
        );
        let full_tokens = engine
            .semantic_tokens_full(uri, PositionEncoding::Utf16)
            .expect("semantic tokens");
        let fresh_tokens = semtokens::encode_full(&full_stream.tokens, &text, PositionEncoding::Utf16);
        assert_eq!(
            full_tokens, fresh_tokens,
            "{language}: semantic tokens differ from full after {needle:?}"
        );
        if let Some(previous) = previous_tokens.as_ref() {
            let delta = engine
                .semantic_tokens_delta(uri, PositionEncoding::Utf16, previous)
                .expect("delta");
            assert_eq!(
                semtokens::apply_edits(previous, &delta),
                full_tokens,
                "{language}: semantic token delta does not reconstruct after {needle:?}"
            );
        }
        previous_tokens = Some(full_tokens);
        let cst = engine.ensure_cst(uri).expect("cst");
        assert!(
            cst.reconstructs(&snapshot.text),
            "{language}: CST reconstructs after {needle:?}"
        );
    }
    incremental_updates
}

#[test]
fn incremental_parity_across_plain_embedded_delegate_and_literate_languages() {
    let cases: &[(&str, &str, &[(&str, &str)])] = &[
        (
            "json",
            "{\n  \"name\": \"semalume\",\n  \"items\": [1, 2, 3],\n  \"flag\": true\n}\n",
            &[("true", "false"), ("3", "30"), ("semalume", "sém😀")],
        ),
        (
            "markdown",
            "# Semalume\n\nHighlights **JSON**, `markdown`, and *more*.\n\n- one\n- two\n",
            &[("two", "three"), ("JSON", "YAML")],
        ),
        (
            "adoc",
            "= Semalume\n\nHighlights *JSON* and _markdown_.\n\n* one\n* two\n",
            &[("two", "three"), ("JSON", "YAML")],
        ),
        (
            "html",
            "<!doctype html>\n<html><head><style>.a { color: red; }</style></head>\n<body><script>const x = 1;</script><p>Hi</p></body></html>\n",
            &[("1", "2"), ("red", "blue")],
        ),
        (
            "css",
            ".a { color: red; margin: 0; }\n.b { color: blue; }\n",
            &[("red", "green"), ("0", "1px")],
        ),
        (
            "javascript",
            "const x = 1;\nfunction add(a, b) {\n  return a + b + x;\n}\n",
            &[("1", "2"), ("add", "sum")],
        ),
        (
            "typescript",
            "interface Point { x: number; y: number; }\nconst p: Point = { x: 1, y: 2 };\n",
            &[("1", "10"), ("Point", "Vector")],
        ),
        (
            "java",
            "class Main {\n  public static void main(String[] args) {\n    int x = 1;\n  }\n}\n",
            &[("1", "2"), ("Main", "App")],
        ),
        (
            "c",
            "int main(void) {\n  int x = 1;\n  return x;\n}\n",
            &[("1", "2"), ("x", "y")],
        ),
        (
            "cpp",
            "#include <vector>\nint main() {\n  int x = 1;\n  return x;\n}\n",
            &[("1", "2"), ("x", "y")],
        ),
        (
            "go",
            "package main\n\nfunc main() {\n\tx := 1\n\t_ = x\n}\n",
            &[("1", "2"), ("x", "y")],
        ),
        (
            "rust",
            "fn main() {\n    let x = 1;\n    println!(\"{}\", x);\n}\n",
            &[("1", "2"), ("x", "y")],
        ),
        (
            "php",
            "<?php\n$x = 1;\necho $x;\n?>\n",
            &[("1", "2"), ("echo", "print")],
        ),
        (
            "ruby",
            "def add(a, b)\n  a + b\nend\n\nputs add(1, 2)\n",
            &[("1", "10"), ("add", "sum")],
        ),
        (
            "python",
            "def add(a, b):\n    return a + b\n\nprint(add(1, 2))\n",
            &[("1", "10"), ("add", "sum")],
        ),
        (
            "html_mako",
            "<% x = 1 %>\n<html><body>${x}</body></html>\n",
            &[("1", "2"), ("body", "main")],
        ),
        (
            "literate_agda",
            "> module Main where\n>\n> main :: IO ()\n> main = putStrLn \"hello\"\n",
            &[("hello", "world"), ("Main", "App")],
        ),
    ];
    let mut total_incremental = 0usize;
    for (language, doc, script) in cases {
        let uri = format!("file:///incremental/{language}");
        let mut engine = IncrementalEngine::new(lexicon_for(language), language, None);
        engine.open(&uri, 1, doc).expect("open");
        total_incremental += scripted_changes(&mut engine, language, &uri, doc, script);
    }
    assert!(
        total_incremental >= 17,
        "expected incremental updates across the matrix, got {total_incremental}"
    );
}

#[test]
fn incremental_parity_handles_crlf_astral_malformed_and_multi_edit_batches() {
    // CRLF plus astral Unicode in a clean JSON document.
    let doc = "{\r\n  \"name\": \"é😀\",\r\n  \"value\": 42\r\n}\r\n";
    let uri = "file:///incremental/crlf.json";
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    engine.open(uri, 1, doc).expect("open");
    scripted_changes(
        &mut engine,
        "json",
        uri,
        doc,
        &[("42", "43"), ("é😀", "ok"), ("ok", "α😀β")],
    );

    // Malformed / recovery input: incremental may fall back to full, but the
    // resulting stream must still match full recomputation exactly.
    let broken = "{\n  \"items\": [1, 2,\n  \"broken\": \n";
    let uri = "file:///incremental/broken.json";
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    engine.open(uri, 1, broken).expect("open");
    scripted_changes(&mut engine, "json", uri, broken, &[("2,", "2,"), ("broken", "fixed")]);

    // Multi-edit batch: offsets for later edits refer to the text produced by
    // earlier edits in the same contentChanges array.
    let doc = "const x = 1;\nconst y = 2;\n";
    let uri = "file:///incremental/batch.js";
    let mut engine = IncrementalEngine::new(lexicon_for("javascript"), "javascript", None);
    engine.open(uri, 1, doc).expect("open");
    let first_start = doc.find("1").unwrap();
    let second_start = doc.find("2").unwrap();
    let changes = vec![
        TextChange {
            start: first_start,
            end: first_start + 1,
            text: "10".into(),
        },
        // The earlier edit added one byte before this offset.
        TextChange {
            start: second_start + 1,
            end: second_start + 2,
            text: "200".into(),
        },
    ];
    let mut expected = doc.to_string();
    expected.replace_range(first_start..first_start + 1, "10");
    let adjusted_second = second_start + 1;
    expected.replace_range(adjusted_second..adjusted_second + 1, "200");
    let snapshot = engine.change(uri, 2, &changes).expect("batch change");
    assert_eq!(snapshot.text, expected);
    let full_stream = engine
        .lexicon()
        .tokenize("javascript", None, &expected)
        .expect("full recompute");
    assert_eq!(
        snapshot.stream.canonical_json(),
        full_stream.canonical_json()
    );
    assert_eq!(engine.diagnostics(uri), full_stream.diagnostics);
}
