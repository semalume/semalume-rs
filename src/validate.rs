//! Language and compiled-artifact validation, with diagnostics matching the
//! Semalume Ruby validator (`Semalume::ArtifactValidator` /
//! `Semalume::LanguageValidator`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::canonical;
use crate::vocabulary::Vocabulary;

const LINT_KINDS: [&str; 7] = [
    "duplicate-declaration",
    "unresolved-reference",
    "cycle",
    "label-pattern",
    "duplicate-label",
    "extended-type",
    "relation-reference",
];
const LINT_SEVERITIES: [&str; 3] = ["error", "warning", "info"];
const SELECTOR_KEYS: [&str; 5] = ["capture", "path", "role", "kind", "exclude_paths"];
const SELECTOR_COLLECTIONS: [&str; 7] = [
    "declarations",
    "references",
    "nodes",
    "edges",
    "labels",
    "selectors",
    "scope",
];
const RETIRED_SUFFIXES: [&str; 8] = [
    ".parg.json",
    ".smll.json",
    ".smlc",
    ".smlt",
    ".smla",
    ".smlf",
    ".semalume",
    ".semalume.json",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ValidationDiagnostic {
    pub severity: String,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

impl ValidationDiagnostic {
    pub fn render(&self) -> String {
        let location = self
            .file
            .as_deref()
            .map(|file| format!("{file}: "))
            .unwrap_or_default();
        format!(
            "{location}{}: [{}] {}",
            self.severity, self.code, self.message
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidationReport {
    pub ok: bool,
    pub diagnostics: Vec<ValidationDiagnostic>,
}

impl ValidationReport {
    fn new(diagnostics: Vec<ValidationDiagnostic>) -> Self {
        let ok = diagnostics.iter().all(|item| item.severity != "error");
        Self { ok, diagnostics }
    }

    pub fn errors(&self) -> Vec<&ValidationDiagnostic> {
        self.diagnostics
            .iter()
            .filter(|item| item.severity == "error")
            .collect()
    }
}

fn diag_error(code: &str, message: impl Into<String>, file: Option<&Path>) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: "error".to_string(),
        code: code.to_string(),
        message: message.into(),
        file: file.map(|path| path.display().to_string()),
    }
}

fn diag_warning(
    code: &str,
    message: impl Into<String>,
    file: Option<&Path>,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: "warning".to_string(),
        code: code.to_string(),
        message: message.into(),
        file: file.map(|path| path.display().to_string()),
    }
}

fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    lexical_normalize(&joined)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let bytes = fs::read(path)?;
    let digest = Sha256::digest(&bytes);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("sha256:{hex}"))
}

fn inspect_str(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""))
}

