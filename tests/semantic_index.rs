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

    let lsif_output = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
        .arg("index")
        .arg("--grammar")
        .arg(&grammar)
        .arg("--classification")
        .arg(&classification)
        .arg("--language")
        .arg("json")
        .arg("--format")
        .arg("lsif")
        .arg("--file")
        .arg(format!("file:///a.json={}", a_path.display()))
        .arg("--file")
        .arg(format!("file:///b.json={}", b_path.display()))
        .output()
        .expect("run semalume-rs index --format lsif");
    assert!(
        lsif_output.status.success(),
        "index --format lsif failed: {}",
        String::from_utf8_lossy(&lsif_output.stderr)
    );
    let lsif: Value = serde_json::from_slice(&lsif_output.stdout).expect("parse lsif JSON");
    assert_eq!(lsif["kind"], "semalume.lsif");
    assert_eq!(lsif["lsif_version"], "0.4.0");
    assert!(!lsif["vertices"].as_array().unwrap().is_empty());
    assert!(!lsif["edges"].as_array().unwrap().is_empty());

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

    // Cross-document rename edits grouped by document URI.
    let rename = request(
        "smp/rename",
        json!({"uri": "file:///b.json", "offset": true_offset_b, "newName": "verity"}),
    );
    let changes = rename["changes"].as_object().unwrap();
    assert!(changes.contains_key("file:///a.json"));
    assert!(changes.contains_key("file:///b.json"));
    assert_eq!(changes["file:///a.json"].as_array().unwrap().len(), 2);
    assert_eq!(changes["file:///b.json"].as_array().unwrap().len(), 1);
    assert!(changes
        .values()
        .all(|edits| edits
            .as_array()
            .unwrap()
            .iter()
            .all(|edit| edit["newText"] == "verity")));
}

const JS_SCOPES: &str = "const x = 0;\nfunction foo() { const x = 1; return x; }\nfunction bar() { return x; }\n";
const JS_SHARED_A: &str = "function shared(v) { return v; }\n";
const JS_SHARED_B: &str = "shared(1);\n";

#[test]
fn scope_aware_resolution_handles_shadowing_and_siblings() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///scope.js".to_string(),
        ("javascript".to_string(), JS_SCOPES.to_string()),
    );
    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild index");

    let inner_ref = JS_SCOPES.find("return x").unwrap() + 7;
    let outer_ref = JS_SCOPES.rfind("return x").unwrap() + 7;
    let inner_def = JS_SCOPES.find("const x = 1").unwrap() + 6;
    let outer_def = JS_SCOPES.find("const x = 0").unwrap() + 6;

    // Inner scope shadows the outer definition.
    let inner_definition = index.definition("file:///scope.js", inner_ref);
    assert_eq!(inner_definition.len(), 1);
    assert_eq!(inner_definition[0].range, range_for(JS_SCOPES, inner_def, inner_def + 1));

    // The sibling `bar` scope cannot see the definition inside `foo`; it sees
    // only the top-level definition.
    let outer_definition = index.definition("file:///scope.js", outer_ref);
    assert_eq!(outer_definition.len(), 1);
    assert_eq!(outer_definition[0].range, range_for(JS_SCOPES, outer_def, outer_def + 1));

    // References/rename group by symbol identity: innermost definition + its
    // uses only.
    let inner_refs = index.references("file:///scope.js", inner_def, true);
    assert_eq!(inner_refs.len(), 2);
    assert_eq!(inner_refs[0].range, range_for(JS_SCOPES, inner_def, inner_def + 1));
    assert_eq!(inner_refs[1].range, range_for(JS_SCOPES, inner_ref, inner_ref + 1));
    let outer_refs = index.references("file:///scope.js", outer_def, true);
    assert_eq!(outer_refs.len(), 2);
    assert_eq!(outer_refs[0].range, range_for(JS_SCOPES, outer_def, outer_def + 1));
    assert_eq!(outer_refs[1].range, range_for(JS_SCOPES, outer_ref, outer_ref + 1));
    let inner_edits = index.rename("file:///scope.js", inner_def, "renamed");
    assert_eq!(inner_edits.len(), 2);
    assert_eq!(inner_edits[0].range, range_for(JS_SCOPES, inner_def, inner_def + 1));
    assert_eq!(inner_edits[1].range, range_for(JS_SCOPES, inner_ref, inner_ref + 1));

    // SCIP export: the two shadowed `x` symbols have distinct symbol ids.
    let scip = index.export_scip();
    let symbols = scip["symbols"].as_array().unwrap();
    let x_symbols: Vec<_> = symbols
        .iter()
        .filter(|symbol| symbol["name"] == "x")
        .collect();
    assert_eq!(x_symbols.len(), 2, "shadowed definitions are distinct symbols");
    assert!(x_symbols
        .iter()
        .all(|symbol| symbol["definitions"].as_array().unwrap().len() == 1));
    assert_eq!(x_symbols.iter().filter(|s| s["references"] == 1).count(), 2);
}

#[test]
fn cross_document_scope_aware_definition_and_rename() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///a.js".to_string(),
        ("javascript".to_string(), JS_SHARED_A.to_string()),
    );
    docs.insert(
        "file:///b.js".to_string(),
        ("javascript".to_string(), JS_SHARED_B.to_string()),
    );
    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild index");

    let call_offset = JS_SHARED_B.find("shared").unwrap();
    let definition = index.definition("file:///b.js", call_offset);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, "file:///a.js");

    let references = index.references("file:///b.js", call_offset, true);
    assert_eq!(references.len(), 2);
    assert_eq!(references[0].uri, "file:///b.js");
    assert_eq!(references[1].uri, "file:///a.js");

    let edits = index.rename_edits("file:///b.js", call_offset, "shared_next");
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].0, "file:///b.js");
    assert_eq!(edits[1].0, "file:///a.js");
    assert!(edits.iter().all(|(_, edit)| edit.new_text == "shared_next"));
}

