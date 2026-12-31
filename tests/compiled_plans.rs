#![cfg(feature = "compiled")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use semalume::{Lexicon, TokenizeBackend};
use serde_json::Value;
use sha2::{Digest, Sha256};

const TOP_LANGUAGES: &[&str] = &[
    "json",
    "markdown",
    "adoc",
    "ruby",
    "python",
    "html",
    "css",
    "javascript",
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn embedded_plans_cover_top_languages_without_artifacts() {
    let samples = [
        ("json", "{\"a\": 1}\n"),
        ("markdown", "# Title\n\nText\n"),
        ("adoc", "= Title\n\nText\n"),
        ("ruby", "puts 1\n"),
        ("python", "print(1)\n"),
        ("html", "<p>x</p>\n"),
        ("css", "a { color: red; }\n"),
        ("javascript", "const x = 1;\n"),
    ];
    for (language, input) in samples {
        let stream = semalume::compiled::try_tokenize(language, None, input)
            .unwrap_or_else(|| panic!("embedded compiled plan did not tokenize {language}"));
        assert_eq!(stream.language, language);
        assert!(!stream.tokens.is_empty(), "{language}: no tokens");
    }
}

#[test]
fn malformed_compiled_plans_fail_validation() {
    let plan_path = root().join("semalume-rs/src/compiled/plans/json.json");
    let valid = std::fs::read_to_string(&plan_path).unwrap();
    semalume::compiled::validate_plan_text(&valid).expect("embedded JSON plan is valid");

    let mut value: Value = serde_json::from_str(&valid).unwrap();
    let semantics_checksum = value["sources"][0]["semantics_checksum"]
        .as_str()
        .unwrap()
        .to_string();
    value["checksum"] = Value::String(format!("sha256:{}", "0".repeat(64)));
    let tampered = serde_json::to_string(&value).unwrap();
    let error = semalume::compiled::validate_plan_text(&tampered).unwrap_err();
    assert!(error.contains("checksum mismatch"), "{error}");

    let mut value: Value = serde_json::from_str(&valid).unwrap();
    value["sources"][0]["source_hash"] = Value::String(format!("sha256:{}", "0".repeat(64)));
    let checksum = semalume::canonical::checksum(&value, &["checksum"]);
    value["checksum"] = Value::String(checksum);
    let plan = semalume::compiled::CompiledPlan::from_json(&serde_json::to_string(&value).unwrap())
        .unwrap();
    plan.validate_for_language("json", None, &semantics_checksum, None)
        .expect("matching semantics checksum accepted");
    let error = plan
        .validate_for_language(
            "json",
            None,
            &semantics_checksum,
            Some(&format!("sha256:{}", "f".repeat(64))),
        )
        .unwrap_err();
    assert!(error.contains("source_hash"), "{error}");
    let error = plan
        .validate_for_language("yaml", None, &semantics_checksum, None)
        .unwrap_err();
    assert!(error.contains("does not contain language"), "{error}");

    let bad_path =
        std::env::temp_dir().join(format!("semalume-bad-plan-{}.json", std::process::id()));
    std::fs::write(&bad_path, &tampered).unwrap();
    let mut lexicon = Lexicon::new();
    let error = lexicon.load_compiled_plan(&bad_path).unwrap_err();
    assert!(
        matches!(error, semalume::SemalumeError::InvalidManifest { .. }),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_file(&bad_path);
}

#[test]
fn sibling_compiled_plan_is_auto_discovered_and_rejects_malformed() {
    let artifacts = std::env::var_os("SEMALUME_ARTIFACTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("build/artifacts"));
    let source = artifacts.join("languages/json");
    if !source.join("json.parg.json").is_file() {
        eprintln!("skipping sibling plan auto-discovery: json artifacts missing");
        return;
    }
    let temp = std::env::temp_dir().join(format!(
        "semalume-sibling-plan-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp).unwrap();
    let grammar = temp.join("json.parg.json");
    let classification = temp.join("json.smls.json");
    let plan = temp.join("json.compiled.json");
    std::fs::copy(source.join("json.parg.json"), &grammar).unwrap();
    std::fs::copy(source.join("json.smls.json"), &classification).unwrap();
    std::fs::write(&plan, include_str!("../src/compiled/plans/json.json")).unwrap();

    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_with_embedded("json", &grammar, &classification)
        .unwrap();
    let input = "{\"a\": [1, true, null]}";
    let compiled = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Compiled)
        .expect("sibling compiled plan must be discovered");
    let interpreter = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Interpreter)
        .unwrap();
    assert_eq!(compiled.canonical_json(), interpreter.canonical_json());

    std::fs::write(&plan, "{not json").unwrap();
    let mut malformed = Lexicon::new();
    let error = malformed
        .load_language_with_embedded("json", &grammar, &classification)
        .unwrap_err();
    assert!(
        matches!(error, semalume::SemalumeError::InvalidManifest { .. }),
        "unexpected error: {error}"
    );

    let mut direct = Lexicon::new();
    direct
        .load_language_from_json(
            "json",
            &std::fs::read_to_string(&grammar).unwrap(),
            &std::fs::read_to_string(&classification).unwrap(),
        )
        .unwrap();
    direct
        .load_compiled_plan_json(include_str!("../src/compiled/plans/json.json"))
        .unwrap();
    assert_eq!(
        direct
            .tokenize_with_backend("json", None, input, TokenizeBackend::Compiled)
            .unwrap()
            .canonical_json(),
        interpreter.canonical_json()
    );
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn compiled_plans_match_interpreter_for_top_languages() {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(run)
        .expect("spawn compiled plan parity worker")
        .join()
        .expect("compiled plan parity worker panicked");
}

fn run() {
    let fixture_path = root().join("grammars/conformance/token-stream-digests.json");
    if !fixture_path.is_file() {
        eprintln!("skipping compiled plan parity: digest fixture is not present");
        return;
    }
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(&fixture_path).unwrap()).unwrap();
    let artifacts = std::env::var_os("SEMALUME_ARTIFACTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("build/artifacts"));
    let language_filter = std::env::var("SEMALUME_COMPILED_PLANS_FILTER").ok();
    // The embedded top-language plans are always checked. Every other digest
    // fixture language is included when the artifact tree carries a sibling
    // `<id>.compiled.json` plan (e.g. the canonical semalume-data artifact
    // ships plans for the full registry), so the same test is a top-language
    // smoke in CI and a full-registry parity sweep wherever the plans exist.
    let mut languages: Vec<String> = Vec::new();
    if let Some(filter) = &language_filter {
        languages.push(filter.clone());
    } else {
        languages.extend(TOP_LANGUAGES.iter().map(|language| (*language).to_string()));
        for language in fixture["languages"].as_array().unwrap() {
            let Some(language) = language.as_str() else {
                continue;
            };
            if TOP_LANGUAGES.contains(&language) {
                continue;
            }
            let dir = artifacts.join("languages").join(language);
            if dir.join(format!("{language}.compiled.json")).is_file()
                && dir.join(format!("{language}.parg.json")).is_file()
                && dir.join(format!("{language}.smls.json")).is_file()
            {
                languages.push(language.to_string());
            }
        }
        languages.sort();
    }
    let selected: BTreeSet<&str> = languages.iter().map(String::as_str).collect();
    let mut by_language: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for vector in fixture["vectors"].as_array().unwrap() {
        let language = vector["language"].as_str().unwrap();
        if selected.contains(language) {
            by_language
                .entry(language.to_string())
                .or_default()
                .push(vector);
        }
    }
    let mut total_checked = 0usize;
    let mut total_compiled = 0usize;
    let mut languages_checked = 0usize;
    for language in &languages {
        let dir = artifacts.join("languages").join(language);
        let grammar = dir.join(format!("{language}.parg.json"));
        let classification = dir.join(format!("{language}.smls.json"));
        if !grammar.is_file() || !classification.is_file() {
            eprintln!("skipping compiled plan parity for {language}: artifacts missing");
            continue;
        }
        let vectors = by_language
            .get(language)
            .unwrap_or_else(|| panic!("no digest vectors for {language}"));
        let mut lexicon = Lexicon::new();
        lexicon
            .load_language_with_embedded(language, &grammar, &classification)
            .unwrap_or_else(|error| panic!("load {language}: {error}"));
        let mut compiled_ok = 0usize;
        let mut fallback = 0usize;
        let mut expected_compiled = 0usize;
        for vector in vectors {
            let input = vector["input"].as_str().unwrap();
            let interpreter = lexicon
                .tokenize_with_backend(language, None, input, TokenizeBackend::Interpreter)
                .unwrap_or_else(|error| panic!("interpreter {}: {error}", vector["name"]));
            assert_eq!(
                sha256_hex(&interpreter.canonical_json()),
                vector["stream_sha256"].as_str().unwrap(),
                "interpreter digest mismatch for {}",
                vector["name"]
            );
            let auto = lexicon
                .tokenize_with_backend(language, None, input, TokenizeBackend::Auto)
                .unwrap_or_else(|error| panic!("auto {}: {error}", vector["name"]));
            assert_eq!(
                auto.canonical_json(),
                interpreter.canonical_json(),
                "auto/interpreter mismatch for {}",
                vector["name"]
            );
            let needs_recovery = interpreter
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "parse-recovery");
            if !needs_recovery {
                expected_compiled += 1;
            }
            match lexicon.tokenize_with_backend(language, None, input, TokenizeBackend::Compiled) {
                Ok(compiled) => {
                    assert_eq!(
                        compiled.canonical_json(),
                        interpreter.canonical_json(),
                        "compiled/interpreter mismatch for {}",
                        vector["name"]
                    );
                    compiled_ok += 1;
                }
                Err(error) => {
                    let debug = std::env::var_os("SEMALUME_DEBUG_COMPILED").is_some();
                    let detail = if debug {
                        let plan_path = dir.join(format!("{language}.compiled.json"));
                        std::fs::read_to_string(&plan_path)
                            .ok()
                            .and_then(|text| {
                                semalume::compiled::CompiledPlan::from_json(&text).ok()
                            })
                            .and_then(|plan| {
                                semalume::compiled::tokenize_plan_checked(
                                    &plan, language, None, input,
                                )
                                .err()
                            })
                            .unwrap_or_else(|| error.to_string())
                    } else {
                        error.to_string()
                    };
                    if !needs_recovery {
                        panic!(
                            "compiled plan unexpectedly fell back for strict-parsable {}: {detail}",
                            vector["name"]
                        );
                    }
                    if debug {
                        eprintln!("compiled failure for {}: {detail}", vector["name"]);
                    }
                    fallback += 1;
                }
            }
            total_checked += 1;
        }
        if expected_compiled > 0 {
            assert!(
                compiled_ok > 0,
                "compiled plan never engaged for {language} (compiled={compiled_ok}, fallback={fallback})"
            );
        }
        total_compiled += compiled_ok;
        languages_checked += 1;
        if language_filter.is_some() || TOP_LANGUAGES.contains(&language.as_str()) {
            eprintln!(
                "compiled plan parity {language}: {compiled_ok} compiled, {fallback} fallback"
            );
        }
    }
    assert!(total_checked > 0, "no compiled-plan vectors checked");
    if language_filter.is_none() {
        assert!(total_compiled > 0, "compiled plans never engaged");
    }
    eprintln!(
        "compiled plan parity summary: {languages_checked} languages, {total_checked} vectors, {total_compiled} compiled"
    );
}

#[test]
fn embedded_plan_is_not_used_when_loaded_artifacts_differ() {
    let artifacts = std::env::var_os("SEMALUME_ARTIFACTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("build/artifacts"));
    let source = artifacts.join("languages/json");
    if !source.join("json.parg.json").is_file() || !source.join("json.smls.json").is_file() {
        eprintln!("skipping compiled plan artifact mismatch test: json artifacts missing");
        return;
    }
    let temp = std::env::temp_dir().join(format!(
        "semalume-plan-mismatch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp).unwrap();
    let grammar = temp.join("json.parg.json");
    let classification_path = temp.join("json.smls.json");
    std::fs::copy(source.join("json.parg.json"), &grammar).unwrap();
    let mut classification: Value =
        serde_json::from_str(&std::fs::read_to_string(source.join("json.smls.json")).unwrap())
            .unwrap();
    for binding in classification["bindings"].as_array_mut().unwrap() {
        binding["role"] = Value::String("text".to_string());
    }
    let checksum = semalume::canonical::checksum(&classification, &["checksum"]);
    classification["checksum"] = Value::String(checksum);
    std::fs::write(
        &classification_path,
        serde_json::to_string_pretty(&classification).unwrap(),
    )
    .unwrap();

    let mut lexicon = Lexicon::new();
    lexicon
        .load_language("json", &grammar, &classification_path)
        .unwrap();
    let input = "{\"a\": 1}";
    let auto = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Auto)
        .unwrap();
    let interpreter = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Interpreter)
        .unwrap();
    assert_eq!(auto.canonical_json(), interpreter.canonical_json());
    let brace = auto
        .tokens
        .iter()
        .find(|token| input.get(token.offset..token.offset + token.length) == Some("{"))
        .expect("opening brace token");
    assert_eq!(brace.role.as_ref(), "text", "embedded plan shadowed loaded classification");
    let compiled = lexicon.tokenize_with_backend("json", None, input, TokenizeBackend::Compiled);
    assert!(
        matches!(compiled, Err(semalume::SemalumeError::InvalidManifest { .. })),
        "expected clear plan mismatch error, got {compiled:?}"
    );
    let _ = std::fs::remove_dir_all(&temp);
}
