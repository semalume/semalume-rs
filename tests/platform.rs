use std::path::PathBuf;

use semalume::format::{format_document, format_range, FormattingModel};
use semalume::{cst, semtokens, IncrementalEngine, Lexicon, PositionEncoding, TextChange};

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
        .load_language(
            language,
            &dir.join(format!("{language}.parg.json")),
            &dir.join(format!("{language}.smls.json")),
        )
        .expect("load language");
    lexicon
}

const DOC: &str = "{\n  \"name\": \"semalume\",\n  \"items\": [1, 2, 3],\n  \"flag\": true\n}\n";

#[test]
fn cst_is_lossless_and_structured() {
    let lexicon = lexicon_for("json");
    let stream = lexicon.tokenize("json", None, DOC).expect("tokenize");
    let grammar = lexicon.language("json").unwrap();
    let shape = grammar.grammar.artifact.parse_shape("main", DOC).expect("shape");
    let tree = cst::build(
        &stream,
        DOC,
        Some(&shape),
        true,
        Some(&grammar.classification),
    );
    assert!(tree.reconstructs(DOC));
    let root = &tree.nodes[tree.root];
    assert_eq!(root.kind.as_ref(), "document");
    assert_eq!(root.start, 0);
    assert_eq!(root.end, DOC.len());
    assert!(tree
        .nodes
        .iter()
        .any(|node| node.kind.as_ref() == "key_string" && node.role.as_deref() == Some("entity.name.label")));
    assert!(tree.nodes.iter().any(|node| node.kind.as_ref() == "number_integer" && node.role.is_some()));
    assert!(tree.nodes.iter().any(|node| node.trivia));
    // Node at a key offset resolves to a leaf spanning that offset.
    let offset = DOC.find("semalume").unwrap();
    let leaf = tree.node_at(offset).expect("node at offset");
    assert!(tree.nodes[leaf].start <= offset && offset < tree.nodes[leaf].end);
    assert_eq!(tree.text(DOC, leaf), "semalume");
    let mut ids: Vec<u64> = tree.nodes.iter().map(|node| node.id).collect();
    ids.sort_unstable();
    let before = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), before, "node ids are unique");
}

#[test]
fn cst_on_malformed_input_marks_recovery() {
    let lexicon = lexicon_for("json");
    let input = "{\"a\": ";
    let stream = lexicon.tokenize("json", None, input).expect("tokenize");
    let grammar = lexicon.language("json").unwrap();
    let shape = grammar.grammar.artifact.parse_shape_recovering("main", input).ok();
    let complete = shape
        .as_ref()
        .and_then(|value| value.get("ok"))
        .and_then(|value| value.as_bool())
        == Some(true);
    let tree = cst::build(
        &stream,
        input,
        shape.as_ref().and_then(|value| value.get("shape").or_else(|| value.get("partial"))),
        complete,
        Some(&grammar.classification),
    );
    assert!(tree.reconstructs(input));
    assert!(tree.nodes.iter().any(|node| node.recovery));
}

#[test]
fn incremental_matches_full_across_edit_script() {
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    let doc = "[\n  1,\n  2,\n  3\n]\n";
    let opened = engine.open("file:///doc.json", 1, doc).expect("open");
    assert_eq!(opened.last_update, "full");
    let script: Vec<Vec<TextChange>> = vec![
        vec![TextChange {
            start: doc.find('3').unwrap(),
            end: doc.find('3').unwrap() + 1,
            text: "30".into(),
        }],
        vec![TextChange {
            start: doc.find('2').unwrap(),
            end: doc.find('2').unwrap() + 1,
            text: "20".into(),
        }],
        vec![TextChange {
            start: 0,
            end: 0,
            text: "\n".into(),
        }],
    ];
    let mut text = doc.to_string();
    let mut incremental_seen = false;
    for (index, changes) in script.into_iter().enumerate() {
        // Recompute edit offsets against the current text so every step stays
        // a valid document (the script's needles are unique at each step).
        let changes: Vec<TextChange> = changes
            .into_iter()
            .map(|change| {
                let needle_len = change.end - change.start;
                let old_needle = &doc[change.start..change.end];
                if let Some(found) = text.find(old_needle) {
                    TextChange {
                        start: found,
                        end: found + needle_len,
                        text: change.text,
                    }
                } else {
                    change
                }
            })
            .collect();
        for change in &changes {
            text.replace_range(change.start..change.end, &change.text);
        }
        let snapshot = engine
            .change("file:///doc.json", index as i64 + 2, &changes)
            .expect("change");
        assert_eq!(snapshot.text, text);
        assert!(snapshot.stream.reconstructs(&text));
        if snapshot.last_update == "incremental" {
            incremental_seen = true;
        }
        let full = engine
            .lexicon()
            .tokenize("json", None, &text)
            .expect("full tokenize");
        assert_eq!(
            snapshot.stream.canonical_json(),
            full.canonical_json(),
            "incremental stream differs from full at step {index}"
        );
        let built = engine.ensure_cst("file:///doc.json").expect("cst");
        assert!(built.reconstructs(&text));
    }
    let stats = engine.stats();
    assert!(incremental_seen && stats.incremental_updates > 0, "expected incremental updates: {:?}", stats);
    assert_eq!(stats.full_fallbacks, 3 - stats.incremental_updates);
}