#[test]
fn declarative_semantic_overlay_adds_definition_roles_and_scopes() {
    let Some(lexicon) = lexicon("json") else {
        return;
    };
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///overlay.json".to_string(),
        ("json".to_string(), JSON_A.to_string()),
    );
    let mut index = SemanticIndex::new(&lexicon);
    // Declare keyword constants (`true`) as symbol definitions and bracket
    // delimiters as scope boundaries.
    let overlay = semalume::SemanticOverlay::from_json(&json!({
        "scopes": [{"open": "[", "close": "]"}],
        "definition_roles": ["keyword.constant"],
    }))
    .expect("overlay parses");
    assert_eq!(overlay.scopes.len(), 1);
    index.set_overlay("json", overlay);
    index.rebuild(&docs).expect("rebuild index");

    let symbols = index.document_symbols("file:///overlay.json");
    let names: Vec<&str> = symbols.iter().map(|(name, _, _)| name.as_str()).collect();
    assert!(names.contains(&"true"), "overlay definition role marks `true` as a symbol: {names:?}");
    let true_value_offset = JSON_A.find("[1, true]").unwrap() + 4;
    let definition = index.definition("file:///overlay.json", true_value_offset);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].range, range_for(JSON_A, true_value_offset, true_value_offset + 4));

    // Invalid overlay JSON is rejected explicitly.
    assert!(semalume::SemanticOverlay::from_json(&json!({"scopes": "nope"})).is_err());
}

#[test]
fn scip_export_conforms_to_contract_and_lsif_export_is_consistent() {
    let Some(index) = json_index() else {
        return;
    };
    let scip = index.export_scip();
    let document_count = scip["documents"].as_array().unwrap().len();
    let symbols = scip["symbols"].as_array().unwrap();
    assert_eq!(scip["kind"], "semalume.scip");
    assert_eq!(scip["schema_version"], "1.0.0");
    assert_eq!(scip["metadata"]["schema_version"], "1.0.0");
    assert_eq!(scip["metadata"]["documents"], json!(document_count));
    assert_eq!(scip["metadata"]["symbols"], json!(symbols.len()));
    assert_eq!(scip["metadata"]["position_encoding"], "utf-16");

    // Symbol table: sorted by symbol id, unique entries, definitions present.
    let symbol_ids: Vec<&str> = symbols.iter().map(|s| s["symbol"].as_str().unwrap()).collect();
    let mut sorted_ids = symbol_ids.clone();
    sorted_ids.sort();
    assert_eq!(symbol_ids, sorted_ids);
    assert_eq!(
        symbol_ids.len(),
        symbol_ids.iter().collect::<std::collections::BTreeSet<_>>().len()
    );
    for symbol in symbols {
        assert!(
            !symbol["definitions"].as_array().unwrap().is_empty(),
            "symbol {} has a definition",
            symbol["symbol"]
        );
    }

    // Occurrences: every occurrence references a table symbol; ranges are
    // ordered and enclosed by enclosing_range; reference counts match.
    let mut reference_counts: BTreeMap<String, u64> = BTreeMap::new();
    for document in scip["documents"].as_array().unwrap() {
        assert!(document["uri"].as_str().is_some());
        assert!(document["language"].as_str().is_some());
        for occurrence in document["occurrences"].as_array().unwrap() {
            let id = occurrence["symbol"].as_str().unwrap();
            assert!(symbol_ids.contains(&id), "occurrence symbol {id} in table");
            let range = &occurrence["range"];
            let start = &range["start"];
            let end = &range["end"];
            assert!(start["line"].as_u64().unwrap() <= end["line"].as_u64().unwrap());
            if start["line"] == end["line"] {
                assert!(start["character"].as_u64().unwrap() <= end["character"].as_u64().unwrap());
            }
            let enclosing = &occurrence["enclosing_range"];
            assert!(
                enclosing["start"]["line"].as_u64().unwrap() <= start["line"].as_u64().unwrap()
                    && enclosing["end"]["line"].as_u64().unwrap() >= end["line"].as_u64().unwrap()
            );
            assert!(occurrence["syntax_kind"].as_str().is_some());
            assert!(occurrence["scope_depth"].as_u64().is_some());
            if occurrence["role"] == "reference" {
                *reference_counts.entry(id.to_string()).or_default() += 1;
            }
        }
    }
    for symbol in symbols {
        let id = symbol["symbol"].as_str().unwrap();
        assert_eq!(
            symbol["references"].as_u64().unwrap(),
            *reference_counts.get(id).unwrap_or(&0),
            "reference count for {id}"
        );
    }

    // LSIF producer graph: unique ids, valid edge endpoints, deterministic.
    let lsif = index.export_lsif();
    assert_eq!(lsif["kind"], "semalume.lsif");
    assert_eq!(lsif["lsif_version"], "0.4.0");
    assert_eq!(lsif["metadata"]["documents"], json!(document_count));
    let vertices = lsif["vertices"].as_array().unwrap();
    let edges = lsif["edges"].as_array().unwrap();
    let mut vertex_ids = std::collections::BTreeSet::new();
    let mut vertex_types: BTreeMap<u64, String> = BTreeMap::new();
    for vertex in vertices {
        let id = vertex["id"].as_u64().unwrap();
        assert!(vertex_ids.insert(id), "duplicate vertex id {id}");
        vertex_types.insert(id, vertex["type"].as_str().unwrap().to_string());
    }
    let mut edge_ids = std::collections::BTreeSet::new();
    let mut edge_types = BTreeMap::new();
    for edge in edges {
        let id = edge["id"].as_u64().unwrap();
        assert!(edge_ids.insert(id), "duplicate edge id {id}");
        let out_v = edge["outV"].as_u64().unwrap();
        assert!(vertex_types.contains_key(&out_v), "edge outV {out_v} exists");
        if let Some(list) = edge["inVs"].as_array() {
            for in_v in list {
                assert!(vertex_types.contains_key(&in_v.as_u64().unwrap()));
            }
        }
        edge_types.entry(edge["type"].as_str().unwrap().to_string()).or_insert(0u64);
        *edge_types.get_mut(edge["type"].as_str().unwrap()).unwrap() += 1;
    }
    assert!(edge_types.get("contains").copied().unwrap_or(0) >= document_count as u64);
    assert!(edge_types.get("next").copied().unwrap_or(0) > 0);
    assert!(edge_types.get("definition").copied().unwrap_or(0) > 0);
    assert!(edge_types.get("references").copied().unwrap_or(0) > 0);
    assert!(edge_types.get("item").copied().unwrap_or(0) > 0);
    assert_eq!(
        lsif["metadata"]["symbols"].as_u64().unwrap(),
        edge_types.get("definition").copied().unwrap_or(0)
    );
    assert_eq!(lsif, index.export_lsif(), "LSIF export is deterministic");
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("semantic_index")
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(fixture_dir().join(name)).expect("read semantic index fixture")
}

