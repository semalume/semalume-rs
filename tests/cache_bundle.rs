use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use semalume::bundle::{
    resolve_collection_candidates, CandidateRef, CollectionManifest, Lockfile, VersionConstraint,
};
use semalume::cache::sha256_prefixed;
use semalume::error::SemalumeError;
use semalume::{canonical, Bundle, Cache, Lexicon, TokenizeBackend};

fn artifacts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
}

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "semalume-rs-test-{}-{nanos}-{counter}-{tag}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let full = self.path.join(relative);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, bytes).unwrap();
        full
    }

    fn write_text(&self, relative: &str, text: &str) -> PathBuf {
        self.write(relative, text.as_bytes())
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct LangFixture {
    package: String,
    grammar: String,
    semantics: String,
    semantics_checksum: String,
    grammar_checksum: String,
    source_hash: String,
    version: String,
}

fn lang_fixture(language: &str) -> LangFixture {
    let dir = artifacts_dir().join("languages").join(language);
    let package = std::fs::read_to_string(dir.join(format!("{language}.package.json"))).unwrap();
    let grammar = std::fs::read_to_string(dir.join(format!("{language}.parg.json"))).unwrap();
    let semantics = std::fs::read_to_string(dir.join(format!("{language}.smls.json"))).unwrap();
    let value: Value = serde_json::from_str(&semantics).unwrap();
    let semantics_checksum = value["checksum"].as_str().unwrap().to_string();
    let grammar_checksum = value["grammar"]["checksum"].as_str().unwrap().to_string();
    let source_hash = value["grammar"]["source_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let package_value: Value = serde_json::from_str(&package).unwrap();
    let version = package_value
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("1.0.0")
        .to_string();
    LangFixture {
        package,
        grammar,
        semantics,
        semantics_checksum,
        grammar_checksum,
        source_hash,
        version,
    }
}

fn theme_github_bytes() -> (Vec<u8>, String, String) {
    let bytes = std::fs::read(artifacts_dir().join("themes").join("github.smlt.json")).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let checksum = value["checksum"].as_str().unwrap().to_string();
    let version = value["version"].as_str().unwrap().to_string();
    (bytes, checksum, version)
}

fn formatting_json_bytes() -> (Vec<u8>, String) {
    let bytes = std::fs::read(artifacts_dir().join("formatting").join("json.smlf.json")).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let checksum = canonical::checksum(&value, &["checksum"]);
    (bytes, checksum)
}

// ---------------------------------------------------------------------------
// Shared cache fixture (contract §7 layout)
// ---------------------------------------------------------------------------

struct CacheFixture {
    temp: TempRoot,
    index: Value,
    lang: LangFixture,
    theme_checksum: String,
    theme_version: String,
    formatting_checksum: String,
    vocab_version: String,
    semantics_object_path: String,
}

fn build_cache_fixture() -> CacheFixture {
    let temp = TempRoot::new("cache");
    let lang = lang_fixture("json");
    let install = |name: &str, bytes: &[u8]| -> (String, String) {
        let sha = sha256_prefixed(bytes);
        let hex = sha.strip_prefix("sha256:").unwrap();
        let rel = format!("objects/sha256/{hex}/{name}");
        temp.write(&rel, bytes);
        (rel, sha)
    };
    let (pkg_rel, pkg_sha) = install("json.package.json", lang.package.as_bytes());
    let (gram_rel, gram_sha) = install("json.parg.json", lang.grammar.as_bytes());
    let (sem_rel, sem_sha) = install("json.smls.json", lang.semantics.as_bytes());
    temp.write_text("languages/json/json.package.json", &lang.package);
    temp.write_text("languages/json/json.parg.json", &lang.grammar);
    temp.write_text("languages/json/json.smls.json", &lang.semantics);

    let (theme_bytes, theme_checksum, theme_version) = theme_github_bytes();
    let (theme_rel, theme_sha) = install("github.smlt.json", &theme_bytes);
    temp.write("themes/github.smlt.json", &theme_bytes);

    let (fmt_bytes, formatting_checksum) = formatting_json_bytes();
    let (fmt_rel, fmt_sha) = install("json.smlf.json", &fmt_bytes);
    temp.write("formatting/json.smlf.json", &fmt_bytes);

    let vocab_bytes = std::fs::read(artifacts_dir().join("vocabulary.json")).unwrap();
    let vocab: Value = serde_json::from_slice(&vocab_bytes).unwrap();
    let vocab_version = vocab["version"].as_str().unwrap().to_string();
    let vocab_sha = sha256_prefixed(&vocab_bytes);
    temp.write("vocabulary.json", &vocab_bytes);

    let index = json!({
        "kind": "semalume.cache-index",
        "schema_version": "1.0.0",
        "vocabulary": {"version": vocab_version, "sha256": vocab_sha},
        "artifacts": [
            {
                "kind": "language",
                "id": "json",
                "version": lang.version,
                "checksum": lang.semantics_checksum,
                "grammar_checksum": lang.grammar_checksum,
                "source_hash": lang.source_hash,
                "path": "languages/json",
                "origin": "registry:https://www.semalume.org/data",
                "files": {
                    "package": {"path": pkg_rel, "sha256": pkg_sha},
                    "grammar": {"path": gram_rel, "sha256": gram_sha},
                    "semantics": {"path": sem_rel, "sha256": sem_sha}
                }
            },
            {
                "kind": "theme",
                "id": "github",
                "version": theme_version,
                "checksum": theme_checksum,
                "path": "themes/github.smlt.json",
                "origin": "test",
                "files": {"theme": {"path": theme_rel, "sha256": theme_sha}}
            },
            {
                "kind": "formatting",
                "id": "json",
                "version": "1.0.0",
                "checksum": formatting_checksum,
                "path": "formatting/json.smlf.json",
                "origin": "test",
                "files": {"formatting": {"path": fmt_rel, "sha256": fmt_sha}}
            }
        ]
    });
    temp.write_text("index.json", &serde_json::to_string_pretty(&index).unwrap());
    CacheFixture {
        temp,
        index,
        lang,
        theme_checksum,
        theme_version,
        formatting_checksum,
        vocab_version,
        semantics_object_path: sem_rel,
    }
}

// ---------------------------------------------------------------------------
// Bundle fixture (contract §3 layout)
// ---------------------------------------------------------------------------

struct BundleFixture {
    temp: TempRoot,
    manifest_path: PathBuf,
    manifest_value: Value,
    lang: LangFixture,
    theme_checksum: String,
    theme_version: String,
    formatting_checksum: String,
    vocab_version: String,
}

fn write_bundle_manifest(temp: &TempRoot, manifest: &Value) -> PathBuf {
    let mut with_checksum = manifest.clone();
    if let Value::Object(map) = &mut with_checksum {
        map.remove("checksum");
    }
    let checksum = canonical::checksum(&with_checksum, &["checksum"]);
    with_checksum["checksum"] = Value::String(checksum);
    temp.write_text(
        "semalume.bundle.json",
        &serde_json::to_string_pretty(&with_checksum).unwrap(),
    )
}

fn build_bundle_fixture() -> BundleFixture {
    let temp = TempRoot::new("bundle");
    let lang = lang_fixture("json");
    let package_path = temp.write_text("languages/json/json.package.json", &lang.package);
    let grammar_path = temp.write_text("languages/json/json.parg.json", &lang.grammar);
    let semantics_path = temp.write_text("languages/json/json.smls.json", &lang.semantics);

    let (theme_bytes, theme_checksum, theme_version) = theme_github_bytes();
    let theme_path = temp.write("themes/github.smlt.json", &theme_bytes);
    let (fmt_bytes, formatting_checksum) = formatting_json_bytes();
    let fmt_path = temp.write("formatting/json.smlf.json", &fmt_bytes);

    let vocab_bytes = std::fs::read(artifacts_dir().join("vocabulary.json")).unwrap();
    let vocab: Value = serde_json::from_slice(&vocab_bytes).unwrap();
    let vocab_version = vocab["version"].as_str().unwrap().to_string();
    let vocab_sha = sha256_prefixed(&vocab_bytes);
    temp.write("vocabulary.json", &vocab_bytes);

    let sha_of = |path: &Path| sha256_prefixed(&std::fs::read(path).unwrap());
    let manifest_value = json!({
        "kind": "semalume.bundle",
        "schema_version": "1.0.0",
        "bundle_version": "1.0.0",
        "vocabulary_version": vocab_version,
        "runtime_compat": {"min": "0.1.0", "max": "1.0.0"},
        "vocabulary": {"path": "vocabulary.json", "sha256": vocab_sha},
        "entries": [
            {
                "kind": "formatting",
                "id": "json",
                "version": "1.0.0",
                "checksum": formatting_checksum,
                "files": {"formatting": "formatting/json.smlf.json"},
                "file_sha256": {"formatting": sha_of(&fmt_path)}
            },
            {
                "kind": "language",
                "id": "json",
                "version": lang.version,
                "schema_version": "1.0.0",
                "checksum": lang.semantics_checksum,
                "grammar_checksum": lang.grammar_checksum,
                "source_hash": lang.source_hash,
                "embedded": [],
                "files": {
                    "package": "languages/json/json.package.json",
                    "grammar": "languages/json/json.parg.json",
                    "semantics": "languages/json/json.smls.json"
                },
                "file_sha256": {
                    "package": sha_of(&package_path),
                    "grammar": sha_of(&grammar_path),
                    "semantics": sha_of(&semantics_path)
                }
            },
            {
                "kind": "theme",
                "id": "github",
                "version": theme_version,
                "schema_version": "1.0.0",
                "checksum": theme_checksum,
                "files": {"theme": "themes/github.smlt.json"},
                "file_sha256": {"theme": sha_of(&theme_path)}
            }
        ],
        "checksum": "sha256:placeholder"
    });
    let manifest_path = write_bundle_manifest(&temp, &manifest_value);
    // Re-read the finalized manifest value (with checksum) for mutation tests.
    let manifest_value: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    BundleFixture {
        temp,
        manifest_path,
        manifest_value,
        lang,
        theme_checksum,
        theme_version,
        formatting_checksum,
        vocab_version,
    }
}

fn compiled_json_plan_bytes() -> &'static str {
    include_str!("../src/compiled/plans/json.json")
}

fn install_cache_compiled_plan(fx: &mut CacheFixture, bytes: &[u8]) -> PathBuf {
    let sha = sha256_prefixed(bytes);
    let hex = sha.strip_prefix("sha256:").unwrap();
    let rel = format!("objects/sha256/{hex}/json.compiled.json");
    fx.temp.write(&rel, bytes);
    let materialized = fx.temp.write_text(
        "languages/json/json.compiled.json",
        &String::from_utf8_lossy(bytes),
    );
    fx.index["artifacts"][0]["files"]["compiled"] = json!({"path": rel, "sha256": sha});
    fx.temp.write_text(
        "index.json",
        &serde_json::to_string_pretty(&fx.index).unwrap(),
    );
    materialized
}

fn add_compiled_plan_to_bundle(fx: &mut BundleFixture, bytes: &[u8]) -> PathBuf {
    let path = fx.temp.write_text(
        "languages/json/json.compiled.json",
        &String::from_utf8_lossy(bytes),
    );
    let mut manifest = fx.manifest_value.clone();
    manifest["entries"][1]["files"]["compiled"] = json!("languages/json/json.compiled.json");
    manifest["entries"][1]["file_sha256"]["compiled"] = json!(sha256_prefixed(bytes));
    fx.manifest_path = write_bundle_manifest(&fx.temp, &manifest);
    fx.manifest_value =
        serde_json::from_str(&std::fs::read_to_string(&fx.manifest_path).unwrap()).unwrap();
    path
}

fn collection_value() -> Value {
    json!({
        "kind": "semalume.collection",
        "schema_version": "1.0.0",
        "id": "test-collection",
        "version": "1.0.0",
        "title": "Test collection",
        "languages": [{"id": "j", "version": ">=1.0.0, <2.0.0"}],
        "themes": [{"id": "github", "version": "^1.0.0"}],
        "formatting": [{"id": "json", "version": "~1.0.0"}],
        "aliases": {"j": "json"},
        "include_embedded": true
    })
}

fn lock_value(
    lang: &LangFixture,
    theme_version: &str,
    theme_checksum: &str,
    formatting_checksum: &str,
) -> Value {
    json!({
        "kind": "semalume.lock",
        "schema_version": "1.0.0",
        "collection": {"id": "test-collection", "version": "1.0.0"},
        "bundle_version": "1.0.0",
        "vocabulary_version": "1.0.0",
        "entries": [
            {
                "kind": "formatting",
                "id": "json",
                "version": "1.0.0",
                "checksum": formatting_checksum
            },
            {
                "kind": "language",
                "id": "json",
                "version": lang.version,
                "schema_version": "1.0.0",
                "checksum": lang.semantics_checksum,
                "grammar_checksum": lang.grammar_checksum,
                "source_hash": lang.source_hash,
                "embedded": []
            },
            {
                "kind": "theme",
                "id": "github",
                "version": theme_version,
                "checksum": theme_checksum
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// Cache resolution tests
// ---------------------------------------------------------------------------

#[test]
fn cache_resolves_language_theme_formatting_and_vocabulary() {
    let fx = build_cache_fixture();
    let cache = Cache::open(fx.temp.path()).unwrap();
    let language = cache.resolve_language("json", None).unwrap();
    assert_eq!(language.version, fx.lang.version);
    assert_eq!(language.checksum, fx.lang.semantics_checksum);
    assert_eq!(
        language.grammar_checksum.as_deref(),
        Some(fx.lang.grammar_checksum.as_str())
    );
    assert_eq!(
        language.source_hash.as_deref(),
        Some(fx.lang.source_hash.as_str())
    );
    let (grammar, semantics) = language.language_paths().unwrap();
    assert!(grammar.is_file());
    assert!(semantics.is_file());

    let theme = cache.resolve_theme("github", None).unwrap();
    assert_eq!(theme.checksum, fx.theme_checksum);
    assert_eq!(theme.version, fx.theme_version);
    assert!(theme.theme.as_deref().unwrap().is_file());

    let formatting = cache.resolve_formatting("json", None).unwrap();
    assert_eq!(formatting.checksum, fx.formatting_checksum);
    assert!(formatting.formatting.as_deref().unwrap().is_file());

    let vocabulary_path = cache.vocabulary_path().unwrap();
    let vocabulary = semalume::Vocabulary::load(&vocabulary_path).unwrap();
    assert_eq!(vocabulary.version, fx.vocab_version);

    // Version-pinned lookup works too.
    let pinned = cache
        .resolve_language("json", Some(&fx.lang.version))
        .unwrap();
    assert_eq!(pinned.version, fx.lang.version);

    // Full-cache verification (every blob + canonical artifact checksum).
    cache.verify_all().unwrap();
}

#[test]
fn cache_token_stream_matches_explicit_paths() {
    let fx = build_cache_fixture();
    let cache = Cache::open(fx.temp.path()).unwrap();
    let resolved = cache.resolve_language("json", None).unwrap();
    let (grammar, semantics) = resolved.language_paths().unwrap();
    let mut from_cache = Lexicon::new();
    from_cache
        .load_language("json", grammar, semantics)
        .unwrap();

    let dir = artifacts_dir().join("languages").join("json");
    let mut explicit = Lexicon::new();
    explicit
        .load_language(
            "json",
            &dir.join("json.parg.json"),
            &dir.join("json.smls.json"),
        )
        .unwrap();

    let input = "{\"a\": 1, \"b\": [true, null, \"x\"]}";
    let cached_stream = from_cache.tokenize("json", None, input).unwrap();
    let explicit_stream = explicit.tokenize("json", None, input).unwrap();
    assert_eq!(
        cached_stream.canonical_json(),
        explicit_stream.canonical_json()
    );
    assert_eq!(cached_stream.tokens.len(), explicit_stream.tokens.len());
}

#[test]
fn cache_resolves_and_executes_optional_compiled_plan() {
    let mut fx = build_cache_fixture();
    let legacy = Cache::open(fx.temp.path()).unwrap();
    assert!(legacy
        .resolve_language("json", None)
        .unwrap()
        .compiled
        .is_none());

    let _plan_path = install_cache_compiled_plan(&mut fx, compiled_json_plan_bytes().as_bytes());
    let cache = Cache::open(fx.temp.path()).unwrap();
    let resolved = cache.resolve_language("json", None).unwrap();
    let compiled_path = resolved.compiled.clone().expect("compiled path resolved");
    assert!(compiled_path.is_file());
    assert_eq!(
        std::fs::read_to_string(&compiled_path).unwrap(),
        compiled_json_plan_bytes()
    );
    cache.verify_all().unwrap();

    let (grammar, semantics) = resolved.language_paths().unwrap();
    let mut lexicon = Lexicon::new();
    lexicon.load_language("json", grammar, semantics).unwrap();
    lexicon.load_compiled_plan(&compiled_path).unwrap();
    let input = "{\"a\": 1, \"b\": [true, null, \"x\"]}";
    let compiled = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Compiled)
        .expect("registered compiled plan must execute");
    let interpreter = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Interpreter)
        .unwrap();
    let auto = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Auto)
        .unwrap();
    assert_eq!(compiled.canonical_json(), interpreter.canonical_json());
    assert_eq!(auto.canonical_json(), interpreter.canonical_json());
}

#[test]
fn cache_rejects_malformed_or_mismatched_compiled_plan_role() {
    let mut fx = build_cache_fixture();
    install_cache_compiled_plan(&mut fx, compiled_json_plan_bytes().as_bytes());
    let compiled_rel = fx.index["artifacts"][0]["files"]["compiled"]["path"]
        .as_str()
        .unwrap()
        .to_string();
    fx.temp.write(&compiled_rel, b"tampered plan bytes");
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::BlobChecksumMismatch { .. }),
        "unexpected error: {error}"
    );

    let mut fx = build_cache_fixture();
    let mut value: Value = serde_json::from_str(compiled_json_plan_bytes()).unwrap();
    value["codegen_version"] = json!("tampered");
    let tampered = serde_json::to_string(&value).unwrap();
    install_cache_compiled_plan(&mut fx, tampered.as_bytes());
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::InvalidManifest { ref kind, .. } if kind == "semalume.compiled-plan"),
        "unexpected error: {error}"
    );
    assert!(error.to_string().contains("checksum mismatch"), "{error}");

    let mut fx = build_cache_fixture();
    let mut value: Value = serde_json::from_str(compiled_json_plan_bytes()).unwrap();
    value["sources"][0]["source_hash"] =
        json!("sha256:0000000000000000000000000000000000000000000000000000000000000000");
    value["checksum"] = Value::String(canonical::checksum(&value, &["checksum"]));
    let mismatched = serde_json::to_string(&value).unwrap();
    install_cache_compiled_plan(&mut fx, mismatched.as_bytes());
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::InvalidManifest { ref kind, .. } if kind == "semalume.compiled-plan"),
        "unexpected error: {error}"
    );
    assert!(error.to_string().contains("source_hash"), "{error}");

    let mut fx = build_cache_fixture();
    install_cache_compiled_plan(&mut fx, compiled_json_plan_bytes().as_bytes());
    fx.index["artifacts"][0]["files"]["compiled"]
        .as_object_mut()
        .unwrap()
        .remove("sha256");
    fx.temp.write_text(
        "index.json",
        &serde_json::to_string_pretty(&fx.index).unwrap(),
    );
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::InvalidManifest { .. }),
        "unexpected error: {error}"
    );
    assert!(error.to_string().contains("sha256"), "{error}");
}

