use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use semalume::smp::SmpServer;
use semalume::{IncrementalEngine, Lexicon, LineIndex, PositionEncoding, Range, SemanticIndex};
use serde_json::{json, Value};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn language_paths(id: &str) -> Option<(PathBuf, PathBuf)> {
    let dir = root()
        .join("build/artifacts/languages")
        .join(id);
    let grammar = dir.join(format!("{id}.parg.json"));
    let classification = dir.join(format!("{id}.smls.json"));
    if grammar.is_file() && classification.is_file() {
        Some((grammar, classification))
    } else {
        eprintln!("skipping semantic index test: {id} build artifacts are not present");
        None
    }
}

fn lexicon(id: &str) -> Option<Lexicon> {
    let (grammar, classification) = language_paths(id)?;
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(id, &grammar, &classification)
        .expect("load language");
    Some(lexicon)
}

fn range_for(text: &str, start: usize, end: usize) -> Range {
    LineIndex::new(text).range_of(text, start, end, PositionEncoding::Utf16)
}

const JSON_A: &str = "{\n  \"alpha\": [1, true],\n  \"true\": 0,\n  \"beta\": \"x\"\n}\n";
const JSON_B: &str = "{\n  \"alpha\": true\n}\n";
const JS_A: &str = "function foo(x) { return x + 1; }\nconst y = foo(2);\ny;\n";

fn json_index() -> Option<SemanticIndex<'static>> {
    // The lexicon must outlive the index; leak the tiny test lexicon so the
    // helper can return an owned index without threading lifetimes.
    let lexicon: &'static Lexicon = Box::leak(Box::new(lexicon("json")?));
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///a.json".to_string(),
        ("json".to_string(), JSON_A.to_string()),
    );
    docs.insert(
        "file:///b.json".to_string(),
        ("json".to_string(), JSON_B.to_string()),
    );
    let mut index = SemanticIndex::new(lexicon);
    index.rebuild(&docs).expect("rebuild index");
    Some(index)
}