fn javascript_docs(docs: &[(&str, &str)]) -> BTreeMap<String, (String, String)> {
    docs.iter()
        .map(|(uri, text)| {
            (
                uri.to_string(),
                ("javascript".to_string(), text.to_string()),
            )
        })
        .collect()
}

/// Asserts that the incremental index is observably identical to a full
/// rebuild over `docs`: symbols, definitions, references, renames, and both
/// export formats.
fn assert_matches_rebuild(
    index: &SemanticIndex<'_>,
    lexicon: &Lexicon,
    docs: &BTreeMap<String, (String, String)>,
    probes: &[(&str, usize)],
) {
    let fresh = SemanticIndex::from_documents(lexicon, docs).expect("full rebuild");
    assert_eq!(index.document_uris(), fresh.document_uris());
    for uri in fresh.document_uris() {
        assert_eq!(
            index.document_symbols(&uri),
            fresh.document_symbols(&uri),
            "document symbols for {uri}"
        );
    }
    assert_eq!(index.workspace_symbols(""), fresh.workspace_symbols(""));
    assert_eq!(index.workspace_symbols("x"), fresh.workspace_symbols("x"));
    assert_eq!(
        index.export_scip(),
        fresh.export_scip(),
        "SCIP export matches a full rebuild"
    );
    assert_eq!(
        index.export_lsif(),
        fresh.export_lsif(),
        "LSIF export matches a full rebuild"
    );
    for &(uri, offset) in probes {
        assert_eq!(
            index.definition(uri, offset),
            fresh.definition(uri, offset),
            "definition at {uri}@{offset}"
        );
        assert_eq!(
            index.references(uri, offset, true),
            fresh.references(uri, offset, true),
            "references at {uri}@{offset}"
        );
        assert_eq!(
            index.references(uri, offset, false),
            fresh.references(uri, offset, false),
            "references without declarations at {uri}@{offset}"
        );
        assert_eq!(
            index.rename_edits(uri, offset, "renamed"),
            fresh.rename_edits(uri, offset, "renamed"),
            "rename at {uri}@{offset}"
        );
    }
}

fn symbol_table<'a>(scip: &'a Value, name: &str) -> Vec<&'a Value> {
    scip["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|symbol| symbol["name"] == name)
        .collect()
}

const URI_A: &str = "file:///duplicate_a.js";
const URI_B: &str = "file:///duplicate_b.js";
const URI_C: &str = "file:///consumer.js";
const URI_SHADOW: &str = "file:///shadow.js";
const URI_SHADOW_CONSUMER: &str = "file:///shadow_consumer.js";

fn duplicate_fixture_docs(a: &str, b: &str, c: &str) -> BTreeMap<String, (String, String)> {
    javascript_docs(&[(URI_A, a), (URI_B, b), (URI_C, c)])
}

fn duplicate_probes(a: &str, b: &str, c: &str) -> Vec<(&'static str, usize)> {
    vec![
        (URI_A, a.find("shared").unwrap()),
        (URI_A, a.find("return x").unwrap() + 7),
        (URI_B, b.find("shared").unwrap()),
        (URI_C, c.find("shared").unwrap()),
        (URI_C, c.find("const x").unwrap() + 6),
        (URI_C, c.find("shared(x)").unwrap() + 7),
    ]
}

