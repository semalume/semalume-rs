use semalume::{SemalumeError, ERROR_SCHEMA_VERSION};

fn variants() -> Vec<(SemalumeError, &'static str, Vec<&'static str>)> {
    vec![
        (SemalumeError::Io("disk".into()), "io", vec!["detail"]),
        (SemalumeError::Json("bad json".into()), "json", vec!["detail"]),
        (
            SemalumeError::ArtifactKind {
                expected: "grammar".into(),
                actual: "semantics".into(),
            },
            "artifact_kind",
            vec!["expected", "actual"],
        ),
        (
            SemalumeError::UnsupportedSchema { got: "2.0.0".into() },
            "unsupported_schema",
            vec!["got"],
        ),
        (
            SemalumeError::ChecksumMismatch {
                stored: "sha256:aaa".into(),
                computed: "sha256:bbb".into(),
            },
            "checksum_mismatch",
            vec!["stored", "computed"],
        ),
        (
            SemalumeError::GrammarPairing { detail: "pair".into() },
            "grammar_pairing",
            vec!["detail"],
        ),
        (
            SemalumeError::UnknownEntry { entry: "main".into() },
            "unknown_entry",
            vec!["entry"],
        ),
        (
            SemalumeError::UnknownLanguage { language: "json".into() },
            "unknown_language",
            vec!["language"],
        ),
        (
            SemalumeError::MissingField { field: "checksum".into() },
            "missing_field",
            vec!["field"],
        ),
        (
            SemalumeError::ParseFailed { detail: "parse".into() },
            "parse_failed",
            vec!["detail"],
        ),
        (
            SemalumeError::InvalidTheme { detail: "theme".into() },
            "invalid_theme",
            vec!["detail"],
        ),
        (
            SemalumeError::InvalidLint { detail: "lint".into() },
            "invalid_lint",
            vec!["detail"],
        ),
        (
            SemalumeError::InvalidDelegate { detail: "delegate".into() },
            "invalid_delegate",
            vec!["detail"],
        ),
        (
            SemalumeError::UnknownDocument { uri: "file:///x".into() },
            "unknown_document",
            vec!["uri"],
        ),
        (
            SemalumeError::InvalidEdit { detail: "edit".into() },
            "invalid_edit",
            vec!["detail"],
        ),
        (
            SemalumeError::UnsupportedEncoding { encoding: "utf-7".into() },
            "unsupported_encoding",
            vec!["encoding"],
        ),
        (
            SemalumeError::ArtifactNotInstalled {
                kind: "language".into(),
                id: "json".into(),
                version: Some("1.0.0".into()),
                command: "semalume data install json".into(),
            },
            "artifact_not_installed",
            vec!["kind", "id", "version", "command"],
        ),
        (
            SemalumeError::BlobChecksumMismatch {
                path: "objects/a".into(),
                expected: "sha256:aaa".into(),
                actual: "sha256:bbb".into(),
            },
            "blob_checksum_mismatch",
            vec!["path", "expected", "actual"],
        ),
        (
            SemalumeError::ArtifactChecksumMismatch {
                kind: "language".into(),
                id: "json".into(),
                expected: "sha256:aaa".into(),
                actual: "sha256:bbb".into(),
            },
            "artifact_checksum_mismatch",
            vec!["kind", "id", "expected", "actual"],
        ),
        (
            SemalumeError::InvalidManifest {
                kind: "bundle".into(),
                detail: "bad".into(),
            },
            "invalid_manifest",
            vec!["kind", "detail"],
        ),
        (
            SemalumeError::UnsupportedManifestSchema {
                kind: "bundle".into(),
                got: "2".into(),
                supported: "1".into(),
            },
            "unsupported_manifest_schema",
            vec!["kind", "got", "supported"],
        ),
        (
            SemalumeError::RuntimeIncompatible {
                runtime: "0.1.0".into(),
                min: Some("0.2.0".into()),
                max: None,
            },
            "runtime_incompatible",
            vec!["runtime", "min", "max"],
        ),
        (
            SemalumeError::VocabularyVersionMismatch {
                expected: "1.0.0".into(),
                actual: "1.1.0".into(),
            },
            "vocabulary_version_mismatch",
            vec!["expected", "actual"],
        ),
        (
            SemalumeError::VersionConstraint {
                constraint: "~x".into(),
                detail: "bad".into(),
            },
            "version_constraint",
            vec!["constraint", "detail"],
        ),
        (
            SemalumeError::LockMismatch { detail: "drift".into() },
            "lock_mismatch",
            vec!["detail"],
        ),
        (
            SemalumeError::InvalidCanonical { detail: "float".into() },
            "invalid_canonical",
            vec!["detail"],
        ),
    ]
}