fn inspect_value(value: Option<&Value>) -> String {
    match value {
        None => "nil".to_string(),
        Some(Value::Null) => "nil".to_string(),
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_language_id(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn load_json_plain(
    path: &Path,
    what: &str,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) -> Option<Value> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            diagnostics.push(diag_error(
                "invalid-json",
                format!("{what} cannot be read: {error}"),
                Some(path),
            ));
            return None;
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Some(value),
        Err(error) => {
            diagnostics.push(diag_error(
                "invalid-json",
                format!("{what} is not valid JSON: {error}"),
                Some(path),
            ));
            None
        }
    }
}

fn load_artifact_json(path: &Path, diagnostics: &mut Vec<ValidationDiagnostic>) -> Option<Value> {
    if !path.is_file() {
        diagnostics.push(diag_error(
            "missing-artifact",
            format!("artifact not found: {}", path.display()),
            Some(path),
        ));
        return None;
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            diagnostics.push(diag_error(
                "invalid-json",
                format!("artifact is not valid JSON: {error}"),
                Some(path),
            ));
            return None;
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Some(value),
        Err(error) => {
            diagnostics.push(diag_error(
                "invalid-json",
                format!("artifact is not valid JSON: {error}"),
                Some(path),
            ));
            None
        }
    }
}

/// Validate a compiled `semalume.semantics` artifact against the vocabulary,
/// its paired grammar artifact, bindings selectors, delegate declaration and
/// source hash.
pub fn validate_classification_artifact(
    artifact_path: &Path,
    vocabulary: Option<&Vocabulary>,
    source_dir: Option<&Path>,
    grammar_override: Option<&Path>,
) -> ValidationReport {
    let mut diagnostics = Vec::new();
    let artifact_path = absolute(artifact_path);
    if let Some(envelope) = load_artifact_json(&artifact_path, &mut diagnostics) {
        let base_dir = artifact_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        validate_semantics_contents(
            &envelope,
            &artifact_path,
            &base_dir,
            vocabulary,
            source_dir,
            grammar_override,
            None,
            &mut diagnostics,
        );
    }
    ValidationReport::new(diagnostics)
}

/// Validate a compiled classification + grammar artifact pair (the Rust CLI
/// `validate --classification C --grammar G` mode).
pub fn validate_compiled_pair(
    classification_path: &Path,
    grammar_path: &Path,
    vocabulary: Option<&Vocabulary>,
) -> ValidationReport {
    let mut diagnostics = Vec::new();
    let classification_path = absolute(classification_path);
    if let Some(envelope) = load_artifact_json(&classification_path, &mut diagnostics) {
        let base_dir = classification_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        validate_semantics_contents(
            &envelope,
            &classification_path,
            &base_dir,
            vocabulary,
            None,
            Some(grammar_path),
            None,
            &mut diagnostics,
        );
    }
    ValidationReport::new(diagnostics)
}

/// Validate a language directory: manifest contract and provenance,
/// grammar_source pin, DSL source references and hashes, compiled packages in
/// the build tree, semantic-lint package and corpus invariants.
pub fn validate_language_dir(
    language_dir: &Path,
    vocabulary_path: &Path,
    build_dir: Option<&Path>,
) -> ValidationReport {
    let language_dir = absolute(language_dir);
    let vocabulary_path = absolute(vocabulary_path);
    let build_dir = build_dir
        .map(absolute)
        .or_else(|| {
            std::env::var("SEMALUME_BUILD_DIR")
                .ok()
                .map(|value| absolute(Path::new(&value)))
        })
        .unwrap_or_else(|| absolute(&language_dir.join("../../../build/artifacts/languages")));

    let mut diagnostics = Vec::new();
    let manifest_path = language_dir.join("manifest.json");
    if !manifest_path.is_file() {
        diagnostics.push(diag_error(
            "missing-manifest",
            "missing manifest.json",
            Some(&manifest_path),
        ));
        return ValidationReport::new(diagnostics);
    }
    let manifest = match load_json_plain(&manifest_path, "manifest", &mut diagnostics) {
        Some(value) => value,
        None => return ValidationReport::new(diagnostics),
    };
    let vocabulary = match Vocabulary::load(&vocabulary_path) {
        Ok(vocabulary) => vocabulary,
        Err(error) => {
            diagnostics.push(diag_error(
                "invalid-vocabulary",
                format!(
                    "cannot load vocabulary {}: {error}",
                    vocabulary_path.display()
                ),
                Some(&vocabulary_path),
            ));
            return ValidationReport::new(diagnostics);
        }
    };

    validate_manifest(&manifest, &manifest_path, &language_dir, &mut diagnostics);
    let source_hashes =
        validate_sources(&manifest, &manifest_path, &language_dir, &mut diagnostics);
    validate_grammar_source(&manifest, &manifest_path, &source_hashes, &mut diagnostics);
    let (grammar_checksum, semantics_checksum) = validate_build(
        &manifest,
        &language_dir,
        &vocabulary,
        &source_hashes,
        &build_dir,
        &mut diagnostics,
    );
    validate_semantic_lint(
        &manifest,
        &language_dir,
        &build_dir,
        &source_hashes,
        &mut diagnostics,
    );
    validate_corpus(
        &manifest,
        &language_dir,
        &vocabulary,
        grammar_checksum.as_deref(),
        semantics_checksum.as_deref(),
        &mut diagnostics,
    );
    ValidationReport::new(diagnostics)
}

fn validate_manifest(
    manifest: &Value,
    manifest_path: &Path,
    language_dir: &Path,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let Some(object) = manifest.as_object() else {
        diagnostics.push(diag_error(
            "manifest-kind",
            "manifest must be an object",
            Some(manifest_path),
        ));
        return;
    };
    let language = object.get("id").and_then(Value::as_str).unwrap_or("");
    for field in [
        "kind",
        "schema_version",
        "id",
        "title",
        "version",
        "entries",
        "artifacts",
        "service_model",
        "provenance",
        "license",
    ] {
        if !object.contains_key(field) {
            diagnostics.push(diag_error(
                "manifest-field",
                format!("manifest missing {field}"),
                Some(manifest_path),
            ));
        }
    }
    if object.get("kind").and_then(Value::as_str) != Some("semalume.language") {
        diagnostics.push(diag_error(
            "manifest-kind",
            "manifest kind mismatch",
            Some(manifest_path),
        ));
    }
    if object.get("schema_version").and_then(Value::as_str) != Some("1.0.0") {
        diagnostics.push(diag_error(
            "manifest-schema",
            "manifest schema mismatch",
            Some(manifest_path),
        ));
    }
    if !is_language_id(language) {
        diagnostics.push(diag_error(
            "manifest-id",
            format!("invalid language id {}", inspect_str(language)),
            Some(manifest_path),
        ));
    }

    let capabilities = object
        .get("service_model")
        .and_then(|value| value.get("capabilities"));
    if capabilities
        .and_then(|value| value.get("highlighting"))
        .is_none()
    {
        diagnostics.push(diag_error(
            "manifest-capability",
            "service_model.capabilities.highlighting required",
            Some(manifest_path),
        ));
    }

    let provenance = object.get("provenance").cloned().unwrap_or(Value::Null);
    for field in ["upstream", "upstream_version", "upstream_class", "license"] {
        let missing = match provenance.get(field) {
            None | Some(Value::Null) => true,
            Some(Value::String(text)) => text.is_empty(),
            Some(_) => false,
        };
        if missing {
            diagnostics.push(diag_error(
                "manifest-provenance",
                format!("provenance missing {field}"),
                Some(manifest_path),
            ));
        }
    }
    let is_rouge = provenance
        .get("upstream")
        .and_then(Value::as_str)
        .map(|text| text.to_lowercase().contains("rouge"))
        .unwrap_or(false);
    if is_rouge && !value_contains_text(provenance.get("license"), "MIT") {
        diagnostics.push(diag_warning(
            "manifest-license",
            "Rouge provenance should carry the MIT license notice",
            Some(manifest_path),
        ));
    }
    if provenance.get("pygments_notice").is_none() {
        diagnostics.push(diag_error(
            "manifest-provenance",
            "pygments_notice not recorded",
            Some(manifest_path),
        ));
    }

    if let Ok(entries) = fs::read_dir(language_dir) {
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            if RETIRED_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)) {
                let stray = language_dir.join(&name);
                diagnostics.push(diag_error(
                    "compiled-file-in-source",
                    format!("retired/compiled file in source tree: {name}"),
                    Some(&stray),
                ));
            }
        }
    }

    if object
        .get("artifacts")
        .and_then(|value| value.get("classification"))
        .is_some()
    {
        diagnostics.push(diag_error(
            "retired-artifact",
            "manifest artifacts.classification is retired; use artifacts.semantics (.smls)",
            Some(manifest_path),
        ));
    }
}

fn value_contains_text(value: Option<&Value>, needle: &str) -> bool {
    match value {
        Some(Value::String(text)) => text.contains(needle),
        Some(Value::Array(items)) => items.iter().any(|item| match item {
            Value::String(text) => text.contains(needle),
            _ => false,
        }),
        _ => false,
    }
}

fn validate_sources(
    manifest: &Value,
    manifest_path: &Path,
    language_dir: &Path,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) -> HashMap<&'static str, String> {
    let mut hashes = HashMap::new();
    let artifacts = manifest.get("artifacts").cloned().unwrap_or(Value::Null);
    let specs: [(&'static str, &str, bool); 3] = [
        ("grammar", ".parg", true),
        ("semantics", ".smls", true),
        ("semantic_lint", ".smll", false),
    ];
    for (kind, ext, required) in specs {
        let Some(reference) = artifacts.get(kind) else {
            if required {
                diagnostics.push(diag_error(
                    "artifact-source-missing",
                    format!("manifest artifacts.{kind} missing"),
                    Some(manifest_path),
                ));
            }
            continue;
        };
        let relpath = reference.get("path").and_then(Value::as_str).unwrap_or("");
        if !relpath.ends_with(ext) {
            diagnostics.push(diag_error(
                "artifact-source-path",
                format!("manifest artifacts.{kind}.path must be a {ext} DSL source"),
                Some(manifest_path),
            ));
        }
        let path = language_dir.join(relpath);
        if path.is_file() {
            match sha256_file(&path) {
                Ok(actual) => {
                    match reference.get("source_hash").and_then(Value::as_str) {
                        None => diagnostics.push(diag_error(
                            "artifact-source-hash",
                            format!("manifest artifacts.{kind}.source_hash missing"),
                            Some(manifest_path),
                        )),
                        Some(declared) if declared != actual => diagnostics.push(diag_error(
                            "artifact-source-hash",
                            format!(
                                "{kind} source hash mismatch: manifest {declared} vs actual {actual}"
                            ),
                            Some(manifest_path),
                        )),
                        _ => {}
                    }
                    hashes.insert(kind, actual);
                }
                Err(error) => diagnostics.push(diag_error(
                    "artifact-source-hash",
                    format!("{kind} source cannot be read: {error}"),
                    Some(&path),
                )),
            }
        } else {
            diagnostics.push(diag_error(
                "artifact-source-missing",
                format!("artifact source missing: {relpath}"),
                Some(language_dir),
            ));
        }
    }
    hashes
}