#[test]
fn adversarial_duplicates_and_shadows_resolve_and_rename_across_files() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let a = fixture("duplicate_a.js");
    let b = fixture("duplicate_b.js");
    let c = fixture("consumer.js");

    // Insert out of URI order so slot allocation differs from a full rebuild.
    let mut index = SemanticIndex::new(&lexicon);
    index.update_document(URI_C, "javascript", &c).expect("index consumer");
    index.update_document(URI_B, "javascript", &b).expect("index duplicate_b");
    index.update_document(URI_A, "javascript", &a).expect("index duplicate_a");

    let scip = index.export_scip();

    // Duplicate definitions of `shared` in two files unify into one symbol.
    let shared_symbols = symbol_table(&scip, "shared");
    assert_eq!(shared_symbols.len(), 1);
    assert_eq!(shared_symbols[0]["symbol"], "semalume:shared");
    assert_eq!(shared_symbols[0]["definitions"].as_array().unwrap().len(), 2);
    assert_eq!(shared_symbols[0]["references"], 2);

    // The depth-1 `x` definitions in both files unify into one shadowed
    // symbol; the consumer's top-level `x` keeps a distinct deterministic id.
    // `consumer.js` sorts before `duplicate_*.js`, so it takes the base id.
    let x_symbols = symbol_table(&scip, "x");
    assert_eq!(x_symbols.len(), 2);
    let consumer_x = x_symbols
        .iter()
        .find(|symbol| symbol["symbol"] == "semalume:x")
        .expect("consumer x symbol");
    let unified_x = x_symbols
        .iter()
        .find(|symbol| symbol["symbol"] == "semalume:x#2")
        .expect("unified shadowed x symbol");
    assert_eq!(unified_x["definitions"].as_array().unwrap().len(), 2);
    assert_eq!(unified_x["references"], 2);
    assert_eq!(consumer_x["definitions"].as_array().unwrap().len(), 1);
    assert_eq!(consumer_x["references"], 1);

    // Cross-file definition falls back deterministically to URI_A.
    let shared_call_c = c.find("shared").unwrap();
    let definition = index.definition(URI_C, shared_call_c);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, URI_A);
    assert_eq!(
        definition[0].range,
        range_for(&a, a.find("shared").unwrap(), a.find("shared").unwrap() + 6)
    );

    // The consumer's `x` resolves to its own top-level definition, never the
    // shadowed depth-1 definitions in the other files.
    let consumer_x_def = c.find("const x").unwrap() + 6;
    let consumer_x_range = range_for(&c, consumer_x_def, consumer_x_def + 1);
    for offset in [consumer_x_def, c.find("shared(x)").unwrap() + 7] {
        let definition = index.definition(URI_C, offset);
        assert_eq!(definition.len(), 1);
        assert_eq!(definition[0].uri, URI_C);
        assert_eq!(definition[0].range, consumer_x_range);
    }

    // Rename `shared` from a call site edits both definitions and both calls.
    let edits = index.rename_edits(URI_C, shared_call_c, "shared_next");
    assert_eq!(edits.len(), 4);
    let mut by_uri: BTreeMap<&str, usize> = BTreeMap::new();
    for (uri, edit) in &edits {
        *by_uri.entry(uri.as_str()).or_default() += 1;
        assert_eq!(edit.new_text, "shared_next");
    }
    assert_eq!(by_uri.get(URI_A), Some(&1));
    assert_eq!(by_uri.get(URI_B), Some(&1));
    assert_eq!(by_uri.get(URI_C), Some(&2));

    // Renaming the shadowed `x` never touches the consumer's `x`.
    let shadowed_edits = index.rename_edits(URI_A, a.find("return x").unwrap() + 7, "inner_x");
    assert_eq!(shadowed_edits.len(), 4);
    assert!(shadowed_edits
        .iter()
        .all(|(uri, _)| uri == URI_A || uri == URI_B));

    // Renaming the consumer's `x` stays inside the consumer document.
    let consumer_edits = index.rename_edits(URI_C, consumer_x_def, "outer_x");
    assert_eq!(consumer_edits.len(), 2);
    assert!(consumer_edits.iter().all(|(uri, _)| uri == URI_C));

    // Incremental insertion is observably identical to a full rebuild.
    let docs = duplicate_fixture_docs(&a, &b, &c);
    assert_matches_rebuild(&index, &lexicon, &docs, &duplicate_probes(&a, &b, &c));
}

