use std::path::PathBuf;

use semalume::format::{apply_edits, format_document, FormattingModel};
use semalume::Lexicon;
use serde_json::Value;

fn fixture() -> Option<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../grammars/conformance/format-result.json");
    if !path.is_file() {
        eprintln!("skipping shared format fixture: {path:?} is not present");
        return None;
    }
    Some(serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap())
}

fn json_lexicon() -> Option<Lexicon> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../build/artifacts/languages/json");
    if !dir.join("json.parg.json").is_file() {
        eprintln!("skipping shared format fixture: json artifacts are not present");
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
        .join("../build/artifacts/formatting/json.smlf.json");
    if !path.is_file() {
        return None;
    }
    Some(FormattingModel::load(&path).expect("load formatting model"))
}

#[test]
fn format_results_match_the_shared_conformance_fixture() {
    let Some(fixture) = fixture() else { return; };
    let Some(lexicon) = json_lexicon() else { return; };
    let Some(model) = json_model() else { return; };
    assert_eq!(fixture["kind"], "semalume.format-result-conformance");
    let profile = &fixture["profile"];
    let result_fields: Vec<&str> = profile["result_fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    let edit_fields: Vec<&str> = profile["edit_fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();

    for vector in fixture["vectors"].as_array().unwrap() {
        let language = vector["language"].as_str().unwrap();
        assert_eq!(language, "json");
        let input = vector["input"].as_str().unwrap();
        let stream = lexicon.tokenize(language, None, input).unwrap();
        let edits = format_document(&stream, input, &model).unwrap();
        let formatted = apply_edits(input, &edits);
        assert_eq!(
            formatted,
            vector["formatted"].as_str().unwrap(),
            "vector {}",
            vector["name"]
        );
        assert_eq!(
            edits.len(),
            vector["edit_count"].as_u64().unwrap() as usize,
            "vector {} edit count",
            vector["name"]
        );
        let result = serde_json::json!({
            "kind": "semalume.format-edits",
            "schema_version": "1.0.0",
            "language": language,
            "mode": vector["mode"],
            "edits": edits.iter().map(|edit| edit.to_value()).collect::<Vec<_>>(),
            "formatted": formatted,
        });
        for field in &result_fields {
            assert!(result.get(*field).is_some(), "result lacks {field}: {result}");
        }
        assert_eq!(result["kind"], profile["kind"]);
        for edit in result["edits"].as_array().unwrap() {
            let keys: Vec<&str> = edit.as_object().unwrap().keys().map(String::as_str).collect();
            for field in &edit_fields {
                assert!(keys.contains(field), "edit lacks {field}: {edit}");
            }
        }
    }
}
