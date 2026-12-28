use std::collections::BTreeMap;
use std::path::PathBuf;

use semalume::Lexicon;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn full_registry_token_stream_digests_match() {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(run)
        .expect("spawn digest parity worker")
        .join()
        .expect("digest parity worker panicked");
}

fn run() {
    let fixture_path = root().join("grammars/conformance/token-stream-digests.json");
    if !fixture_path.is_file() {
        eprintln!("skipping digest parity: fixture is not present at {fixture_path:?}");
        return;
    }
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(&fixture_path).unwrap()).unwrap();
    let shard = std::env::var("SEMALUME_PARITY_SHARD")
        .ok()
        .and_then(|value| value.parse::<usize>().ok());
    let require_all = std::env::var("SEMALUME_PARITY_REQUIRE_ALL")
        .map(|value| value == "1" || value == "true")
        .unwrap_or(false);

    let mut by_language: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for vector in fixture["vectors"].as_array().unwrap() {
        if let Some(shard) = shard {
            if vector["shard"].as_u64() != Some(shard as u64) {
                continue;
            }
        }
        by_language
            .entry(vector["language"].as_str().unwrap())
            .or_default()
            .push(vector);
    }

    let mut checked = 0;
    let mut skipped = 0;
    let artifacts = std::env::var_os("SEMALUME_ARTIFACTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("build/artifacts"));
    for (language, vectors) in by_language {
        let dir = artifacts.join("languages").join(language);
        let grammar = dir.join(format!("{language}.parg.json"));
        let classification = dir.join(format!("{language}.smls.json"));
        if !grammar.is_file() || !classification.is_file() {
            skipped += vectors.len();
            continue;
        }
        let mut lexicon = Lexicon::new();
        lexicon
            .load_language_with_embedded(language, &grammar, &classification)
            .unwrap_or_else(|error| panic!("load {language}: {error}"));
        for vector in vectors {
            let input = vector["input"].as_str().unwrap();
            let stream = lexicon
                .tokenize(language, None, input)
                .unwrap_or_else(|error| panic!("tokenize {}: {error}", vector["name"]));
            assert_eq!(
                sha256_hex(&stream.canonical_json()),
                vector["stream_sha256"].as_str().unwrap(),
                "digest mismatch for {}",
                vector["name"]
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "no digest vectors were checked");
    if require_all {
        assert_eq!(skipped, 0, "skipped {skipped} vectors while SEMALUME_PARITY_REQUIRE_ALL is set");
    }
    eprintln!("token-stream digest parity: {checked} checked, {skipped} skipped");
}