#[test]
fn incremental_update_and_remove_match_full_rebuild_with_slot_reuse() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let a = fixture("duplicate_a.js");
    let b = fixture("duplicate_b.js");
    let c = fixture("consumer.js");

    let mut index = SemanticIndex::new(&lexicon);
    index.update_document(URI_A, "javascript", &a).expect("index a");
    index.update_document(URI_B, "javascript", &b).expect("index b");
    index.update_document(URI_C, "javascript", &c).expect("index c");

    let mut docs = duplicate_fixture_docs(&a, &b, &c);
    assert_matches_rebuild(&index, &lexicon, &docs, &duplicate_probes(&a, &b, &c));

    // Update one document: rename its duplicate `shared` definition.
    let b_renamed = b.replace("shared", "shared_next");
    index
        .update_document(URI_B, "javascript", &b_renamed)
        .expect("update b");
    docs.insert(
        URI_B.to_string(),
        ("javascript".to_string(), b_renamed.clone()),
    );
    assert_matches_rebuild(
        &index,
        &lexicon,
        &docs,
        &duplicate_probes(&a, &b_renamed, &c),
    );
    // With the duplicate renamed, the surviving `shared` has one definition
    // and the old definition name no longer exists.
    let scip = index.export_scip();
    let shared_symbols = symbol_table(&scip, "shared");
    assert_eq!(shared_symbols.len(), 1);
    assert_eq!(shared_symbols[0]["definitions"].as_array().unwrap().len(), 1);
    assert_eq!(shared_symbols[0]["references"], 2);
    let renamed_symbols = symbol_table(&scip, "shared_next");
    assert_eq!(renamed_symbols.len(), 1);
    assert_eq!(renamed_symbols[0]["definitions"].as_array().unwrap().len(), 1);
    assert_eq!(renamed_symbols[0]["references"], 0);
    assert_eq!(
        index.definition(URI_C, c.find("shared").unwrap())[0].uri,
        URI_A
    );

    // Removing a document drops its occurrences and its symbols.
    assert!(index.remove_document(URI_A));
    assert!(!index.remove_document(URI_A), "second removal is a no-op");
    docs.remove(URI_A);
    assert!(!index.is_indexed(URI_A));
    assert!(index.document_symbols(URI_A).is_empty());
    assert!(index.definition(URI_A, 0).is_empty());
    assert!(index.references(URI_A, 0, true).is_empty());
    assert!(index.rename(URI_A, 0, "nm").is_empty());
    assert_matches_rebuild(
        &index,
        &lexicon,
        &docs,
        &[
            (URI_B, b_renamed.find("shared_next").unwrap()),
            (URI_C, c.find("const x").unwrap() + 6),
        ],
    );
    let scip = index.export_scip();
    assert_eq!(scip["documents"].as_array().unwrap().len(), 2);
    assert!(scip["documents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|document| document["uri"] != URI_A));
    let lsif = index.export_lsif();
    assert!(lsif["vertices"]
        .as_array()
        .unwrap()
        .iter()
        .all(|vertex| vertex["uri"] != URI_A));

    // Re-adding the removed document reuses its vacant slots and restores the
    // same results as a full rebuild over all three documents.
    let before_readd = index.stats();
    assert!(before_readd.vacant_slots > 0);
    index.update_document(URI_A, "javascript", &a).expect("re-add a");
    docs.insert(URI_A.to_string(), ("javascript".to_string(), a.clone()));
    assert_eq!(index.stats().vacant_slots, 0, "vacant slots are reused");
    assert_matches_rebuild(&index, &lexicon, &docs, &duplicate_probes(&a, &b_renamed, &c));
    assert_eq!(
        index.definition(URI_C, c.find("shared").unwrap())[0].uri,
        URI_A
    );
}

#[test]
fn shadowing_across_documents_survives_incremental_updates() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let shadow = fixture("shadow.js");
    let consumer = fixture("shadow_consumer.js");

    let mut index = SemanticIndex::new(&lexicon);
    index
        .update_document(URI_SHADOW, "javascript", &shadow)
        .expect("index shadow");
    index
        .update_document(URI_SHADOW_CONSUMER, "javascript", &consumer)
        .expect("index shadow consumer");

    let outer_x_def = shadow.find("const x").unwrap() + 6;
    let inner_x_def = shadow.find("const x = 1").unwrap() + 6;
    let bar_x = shadow.rfind("return x").unwrap() + 7;
    let consumer_x = consumer.find("= x").unwrap() + 2;

    let mut docs = javascript_docs(&[
        (URI_SHADOW, shadow.as_str()),
        (URI_SHADOW_CONSUMER, consumer.as_str()),
    ]);
    let probes = vec![
        (URI_SHADOW, outer_x_def),
        (URI_SHADOW, inner_x_def),
        (URI_SHADOW, bar_x),
        (URI_SHADOW_CONSUMER, consumer_x),
    ];
    assert_matches_rebuild(&index, &lexicon, &docs, &probes);
    // The consumer's `x` sees the outer definition, never the shadowing inner
    // one, and the inner definition owns only its own document's use.
    let definition = index.definition(URI_SHADOW_CONSUMER, consumer_x);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, URI_SHADOW);
    assert_eq!(
        definition[0].range,
        range_for(&shadow, outer_x_def, outer_x_def + 1)
    );
    let references = index.references(URI_SHADOW_CONSUMER, consumer_x, true);
    assert_eq!(references.len(), 3);
    assert!(references
        .iter()
        .all(|location| location.range != range_for(&shadow, inner_x_def, inner_x_def + 1)));

    // Dropping the outer definition rebinds the consumer to the remaining one.
    let inner_only = "function foo() { const x = 1; return x; }\nfunction bar() { return x; }\n";
    index
        .update_document(URI_SHADOW, "javascript", inner_only)
        .expect("update shadow");
    docs.insert(
        URI_SHADOW.to_string(),
        ("javascript".to_string(), inner_only.to_string()),
    );
    let inner_only_def = inner_only.find("const x").unwrap() + 6;
    let probes_after = vec![(URI_SHADOW, inner_only_def), (URI_SHADOW_CONSUMER, consumer_x)];
    assert_matches_rebuild(&index, &lexicon, &docs, &probes_after);
    let definition = index.definition(URI_SHADOW_CONSUMER, consumer_x);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, URI_SHADOW);
    assert_eq!(
        definition[0].range,
        range_for(inner_only, inner_only_def, inner_only_def + 1)
    );

    // Renaming the remaining binding leaves the consumer's `x` unresolved and
    // removes the stale `x` definition from the workspace.
    let renamed = "function foo() { const w = 1; return w; }\nfunction bar() { return x; }\n";
    index
        .update_document(URI_SHADOW, "javascript", renamed)
        .expect("update shadow");
    docs.insert(
        URI_SHADOW.to_string(),
        ("javascript".to_string(), renamed.to_string()),
    );
    assert_matches_rebuild(&index, &lexicon, &docs, &probes_after);
    assert!(index.definition(URI_SHADOW_CONSUMER, consumer_x).is_empty());
    assert!(index
        .workspace_symbols("w")
        .iter()
        .any(|(name, _, uri, _)| name == "w" && uri == URI_SHADOW));
    assert!(index
        .workspace_symbols("x")
        .iter()
        .all(|(name, _, _, _)| name != "x"));

    // Emptying a document removes its occurrences but keeps the URI indexed.
    index
        .update_document(URI_SHADOW_CONSUMER, "javascript", "")
        .expect("empty consumer");
    docs.insert(
        URI_SHADOW_CONSUMER.to_string(),
        ("javascript".to_string(), String::new()),
    );
    assert_eq!(
        index.document_uris(),
        vec![URI_SHADOW.to_string(), URI_SHADOW_CONSUMER.to_string()]
    );
    assert!(index.document_symbols(URI_SHADOW_CONSUMER).is_empty());
    assert!(index.definition(URI_SHADOW_CONSUMER, consumer_x).is_empty());
    let probe = [(URI_SHADOW, inner_only_def)];
    assert_matches_rebuild(&index, &lexicon, &docs, &probe);

    // Removing the last real document leaves an empty workspace.
    assert!(index.remove_document(URI_SHADOW));
    docs.remove(URI_SHADOW);
    assert_eq!(index.document_uris(), vec![URI_SHADOW_CONSUMER.to_string()]);
    assert!(index.workspace_symbols("").is_empty());
    assert_matches_rebuild(&index, &lexicon, &docs, &[]);
}