fn validate_grammar_source(
    manifest: &Value,
    manifest_path: &Path,
    source_hashes: &HashMap<&'static str, String>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let grammar_source = match manifest.get("grammar_source") {
        None | Some(Value::Null) => return,
        Some(value) => value,
    };
    let Some(object) = grammar_source.as_object() else {
        diagnostics.push(diag_error(
            "grammar-source",
            "grammar_source must be an object",
            Some(manifest_path),
        ));
        return;
    };
    if object.get("repository").and_then(Value::as_str) != Some("parsanol/grammars") {
        diagnostics.push(diag_error(
            "grammar-source",
            "grammar_source.repository must be parsanol/grammars",
            Some(manifest_path),
        ));
    }
    for field in ["branch", "commit", "path", "sha256"] {
        let present = object
            .get(field)
            .and_then(Value::as_str)
            .map(|value| !value.is_empty())
            .unwrap_or(false);
        if !present {
            diagnostics.push(diag_error(
                "grammar-source",
                format!("grammar_source.{field} missing"),
                Some(manifest_path),
            ));
        }
    }
    let commit = object.get("commit").and_then(Value::as_str).unwrap_or("");
    if !is_lower_hex(commit, 40) {
        diagnostics.push(diag_error(
            "grammar-source",
            "grammar_source.commit must be a 40-char sha",
            Some(manifest_path),
        ));
    }
    let digest = object.get("sha256").and_then(Value::as_str).unwrap_or("");
    let digest_ok = digest.starts_with("sha256:")
        && digest
            .strip_prefix("sha256:")
            .map(|hex| is_lower_hex(hex, 64))
            .unwrap_or(false);
    if !digest_ok {
        diagnostics.push(diag_error(
            "grammar-source",
            "grammar_source.sha256 must be a sha256 digest",
            Some(manifest_path),
        ));
    }
    let profile = object.get("profile").and_then(Value::as_str);
    if let Some(profile) = profile {
        if !matches!(profile, "tokenizer" | "parser") {
            diagnostics.push(diag_error(
                "grammar-source",
                "grammar_source.profile must be tokenizer or parser",
                Some(manifest_path),
            ));
        }
    }
    if profile != Some("parser") {
        if let Some(actual) = source_hashes.get("grammar") {
            if object.get("sha256").and_then(Value::as_str) != Some(actual.as_str()) {
                diagnostics.push(diag_error(
                    "grammar-source",
                    "grammar_source.sha256 does not match materialized grammar source",
                    Some(manifest_path),
                ));
            }
        }
    }
}

fn validate_build(
    manifest: &Value,
    language_dir: &Path,
    vocabulary: &Vocabulary,
    source_hashes: &HashMap<&'static str, String>,
    build_dir: &Path,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) -> (Option<String>, Option<String>) {
    let language = manifest.get("id").and_then(Value::as_str).unwrap_or("");
    let pkg_dir = build_dir.join(language);
    let parg_out = pkg_dir.join(format!("{language}.parg.json"));
    let smls_out = pkg_dir.join(format!("{language}.smls.json"));
    let package_out = pkg_dir.join(format!("{language}.package.json"));
    let mut grammar_checksum = None;
    let mut semantics_checksum = None;

    if parg_out.is_file() && smls_out.is_file() {
        let grammar = load_grammar_artifact(&parg_out, &smls_out, diagnostics);
        grammar_checksum = grammar.as_ref().map(|artifact| artifact.checksum.clone());
        if let Some(smls) = load_json_plain(&smls_out, "compiled semantics package", diagnostics) {
            semantics_checksum = smls
                .get("checksum")
                .and_then(Value::as_str)
                .map(str::to_string);
            validate_semantics_contents(
                &smls,
                &smls_out,
                &pkg_dir,
                Some(vocabulary),
                Some(language_dir),
                None,
                grammar.as_ref(),
                diagnostics,
            );
            if let Some(value) = smls.get("language").and_then(Value::as_str) {
                if value != language {
                    diagnostics.push(diag_error(
                        "semantics-language",
                        format!(
                            "compiled semantics language {} != {}",
                            inspect_str(value),
                            inspect_str(language)
                        ),
                        Some(&smls_out),
                    ));
                }
            }
            let grammar_ref = smls.get("grammar").cloned().unwrap_or(Value::Null);
            let expected_grammar_file = format!("{language}.parg");
            if grammar_ref.get("file").and_then(Value::as_str)
                != Some(expected_grammar_file.as_str())
            {
                diagnostics.push(diag_error(
                    "semantics-grammar-file",
                    format!(
                        "compiled semantics grammar file {} != {language}.parg",
                        inspect_value(grammar_ref.get("file"))
                    ),
                    Some(&smls_out),
                ));
            }
            if let Some(actual) = source_hashes.get("grammar") {
                if grammar_ref.get("source_hash").and_then(Value::as_str) != Some(actual.as_str()) {
                    diagnostics.push(diag_error(
                        "semantics-grammar-stale",
                        "compiled semantics grammar source_hash is stale",
                        Some(&smls_out),
                    ));
                }
            }
            let source_ref = smls.get("source").cloned().unwrap_or(Value::Null);
            let expected_source_file = format!("{language}.smls");
            if source_ref.get("file").and_then(Value::as_str) != Some(expected_source_file.as_str())
            {
                diagnostics.push(diag_error(
                    "semantics-source-file",
                    format!(
                        "compiled semantics source file {} != {language}.smls",
                        inspect_value(source_ref.get("file"))
                    ),
                    Some(&smls_out),
                ));
            }
            if let Some(actual) = source_hashes.get("semantics") {
                if source_ref.get("hash").and_then(Value::as_str) != Some(actual.as_str()) {
                    diagnostics.push(diag_error(
                        "semantics-source-stale",
                        "compiled semantics source hash is stale",
                        Some(&smls_out),
                    ));
                }
            }
            if !package_out.is_file() {
                let name = package_out
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("package.json");
                diagnostics.push(diag_error(
                    "language-package-missing",
                    format!("compiled language package missing: {name}"),
                    Some(&pkg_dir),
                ));
            }
        }
    } else {
        diagnostics.push(diag_warning(
            "language-package-missing",
            format!(
                "compiled language package missing at {} (run semalume build --only languages)",
                pkg_dir.display()
            ),
            Some(&pkg_dir),
        ));
    }
    (grammar_checksum, semantics_checksum)
}

