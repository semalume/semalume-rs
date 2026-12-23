use std::fs;
use std::path::PathBuf;

use semalume::canonical::{canonical_json, checksum, validate};
use serde_json::Value;

fn conformance_fixture() -> Option<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("grammars")
        .join("conformance")
        .join("canonical-json.json");
    if !path.is_file() {
        eprintln!("skipping canonical conformance test: fixture is not present at {path:?}");
        return None;
    }
    Some(serde_json::from_str(&fs::read_to_string(&path).expect("read fixture")).expect("parse fixture"))
}

#[test]
fn canonical_json_matches_shared_golden_vectors() {
    let Some(fixture) = conformance_fixture() else {
        return;
    };
    assert_eq!(
        fixture["kind"].as_str(),
        Some("semalume.canonical-json-conformance")
    );
    for vector in fixture["vectors"].as_array().expect("vectors") {
        let name = vector["name"].as_str().unwrap();
        let value: Value =
            serde_json::from_str(vector["input_json"].as_str().unwrap()).expect("vector input");
        assert!(validate(&value).is_ok(), "{name}: validate");
        assert_eq!(
            canonical_json(&value),
            vector["canonical"].as_str().unwrap(),
            "{name}: canonical"
        );
    }
}

#[test]
fn checksum_matches_shared_vectors_and_rejects_invalid_values() {
    let Some(fixture) = conformance_fixture() else {
        return;
    };
    for vector in fixture["checksum_vectors"].as_array().expect("checksum vectors") {
        let name = vector["name"].as_str().unwrap();
        let value: Value =
            serde_json::from_str(vector["input_json"].as_str().unwrap()).expect("checksum input");
        let excluded: Vec<&str> = vector["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap())
            .collect();
        let mut stripped = value.clone();
        if let Some(map) = stripped.as_object_mut() {
            for key in &excluded {
                map.remove(*key);
            }
        }
        assert_eq!(
            canonical_json(&stripped),
            vector["canonical"].as_str().unwrap(),
            "{name}: stripped canonical"
        );
        assert_eq!(
            checksum(&value, &excluded),
            vector["checksum"].as_str().unwrap(),
            "{name}: checksum"
        );
    }
    for vector in fixture["error_vectors"].as_array().expect("error vectors") {
        let name = vector["name"].as_str().unwrap();
        match serde_json::from_str::<Value>(vector["input_json"].as_str().unwrap()) {
            Ok(value) => assert!(validate(&value).is_err(), "{name} was accepted"),
            Err(_) => {}
        }
    }
}