#[test]
fn deleted_file_rebinds_cross_file_definition_references_and_rename() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let a = fixture("duplicate_a.js");
    let b = fixture("duplicate_b.js");
    let c = fixture("consumer.js");

    let mut index = SemanticIndex::new(&lexicon);
    index.update_document(URI_A, "javascript", &a).expect("index a");
    index.update_document(URI_B, "javascript", &b).expect("index b");
    index.update_document(URI_C, "javascript", &c).expect("index c");

    let shared_call_c = c.find("shared").unwrap();

    // Before deletion the cross-file definition prefers URI_A.
    let definition = index.definition(URI_C, shared_call_c);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, URI_A);
    assert_eq!(index.references(URI_C, shared_call_c, true).len(), 4);

    // Delete one of the duplicate definers.
    assert!(index.remove_document(URI_A));

    // The call site now resolves to the surviving definition in URI_B.
    let definition = index.definition(URI_C, shared_call_c);
    assert_eq!(definition.len(), 1);
    assert_eq!(definition[0].uri, URI_B);

    let references = index.references(URI_C, shared_call_c, true);
    assert_eq!(references.len(), 3);
    assert!(references.iter().all(|location| location.uri != URI_A));
    assert!(references.iter().any(|location| location.uri == URI_B));
    assert_eq!(
        references.iter().filter(|location| location.uri == URI_C).count(),
        2
    );

    let edits = index.rename_edits(URI_C, shared_call_c, "shared_next");
    assert_eq!(edits.len(), 3);
    assert!(edits.iter().all(|(uri, _)| uri != URI_A));
    assert_eq!(edits.iter().filter(|(uri, _)| uri == URI_B).count(), 1);
    assert_eq!(edits.iter().filter(|(uri, _)| uri == URI_C).count(), 2);

    // Exports match a rebuild over the surviving documents.
    let docs = javascript_docs(&[(URI_B, b.as_str()), (URI_C, c.as_str())]);
    assert_matches_rebuild(
        &index,
        &lexicon,
        &docs,
        &[(URI_B, b.find("shared").unwrap()), (URI_C, shared_call_c)],
    );
    let scip = index.export_scip();
    assert_eq!(scip["metadata"]["documents"], 2);
    assert!(symbol_table(&scip, "shared")
        .iter()
        .all(|symbol| symbol["definitions"].as_array().unwrap().len() == 1));
    let lsif = index.export_lsif();
    assert_eq!(lsif["metadata"]["documents"], 2);
}

#[test]
fn incremental_stats_show_bounded_retokenization_and_stable_symbol_roots() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let a = fixture("duplicate_a.js");
    let b = fixture("duplicate_b.js");
    let c = fixture("consumer.js");
    let docs = duplicate_fixture_docs(&a, &b, &c);

    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild");
    let baseline = index.stats();
    assert_eq!(baseline.documents, 3);
    assert_eq!(baseline.full_rebuilds, 1);
    assert_eq!(baseline.incremental_updates, 0);
    assert_eq!(baseline.tokenized_documents, 3);
    assert_eq!(baseline.resolution_passes, 1);
    assert_eq!(baseline.vacant_slots, 0);

    let total_offset = c.find("total").unwrap();
    let total_root = index
        .symbol_root_at(URI_C, total_offset)
        .expect("total symbol root");
    let a_occurrences = index.export_scip()["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|document| document["uri"] == URI_A)
        .unwrap()["occurrences"]
        .as_array()
        .unwrap()
        .len() as u64;

    // Updating one document re-tokenizes only that document and re-resolves.
    let b_updated = b.replace("shared", "shared_next");
    index
        .update_document(URI_B, "javascript", &b_updated)
        .expect("update b");
    let after_update = index.stats();
    assert_eq!(
        after_update.tokenized_documents,
        baseline.tokenized_documents + 1
    );
    assert_eq!(after_update.incremental_updates, 1);
    assert_eq!(after_update.full_rebuilds, 1);
    assert_eq!(after_update.resolution_passes, 2);
    assert_eq!(after_update.documents, 3);
    assert_eq!(after_update.occurrences, baseline.occurrences);
    assert_eq!(
        after_update.vacant_slots, 0,
        "an updated document reuses its own slots"
    );
    assert_eq!(
        index.symbol_root_at(URI_C, total_offset),
        Some(total_root),
        "untouched symbol identity is stable"
    );

    // Removing a document frees its slots without tokenizing anything.
    assert!(index.remove_document(URI_A));
    let after_remove = index.stats();
    assert_eq!(
        after_remove.tokenized_documents,
        after_update.tokenized_documents
    );
    assert_eq!(after_remove.incremental_updates, 2);
    assert_eq!(after_remove.documents, 2);
    assert_eq!(after_remove.occurrences, baseline.occurrences - a_occurrences);
    assert_eq!(after_remove.vacant_slots, a_occurrences);
    assert_eq!(index.symbol_root_at(URI_C, total_offset), Some(total_root));

    // Removing an unknown document is a no-op.
    assert!(!index.remove_document("file:///missing.js"));
    assert_eq!(index.stats().incremental_updates, 2);

    // A failed update leaves the index and its counters untouched.
    let before_error = index.export_scip();
    let before_error_stats = index.stats();
    assert!(index
        .update_document(URI_A, "not-a-loaded-language", "const x = 1;")
        .is_err());
    assert_eq!(index.export_scip(), before_error);
    assert_eq!(index.stats(), before_error_stats);

    // Re-adding the removed document reuses the vacant slots.
    index.update_document(URI_A, "javascript", &a).expect("re-add a");
    let after_readd = index.stats();
    assert_eq!(
        after_readd.tokenized_documents,
        after_remove.tokenized_documents + 1
    );
    assert_eq!(after_readd.incremental_updates, 3);
    assert_eq!(after_readd.vacant_slots, 0);
    assert_eq!(after_readd.occurrences, baseline.occurrences);
    assert_eq!(index.symbol_root_at(URI_C, total_offset), Some(total_root));
}