#[test]
fn every_variant_has_a_stable_code_and_payload_shape() {
    for (error, code, detail_keys) in variants() {
        assert_eq!(error.code(), code, "code for {error:?}");
        let payload = error.payload();
        assert_eq!(payload["schema_version"], ERROR_SCHEMA_VERSION);
        assert_eq!(payload["code"], code);
        assert_eq!(payload["message"], error.to_string());
        for key in detail_keys {
            assert!(
                payload["details"].as_object().unwrap().contains_key(key),
                "{code} payload lacks detail {key}: {payload}"
            );
        }
        let parsed: serde_json::Value =
            serde_json::from_str(&error.payload_json()).expect("payload_json parses");
        assert_eq!(parsed, payload);
    }
}

#[test]
fn payload_details_preserve_variant_fields() {
    let error = SemalumeError::ChecksumMismatch {
        stored: "sha256:stored".into(),
        computed: "sha256:computed".into(),
    };
    let payload = error.payload();
    assert_eq!(payload["details"]["stored"], "sha256:stored");
    assert_eq!(payload["details"]["computed"], "sha256:computed");

    let missing = SemalumeError::ArtifactNotInstalled {
        kind: "theme".into(),
        id: "github".into(),
        version: None,
        command: "semalume data install theme:github".into(),
    };
    assert_eq!(missing.payload()["details"]["version"], serde_json::Value::Null);
    assert_eq!(
        missing.payload()["details"]["command"],
        "semalume data install theme:github"
    );
}

#[test]
fn error_codes_match_the_shared_conformance_fixture() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../grammars/conformance/engine-errors.json");
    if !path.is_file() {
        eprintln!("skipping shared error fixture: {path:?} is not present");
        return;
    }
    let fixture: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(fixture["kind"], "semalume.engine-error-conformance");
    let profile = &fixture["profile"];
    assert_eq!(profile["schema_version"], ERROR_SCHEMA_VERSION);
    let fixture_codes: Vec<String> = profile["codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_string())
        .collect();
    let actual_codes: Vec<String> = variants()
        .into_iter()
        .map(|(_, code, _)| code.to_string())
        .collect();
    assert_eq!(fixture_codes, actual_codes, "all variants match the shared code list");

    let payload_fields: Vec<String> = profile["payload_fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_string())
        .collect();
    for (error, _, _) in variants() {
        let payload = error.payload();
        for field in &payload_fields {
            assert!(payload.get(field).is_some(), "payload lacks {field}: {payload}");
        }
    }
    for vector in fixture["vectors"].as_array().unwrap() {
        let code = vector["code"].as_str().unwrap();
        let (error, _, _) = variants()
            .into_iter()
            .find(|(_, candidate, _)| *candidate == code)
            .expect("vector code is a known error code");
        let payload = error.payload();
        assert_eq!(payload["schema_version"], ERROR_SCHEMA_VERSION);
        assert_eq!(payload["code"], code);
        let expected_details = vector["details"].as_object().unwrap();
        for key in expected_details.keys() {
            assert!(
                payload["details"].get(key).is_some(),
                "vector {code} payload lacks detail {key}"
            );
        }
    }
}