fn validate_semantic_lint(
    manifest: &Value,
    language_dir: &Path,
    build_dir: &Path,
    source_hashes: &HashMap<&'static str, String>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let language = manifest.get("id").and_then(Value::as_str).unwrap_or("");
    let artifacts = manifest.get("artifacts").cloned().unwrap_or(Value::Null);
    let lint_out = build_dir
        .join(language)
        .join(format!("{language}.smll.json"));
    if artifacts.get("semantic_lint").is_some() {
        if lint_out.is_file() {
            let Some(lint) =
                load_json_plain(&lint_out, "compiled semantic-lint package", diagnostics)
            else {
                return;
            };
            if lint.get("kind").and_then(Value::as_str) != Some("semalume.semantic-lint") {
                diagnostics.push(diag_error(
                    "lint-kind",
                    format!(
                        "compiled semantic-lint kind {} != \"semalume.semantic-lint\"",
                        inspect_value(lint.get("kind"))
                    ),
                    Some(&lint_out),
                ));
            }
            if lint.get("schema_version").and_then(Value::as_str) != Some("1.0.0") {
                diagnostics.push(diag_error(
                    "lint-schema",
                    format!(
                        "compiled semantic-lint schema_version {} != \"1.0.0\"",
                        inspect_value(lint.get("schema_version"))
                    ),
                    Some(&lint_out),
                ));
            }
            if lint.get("language").and_then(Value::as_str) != Some(language) {
                diagnostics.push(diag_error(
                    "lint-language",
                    format!(
                        "compiled semantic-lint language {} != {}",
                        inspect_value(lint.get("language")),
                        inspect_str(language)
                    ),
                    Some(&lint_out),
                ));
            }
            let stored = lint
                .get("checksum")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Err(detail) = canonical::validate(&lint) {
                diagnostics.push(diag_error("canonical-json", detail, Some(&lint_out)));
            }
            let computed = canonical::checksum(&lint, &["checksum"]);
            if stored != computed {
                diagnostics.push(diag_error(
                    "lint-checksum",
                    format!("compiled semantic-lint checksum mismatch: {stored} != {computed}"),
                    Some(&lint_out),
                ));
            }
            if let Some(expected_hash) = source_hashes.get("semantic_lint") {
                let source_ref = lint.get("source").cloned().unwrap_or(Value::Null);
                let expected_file = artifacts
                    .get("semantic_lint")
                    .and_then(|value| value.get("path"))
                    .and_then(Value::as_str)
                    .map(|path| {
                        Path::new(path)
                            .file_name()
                            .and_then(|value| value.to_str())
                            .unwrap_or(path)
                            .to_string()
                    })
                    .unwrap_or_default();
                if source_ref.get("file").and_then(Value::as_str) != Some(expected_file.as_str()) {
                    diagnostics.push(diag_error(
                        "lint-source-file",
                        format!(
                            "compiled semantic-lint source file {} != {expected_file}",
                            inspect_value(source_ref.get("file"))
                        ),
                        Some(&lint_out),
                    ));
                }
                if source_ref.get("hash").and_then(Value::as_str) != Some(expected_hash.as_str()) {
                    diagnostics.push(diag_error(
                        "lint-source-stale",
                        "compiled semantic-lint source hash is stale",
                        Some(&lint_out),
                    ));
                }
            }
            validate_lint_rules(&lint, &lint_out, diagnostics);
        } else {
            diagnostics.push(diag_warning(
                "lint-package-missing",
                format!(
                    "compiled semantic-lint package missing at {}",
                    lint_out.display()
                ),
                Some(&lint_out),
            ));
        }
    } else if lint_out.is_file() {
        diagnostics.push(diag_warning(
            "lint-package-unlisted",
            format!(
                "compiled semantic-lint package present without manifest artifacts.semantic_lint: {}",
                lint_out.display()
            ),
            Some(&lint_out),
        ));
    }
    let _ = language_dir;
}