#[test]
fn cache_rejects_blob_byte_checksum_mismatch() {
    let fx = build_cache_fixture();
    let cache = Cache::open(fx.temp.path()).unwrap();
    // Corrupt the object blob without updating the index digest.
    fx.temp.write(&fx.semantics_object_path, b"tampered bytes");
    let error = cache.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::BlobChecksumMismatch { .. }),
        "unexpected error: {error}"
    );
    let message = error.to_string();
    assert!(message.contains("blob checksum mismatch"), "{message}");
    assert!(message.contains("expected sha256:"), "{message}");
}

#[test]
fn cache_rejects_canonical_checksum_mismatch() {
    let fx = build_cache_fixture();
    // Tamper with the semantics artifact contents while making the byte-sha
    // index entry match the tampered bytes (so only canonical verification
    // can catch it).
    let semantics_path = fx.temp.path().join("languages/json/json.smls.json");
    let mut value: Value =
        serde_json::from_str(&std::fs::read_to_string(&semantics_path).unwrap()).unwrap();
    value["checksum"] = Value::String(
        "sha256:0000000000000000000000000000000000000000000000000000000000000000".to_string(),
    );
    let tampered = serde_json::to_string(&value).unwrap();
    fx.temp
        .write_text("languages/json/json.smls.json", &tampered);
    let tampered_sha = sha256_prefixed(tampered.as_bytes());
    let mut index = fx.index.clone();
    index["artifacts"][0]["files"]["semantics"] = json!({
        "path": "languages/json/json.smls.json",
        "sha256": tampered_sha
    });
    fx.temp
        .write_text("index.json", &serde_json::to_string_pretty(&index).unwrap());
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::ChecksumMismatch { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn cache_rejects_object_path_hex_mismatch() {
    let fx = build_cache_fixture();
    // Point the semantics role at the grammar object blob under the semantics
    // digest path: the byte digest no longer matches the content-addressed
    // path hex, even if the declared sha256 is updated.
    let grammar_rel = fx.index["artifacts"][0]["files"]["grammar"]["path"]
        .as_str()
        .unwrap()
        .to_string();
    let mut index = fx.index.clone();
    index["artifacts"][0]["files"]["semantics"]["path"] = Value::String(grammar_rel);
    fx.temp
        .write_text("index.json", &serde_json::to_string_pretty(&index).unwrap());
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::BlobChecksumMismatch { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn cache_missing_artifact_error_is_actionable() {
    let fx = build_cache_fixture();
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache.resolve_language("express", None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "language `express` is not installed; run `semalume data install express`"
    );
    let pinned = cache.resolve_language("json", Some("9.9.9")).unwrap_err();
    assert_eq!(
        pinned.to_string(),
        "language `json` version 9.9.9 is not installed; run `semalume data install json`"
    );
}

// ---------------------------------------------------------------------------
// Bundle resolution tests
// ---------------------------------------------------------------------------

#[test]
fn bundle_loads_resolves_and_matches_explicit_paths() {
    let fx = build_bundle_fixture();
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    assert_eq!(bundle.bundle_version(), "1.0.0");
    assert_eq!(bundle.vocabulary_version(), fx.vocab_version);
    assert!(bundle.vocabulary_path().unwrap().is_file());

    // Loading by root directory also works.
    let by_dir = Bundle::load(fx.temp.path()).unwrap();
    assert_eq!(by_dir.entries().len(), 3);

    let resolved = bundle.resolve_language("json", None).unwrap();
    assert_eq!(resolved.version, fx.lang.version);
    assert_eq!(resolved.checksum, fx.lang.semantics_checksum);
    assert_eq!(
        resolved.grammar_checksum.as_deref(),
        Some(fx.lang.grammar_checksum.as_str())
    );
    let (grammar, semantics) = resolved.language_paths().unwrap();
    let mut from_bundle = Lexicon::new();
    from_bundle
        .load_language("json", grammar, semantics)
        .unwrap();

    let dir = artifacts_dir().join("languages").join("json");
    let mut explicit = Lexicon::new();
    explicit
        .load_language(
            "json",
            &dir.join("json.parg.json"),
            &dir.join("json.smls.json"),
        )
        .unwrap();

    let input = "{\"k\": [1, 2, 3]}";
    assert_eq!(
        from_bundle
            .tokenize("json", None, input)
            .unwrap()
            .canonical_json(),
        explicit
            .tokenize("json", None, input)
            .unwrap()
            .canonical_json()
    );

    let theme = bundle.resolve_theme("github", None).unwrap();
    assert_eq!(theme.checksum, fx.theme_checksum);
    assert!(theme.theme_path().unwrap().is_file());

    let formatting = bundle.resolve("formatting", "json", None).unwrap();
    assert_eq!(formatting.checksum, fx.formatting_checksum);
    assert!(formatting.formatting_path().unwrap().is_file());
}

#[test]
fn bundle_resolves_and_executes_optional_compiled_plan() {
    let mut fx = build_bundle_fixture();
    let legacy = Bundle::load(&fx.manifest_path).unwrap();
    assert!(legacy
        .resolve_language("json", None)
        .unwrap()
        .compiled_plan_path()
        .is_none());

    let plan_path = add_compiled_plan_to_bundle(&mut fx, compiled_json_plan_bytes().as_bytes());
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    let resolved = bundle.resolve_language("json", None).unwrap();
    assert_eq!(resolved.compiled_plan_path(), Some(&plan_path));
    let (grammar, semantics) = resolved.language_paths().unwrap();
    let mut lexicon = Lexicon::new();
    lexicon.load_language("json", grammar, semantics).unwrap();
    lexicon.load_compiled_plan(&plan_path).unwrap();
    let input = "{\"k\": [1, 2, 3]}";
    let compiled = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Compiled)
        .expect("bundle compiled plan must execute");
    let interpreter = lexicon
        .tokenize_with_backend("json", None, input, TokenizeBackend::Interpreter)
        .unwrap();
    assert_eq!(compiled.canonical_json(), interpreter.canonical_json());

    let collection =
        CollectionManifest::from_json(&serde_json::to_string(&collection_value()).unwrap())
            .unwrap();
    let collection_paths = bundle.resolve_collection(&collection, None).unwrap();
    assert_eq!(
        collection_paths.languages["json"].compiled.as_deref(),
        Some(plan_path.as_path())
    );
}

#[test]
fn bundle_rejects_malformed_or_mismatched_compiled_plan_role() {
    let mut fx = build_bundle_fixture();
    let plan_path = add_compiled_plan_to_bundle(&mut fx, compiled_json_plan_bytes().as_bytes());
    fx.temp
        .write("languages/json/json.compiled.json", b"tampered");
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    let error = bundle.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::BlobChecksumMismatch { .. }),
        "unexpected error: {error}"
    );

    let mut fx = build_bundle_fixture();
    let mut value: Value = serde_json::from_str(compiled_json_plan_bytes()).unwrap();
    value["sources"][0]["grammar_checksum"] =
        json!("sha256:0000000000000000000000000000000000000000000000000000000000000000");
    value["checksum"] = Value::String(canonical::checksum(&value, &["checksum"]));
    let mismatched = serde_json::to_string(&value).unwrap();
    add_compiled_plan_to_bundle(&mut fx, mismatched.as_bytes());
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    let error = bundle.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::InvalidManifest { ref kind, .. } if kind == "semalume.compiled-plan"),
        "unexpected error: {error}"
    );
    assert!(error.to_string().contains("grammar_checksum"), "{error}");

    let mut fx = build_bundle_fixture();
    add_compiled_plan_to_bundle(&mut fx, compiled_json_plan_bytes().as_bytes());
    let mut manifest = fx.manifest_value.clone();
    manifest["entries"][1]["file_sha256"]
        .as_object_mut()
        .unwrap()
        .remove("compiled");
    let manifest_path = write_bundle_manifest(&fx.temp, &manifest);
    let bundle = Bundle::load(&manifest_path).unwrap();
    let error = bundle.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::InvalidManifest { .. }),
        "unexpected error: {error}"
    );
    assert!(
        error.to_string().contains("file_sha256.compiled"),
        "{error}"
    );
    assert!(plan_path.exists());
}