#[test]
fn json_symbols_definition_references_rename_and_scip() {
    let Some(index) = json_index() else {
        return;
    };

    // Document symbols: JSON object keys are `entity.name.label` definitions,
    // normalized without quotes, with ranges covering the inner identifier.
    let symbols = index.document_symbols("file:///a.json");
    let names: Vec<(&str, &str)> = symbols
        .iter()
        .map(|(name, kind, _)| (name.as_str(), kind.as_str()))
        .collect();
    assert_eq!(
        names,
        vec![("alpha", "label"), ("true", "label"), ("beta", "label")]
    );
    assert_eq!(symbols[0].2, range_for(JSON_A, 5, 10));
    assert_eq!(symbols[1].2, range_for(JSON_A, 27, 31));
    assert_eq!(symbols[2].2, range_for(JSON_A, 40, 44));

    // Workspace symbols are query-filtered across documents.
    let workspace = index.workspace_symbols("ALP");
    assert_eq!(workspace.len(), 2);
    assert_eq!(workspace[0].0, "alpha");
    assert_eq!(workspace[0].1, "label");
    assert_eq!(workspace[0].2, "file:///a.json");
    assert_eq!(workspace[0].3, range_for(JSON_A, 5, 10));
    assert_eq!(workspace[1].2, "file:///b.json");
    assert_eq!(workspace[1].3, range_for(JSON_B, 5, 10));

    // Definitions prefer the current document.
    let definition = index.definition("file:///a.json", 5);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, "file:///a.json");
    assert_eq!(definition[0].range, range_for(JSON_A, 5, 10));

    // A reference with no local definition resolves to a workspace definition:
    // `true` in b.json points at the `"true"` key in a.json.
    let true_offset_b = JSON_B.find("true").unwrap();
    let definition = index.definition("file:///b.json", true_offset_b);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, "file:///a.json");
    assert_eq!(definition[0].range, range_for(JSON_A, 27, 31));

    // References are document-local first, then workspace, and honor
    // `include_declaration`.
    let references = index.references("file:///a.json", 5, true);
    assert_eq!(references.len(), 2);
    assert_eq!(references[0].uri, "file:///a.json");
    assert_eq!(references[0].range, range_for(JSON_A, 5, 10));
    assert_eq!(references[1].uri, "file:///b.json");
    assert_eq!(references[1].range, range_for(JSON_B, 5, 10));
    assert!(index.references("file:///a.json", 5, false).is_empty());

    let all_true = index.references("file:///b.json", true_offset_b, true);
    assert_eq!(all_true.len(), 3);
    assert_eq!(all_true[0].uri, "file:///b.json");
    let without_declarations = index.references("file:///b.json", true_offset_b, false);
    assert_eq!(without_declarations.len(), 2);
    assert_eq!(without_declarations[0].uri, "file:///b.json");
    assert_eq!(without_declarations[1].uri, "file:///a.json");

    // Rename emits edits for every occurrence across the workspace, with
    // ranges narrowed to the identifier inside quotes.
    let edits = index.rename("file:///a.json", 5, "omega");
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].range, range_for(JSON_A, 5, 10));
    assert_eq!(edits[1].range, range_for(JSON_B, 5, 10));
    assert!(edits.iter().all(|edit| edit.new_text == "omega"));

    // SCIP-style export: metadata + documents/occurrences + symbol table.
    let scip = index.export_scip();
    assert_eq!(scip["kind"], "semalume.scip");
    assert_eq!(scip["metadata"]["tool"], "semalume-rs");
    assert_eq!(scip["metadata"]["position_encoding"], "utf-16");
    assert_eq!(scip["metadata"]["documents"], 2);
    let documents = scip["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 2);
    let doc_a = documents
        .iter()
        .find(|document| document["uri"] == "file:///a.json")
        .expect("document a");
    let occurrences = doc_a["occurrences"].as_array().unwrap();
    let alpha = occurrences
        .iter()
        .find(|occurrence| occurrence["symbol"] == "semalume:alpha")
        .expect("alpha occurrence");
    assert_eq!(alpha["role"], "definition");
    assert_eq!(alpha["syntax_kind"], "entity.name.label");
    assert_eq!(alpha["range"]["start"]["line"], 1);
    assert_eq!(alpha["range"]["start"]["character"], 3);
    assert_eq!(alpha["enclosing_range"]["start"]["line"], 1);
    assert_eq!(alpha["enclosing_range"]["start"]["character"], 3);
    let true_reference = occurrences
        .iter()
        .find(|occurrence| {
            occurrence["symbol"] == "semalume:true" && occurrence["role"] == "reference"
        })
        .expect("true reference");
    assert_eq!(true_reference["syntax_kind"], "keyword.constant");
    assert_eq!(
        true_reference["enclosing_range"],
        json!(range_for(JSON_A, 0, JSON_A.len()))
    );
    let symbols_table = scip["symbols"].as_array().unwrap();
    let alpha_symbol = symbols_table
        .iter()
        .find(|symbol| symbol["symbol"] == "semalume:alpha")
        .expect("alpha symbol");
    assert_eq!(alpha_symbol["name"], "alpha");
    assert_eq!(alpha_symbol["kind"], "label");
    assert_eq!(alpha_symbol["definitions"].as_array().unwrap().len(), 2);
    assert_eq!(alpha_symbol["references"], 0);
    let true_symbol = symbols_table
        .iter()
        .find(|symbol| symbol["symbol"] == "semalume:true")
        .expect("true symbol");
    assert_eq!(true_symbol["definitions"].as_array().unwrap().len(), 1);
    assert_eq!(true_symbol["references"], 2);
}