fn validate_lint_rules(lint: &Value, path: &Path, diagnostics: &mut Vec<ValidationDiagnostic>) {
    let rules = lint.get("rules").and_then(Value::as_array);
    let Some(rules) = rules.filter(|items| !items.is_empty()) else {
        diagnostics.push(diag_error(
            "lint-rules",
            "compiled semantic-lint has no rules",
            Some(path),
        ));
        return;
    };
    let mut codes: HashSet<String> = HashSet::new();
    for rule in rules {
        let code = rule.get("code").and_then(Value::as_str).unwrap_or("");
        if code.is_empty() {
            diagnostics.push(diag_error(
                "lint-rule-code",
                "compiled semantic-lint rule missing code",
                Some(path),
            ));
        }
        if !codes.insert(code.to_string()) {
            diagnostics.push(diag_error(
                "lint-rule-code",
                format!(
                    "compiled semantic-lint duplicate rule code {}",
                    inspect_str(code)
                ),
                Some(path),
            ));
        }
        let severity = rule.get("severity").and_then(Value::as_str).unwrap_or("");
        if !LINT_SEVERITIES.contains(&severity) {
            diagnostics.push(diag_error(
                "lint-rule-severity",
                format!(
                    "rule {code}: unknown severity {}",
                    inspect_value(rule.get("severity"))
                ),
                Some(path),
            ));
        }
        let kind = rule.get("kind").and_then(Value::as_str).unwrap_or("");
        if !LINT_KINDS.contains(&kind) {
            diagnostics.push(diag_error(
                "lint-rule-kind",
                format!(
                    "rule {code}: unknown kind {}",
                    inspect_value(rule.get("kind"))
                ),
                Some(path),
            ));
        }
        if let Some(normalize) = rule.get("normalize").filter(|value| !value.is_null()) {
            let normalize = normalize.as_str().unwrap_or("");
            if !["exact", "lowercase", "uppercase"].contains(&normalize) {
                diagnostics.push(diag_error(
                    "lint-rule-normalize",
                    format!(
                        "rule {code}: unknown normalize {}",
                        inspect_value(rule.get("normalize"))
                    ),
                    Some(path),
                ));
            }
        }
        for collection in SELECTOR_COLLECTIONS {
            let Some(selectors) = rule.get(collection) else {
                continue;
            };
            let Some(selectors) = selectors.as_array().filter(|items| !items.is_empty()) else {
                diagnostics.push(diag_error(
                    "lint-selectors",
                    format!("rule {code}: {collection} must be a non-empty array"),
                    Some(path),
                ));
                continue;
            };
            for (index, selector) in selectors.iter().enumerate() {
                let Some(selector_object) = selector.as_object() else {
                    diagnostics.push(diag_error(
                        "lint-selectors",
                        format!("rule {code}: {collection}[{index}] is not an object"),
                        Some(path),
                    ));
                    continue;
                };
                let unknown: Vec<&str> = selector_object
                    .keys()
                    .map(String::as_str)
                    .filter(|key| !SELECTOR_KEYS.contains(key))
                    .collect();
                if !unknown.is_empty() {
                    diagnostics.push(diag_error(
                        "lint-selectors",
                        format!(
                            "rule {code}: {collection}[{index}] unknown keys {}",
                            unknown.join(", ")
                        ),
                        Some(path),
                    ));
                }
                if !["capture", "path", "role", "kind"]
                    .iter()
                    .any(|key| selector_object.contains_key(*key))
                {
                    diagnostics.push(diag_error(
                        "lint-selectors",
                        format!("rule {code}: {collection}[{index}] needs capture/path/role/kind"),
                        Some(path),
                    ));
                }
            }
        }
    }
    if let Some(catalogue) = lint.get("catalogue").and_then(Value::as_array) {
        for entry in catalogue {
            let status = entry.get("status").and_then(Value::as_str).unwrap_or("");
            if !["implemented", "planned"].contains(&status) {
                diagnostics.push(diag_error(
                    "lint-catalogue",
                    format!(
                        "catalogue {}: unknown status {}",
                        inspect_value(entry.get("code")),
                        inspect_value(entry.get("status"))
                    ),
                    Some(path),
                ));
            }
        }
    }
}

fn validate_corpus(
    manifest: &Value,
    language_dir: &Path,
    vocabulary: &Vocabulary,
    grammar_checksum: Option<&str>,
    semantics_checksum: Option<&str>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let language = manifest.get("id").and_then(Value::as_str).unwrap_or("");
    let Some(corpus_rel) = manifest.get("corpus").and_then(Value::as_str) else {
        return;
    };
    let corpus_path = language_dir.join(corpus_rel);
    if !corpus_path.is_file() {
        diagnostics.push(diag_error(
            "corpus-missing",
            format!("corpus file missing: {corpus_rel}"),
            Some(&corpus_path),
        ));
        return;
    }
    let Some(corpus) = load_json_plain(&corpus_path, "corpus", diagnostics) else {
        return;
    };
    if corpus.get("language").and_then(Value::as_str) != Some(language) {
        diagnostics.push(diag_error(
            "corpus-language",
            "corpus language mismatch",
            Some(&corpus_path),
        ));
    }
    if corpus.get("schema_version").and_then(Value::as_str) != Some("1.0.0") {
        diagnostics.push(diag_error(
            "corpus-schema",
            "corpus schema mismatch",
            Some(&corpus_path),
        ));
    }
    let corpus_artifacts = corpus.get("artifacts").cloned().unwrap_or(Value::Null);
    if let Some(expected) = grammar_checksum {
        if corpus_artifacts
            .get("grammar_checksum")
            .and_then(Value::as_str)
            != Some(expected)
        {
            diagnostics.push(diag_error(
                "corpus-checksum",
                "corpus grammar checksum stale",
                Some(&corpus_path),
            ));
        }
    }
    if let Some(expected) = semantics_checksum {
        if corpus_artifacts
            .get("semantics_checksum")
            .and_then(Value::as_str)
            != Some(expected)
        {
            diagnostics.push(diag_error(
                "corpus-checksum",
                "corpus semantics checksum stale",
                Some(&corpus_path),
            ));
        }
    }
    if corpus_artifacts.get("classification_checksum").is_some() {
        diagnostics.push(diag_error(
            "corpus-retired",
            "corpus artifacts.classification_checksum is retired; use semantics_checksum",
            Some(&corpus_path),
        ));
    }
    let Some(cases) = corpus.get("cases").and_then(Value::as_array) else {
        return;
    };
    for test_case in cases {
        let name = test_case.get("name").and_then(Value::as_str).unwrap_or("");
        let input = test_case.get("input").and_then(Value::as_str).unwrap_or("");
        let tokens = test_case.get("tokens").and_then(Value::as_array);
        let Some(tokens) = tokens else {
            diagnostics.push(diag_error(
                "corpus-tokens",
                format!("{name}: missing tokens"),
                Some(&corpus_path),
            ));
            continue;
        };
        let mut cursor: i64 = 0;
        for token in tokens {
            let offset = token.get("offset").and_then(Value::as_i64);
            if offset != Some(cursor) {
                diagnostics.push(diag_error(
                    "corpus-token-gap",
                    format!(
                        "{name}: token gap/overlap at {}",
                        inspect_value(token.get("offset"))
                    ),
                    Some(&corpus_path),
                ));
            }
            let length = token.get("length").and_then(Value::as_i64);
            let valid_length = matches!(length, Some(value) if value > 0);
            if !valid_length {
                diagnostics.push(diag_error(
                    "corpus-token-length",
                    format!("{name}: token length invalid"),
                    Some(&corpus_path),
                ));
            }
            cursor += length.unwrap_or(0);
            let role = token.get("role").and_then(Value::as_str).unwrap_or("");
            if vocabulary.role(role).is_none() {
                diagnostics.push(diag_error(
                    "corpus-role",
                    format!(
                        "{name}: unknown token role {}",
                        inspect_value(token.get("role"))
                    ),
                    Some(&corpus_path),
                ));
            }
            if let Some(modifiers) = token.get("modifiers") {
                let list: Vec<&str> = match modifiers {
                    Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
                    Value::String(text) => vec![text.as_str()],
                    _ => Vec::new(),
                };
                for modifier in list {
                    if !vocabulary.modifiers.iter().any(|item| item == modifier) {
                        diagnostics.push(diag_error(
                            "corpus-modifier",
                            format!("{name}: unknown token modifier {}", inspect_str(modifier)),
                            Some(&corpus_path),
                        ));
                    }
                }
            }
        }
        let expected_bytes = input.len() as i64;
        if cursor != expected_bytes {
            diagnostics.push(diag_error(
                "corpus-coverage",
                format!("{name}: tokens do not cover input bytes ({cursor} vs {expected_bytes})"),
                Some(&corpus_path),
            ));
        }
    }
}