#[test]
fn bundle_missing_language_error_is_actionable() {
    let fx = build_bundle_fixture();
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    let error = bundle.resolve_language("express", None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "language `express` is not installed; run `semalume data install express`"
    );
}

#[test]
fn bundle_rejects_runtime_compat_mismatch_with_both_versions() {
    let runtime = semalume::VERSION;
    let fx = build_bundle_fixture();
    let mut manifest = fx.manifest_value.clone();
    manifest["runtime_compat"] = json!({"min": "0.2.0", "max": "1.0.0"});
    let path = write_bundle_manifest(&fx.temp, &manifest);
    let error = Bundle::load(&path).unwrap_err();
    assert!(
        matches!(error, SemalumeError::RuntimeIncompatible { .. }),
        "unexpected error: {error}"
    );
    let message = error.to_string();
    assert!(message.contains(runtime), "{message}");
    assert!(message.contains("0.2.0"), "{message}");

    // max is exclusive: a runtime equal to max is rejected.
    let mut manifest = fx.manifest_value.clone();
    manifest["runtime_compat"] = json!({"min": "0.1.0", "max": runtime});
    let path = write_bundle_manifest(&fx.temp, &manifest);
    let error = Bundle::load(&path).unwrap_err();
    assert!(matches!(error, SemalumeError::RuntimeIncompatible { .. }));
    assert!(error.to_string().contains(runtime), "{error}");

    // Boundary min inclusive is accepted.
    let mut manifest = fx.manifest_value.clone();
    manifest["runtime_compat"] = json!({"min": runtime, "max": "1.0.0"});
    let path = write_bundle_manifest(&fx.temp, &manifest);
    assert!(Bundle::load(&path).is_ok());
}