#[test]
fn javascript_keyword_declaration_pairing_and_rename() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///a.js".to_string(),
        ("javascript".to_string(), JS_A.to_string()),
    );
    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild index");

    // `const y` pairs a `keyword.declaration` token with the following
    // identifier even though its role is `entity.name.other`.
    let symbols = index.document_symbols("file:///a.js");
    let y_symbols: Vec<_> = symbols
        .iter()
        .filter(|(name, _, _)| name == "y")
        .collect();
    assert_eq!(y_symbols.len(), 1);
    assert_eq!(y_symbols[0].1, "variable");
    assert_eq!(y_symbols[0].2, range_for(JS_A, 40, 41));
    assert!(symbols.iter().any(|(name, kind, _)| name == "foo" && kind == "function"));

    // `y;` is a reference to the paired declaration.
    let definition = index.definition("file:///a.js", 52);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].range, range_for(JS_A, 40, 41));

    let references = index.references("file:///a.js", 40, true);
    assert_eq!(references.len(), 2);
    assert_eq!(references[0].range, range_for(JS_A, 40, 41));
    assert_eq!(references[1].range, range_for(JS_A, 52, 53));
    let without_declaration = index.references("file:///a.js", 40, false);
    assert_eq!(without_declaration.len(), 1);
    assert_eq!(without_declaration[0].range, range_for(JS_A, 52, 53));

    let edits = index.rename("file:///a.js", 40, "count");
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].range, range_for(JS_A, 40, 41));
    assert_eq!(edits[1].range, range_for(JS_A, 52, 53));
    assert!(edits.iter().all(|edit| edit.new_text == "count"));

    let scip = index.export_scip();
    let symbols_table = scip["symbols"].as_array().unwrap();
    let y_symbol = symbols_table
        .iter()
        .find(|symbol| symbol["symbol"] == "semalume:y")
        .expect("y symbol");
    assert_eq!(y_symbol["kind"], "variable");
    assert_eq!(y_symbol["definitions"].as_array().unwrap().len(), 1);
    assert_eq!(y_symbol["references"], 1);
    assert!(symbols_table.iter().any(|symbol| symbol["name"] == "x"));
}

#[test]
fn cli_index_emits_scip_like_json() {
    let Some((grammar, classification)) = language_paths("json") else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("semalume-index-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let a_path = dir.join("a.json");
    let b_path = dir.join("b.json");
    std::fs::write(&a_path, JSON_A).expect("write a.json");
    std::fs::write(&b_path, JSON_B).expect("write b.json");

    let output = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
        .arg("index")
        .arg("--grammar")
        .arg(&grammar)
        .arg("--classification")
        .arg(&classification)
        .arg("--language")
        .arg("json")
        .arg("--file")
        .arg(format!("file:///a.json={}", a_path.display()))
        .arg("--file")
        .arg(format!("file:///b.json={}", b_path.display()))
        .output()
        .expect("run semalume-rs index");
    assert!(
        output.status.success(),
        "index command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).expect("parse index JSON");
    assert_eq!(value["kind"], "semalume.scip");
    assert_eq!(value["documents"].as_array().unwrap().len(), 2);
    assert_eq!(value["metadata"]["position_encoding"], "utf-16");
    let symbols = value["symbols"].as_array().unwrap();
    assert!(symbols.iter().any(|symbol| symbol["symbol"] == "semalume:alpha"));

    std::fs::remove_file(&a_path).ok();
    std::fs::remove_file(&b_path).ok();
    std::fs::remove_dir(&dir).ok();
}

#[test]
fn smp_workspace_symbols_definition_and_references() {
    let Some(lexicon) = lexicon("json") else {
        return;
    };
    let engine = IncrementalEngine::new(lexicon, "json", None);
    let mut server = SmpServer::new(engine, "json", None, None, None, None);
    let mut request = |method: &str, params: Value| -> Value {
        let responses = server.handle(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        }));
        let response = responses
            .into_iter()
            .find(|message| message.get("id") == Some(&json!(1)))
            .expect("response for id 1");
        assert!(
            response.get("error").is_none(),
            "{method} failed: {}",
            response["error"]
        );
        response["result"].clone()
    };

    request(
        "smp/open",
        json!({"uri": "file:///a.json", "text": JSON_A, "version": 1}),
    );
    request(
        "smp/open",
        json!({"uri": "file:///b.json", "text": JSON_B, "version": 1}),
    );

    let symbols = request("smp/workspaceSymbols", json!({"query": "alp"}));
    let items = symbols["symbols"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["name"] == "alpha"));
    assert!(items.iter().any(|item| item["uri"] == "file:///a.json"));

    let true_offset_b = JSON_B.find("true").unwrap();
    let definition = request(
        "smp/definition",
        json!({"uri": "file:///b.json", "offset": true_offset_b}),
    );
    let locations = definition["locations"].as_array().unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0]["uri"], "file:///a.json");

    let references = request(
        "smp/references",
        json!({
            "uri": "file:///b.json",
            "offset": true_offset_b,
            "includeDeclaration": false
        }),
    );
    let locations = references["locations"].as_array().unwrap();
    assert_eq!(locations.len(), 2);
    assert_eq!(locations[0]["uri"], "file:///b.json");
    assert_eq!(locations[1]["uri"], "file:///a.json");
}