struct GrammarArtifactData {
    checksum: String,
    source_hash: String,
    captures: HashMap<String, HashSet<String>>,
}

fn load_grammar_artifact(
    path: &Path,
    artifact_path: &Path,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) -> Option<GrammarArtifactData> {
    if path
        .extension()
        .and_then(|value| value.to_str())
        .map(|ext| ext == "parg")
        .unwrap_or(false)
    {
        diagnostics.push(diag_error(
            "grammar-artifact",
            format!(
                "grammar source {} needs its compiled .parg.json artifact",
                path.display()
            ),
            Some(artifact_path),
        ));
        return None;
    }
    if !path.is_file() {
        diagnostics.push(diag_error(
            "grammar-artifact",
            format!("grammar artifact not found: {}", path.display()),
            Some(artifact_path),
        ));
        return None;
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            diagnostics.push(diag_error(
                "grammar-artifact",
                format!("cannot read grammar artifact {}: {error}", path.display()),
                Some(artifact_path),
            ));
            return None;
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            diagnostics.push(diag_error(
                "grammar-artifact",
                format!(
                    "grammar artifact is not valid JSON ({}): {error}",
                    path.display()
                ),
                Some(artifact_path),
            ));
            return None;
        }
    };
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("grammar");
    let stored = value
        .get("checksum")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if stored.is_empty() {
        diagnostics.push(diag_error(
            "grammar-artifact",
            format!("grammar artifact {name} has no checksum"),
            Some(artifact_path),
        ));
        return None;
    }
    if let Err(detail) = canonical::validate(&value) {
        diagnostics.push(diag_error("canonical-json", detail, Some(artifact_path)));
    }
    let computed = canonical::checksum(&value, &["checksum", "byte_checksum"]);
    if stored != computed {
        diagnostics.push(diag_error(
            "grammar-artifact",
            format!(
                "grammar artifact checksum mismatch for {name}: stored {stored}, computed {computed}"
            ),
            Some(artifact_path),
        ));
        return None;
    }
    let source_hash_raw = value
        .get("source_hash")
        .and_then(Value::as_str)
        .unwrap_or("");
    let source_hash = format!("sha256:{source_hash_raw}");
    let mut captures: HashMap<String, HashSet<String>> = HashMap::new();
    if let Some(entries) = value.get("entries").and_then(Value::as_object) {
        for (entry_name, entry_value) in entries {
            let mut names = HashSet::new();
            if let Some(atoms) = entry_value
                .get("grammar")
                .and_then(|grammar| grammar.get("atoms"))
            {
                collect_named_captures(atoms, &mut names);
            }
            captures.insert(entry_name.clone(), names);
        }
    }
    Some(GrammarArtifactData {
        checksum: stored,
        source_hash,
        captures,
    })
}