#[test]
fn bundle_rejects_schema_major_mismatch_with_diagnostic() {
    let fx = build_bundle_fixture();
    let mut manifest = fx.manifest_value.clone();
    manifest["schema_version"] = json!("2.0.0");
    let path = write_bundle_manifest(&fx.temp, &manifest);
    let error = Bundle::load(&path).unwrap_err();
    assert!(
        matches!(error, SemalumeError::UnsupportedManifestSchema { .. }),
        "unexpected error: {error}"
    );
    let message = error.to_string();
    assert!(message.contains("semalume.bundle"), "{message}");
    assert!(message.contains("2.0.0"), "{message}");
    assert!(message.contains("1.x"), "{message}");

    // Entry schema major mismatch.
    let mut manifest = fx.manifest_value.clone();
    manifest["entries"][1]["schema_version"] = json!("2.0.0");
    let path = write_bundle_manifest(&fx.temp, &manifest);
    let error = Bundle::load(&path).unwrap_err();
    assert!(matches!(
        error,
        SemalumeError::UnsupportedManifestSchema { .. }
    ));
    let message = error.to_string();
    assert!(message.contains("2.0.0"), "{message}");
    assert!(message.contains("1.x"), "{message}");
}

#[test]
fn bundle_rejects_vocabulary_version_mismatch_with_both_versions() {
    let fx = build_bundle_fixture();
    let mut manifest = fx.manifest_value.clone();
    manifest["vocabulary_version"] = json!("2.0.0");
    let path = write_bundle_manifest(&fx.temp, &manifest);
    let error = Bundle::load(&path).unwrap_err();
    assert!(
        matches!(error, SemalumeError::VocabularyVersionMismatch { .. }),
        "unexpected error: {error}"
    );
    let message = error.to_string();
    assert!(message.contains("2.0.0"), "{message}");
    assert!(message.contains("1.0.0"), "{message}");
}