#[test]
fn call_hierarchy_resolves_scope_aware_callers_and_callees() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let text = "function bar() { return foo(1); }\nfunction foo() { return 2; }\n";
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///calls.js".to_string(),
        ("javascript".to_string(), text.to_string()),
    );
    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild index");
    let call_offset = text.find("foo(1)").unwrap() + 1;
    let foo_offset = text.rfind("foo()").unwrap();
    let bar_offset = text.find("bar()").unwrap();
    let incoming = index.call_hierarchy_incoming("file:///calls.js", foo_offset);
    assert!(
        incoming.iter().any(|edge| edge.symbol.name == "bar"),
        "foo's caller must be bar: {incoming:?}"
    );
    let outgoing = index.call_hierarchy_outgoing("file:///calls.js", bar_offset);
    assert!(
        outgoing.iter().any(|edge| edge.symbol.name == "foo"),
        "bar must call foo: {outgoing:?}"
    );
    let prepared = index
        .prepare_call_hierarchy("file:///calls.js", call_offset)
        .expect("prepare call hierarchy");
    assert_eq!(prepared.name, "foo");
}

#[test]
fn call_hierarchy_resolves_cross_document_edges() {
    let Some(lexicon) = lexicon("javascript") else {
        return;
    };
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///lib.js".to_string(),
        ("javascript".to_string(), "function foo() { return 1; }\n".to_string()),
    );
    docs.insert(
        "file:///app.js".to_string(),
        ("javascript".to_string(), "function bar() { return foo(); }\n".to_string()),
    );
    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild index");
    let lib = docs["file:///lib.js"].1.clone();
    let app = docs["file:///app.js"].1.clone();
    let foo_offset = lib.find("foo").unwrap();
    let bar_offset = app.find("bar").unwrap();
    let incoming = index.call_hierarchy_incoming("file:///lib.js", foo_offset);
    assert!(
        incoming.iter().any(|edge| edge.symbol.name == "bar" && edge.symbol.uri == "file:///app.js"),
        "cross-document caller must resolve to bar: {incoming:?}"
    );
    let outgoing = index.call_hierarchy_outgoing("file:///app.js", bar_offset);
    assert!(
        outgoing.iter().any(|edge| edge.symbol.name == "foo" && edge.symbol.uri == "file:///lib.js"),
        "cross-document callee must resolve to foo: {outgoing:?}"
    );
}

#[test]
fn semantic_index_snapshot_roundtrip_preserves_queries() {
    let Some(lexicon) = lexicon("json") else {
        return;
    };
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///a.json".to_string(),
        ("json".to_string(), JSON_A.to_string()),
    );
    docs.insert(
        "file:///b.json".to_string(),
        ("json".to_string(), JSON_B.to_string()),
    );
    let index = SemanticIndex::from_documents(&lexicon, &docs).expect("build index");
    let snapshot = index.snapshot();
    let restored = SemanticIndex::from_snapshot(&lexicon, &snapshot).expect("restore snapshot");
    assert_eq!(restored.export_scip(), index.export_scip());
    assert_eq!(restored.workspace_symbols("alpha"), index.workspace_symbols("alpha"));
    assert_eq!(
        restored.definition("file:///b.json", JSON_B.find("true").unwrap()),
        index.definition("file:///b.json", JSON_B.find("true").unwrap())
    );
    assert_eq!(restored.stats().occurrences, index.stats().occurrences);

    let path = std::env::temp_dir().join(format!(
        "semalume-semantic-index-{}.json",
        std::process::id()
    ));
    index.save_snapshot(&path).expect("save snapshot");
    let loaded = SemanticIndex::load_snapshot(&lexicon, &path).expect("load snapshot");
    assert_eq!(loaded.export_scip(), index.export_scip());
    let _ = std::fs::remove_file(&path);

    let mut malformed = snapshot.clone();
    malformed["occurrences"] = json!([]);
    assert!(SemanticIndex::from_snapshot(&lexicon, &malformed).is_err());
}

#[test]
fn semantic_overlay_artifact_round_trip_pairing_and_auto_discovery() {
    let Some(base_lexicon) = lexicon("json") else {
        return;
    };
    let language = base_lexicon.language("json").expect("json loaded");
    let grammar_checksum = language.classification.grammar.checksum.clone();
    let semantics_checksum = language.classification.checksum.clone();
    let overlay = semalume::SemanticOverlay::from_json(&json!({
        "scopes": [{"open": "[", "close": "]"}],
        "definition_roles": ["keyword.constant"],
        "symbol_kinds": {"entity.name.label": "property"},
    }))
    .expect("overlay parses");
    let artifact = semalume::SemanticOverlayArtifact::new(
        "json",
        grammar_checksum.clone(),
        semantics_checksum.clone(),
        overlay,
    )
    .seal()
    .expect("seal artifact");
    assert_eq!(artifact.kind, "semalume.semantic-overlay");
    assert_eq!(artifact.schema_version, "1.0.0");
    assert!(artifact.checksum.starts_with("sha256:"));

    let canonical = artifact.to_canonical_json().expect("canonical artifact JSON");
    let reloaded = semalume::SemanticOverlayArtifact::from_json(&canonical).expect("reload");
    assert_eq!(reloaded.checksum, artifact.checksum);
    artifact
        .verify_pairing("json", &grammar_checksum, &semantics_checksum)
        .expect("pairing matches");
    assert!(artifact
        .verify_pairing("json", "sha256:other", &semantics_checksum)
        .is_err());
    assert!(artifact
        .verify_pairing("json", &grammar_checksum, "sha256:other")
        .is_err());

    // Tampering with the overlay payload without resealing is rejected.
    let mut value: Value = serde_json::from_str(&canonical).unwrap();
    value["overlay"]["definition_roles"] = json!(["keyword.other"]);
    let error = semalume::SemanticOverlayArtifact::from_json(&value.to_string())
        .expect_err("tampered artifact rejected");
    assert_eq!(error.code(), "checksum_mismatch");

    // A resealed artifact with a mismatched grammar checksum fails pairing.
    let mut wrong = artifact.clone();
    wrong.grammar_checksum = "sha256:wrong".to_string();
    let wrong = wrong.seal().expect("seal wrong pairing");
    let mut lexicon_json = base_lexicon;
    let error = lexicon_json
        .load_semantic_overlay_from_json("json", &wrong.to_canonical_json().unwrap())
        .expect_err("pairing mismatch rejected");
    assert_eq!(error.code(), "invalid_manifest");

    // Rule-shape validation.
    assert!(semalume::SemanticOverlay::from_json(&json!({
        "selectors": [{"classification": "definition"}]
    }))
    .is_err());
    assert!(semalume::SemanticOverlay::from_json(&json!({
        "selectors": [{"role": ["x"], "classification": "bogus"}]
    }))
    .is_err());
    assert!(semalume::SemanticOverlay::from_json(&json!({
        "symbol_kinds": {"entity.name": "not-a-kind"}
    }))
    .is_err());

    // Sibling auto-discovery: `<id>.smlo.json` beside the classification
    // artifact is attached by `load_language_with_embedded`.
    let Some((grammar, classification)) = language_paths("json") else {
        return;
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "semalume-overlay-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp overlay dir");
    let grammar_copy = dir.join("json.parg.json");
    let classification_copy = dir.join("json.smls.json");
    let overlay_path = dir.join("json.smlo.json");
    std::fs::copy(&grammar, &grammar_copy).expect("copy grammar");
    std::fs::copy(&classification, &classification_copy).expect("copy classification");
    std::fs::write(&overlay_path, &canonical).expect("write overlay");
    let mut discovered = Lexicon::new();
    discovered
        .load_language_with_embedded("json", &grammar_copy, &classification_copy)
        .expect("load with sibling overlay");
    assert!(discovered.semantic_overlay("json").is_some());
    assert_eq!(
        discovered
            .semantic_overlay_artifact("json")
            .map(|artifact| artifact.checksum.as_str()),
        Some(artifact.checksum.as_str())
    );
    assert_eq!(discovered.semantic_overlays().len(), 1);
    let _ = std::fs::remove_file(&overlay_path);
    let _ = std::fs::remove_file(&classification_copy);
    let _ = std::fs::remove_file(&grammar_copy);
    let _ = std::fs::remove_dir(&dir);
}

