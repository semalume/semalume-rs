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