#[test]
fn bundle_rejects_manifest_checksum_mismatch() {
    let fx = build_bundle_fixture();
    let mut manifest = fx.manifest_value.clone();
    manifest["checksum"] =
        json!("sha256:0000000000000000000000000000000000000000000000000000000000000000");
    fx.temp.write_text(
        "semalume.bundle.json",
        &serde_json::to_string_pretty(&manifest).unwrap(),
    );
    let error = Bundle::load(&fx.manifest_path).unwrap_err();
    assert!(
        matches!(error, SemalumeError::ChecksumMismatch { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn bundle_rejects_blob_checksum_mismatch() {
    let fx = build_bundle_fixture();
    fx.temp
        .write_text("languages/json/json.parg.json", "tampered");
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    let error = bundle.resolve_language("json", None).unwrap_err();
    assert!(
        matches!(error, SemalumeError::BlobChecksumMismatch { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn bundle_rejects_missing_embedded_closure() {
    let fx = build_bundle_fixture();
    let mut manifest = fx.manifest_value.clone();
    manifest["entries"][1]["embedded"] = json!(["inner"]);
    let path = write_bundle_manifest(&fx.temp, &manifest);
    let error = Bundle::load(&path).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("inner"), "{message}");
    assert!(message.contains("not present in the bundle"), "{message}");
}

// ---------------------------------------------------------------------------
// Collection / lockfile resolution tests
// ---------------------------------------------------------------------------

#[test]
fn collection_and_lock_resolve_against_bundle() {
    let fx = build_bundle_fixture();
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    let collection =
        CollectionManifest::from_json(&serde_json::to_string(&collection_value()).unwrap())
            .unwrap();
    let locked = lock_value(
        &fx.lang,
        &fx.theme_version,
        &fx.theme_checksum,
        &fx.formatting_checksum,
    );
    let lock = Lockfile::from_json(&serde_json::to_string(&locked).unwrap()).unwrap();

    let resolved = bundle.resolve_collection(&collection, Some(&lock)).unwrap();
    assert_eq!(resolved.collection_id, "test-collection");
    assert_eq!(resolved.entries.len(), 3);
    assert_eq!(
        resolved
            .entries
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.id.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("formatting", "json"),
            ("language", "json"),
            ("theme", "github")
        ]
    );
    let json_paths = resolved.languages.get("json").unwrap();
    assert!(json_paths.grammar.is_file());
    assert!(json_paths.semantics.is_file());
    assert!(resolved.themes.get("github").unwrap().is_file());
    assert!(resolved.formatting.get("json").unwrap().is_file());

    // Resolution without a lockfile also works.
    let without_lock = bundle.resolve_collection(&collection, None).unwrap();
    assert_eq!(without_lock.languages.len(), 1);
}

#[test]
fn collection_resolution_cached_paths_work_in_lexicon() {
    let fx = build_cache_fixture();
    let cache = Cache::open(fx.temp.path()).unwrap();
    let collection =
        CollectionManifest::from_json(&serde_json::to_string(&collection_value()).unwrap())
            .unwrap();
    let locked = lock_value(
        &fx.lang,
        &fx.theme_version,
        &fx.theme_checksum,
        &fx.formatting_checksum,
    );
    let lock = Lockfile::from_json(&serde_json::to_string(&locked).unwrap()).unwrap();
    let resolved = cache.resolve_collection(&collection, Some(&lock)).unwrap();
    let paths = resolved.languages.get("json").unwrap();
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language("json", &paths.grammar, &paths.semantics)
        .unwrap();
    let stream = lexicon.tokenize("json", None, "{\"a\": 1}").unwrap();
    assert_eq!(stream.language, "json");
    assert!(!stream.tokens.is_empty());
}

#[test]
fn lockfile_pin_mismatches_are_deterministic_errors() {
    let fx = build_bundle_fixture();
    let bundle = Bundle::load(&fx.manifest_path).unwrap();
    let collection =
        CollectionManifest::from_json(&serde_json::to_string(&collection_value()).unwrap())
            .unwrap();
    let base = lock_value(
        &fx.lang,
        &fx.theme_version,
        &fx.theme_checksum,
        &fx.formatting_checksum,
    );

    let check_error = |lock_value: Value| -> String {
        let lock = Lockfile::from_json(&serde_json::to_string(&lock_value).unwrap()).unwrap();
        let error = bundle
            .resolve_collection(&collection, Some(&lock))
            .unwrap_err();
        assert!(
            matches!(error, SemalumeError::LockMismatch { .. }),
            "unexpected error: {error}"
        );
        error.to_string()
    };

    // Version pin mismatch.
    let mut tampered = base.clone();
    tampered["entries"][1]["version"] = json!("2.0.0");
    let message = check_error(tampered);
    assert!(message.contains("version mismatch"), "{message}");
    assert!(message.contains("json"), "{message}");

    // Checksum pin mismatch.
    let mut tampered = base.clone();
    tampered["entries"][1]["checksum"] = json!("sha256:deadbeef");
    let message = check_error(tampered);
    assert!(message.contains("checksum mismatch"), "{message}");

    // Missing lock entry.
    let mut tampered = base.clone();
    tampered["entries"].as_array_mut().unwrap().remove(1);
    let message = check_error(tampered);
    assert!(
        message.contains("lockfile is missing language `json`"),
        "{message}"
    );

    // Extra lock entry.
    let mut tampered = base.clone();
    tampered["entries"].as_array_mut().unwrap().push(json!({
        "kind": "language",
        "id": "extra",
        "version": "1.0.0",
        "checksum": "sha256:00",
        "grammar_checksum": "sha256:00",
        "source_hash": "sha256:00",
        "embedded": []
    }));
    let message = check_error(tampered);
    assert!(message.contains("does not require"), "{message}");
    assert!(message.contains("extra"), "{message}");

    // Collection identity mismatch.
    let mut tampered = base.clone();
    tampered["collection"]["version"] = json!("9.9.9");
    let message = check_error(tampered);
    assert!(message.contains("lockfile is for collection"), "{message}");
    assert!(message.contains("9.9.9"), "{message}");

    // Deterministic: same tampered input yields the same message twice.
    let mut tampered = base.clone();
    tampered["entries"][1]["grammar_checksum"] = json!("sha256:deadbeef");
    let first = check_error(tampered.clone());
    let second = check_error(tampered);
    assert_eq!(first, second);
    assert!(first.contains("grammar_checksum mismatch"), "{first}");
}

#[test]
fn collection_constraint_and_embedded_closure_selection() {
    let candidates = vec![
        CandidateRef {
            kind: "language".to_string(),
            id: "outer".to_string(),
            version: "1.0.0".to_string(),
            checksum: "sha256:outer".to_string(),
            grammar_checksum: Some("sha256:outer-g".to_string()),
            source_hash: Some("sha256:outer-s".to_string()),
            embedded: vec!["inner".to_string()],
        },
        CandidateRef {
            kind: "language".to_string(),
            id: "inner".to_string(),
            version: "1.0.0".to_string(),
            checksum: "sha256:inner".to_string(),
            grammar_checksum: Some("sha256:inner-g".to_string()),
            source_hash: Some("sha256:inner-s".to_string()),
            embedded: Vec::new(),
        },
        CandidateRef {
            kind: "language".to_string(),
            id: "outer".to_string(),
            version: "2.0.0".to_string(),
            checksum: "sha256:outer2".to_string(),
            grammar_checksum: Some("sha256:outer2-g".to_string()),
            source_hash: Some("sha256:outer2-s".to_string()),
            embedded: Vec::new(),
        },
    ];
    let collection = CollectionManifest::from_json(
        r#"{
            "kind": "semalume.collection",
            "schema_version": "1.0.0",
            "id": "embed-test",
            "version": "1.0.0",
            "languages": [{"id": "outer", "version": "^1.0.0"}],
            "include_embedded": true
        }"#,
    )
    .unwrap();
    let resolution = resolve_collection_candidates(&collection, &candidates).unwrap();
    assert_eq!(resolution.language_ids(), vec!["inner", "outer"]);
    let outer = resolution.entry("language", "outer").unwrap();
    assert_eq!(outer.version, "1.0.0");

    let mut collection_no_embedded = collection.clone();
    collection_no_embedded.include_embedded = false;
    let resolution = resolve_collection_candidates(&collection_no_embedded, &candidates).unwrap();
    assert_eq!(resolution.language_ids(), vec!["outer"]);

    // Missing requirement is actionable.
    let missing = CollectionManifest::from_json(
        r#"{
            "kind": "semalume.collection",
            "schema_version": "1.0.0",
            "id": "missing-test",
            "version": "1.0.0",
            "languages": [{"id": "absent", "version": ">=3.0.0"}]
        }"#,
    )
    .unwrap();
    let error = resolve_collection_candidates(&missing, &candidates).unwrap_err();
    assert_eq!(
        error.to_string(),
        "language `absent` version >=3.0.0 is not installed; run `semalume data install absent`"
    );
}

#[test]
fn collection_manifest_validates_schema_and_requirements() {
    let bad_kind = CollectionManifest::from_json(
        r#"{"kind": "semalume.bundle", "schema_version": "1.0.0", "id": "x", "version": "1.0.0", "languages": [{"id": "json"}]}"#,
    )
    .unwrap_err();
    assert!(matches!(bad_kind, SemalumeError::ArtifactKind { .. }));

    let bad_schema = CollectionManifest::from_json(
        r#"{"kind": "semalume.collection", "schema_version": "2.0.0", "id": "x", "version": "1.0.0", "languages": [{"id": "json"}]}"#,
    )
    .unwrap_err();
    assert!(matches!(
        bad_schema,
        SemalumeError::UnsupportedManifestSchema { .. }
    ));

    let empty = CollectionManifest::from_json(
        r#"{"kind": "semalume.collection", "schema_version": "1.0.0", "id": "x", "version": "1.0.0"}"#,
    )
    .unwrap_err();
    assert!(
        empty.to_string().contains("at least one of languages"),
        "{empty}"
    );

    let bad_constraint = CollectionManifest::from_json(
        r#"{"kind": "semalume.collection", "schema_version": "1.0.0", "id": "x", "version": "1.0.0", "languages": [{"id": "json", "version": "~oops"}]}"#,
    )
    .unwrap_err();
    assert!(matches!(
        bad_constraint,
        SemalumeError::VersionConstraint { .. }
    ));
}

// ---------------------------------------------------------------------------
// Semver constraint evaluation (contract §4)
// ---------------------------------------------------------------------------

#[test]
fn version_constraint_operators() {
    let wildcard = VersionConstraint::parse("*").unwrap();
    assert!(wildcard.is_wildcard());
    assert!(wildcard.matches_str("0.0.1"));
    assert!(wildcard.matches_str("9.9.9"));

    let exact = VersionConstraint::parse("1.2.3").unwrap();
    assert!(exact.matches_str("1.2.3"));
    assert!(!exact.matches_str("1.2.4"));

    let eq = VersionConstraint::parse("=1.2.3").unwrap();
    assert!(eq.matches_str("1.2.3"));
    assert!(!eq.matches_str("1.2.2"));

    let ge_lt = VersionConstraint::parse(">=1.0.0, <2.0.0").unwrap();
    assert!(ge_lt.matches_str("1.0.0"));
    assert!(ge_lt.matches_str("1.9.9"));
    assert!(!ge_lt.matches_str("2.0.0"));
    assert!(!ge_lt.matches_str("0.9.9"));

    let gt = VersionConstraint::parse(">1.0.0").unwrap();
    assert!(!gt.matches_str("1.0.0"));
    assert!(gt.matches_str("1.0.1"));

    let le = VersionConstraint::parse("<=1.0.0").unwrap();
    assert!(le.matches_str("1.0.0"));
    assert!(!le.matches_str("1.0.1"));

    let lt = VersionConstraint::parse("<1.0.0").unwrap();
    assert!(!lt.matches_str("1.0.0"));
    assert!(lt.matches_str("0.9.9"));

    let ne = VersionConstraint::parse("!=1.0.0, >=1.0.0").unwrap();
    assert!(!ne.matches_str("1.0.0"));
    assert!(ne.matches_str("1.0.1"));

    let caret = VersionConstraint::parse("^1.2.3").unwrap();
    assert!(caret.matches_str("1.2.3"));
    assert!(caret.matches_str("1.9.9"));
    assert!(!caret.matches_str("1.2.2"));
    assert!(!caret.matches_str("2.0.0"));

    let tilde = VersionConstraint::parse("~1.2.3").unwrap();
    assert!(tilde.matches_str("1.2.3"));
    assert!(tilde.matches_str("1.2.9"));
    assert!(!tilde.matches_str("1.2.2"));
    assert!(!tilde.matches_str("1.3.0"));

    assert!(VersionConstraint::parse("").is_ok());
    assert!(VersionConstraint::parse(">=1.0.0,").is_err());
    assert!(VersionConstraint::parse(">=abc").is_err());
    assert!(VersionConstraint::parse("1.2").is_err());
}

// ---------------------------------------------------------------------------
// CLI tests (--bundle / --cache resolution, backward compatibility)
// ---------------------------------------------------------------------------

fn run_cli(args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
        .args(args)
        .output()
        .expect("run semalume-rs")
}

#[test]
fn cli_tokenize_from_bundle_and_cache_matches_explicit_paths() {
    let fx = build_bundle_fixture();
    let input_path = fx
        .temp
        .write_text("input.json", "{\"a\": 1, \"b\": [2, 3]}");
    let dir = artifacts_dir().join("languages").join("json");
    let grammar_flag = dir.join("json.parg.json");
    let classification_flag = dir.join("json.smls.json");

    let explicit = run_cli(&[
        "tokenize",
        "--grammar",
        grammar_flag.to_str().unwrap(),
        "--classification",
        classification_flag.to_str().unwrap(),
        "--input",
        input_path.to_str().unwrap(),
    ]);
    assert!(
        explicit.status.success(),
        "explicit failed: {}",
        String::from_utf8_lossy(&explicit.stderr)
    );

    let via_bundle = run_cli(&[
        "tokenize",
        "--bundle",
        fx.manifest_path.to_str().unwrap(),
        "--language",
        "json",
        "--input",
        input_path.to_str().unwrap(),
    ]);
    assert!(
        via_bundle.status.success(),
        "bundle failed: {}",
        String::from_utf8_lossy(&via_bundle.stderr)
    );
    assert_eq!(via_bundle.stdout, explicit.stdout);

    // Missing language: actionable message on stderr, non-zero exit.
    let missing = run_cli(&[
        "tokenize",
        "--bundle",
        fx.manifest_path.to_str().unwrap(),
        "--language",
        "express",
        "--input",
        input_path.to_str().unwrap(),
    ]);
    assert!(!missing.status.success());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("language `express` is not installed; run `semalume data install express`"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn cli_tokenize_from_cache_matches_bundle() {
    let cache_fx = build_cache_fixture();
    let input_path = cache_fx.temp.write_text("input.json", "{\"x\": [1, 2]}");
    let via_cache = run_cli(&[
        "tokenize",
        "--cache",
        cache_fx.temp.path().to_str().unwrap(),
        "--language",
        "json",
        "--input",
        input_path.to_str().unwrap(),
    ]);
    assert!(
        via_cache.status.success(),
        "cache failed: {}",
        String::from_utf8_lossy(&via_cache.stderr)
    );
    let dir = artifacts_dir().join("languages").join("json");
    let explicit = run_cli(&[
        "tokenize",
        "--grammar",
        dir.join("json.parg.json").to_str().unwrap(),
        "--classification",
        dir.join("json.smls.json").to_str().unwrap(),
        "--input",
        input_path.to_str().unwrap(),
    ]);
    assert!(explicit.status.success());
    assert_eq!(via_cache.stdout, explicit.stdout);
}

#[test]
fn cache_rejects_paths_escaping_its_root() {
    let outside = TempRoot::new("cache-outside");
    let outside_file = outside.write("escaped.json", b"{}");
    let outside_abs = outside_file.to_string_lossy().to_string();

    for candidate in [
        "../escaped.json",
        "languages/../../escaped.json",
        outside_abs.as_str(),
    ] {
        let mut fx = build_cache_fixture();
        fx.index["artifacts"][0]["files"]["package"]["path"] = json!(candidate);
        fx.temp.write_text(
            "index.json",
            &serde_json::to_string_pretty(&fx.index).unwrap(),
        );
        let cache = Cache::open(fx.temp.path()).unwrap();
        let error = cache
            .resolve_language("json", None)
            .expect_err("escaping artifact path must be rejected");
        assert!(
            error
                .to_string()
                .contains("escapes the semalume.cache-index root"),
            "unexpected error for `{candidate}`: {error}"
        );
    }

    // The materialized-view fallback derived from `path` is checked too.
    let mut fx = build_cache_fixture();
    fx.index["artifacts"][0]["files"] = json!({});
    fx.index["artifacts"][0]["path"] = json!("../escaped");
    fx.temp.write_text(
        "index.json",
        &serde_json::to_string_pretty(&fx.index).unwrap(),
    );
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache
        .resolve_language("json", None)
        .expect_err("escaping fallback path must be rejected");
    assert!(
        error
            .to_string()
            .contains("escapes the semalume.cache-index root"),
        "{error}"
    );

    // The resolved artifact directory is checked even when every blob is
    // inside the cache root.
    let mut fx = build_cache_fixture();
    fx.index["artifacts"][0]["path"] = json!("../escaped");
    fx.temp.write_text(
        "index.json",
        &serde_json::to_string_pretty(&fx.index).unwrap(),
    );
    let cache = Cache::open(fx.temp.path()).unwrap();
    let error = cache
        .resolve_language("json", None)
        .expect_err("escaping artifact directory must be rejected");
    assert!(
        error
            .to_string()
            .contains("escapes the semalume.cache-index root"),
        "{error}"
    );
}

#[test]
fn bundle_rejects_paths_escaping_its_root() {
    let outside = TempRoot::new("bundle-outside");
    let outside_file = outside.write("escaped.json", b"{}");
    let outside_abs = outside_file.to_string_lossy().to_string();

    for candidate in [outside_abs.as_str(), "../escaped/formatting.json"] {
        let mut fx = build_bundle_fixture();
        let mut manifest = fx.manifest_value.clone();
        manifest["entries"][0]["files"]["formatting"] = json!(candidate);
        fx.manifest_path = write_bundle_manifest(&fx.temp, &manifest);
        let bundle = Bundle::load(&fx.manifest_path).unwrap();
        let error = bundle
            .resolve_formatting("json", Some("1.0.0"))
            .expect_err("escaping bundle file path must be rejected");
        assert!(
            error
                .to_string()
                .contains("escapes the semalume.bundle root"),
            "unexpected error for `{candidate}`: {error}"
        );
    }

    let mut fx = build_bundle_fixture();
    let mut manifest = fx.manifest_value.clone();
    manifest["vocabulary"]["path"] = json!("../vocabulary.json");
    fx.manifest_path = write_bundle_manifest(&fx.temp, &manifest);
    let error =
        Bundle::load(&fx.manifest_path).expect_err("escaping vocabulary path must be rejected");
    assert!(
        error
            .to_string()
            .contains("escapes the semalume.bundle root"),
        "{error}"
    );
}