#[test]
fn memo_reuses_previous_document_and_invalidation_clears_it() {
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    engine.open("file:///doc.json", 1, DOC).expect("open");
    let edit = vec![TextChange {
        start: DOC.find("true").unwrap(),
        end: DOC.find("true").unwrap() + 4,
        text: "false".into(),
    }];
    let changed = engine.change("file:///doc.json", 2, &edit).expect("change");
    assert!(matches!(changed.last_update.as_str(), "incremental" | "full-fallback"));
    // Revert to the exact original content: content-addressed memo hit.
    let revert_start = DOC.find("true").unwrap();
    let revert = vec![TextChange {
        start: revert_start,
        end: revert_start + 5,
        text: "true".into(),
    }];
    let reverted = engine.change("file:///doc.json", 3, &revert).expect("revert");
    assert_eq!(reverted.text, DOC);
    assert_eq!(reverted.last_update, "memo-hit");
    assert!(engine.stats().memo_hits >= 1);

    let entries_before = engine.memo_size();
    assert!(entries_before >= 2);
    engine.invalidate_artifacts();
    assert_eq!(engine.memo_size(), 0);
    assert_eq!(engine.stats().invalidations, 1);
    let snapshot = engine.document("file:///doc.json").unwrap();
    assert!(snapshot.revision < engine.revision(), "old snapshots are stale after invalidation");
    assert!(snapshot.cst.is_none(), "cst cache invalidated");
    let refreshed = engine.ensure_cst("file:///doc.json").expect("re-derived cst");
    assert!(refreshed.reconstructs(DOC));
}

#[test]
fn semantic_tokens_full_range_delta_and_encodings() {
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    engine.open("file:///doc.json", 1, DOC).expect("open");
    let full_utf16 = engine
        .semantic_tokens_full("file:///doc.json", PositionEncoding::Utf16)
        .expect("full");
    assert!(!full_utf16.is_empty());
    assert_eq!(full_utf16.len() % 5, 0);
    let full_utf8 = engine
        .semantic_tokens_full("file:///doc.json", PositionEncoding::Utf8)
        .expect("full utf8");
    assert_eq!(full_utf16.len(), full_utf8.len());

    let range = engine
        .semantic_tokens_range("file:///doc.json", PositionEncoding::Utf16, 0, 12)
        .expect("range");
    assert!(range.len() < full_utf16.len());
    assert_eq!(range.len() % 5, 0);

    let start = DOC.find("true").unwrap();
    let edit = vec![TextChange {
        start,
        end: start + 4,
        text: "false".into(),
    }];
    engine.change("file:///doc.json", 2, &edit).expect("change");
    let edits = engine
        .semantic_tokens_delta("file:///doc.json", PositionEncoding::Utf16, &full_utf16)
        .expect("delta");
    let current = engine
        .semantic_tokens_full("file:///doc.json", PositionEncoding::Utf16)
        .expect("full");
    assert_eq!(semtokens::apply_edits(&full_utf16, &edits), current);
}

#[test]
fn invalid_edit_ranges_are_rejected() {
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    engine.open("file:///doc.json", 1, "{\"é\": 1}").expect("open");
    let bad = vec![TextChange {
        start: 2,
        end: 3,
        text: "x".into(),
    }];
    assert!(engine.change("file:///doc.json", 2, &bad).is_err());
    let beyond = vec![TextChange {
        start: 99,
        end: 99,
        text: "x".into(),
    }];
    assert!(engine.change("file:///doc.json", 2, &beyond).is_err());
}


