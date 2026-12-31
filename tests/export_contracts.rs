use std::collections::BTreeMap;
use std::path::PathBuf;

use semalume::SemanticIndex;
use serde_json::Value;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture(name: &str) -> Option<Value> {
    let text = std::fs::read_to_string(root().join("tests/fixtures").join(name)).ok()?;
    Some(serde_json::from_str(&text).expect("contract fixture JSON"))
}

fn assert_keys(value: &Value, keys: &[String], context: &str) {
    let object = value.as_object().unwrap_or_else(|| panic!("{context} is not an object"));
    for key in keys {
        assert!(object.contains_key(key), "{context} lacks required key {key}");
    }
}

#[test]
fn scip_and_lsif_exports_conform_to_contract_fixtures() {
    let dir = root().join("../build/artifacts/languages/json");
    let grammar = dir.join("json.parg.json");
    let classification = dir.join("json.smls.json");
    if !grammar.is_file() || !classification.is_file() {
        eprintln!("skipping export contract test: json artifacts not present");
        return;
    }
    let mut lexicon = semalume::Lexicon::new();
    lexicon
        .load_language("json", &grammar, &classification)
        .expect("load json");
    let mut docs = BTreeMap::new();
    docs.insert(
        "file:///a.json".to_string(),
        (
            "json".to_string(),
            "{\n  \"alpha\": [1, true],\n  \"true\": 0\n}\n".to_string(),
        ),
    );
    docs.insert(
        "file:///b.json".to_string(),
        ("json".to_string(), "{\n  \"alpha\": true\n}\n".to_string()),
    );
    let mut index = SemanticIndex::new(&lexicon);
    index.rebuild(&docs).expect("rebuild");

    let scip_contract = fixture("scip-contract.json").expect("scip contract fixture");
    let scip = index.export_scip();
    let required: Vec<String> = scip_contract["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_keys(&scip, &required, "SCIP export");
    assert_eq!(scip["kind"], scip_contract["kind_value"]);
    assert_eq!(scip["schema_version"], scip_contract["schema_version_value"]);
    let keys = |path: &str| -> Vec<String> {
        scip_contract[path]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    assert_keys(&scip["metadata"], &keys("metadata_required"), "SCIP metadata");
    assert_eq!(
        scip["metadata"]["documents"],
        Value::from(scip["documents"].as_array().unwrap().len() as u64)
    );
    assert_eq!(
        scip["metadata"]["symbols"],
        Value::from(scip["symbols"].as_array().unwrap().len() as u64)
    );
    let roles: Vec<&str> = scip_contract["occurrence_roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for document in scip["documents"].as_array().unwrap() {
        assert_keys(document, &keys("document_required"), "SCIP document");
        for occurrence in document["occurrences"].as_array().unwrap() {
            assert_keys(occurrence, &keys("occurrence_required"), "SCIP occurrence");
            assert!(roles.contains(&occurrence["role"].as_str().unwrap()));
        }
    }
    for symbol in scip["symbols"].as_array().unwrap() {
        assert_keys(symbol, &keys("symbol_required"), "SCIP symbol");
    }

    let lsif_contract = fixture("lsif-contract.json").expect("lsif contract fixture");
    let lsif = index.export_lsif();
    let required: Vec<String> = lsif_contract["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_keys(&lsif, &required, "LSIF export");
    assert_eq!(lsif["kind"], lsif_contract["kind_value"]);
    assert_eq!(lsif["schema_version"], lsif_contract["schema_version_value"]);
    assert_eq!(lsif["lsif_version"], lsif_contract["lsif_version_value"]);
    let keys = |path: &str| -> Vec<String> {
        lsif_contract[path]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    assert_keys(&lsif["metadata"], &keys("metadata_required"), "LSIF metadata");
    let vertex_types: Vec<&str> = lsif_contract["vertex_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let edge_types: Vec<&str> = lsif_contract["edge_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for vertex in lsif["vertices"].as_array().unwrap() {
        assert!(vertex["id"].as_u64().is_some());
        assert!(vertex_types.contains(&vertex["type"].as_str().unwrap()));
    }
    let edge_signature = keys("edge_signature");
    for edge in lsif["edges"].as_array().unwrap() {
        assert_keys(edge, &edge_signature, "LSIF edge");
        assert!(edge_types.contains(&edge["type"].as_str().unwrap()));
    }
    assert_eq!(lsif, index.export_lsif(), "LSIF deterministic");
    assert_eq!(scip, index.export_scip(), "SCIP deterministic");
}