fn collect_named_captures(node: &Value, out: &mut HashSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(named) = map.get("Named") {
                if let Some(name) = named.get("name").and_then(Value::as_str) {
                    out.insert(name.to_string());
                }
            }
            for value in map.values() {
                collect_named_captures(value, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_named_captures(item, out);
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_semantics_contents(
    envelope: &Value,
    artifact_path: &Path,
    base_dir: &Path,
    vocabulary: Option<&Vocabulary>,
    source_dir: Option<&Path>,
    grammar_override: Option<&Path>,
    preloaded_grammar: Option<&GrammarArtifactData>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    if envelope.get("kind").and_then(Value::as_str) != Some("semalume.semantics") {
        diagnostics.push(diag_error(
            "wrong-kind",
            format!(
                "expected kind \"semalume.semantics\", got {}",
                inspect_value(envelope.get("kind"))
            ),
            Some(artifact_path),
        ));
    }
    if envelope.get("schema_version").and_then(Value::as_str) != Some("1.0.0") {
        diagnostics.push(diag_error(
            "unsupported-schema",
            format!(
                "unsupported schema_version {}",
                inspect_value(envelope.get("schema_version"))
            ),
            Some(artifact_path),
        ));
    }
    if let Err(detail) = canonical::validate(envelope) {
        diagnostics.push(diag_error("canonical-json", detail, Some(artifact_path)));
    }
    let recomputed = canonical::checksum(envelope, &["checksum"]);
    if envelope.get("checksum").and_then(Value::as_str) != Some(recomputed.as_str()) {
        diagnostics.push(diag_error(
            "checksum-mismatch",
            format!(
                "stored checksum {} does not match computed {recomputed}",
                inspect_value(envelope.get("checksum"))
            ),
            Some(artifact_path),
        ));
    }
    if let Some(vocabulary) = vocabulary {
        if envelope.get("vocabulary_version").and_then(Value::as_str)
            != Some(vocabulary.version.as_str())
        {
            diagnostics.push(diag_error(
                "vocabulary-version",
                format!(
                    "artifact vocabulary_version {} does not match vocabulary {}",
                    inspect_value(envelope.get("vocabulary_version")),
                    inspect_str(&vocabulary.version)
                ),
                Some(artifact_path),
            ));
        }
    }

    let bindings: Vec<Value> = envelope
        .get("bindings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(vocabulary) = vocabulary {
        for binding in &bindings {
            let role = binding.get("role").and_then(Value::as_str).unwrap_or("");
            if vocabulary.role(role).is_none() {
                diagnostics.push(diag_error(
                    "unknown-role",
                    format!(
                        "binding {} uses unknown role {}",
                        inspect_value(binding.get("selector")),
                        inspect_value(binding.get("role"))
                    ),
                    Some(artifact_path),
                ));
            }
            let modifiers: Vec<&str> = match binding.get("modifiers") {
                Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
                Some(Value::String(text)) => vec![text.as_str()],
                _ => Vec::new(),
            };
            for modifier in modifiers {
                if !vocabulary.modifiers.iter().any(|item| item == modifier) {
                    diagnostics.push(diag_error(
                        "unknown-modifier",
                        format!(
                            "binding {} uses unknown modifier {}",
                            inspect_value(binding.get("selector")),
                            inspect_str(modifier)
                        ),
                        Some(artifact_path),
                    ));
                }
            }
        }
    }

    let grammar_ref = envelope.get("grammar").cloned().unwrap_or(Value::Null);
    let grammar_file = grammar_ref
        .get("file")
        .and_then(Value::as_str)
        .unwrap_or("");
    let fallback_grammar = if preloaded_grammar.is_none() {
        let grammar_path = match grammar_override {
            Some(path) => absolute(path),
            None => resolve_grammar_path(grammar_file, base_dir, source_dir),
        };
        load_grammar_artifact(&grammar_path, artifact_path, diagnostics)
    } else {
        None
    };
    if let Some(grammar) = preloaded_grammar.or(fallback_grammar.as_ref()) {
        if grammar_ref.get("checksum").and_then(Value::as_str) != Some(grammar.checksum.as_str()) {
            diagnostics.push(diag_error(
                "grammar-checksum-mismatch",
                format!(
                    "artifact pairs with grammar checksum {} actual {}",
                    inspect_value(grammar_ref.get("checksum")),
                    inspect_str(&grammar.checksum)
                ),
                Some(artifact_path),
            ));
        }
        if grammar_ref.get("source_hash").and_then(Value::as_str)
            != Some(grammar.source_hash.as_str())
        {
            diagnostics.push(diag_error(
                "grammar-source-hash-mismatch",
                format!(
                    "artifact pairs with grammar source_hash {} actual {}",
                    inspect_value(grammar_ref.get("source_hash")),
                    inspect_str(&grammar.source_hash)
                ),
                Some(artifact_path),
            ));
        }
        let entry = grammar_ref
            .get("entry")
            .and_then(Value::as_str)
            .unwrap_or("");
        match grammar.captures.get(entry) {
            None => diagnostics.push(diag_error(
                "unknown-entry",
                format!("paired grammar has no entry {}", inspect_str(entry)),
                Some(artifact_path),
            )),
            Some(captures) => {
                for binding in &bindings {
                    let selector = binding
                        .get("selector")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let kind = binding.get("kind").and_then(Value::as_str).unwrap_or("");
                    validate_selector(kind, selector, captures, artifact_path, diagnostics);
                }
                if let Some(embedded) = envelope.get("embedded").and_then(Value::as_array) {
                    for embed in embedded {
                        let selector = embed.get("selector").and_then(Value::as_str).unwrap_or("");
                        let kind = embed
                            .get("selector_kind")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                if selector.contains('.') {
                                    "path".to_string()
                                } else {
                                    "rule".to_string()
                                }
                            });
                        validate_selector(&kind, selector, captures, artifact_path, diagnostics);
                    }
                }
            }
        }
    }
    if let Some(delegate) = envelope.get("delegate") {
        if !delegate.is_null() {
            validate_delegate(delegate, artifact_path, diagnostics);
        }
    }

    let source_ref = envelope.get("source").cloned().unwrap_or(Value::Null);
    let source_file = source_ref.get("file").and_then(Value::as_str).unwrap_or("");
    let source_path = resolve_source_path(source_file, base_dir, source_dir);
    if source_path.is_file() {
        if let Ok(actual) = sha256_file(&source_path) {
            if source_ref.get("hash").and_then(Value::as_str) != Some(actual.as_str()) {
                diagnostics.push(diag_error(
                    "source-hash-mismatch",
                    format!(
                        "source hash {} does not match {}",
                        inspect_value(source_ref.get("hash")),
                        inspect_str(&actual)
                    ),
                    Some(artifact_path),
                ));
            }
        }
    } else {
        let name = source_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or(source_file);
        diagnostics.push(diag_warning(
            "source-missing",
            format!("source file {name} not found"),
            Some(artifact_path),
        ));
    }
}

fn resolve_grammar_path(file: &str, base_dir: &Path, source_dir: Option<&Path>) -> PathBuf {
    let candidate = absolute(&base_dir.join(file));
    if candidate.is_file() {
        return candidate;
    }
    let built = PathBuf::from(format!("{}.json", candidate.display()));
    if built.is_file() {
        return built;
    }
    if let Some(dir) = source_dir {
        let source_candidate = absolute(&dir.join(file));
        if source_candidate.is_file() {
            return source_candidate;
        }
        let source_built = PathBuf::from(format!("{}.json", source_candidate.display()));
        if source_built.is_file() {
            return source_built;
        }
    }
    candidate
}

fn resolve_source_path(file: &str, base_dir: &Path, source_dir: Option<&Path>) -> PathBuf {
    let dirs: Vec<&Path> = source_dir
        .into_iter()
        .chain(std::iter::once(base_dir))
        .collect();
    for dir in &dirs {
        let candidate = absolute(&dir.join(file));
        if candidate.is_file() {
            return candidate;
        }
    }
    absolute(&(source_dir.unwrap_or(base_dir)).join(file))
}

fn validate_selector(
    kind: &str,
    selector: &str,
    captures: &HashSet<String>,
    artifact_path: &Path,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    if kind == "rule" {
        if !captures.contains(selector) {
            diagnostics.push(diag_error(
                "unknown-rule",
                format!(
                    "binding {} does not name a capture in the paired grammar",
                    inspect_str(selector)
                ),
                Some(artifact_path),
            ));
        }
        return;
    }
    let segments: Vec<&str> = selector.split('.').collect();
    if segments.len() < 2 {
        diagnostics.push(diag_error(
            "invalid-path",
            format!("path {} needs at least two segments", inspect_str(selector)),
            Some(artifact_path),
        ));
        return;
    }
    if let Some(missing) = segments
        .iter()
        .find(|segment| !captures.contains(**segment))
    {
        diagnostics.push(diag_error(
            "unknown-path",
            format!(
                "path {} cannot resolve: segment {} is not produced by the paired grammar",
                inspect_str(selector),
                inspect_str(missing)
            ),
            Some(artifact_path),
        ));
    }
}

fn validate_delegate(
    delegate: &Value,
    artifact_path: &Path,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let Some(object) = delegate.as_object() else {
        diagnostics.push(diag_error(
            "invalid-delegate",
            "delegate must be an object",
            Some(artifact_path),
        ));
        return;
    };
    match object.get("kind").and_then(Value::as_str) {
        Some("delegating") => {
            validate_delegate_ref(object.get("root"), "root", artifact_path, diagnostics);
            validate_delegate_ref(
                object.get("language"),
                "language",
                artifact_path,
                diagnostics,
            );
            let needle_ok = object
                .get("needle")
                .and_then(Value::as_str)
                .map(|value| !value.is_empty())
                .unwrap_or(false);
            if !needle_ok {
                diagnostics.push(diag_error(
                    "invalid-delegate",
                    "delegate needle must be a non-empty string",
                    Some(artifact_path),
                ));
            }
        }
        Some("literate") => {
            validate_delegate_ref(object.get("base"), "base", artifact_path, diagnostics);
            validate_delegate_ref(object.get("tex"), "tex", artifact_path, diagnostics);
            let style = object.get("style").and_then(Value::as_str);
            if !matches!(style, Some("auto") | Some("bird") | Some("latex")) {
                diagnostics.push(diag_error(
                    "invalid-delegate",
                    format!(
                        "delegate style {} must be one of auto, bird, latex",
                        inspect_value(object.get("style"))
                    ),
                    Some(artifact_path),
                ));
            }
        }
        other => {
            diagnostics.push(diag_error(
                "invalid-delegate",
                format!(
                    "delegate kind {} must be delegating or literate",
                    match other {
                        Some(value) => inspect_str(value),
                        None => "nil".to_string(),
                    }
                ),
                Some(artifact_path),
            ));
        }
    }
}

fn validate_delegate_ref(
    reference: Option<&Value>,
    name: &str,
    artifact_path: &Path,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let Some(object) = reference.and_then(Value::as_object) else {
        diagnostics.push(diag_error(
            "invalid-delegate",
            format!("delegate {name} must be an object with language and entry"),
            Some(artifact_path),
        ));
        return;
    };
    let language = object.get("language").and_then(Value::as_str);
    if !language.map(is_language_id).unwrap_or(false) {
        diagnostics.push(diag_error(
            "invalid-delegate",
            format!(
                "delegate {name} language {} is not a valid language id",
                inspect_value(object.get("language"))
            ),
            Some(artifact_path),
        ));
    }
    let entry_ok = object
        .get("entry")
        .and_then(Value::as_str)
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    if !entry_ok {
        diagnostics.push(diag_error(
            "invalid-delegate",
            format!("delegate {name} entry must be a non-empty string"),
            Some(artifact_path),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "semalume-validate-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    #[test]
    fn validates_language_directory_manifest_sources_and_corpus() {
        let dir = temp_dir("lang");
        let parg = "grammar Demo version \"1.0.0\" edition 2 {\n  word = ( 1*( %x61-7A ) ) as word\n  entry main: word\n}\n";
        let smls = "semalume_semantics \"1.0\" language demo {\n  grammar \"demo.parg\" entry \"main\"\n  rule word -> scope entity.name.label\n}\n";
        write(&dir.join("demo.parg"), parg);
        write(&dir.join("demo.smls"), smls);
        let parg_hash = sha256_file(&dir.join("demo.parg")).unwrap();
        let smls_hash = sha256_file(&dir.join("demo.smls")).unwrap();
        write(
            &dir.join("corpus/corpus.json"),
            &json!({
                "kind": "semalume.corpus",
                "schema_version": "1.0.0",
                "language": "demo",
                "artifacts": {},
                "cases": [{
                    "name": "word",
                    "input": "abc",
                    "tokens": [{"offset": 0, "length": 3, "role": "entity.name.label", "modifiers": []}]
                }]
            })
            .to_string(),
        );
        let manifest = json!({
            "kind": "semalume.language",
            "schema_version": "1.0.0",
            "id": "demo",
            "title": "Demo",
            "version": "1.0.0",
            "entries": [{"name": "main", "grammar_entry": "main"}],
            "artifacts": {
                "grammar": {"path": "demo.parg", "source_hash": parg_hash},
                "semantics": {"path": "demo.smls", "source_hash": smls_hash}
            },
            "service_model": {"capabilities": {"highlighting": {"status": "available"}}},
            "provenance": {
                "upstream": "rouge",
                "upstream_version": "5.1.0",
                "upstream_class": "Rouge::Lexers::Demo",
                "license": ["MIT"],
                "pygments_notice": true
            },
            "license": ["MIT"],
            "corpus": "corpus/corpus.json",
            "grammar_source": {
                "repository": "parsanol/grammars",
                "branch": "main",
                "commit": "0d1836b85e1cd1b1dc79cc8b9daad61ffc832c08",
                "path": "lite/grammars/demo.parg",
                "sha256": parg_hash
            }
        });
        write(&dir.join("manifest.json"), &manifest.to_string());
        let vocabulary_path = dir.join("vocabulary.json");
        write(
            &vocabulary_path,
            &json!({
                "version": "1.0.0",
                "roles": [
                    {"name": "text", "parent": null},
                    {"name": "entity.name.label", "parent": "text"}
                ],
                "modifiers": []
            })
            .to_string(),
        );
        let report = validate_language_dir(&dir, &vocabulary_path, Some(&dir.join("build")));
        let errors = report.errors();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(report
            .diagnostics
            .iter()
            .any(|item| item.code == "language-package-missing"));
    }

    #[test]
    fn selector_checks_match_vocabulary_and_captures() {
        let mut captures = HashSet::new();
        captures.insert("word".to_string());
        let mut diagnostics = Vec::new();
        let path = Path::new("/tmp/artifact.smls.json");
        validate_selector("rule", "missing", &captures, path, &mut diagnostics);
        validate_selector("path", "word.child", &captures, path, &mut diagnostics);
        validate_selector("rule", "word", &captures, path, &mut diagnostics);
        let codes: Vec<&str> = diagnostics.iter().map(|item| item.code.as_str()).collect();
        assert_eq!(codes, vec!["unknown-rule", "unknown-path"]);
    }

    #[test]
    fn validates_delegate_and_lint_rules() {
        let mut diagnostics = Vec::new();
        let path = Path::new("/tmp/artifact.smls.json");
        validate_delegate(
            &json!({"kind": "literate", "base": {"language": "ruby", "entry": "main"},
                    "tex": {"language": "Bad", "entry": ""}, "style": "nope"}),
            path,
            &mut diagnostics,
        );
        assert!(diagnostics
            .iter()
            .any(|item| item.message.contains("style")));
        assert!(diagnostics
            .iter()
            .any(|item| item.message.contains("language")));
        let mut lint_diagnostics = Vec::new();
        validate_lint_rules(
            &json!({"rules": [{"code": "dup", "severity": "weird", "kind": "bogus",
                               "nodes": [{"unknown_key": true}]}],
                    "catalogue": [{"code": "dup", "status": "bogus"}]}),
            path,
            &mut lint_diagnostics,
        );
        let codes: HashSet<&str> = lint_diagnostics
            .iter()
            .map(|item| item.code.as_str())
            .collect();
        assert!(codes.contains("lint-rule-severity"));
        assert!(codes.contains("lint-rule-kind"));
        assert!(codes.contains("lint-selectors"));
        assert!(codes.contains("lint-catalogue"));
    }
}