#[test]
fn semantic_overlay_selectors_roles_and_kinds_shape_index() {
    const JSON_O: &str = "{\"alpha\": \"beta\", \"flag\": true}\n";
    let Some(mut selector_lexicon) = lexicon("json") else {
        return;
    };
    let language = selector_lexicon.language("json").expect("json loaded");
    let grammar_checksum = language.classification.grammar.checksum.clone();
    let semantics_checksum = language.classification.checksum.clone();
    let overlay = semalume::SemanticOverlay::from_json(&json!({
        "export_roles": ["keyword.constant"],
        "symbol_kinds": {"entity.name.label": "property"},
        "selectors": [{
            "capture": ["string_content"],
            "path": ["**.string_content"],
            "role": ["string.quoted.double"],
            "classification": "definition",
            "symbol_kind": "property",
        }],
    }))
    .expect("overlay parses");
    let artifact = semalume::SemanticOverlayArtifact::new(
        "json",
        grammar_checksum,
        semantics_checksum,
        overlay,
    )
    .seal()
    .expect("seal");
    selector_lexicon
        .load_semantic_overlay_from_json("json", &artifact.to_canonical_json().unwrap())
        .expect("attach overlay");

    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///overlay-selector.json".to_string(),
        ("json".to_string(), JSON_O.to_string()),
    );
    // SemanticIndex::new inherits overlays attached to the lexicon.
    let mut index = SemanticIndex::new(&selector_lexicon);
    index.rebuild(&docs).expect("rebuild index");
    let symbols = index.document_symbols("file:///overlay-selector.json");
    assert!(
        symbols
            .iter()
            .any(|(name, kind, _)| name.as_str() == "alpha" && kind.as_str() == "property"),
        "role-prefix symbol kind override: {symbols:?}"
    );
    assert!(
        symbols
            .iter()
            .any(|(name, kind, _)| name.as_str() == "beta" && kind.as_str() == "property"),
        "CST selector marks string content as a definition: {symbols:?}"
    );
    assert!(
        symbols
            .iter()
            .any(|(name, kind, _)| name.as_str() == "true" && kind.as_str() == "constant"),
        "export role marks keyword constant as a definition: {symbols:?}"
    );
    let beta = JSON_O.find("beta").unwrap();
    let edits = index.rename_edits("file:///overlay-selector.json", beta, "gamma");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].1.new_text, "gamma");

    // Import roles admit reference occurrences that are not definitions.
    let Some(mut import_lexicon) = lexicon("json") else {
        return;
    };
    let language = import_lexicon.language("json").expect("json loaded");
    let import_overlay = semalume::SemanticOverlay::from_json(&json!({
        "import_roles": ["string.quoted.double"],
    }))
    .expect("import overlay parses");
    let import_artifact = semalume::SemanticOverlayArtifact::new(
        "json",
        language.classification.grammar.checksum.clone(),
        language.classification.checksum.clone(),
        import_overlay,
    )
    .seal()
    .expect("seal import overlay");
    import_lexicon
        .load_semantic_overlay_from_json("json", &import_artifact.to_canonical_json().unwrap())
        .expect("attach import overlay");
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///import-role.json".to_string(),
        ("json".to_string(), "{\"alpha\": \"beta\"}\n".to_string()),
    );
    let mut index = SemanticIndex::new(&import_lexicon);
    index.rebuild(&docs).expect("rebuild import index");
    let symbols = index.document_symbols("file:///import-role.json");
    assert!(
        !symbols.iter().any(|(name, _, _)| name.as_str() == "beta"),
        "import role is a reference, not a definition: {symbols:?}"
    );
    let beta = "{\"alpha\": \"beta\"}\n".find("beta").unwrap();
    let edits = index.rename_edits("file:///import-role.json", beta, "gamma");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].1.new_text, "gamma");
}
