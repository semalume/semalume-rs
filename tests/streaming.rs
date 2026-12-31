use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use semalume::streaming::StreamingTokenizer;
use semalume::{Lexicon, PositionEncoding};
use serde_json::json;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn lexicon(id: &str) -> Option<Lexicon> {
    let dir = root().join("build/artifacts/languages").join(id);
    let grammar = dir.join(format!("{id}.parg.json"));
    let classification = dir.join(format!("{id}.smls.json"));
    if !grammar.is_file() || !classification.is_file() {
        eprintln!("skipping streaming test: {id} build artifacts are not present");
        return None;
    }
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(id, &grammar, &classification)
        .expect("load language");
    Some(lexicon)
}

fn assert_full_equivalence(session: &StreamingTokenizer, lexicon: &Lexicon) {
    let text = session.text();
    let full = lexicon
        .tokenize(session.language(), session.entry(), text)
        .expect("full tokenize");
    let stream = session.tokens().expect("started stream");
    assert_eq!(stream.canonical_json(), full.canonical_json());
    assert_eq!(
        session
            .semantic_tokens(PositionEncoding::Utf16)
            .expect("semantic tokens"),
        semalume::semtokens::encode_full(&full.tokens, text, PositionEncoding::Utf16)
    );
}

#[test]
fn json_append_chunks_match_full_tokenization_after_each_chunk() {
    let Some(mut json_lexicon) = lexicon("json") else {
        return;
    };
    let chunks = [
        "{",
        "\"a",
        "\": [",
        "1, 2,",
        " 3],",
        "\n \"b\": \"unterminated",
        " string\",\n \"c\": true",
        "}\n",
    ];
    let mut session = StreamingTokenizer::new(std::mem::take(&mut json_lexicon), "json", None);
    // Reuse a separate lexicon for full-tokenization comparisons.
    let Some(compare) = lexicon("json") else {
        return;
    };
    for chunk in chunks {
        let update = session.append(chunk).expect("append chunk");
        assert_eq!(update.kind, "semalume.stream-update");
        assert_eq!(update.schema_version, "1.0.0");
        assert_eq!(update.uri, "file:///stream.json");
        assert_eq!(update.byte_length, session.text().len());
        assert_full_equivalence(&session, &compare);
        assert_eq!(update.token_count, session.tokens().unwrap().tokens.len());
    }
    assert_eq!(session.text(), chunks.concat());
}

#[test]
fn streaming_handles_crlf_unicode_editor_edits_and_incomplete_constructs() {
    let Some(js_lexicon) = lexicon("javascript") else {
        return;
    };
    let mut session = StreamingTokenizer::new(js_lexicon, "javascript", None);
    let compare_lexicon = lexicon("javascript").unwrap();
    for chunk in [
        "// comment with \\r\\n",
        "const emoji = \"\\u{1F600} café\";\r\n",
        "function greet(name) { /* open comment",
        "\n  return `hi ${name}`;\n}\n",
    ] {
        session.append(chunk).expect("append");
        assert_full_equivalence(&session, &compare_lexicon);
    }
    // Editor-style replacement over an exact byte range.
    let text = session.text();
    let start = text.find("greet").unwrap();
    let update = session
        .replace_range(start, start + "greet".len(), "hello")
        .expect("replace range");
    assert!(update.update == "incremental" || update.update == "full-fallback");
    assert!(session.text().contains("function hello(name)"));
    assert_full_equivalence(&session, &compare_lexicon);

    // Whole-buffer replacement.
    session
        .replace("const x = 1;\r\nconst y = \"é\";\n")
        .expect("replace");
    assert_eq!(session.text(), "const x = 1;\r\nconst y = \"é\";\n");
    assert_full_equivalence(&session, &compare_lexicon);
}

#[test]
fn streaming_markdown_incomplete_fence_and_info_string() {
    let Some(md_lexicon) = lexicon("markdown") else {
        return;
    };
    let compare_lexicon = lexicon("markdown").unwrap();
    let mut session = StreamingTokenizer::new(md_lexicon, "markdown", None);
    for chunk in [
        "# Heading\n\n",
        "```js",
        "\nconst x = ",
        "1; // incomplete comment",
        "\n```\n",
        "tail with é 😀\n",
    ] {
        session.append(chunk).expect("append markdown");
        assert_full_equivalence(&session, &compare_lexicon);
    }
}

#[test]
fn streaming_cancel_checkpoint_resume_and_state() {
    let Some(json_lexicon) = lexicon("json") else {
        return;
    };
    let mut session = StreamingTokenizer::with_uri(json_lexicon, "json", None, "file:///fence.json");
    session.append("{\"k\": [1,").expect("append");
    let checkpoint = session.checkpoint();
    assert_eq!(checkpoint.kind, "semalume.stream-checkpoint");
    assert_eq!(checkpoint.version, 1);
    assert_eq!(checkpoint.text, "{\"k\": [1,");
    let checkpoint_json = checkpoint.to_json().expect("checkpoint JSON");
    let parsed = semalume::StreamerCheckpoint::from_json(&checkpoint_json).expect("parse");
    assert_eq!(parsed, checkpoint);

    // Cancellation leaves state untouched until reset.
    session.cancel();
    assert!(session.is_cancelled());
    let error = session.append(" 2]").expect_err("cancelled append");
    assert_eq!(error.code(), "invalid_edit");
    assert_eq!(session.text(), "{\"k\": [1,");
    assert_eq!(session.checkpoint(), checkpoint);
    session.reset_cancellation();

    // A separate cooperative cancellation flag cancels before mutation.
    let cancelled = AtomicBool::new(true);
    assert!(session
        .append_with_cancel(" 2]", &cancelled)
        .is_err());
    assert_eq!(session.text(), "{\"k\": [1,");
    session.reset_cancellation();
    let cancelled = AtomicBool::new(false);
    session
        .append_with_cancel(" 2]}", &cancelled)
        .expect("append after reset");

    // Resume from the earlier checkpoint in a fresh session.
    let Some(json_lexicon) = lexicon("json") else {
        return;
    };
    let mut resumed =
        StreamingTokenizer::resume_json(json_lexicon, &checkpoint_json).expect("resume checkpoint");
    assert_eq!(resumed.text(), "{\"k\": [1,");
    assert_eq!(resumed.uri(), "file:///fence.json");
    let update = resumed.append(" 2]}").expect("append after resume");
    assert_eq!(update.version, 2);
    assert_eq!(resumed.text(), "{\"k\": [1, 2]}");
    let state = resumed.state_value();
    assert_eq!(state["kind"], "semalume.stream-state");
    assert_eq!(state["started"], true);
    assert_eq!(state["version"], 2);
    assert_eq!(state["stream"]["language"], "json");

    // Malformed checkpoints are rejected explicitly.
    let mut bad = serde_json::to_value(&parsed).unwrap();
    bad["kind"] = json!("semalume.other");
    assert!(semalume::StreamerCheckpoint::from_json(&bad.to_string()).is_err());
    let mut bad_schema = serde_json::to_value(&parsed).unwrap();
    bad_schema["schema_version"] = json!("2.0.0");
    assert!(semalume::StreamerCheckpoint::from_json(&bad_schema.to_string()).is_err());
}