#[test]
fn incremental_cst_reuses_unchanged_nodes() {
    let doc = "[\n  1,\n  2,\n  3\n]\n";
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    let opened = engine.open("file:///doc.json", 1, doc).expect("open");
    let previous_cst = opened.cst.clone().expect("cst built on open");
    let start = doc.find('3').unwrap();
    let changes = vec![TextChange {
        start,
        end: start + 1,
        text: "30".into(),
    }];
    let changed = engine.change("file:///doc.json", 2, &changes).expect("change");
    assert_eq!(changed.last_update, "incremental");
    assert!(changed.cst.is_none(), "incremental CST splice is deferred until requested");
    let spliced = engine.ensure_cst("file:///doc.json").expect("incremental cst retained");
    assert!(spliced.reconstructs(&changed.text));
    assert!(engine.stats().cst_incremental_updates >= 1);
    let mut ids: Vec<u64> = spliced.nodes.iter().map(|node| node.id).collect();
    ids.sort_unstable();
    let count = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), count, "spliced CST node ids remain unique");
    let previous_ids: std::collections::HashSet<u64> = previous_cst.nodes.iter().map(|node| node.id).collect();
    let reused = spliced.nodes.iter().filter(|node| previous_ids.contains(&node.id)).count();
    assert!(reused > 0, "spliced CST reuses unchanged node ids");
    let full_rebuilds_before = engine.stats().cst_full_rebuilds;
    let ensured = engine.ensure_cst("file:///doc.json").expect("cst");
    assert_eq!(ensured.text_hash, spliced.text_hash);
    assert_eq!(engine.stats().cst_full_rebuilds, full_rebuilds_before);

    let mut fresh = IncrementalEngine::new(lexicon_for("json"), "json", None);
    fresh.open("file:///doc.json", 1, &changed.text).expect("fresh");
    assert_eq!(
        changed.stream.canonical_json(),
        fresh.document("file:///doc.json").unwrap().stream.canonical_json()
    );
    assert_eq!(engine.diagnostics("file:///doc.json"), fresh.diagnostics("file:///doc.json"));
    let hits_before = engine.stats().diagnostic_memo_hits;
    let again = engine.diagnostics("file:///doc.json");
    assert_eq!(again, fresh.diagnostics("file:///doc.json"));
    assert!(engine.stats().diagnostic_memo_hits > hits_before);
}

#[test]
fn incremental_diagnostics_tokens_and_formatting_match_full_recompute() {
    let model = FormattingModel::generic("json");
    let doc = "[\n  1,\n  2,\n  3\n]\n";
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    engine.open("file:///doc.json", 1, doc).expect("open");
    let edits: Vec<(&str, &str)> = vec![("3", "30"), ("2", "20"), ("1", "10")];
    let mut text = doc.to_string();
    let mut previous_tokens: Option<Vec<u32>> = None;
    for (index, (needle, replacement)) in edits.into_iter().enumerate() {
        let start = text.find(needle).unwrap();
        let changes = vec![TextChange {
            start,
            end: start + needle.len(),
            text: replacement.to_string(),
        }];
        text.replace_range(start..start + needle.len(), replacement);
        let snapshot = engine
            .change("file:///doc.json", index as i64 + 2, &changes)
            .expect("change");
        let mut fresh = IncrementalEngine::new(lexicon_for("json"), "json", None);
        let fresh_snapshot = fresh.open("file:///doc.json", 1, &text).expect("fresh open");
        assert_eq!(snapshot.stream.canonical_json(), fresh_snapshot.stream.canonical_json());
        assert_eq!(engine.diagnostics("file:///doc.json"), fresh.diagnostics("file:///doc.json"));
        let full_tokens = engine
            .semantic_tokens_full("file:///doc.json", PositionEncoding::Utf16)
            .expect("full tokens");
        if let Some(previous) = previous_tokens.as_ref() {
            let delta = engine
                .semantic_tokens_delta("file:///doc.json", PositionEncoding::Utf16, previous)
                .expect("delta");
            assert_eq!(semtokens::apply_edits(previous, &delta), full_tokens);
        }
        previous_tokens = Some(full_tokens);
        let whole = format_document(&snapshot.stream, &snapshot.text, &model).expect("format");
        let fresh_whole = format_document(&fresh_snapshot.stream, &fresh_snapshot.text, &model).expect("fresh format");
        assert_eq!(whole, fresh_whole);
        let mid = snapshot.text.len() / 2;
        let line_start = snapshot.text[..mid].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = snapshot.text[mid..].find('\n').map(|i| mid + i + 1).unwrap_or(snapshot.text.len());
        let ranged = format_range(&snapshot.stream, &snapshot.text, &model, line_start, line_end).expect("range format");
        let fresh_ranged = format_range(&fresh_snapshot.stream, &fresh_snapshot.text, &model, line_start, line_end).expect("fresh range format");
        assert_eq!(ranged, fresh_ranged);
    }
    assert!(engine.stats().incremental_updates > 0);
}

#[test]
fn memo_revert_after_incremental_splice_rebuilds_original_cst() {
    let mut engine = IncrementalEngine::new(lexicon_for("json"), "json", None);
    engine.open("file:///doc.json", 1, DOC).expect("open");
    let start = DOC.find("true").unwrap();
    let edit = vec![TextChange {
        start,
        end: start + 4,
        text: "false".into(),
    }];
    let changed = engine.change("file:///doc.json", 2, &edit).expect("change");
    assert_eq!(changed.last_update, "incremental");
    assert!(engine.ensure_cst("file:///doc.json").unwrap().reconstructs(&changed.text));
    let revert = vec![TextChange {
        start,
        end: start + 5,
        text: "true".into(),
    }];
    let reverted = engine.change("file:///doc.json", 3, &revert).expect("revert");
    assert_eq!(reverted.last_update, "memo-hit");
    assert!(reverted.cst.as_ref().map(|cst| cst.reconstructs(DOC)).unwrap_or(true));
    assert!(engine.ensure_cst("file:///doc.json").unwrap().reconstructs(DOC));
}
