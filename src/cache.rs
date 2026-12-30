//! Shared Semalume data cache (contract §7): index parsing, artifact
//! resolution by kind+id(+version), byte-level blob sha256 verification, and
//! canonical artifact checksum verification.
//!
//! Everything here is local and read-only — the cache resolver never touches
//! the network and never mutates the cache directory. Root resolution order:
//! `$SEMALUME_CACHE` → `$XDG_CACHE_HOME/semalume` → `~/.cache/semalume`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::artifact::{verify_pairing, ClassificationArtifact, LoadedGrammar, ThemeArtifact};
use crate::bundle::{check_schema_major, install_command, missing_artifact, CandidateRef, Version};
use crate::canonical;
use crate::error::{Result, SemalumeError};
use crate::path::contained_join;
use crate::vocabulary::Vocabulary;

/// `sha256:<64 lowercase hex>` over exact bytes.
pub fn sha256_prefixed(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(7 + digest.len() * 2);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[derive(Debug, Clone, Deserialize)]
pub struct CacheVocabulary {
    pub version: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CacheFileRef {
    pub path: String,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CacheIndexEntry {
    pub kind: String,
    pub id: String,
    pub version: String,
    pub checksum: String,
    #[serde(default)]
    pub grammar_checksum: Option<String>,
    #[serde(default)]
    pub source_hash: Option<String>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub files: BTreeMap<String, CacheFileRef>,
    #[serde(default)]
    pub embedded: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CacheIndex {
    pub kind: String,
    pub schema_version: String,
    #[serde(default)]
    pub vocabulary: Option<CacheVocabulary>,
    #[serde(default)]
    pub artifacts: Vec<CacheIndexEntry>,
}

/// A cache artifact resolved to verified local paths.
#[derive(Debug, Clone)]
pub struct ResolvedArtifact {
    pub kind: String,
    pub id: String,
    pub version: String,
    pub checksum: String,
    pub grammar_checksum: Option<String>,
    pub source_hash: Option<String>,
    pub embedded: Vec<String>,
    pub path: PathBuf,
    pub package: Option<PathBuf>,
    pub grammar: Option<PathBuf>,
    pub semantics: Option<PathBuf>,
    pub compiled: Option<PathBuf>,
    pub theme: Option<PathBuf>,
    pub formatting: Option<PathBuf>,
}

impl ResolvedArtifact {
    /// Returns `(grammar_path, classification_path)` for a language.
    pub fn language_paths(&self) -> Result<(&Path, &Path)> {
        let grammar = self
            .grammar
            .as_deref()
            .ok_or_else(|| SemalumeError::InvalidManifest {
                kind: "semalume.cache-index".to_string(),
                detail: format!("language `{}` has no grammar file", self.id),
            })?;
        let semantics =
            self.semantics
                .as_deref()
                .ok_or_else(|| SemalumeError::InvalidManifest {
                    kind: "semalume.cache-index".to_string(),
                    detail: format!("language `{}` has no semantics file", self.id),
                })?;
        Ok((grammar, semantics))
    }
}

#[derive(Debug)]
pub struct Cache {
    root: PathBuf,
    index: CacheIndex,
}

impl Cache {
    /// Resolves the default shared cache root from the environment:
    /// `$SEMALUME_CACHE` → `$XDG_CACHE_HOME/semalume` → `~/.cache/semalume`.
    pub fn default_root() -> Option<PathBuf> {
        if let Ok(value) = std::env::var("SEMALUME_CACHE") {
            if !value.trim().is_empty() {
                return Some(PathBuf::from(value));
            }
        }
        if let Ok(value) = std::env::var("XDG_CACHE_HOME") {
            if !value.trim().is_empty() {
                return Some(PathBuf::from(value).join("semalume"));
            }
        }
        std::env::var("HOME")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|home| PathBuf::from(home).join(".cache").join("semalume"))
    }

    /// Opens the cache at an explicit root (reads `<root>/index.json`).
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let index_path = root.join("index.json");
        let text = std::fs::read_to_string(&index_path).map_err(|error| {
            SemalumeError::Io(format!(
                "cannot read cache index {}: {error}",
                index_path.display()
            ))
        })?;
        Self::from_index_text(&root, &text)
    }

    /// Opens the cache at the discovered default root.
    pub fn discover() -> Result<Self> {
        let root = Self::default_root().ok_or_else(|| {
            SemalumeError::Io(
                "cannot determine semalume cache root (set SEMALUME_CACHE, XDG_CACHE_HOME, or HOME)"
                    .to_string(),
            )
        })?;
        Self::open(root)
    }

    pub fn from_index_text(root: &Path, text: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        let kind = value
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField {
                field: "kind".to_string(),
            })?;
        if kind != "semalume.cache-index" {
            return Err(SemalumeError::ArtifactKind {
                expected: "semalume.cache-index".to_string(),
                actual: kind.to_string(),
            });
        }
        let schema = value
            .get("schema_version")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField {
                field: "schema_version".to_string(),
            })?;
        check_schema_major("semalume.cache-index", schema)?;
        let index: CacheIndex =
            serde_json::from_value(value).map_err(|error| SemalumeError::InvalidManifest {
                kind: "semalume.cache-index".to_string(),
                detail: error.to_string(),
            })?;
        Ok(Self {
            root: root.to_path_buf(),
            index,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn index(&self) -> &CacheIndex {
        &self.index
    }

    pub fn entries(&self) -> &[CacheIndexEntry] {
        &self.index.artifacts
    }

    /// Recomputes every blob's byte sha256 and every artifact's canonical
    /// checksum for all artifacts in the index (contract §7 `verify`).
    pub fn verify_all(&self) -> Result<()> {
        let entries: Vec<(String, String, String)> = self
            .index
            .artifacts
            .iter()
            .map(|entry| (entry.kind.clone(), entry.id.clone(), entry.version.clone()))
            .collect();
        for (kind, id, version) in entries {
            self.resolve(&kind, &id, Some(&version))?;
        }
        self.vocabulary_path()?;
        Ok(())
    }

    /// Resolves `kind` + `id` (optionally an exact `version`) to verified
    /// local paths. Verifies blob byte sha256 against the index and the
    /// artifact's canonical checksum.
    pub fn resolve(&self, kind: &str, id: &str, version: Option<&str>) -> Result<ResolvedArtifact> {
        let entry = self.select_entry(kind, id, version)?;
        match kind {
            "language" => self.resolve_language_entry(entry),
            "theme" => self.resolve_theme_entry(entry),
            "formatting" => self.resolve_formatting_entry(entry),
            _ => Err(SemalumeError::InvalidManifest {
                kind: "semalume.cache-index".to_string(),
                detail: format!("unsupported artifact kind `{kind}`"),
            }),
        }
    }

    pub fn resolve_language(&self, id: &str, version: Option<&str>) -> Result<ResolvedArtifact> {
        self.resolve("language", id, version)
    }

    pub fn resolve_theme(&self, id: &str, version: Option<&str>) -> Result<ResolvedArtifact> {
        self.resolve("theme", id, version)
    }

    pub fn resolve_formatting(&self, id: &str, version: Option<&str>) -> Result<ResolvedArtifact> {
        self.resolve("formatting", id, version)
    }

    fn select_entry(
        &self,
        kind: &str,
        id: &str,
        version: Option<&str>,
    ) -> Result<&CacheIndexEntry> {
        let matching: Vec<&CacheIndexEntry> = self
            .index
            .artifacts
            .iter()
            .filter(|entry| entry.kind == kind && entry.id == id)
            .collect();
        if matching.is_empty() {
            return Err(missing_artifact(kind, id, version));
        }
        match version {
            Some(wanted) => matching
                .into_iter()
                .find(|entry| entry.version == wanted)
                .ok_or_else(|| missing_artifact(kind, id, Some(wanted))),
            None => {
                let mut best: Option<(&CacheIndexEntry, Version)> = None;
                for entry in matching {
                    let parsed = Version::parse(&entry.version).map_err(|detail| {
                        SemalumeError::InvalidManifest {
                            kind: "semalume.cache-index".to_string(),
                            detail: format!(
                                "entry {kind} `{id}` has invalid version `{}`: {detail}",
                                entry.version
                            ),
                        }
                    })?;
                    match best {
                        Some((_, current)) if current >= parsed => {}
                        _ => best = Some((entry, parsed)),
                    }
                }
                Ok(best.expect("matching is non-empty").0)
            }
        }
    }

    /// Verifies and resolves a file role from the index entry. When the index
    /// lists no explicit `files` map (or lacks the role), falls back to the
    /// materialized view path derived from `path`.
    fn resolve_blob(
        &self,
        entry: &CacheIndexEntry,
        role: &str,
        fallback_relative: Option<&str>,
    ) -> Result<(PathBuf, Vec<u8>)> {
        if let Some(file_ref) = entry.files.get(role) {
            let full = contained_join(&self.root, &file_ref.path, "semalume.cache-index")?;
            let bytes = std::fs::read(&full).map_err(|error| {
                SemalumeError::Io(format!(
                    "cannot read cache blob {} for {} `{}`: {error}",
                    full.display(),
                    entry.kind,
                    entry.id
                ))
            })?;
            let actual = sha256_prefixed(&bytes);
            if let Some(expected) = &file_ref.sha256 {
                if expected != &actual {
                    return Err(SemalumeError::BlobChecksumMismatch {
                        path: full.display().to_string(),
                        expected: expected.clone(),
                        actual,
                    });
                }
            }
            if let Some(hex) = object_path_hex(&file_ref.path) {
                let expected = format!("sha256:{hex}");
                if expected != actual {
                    return Err(SemalumeError::BlobChecksumMismatch {
                        path: full.display().to_string(),
                        expected,
                        actual,
                    });
                }
            }
            return Ok((full, bytes));
        }
        if let Some(relative) = fallback_relative {
            let full = contained_join(&self.root, relative, "semalume.cache-index")?;
            let bytes = std::fs::read(&full).map_err(|error| {
                SemalumeError::Io(format!(
                    "cannot read cache file {} for {} `{}`: {error}",
                    full.display(),
                    entry.kind,
                    entry.id
                ))
            })?;
            return Ok((full, bytes));
        }
        Err(SemalumeError::InvalidManifest {
            kind: "semalume.cache-index".to_string(),
            detail: format!(
                "{} `{}` (version {}) has no `{role}` file entry",
                entry.kind, entry.id, entry.version
            ),
        })
    }

    fn fallback_relative(&self, entry: &CacheIndexEntry, filename: &str) -> String {
        let dir = if entry.path.is_empty() {
            format!("languages/{}", entry.id)
        } else {
            entry.path.trim_end_matches('/').to_string()
        };
        format!("{dir}/{filename}")
    }

    fn resolve_language_entry(&self, entry: &CacheIndexEntry) -> Result<ResolvedArtifact> {
        let package_name = format!("{}.package.json", entry.id);
        let grammar_name = format!("{}.parg.json", entry.id);
        let semantics_name = format!("{}.smls.json", entry.id);

        let (package_path, package_bytes) = self.resolve_blob_with_fallback(
            entry,
            "package",
            &self.fallback_relative(entry, &package_name),
        )?;
        let (grammar_path, grammar_bytes) = self.resolve_blob_with_fallback(
            entry,
            "grammar",
            &self.fallback_relative(entry, &grammar_name),
        )?;
        let (semantics_path, semantics_bytes) = self.resolve_blob_with_fallback(
            entry,
            "semantics",
            &self.fallback_relative(entry, &semantics_name),
        )?;

        // Canonical semantics verification.
        let semantics_text = String::from_utf8(semantics_bytes)
            .map_err(|error| SemalumeError::Io(format!("{semantics_name}: {error}")))?;
        let classification = ClassificationArtifact::from_json(&semantics_text)?;
        if classification.language != entry.id {
            return Err(SemalumeError::InvalidManifest {
                kind: "semalume.cache-index".to_string(),
                detail: format!(
                    "language `{}` semantics declare language `{}`",
                    entry.id, classification.language
                ),
            });
        }
        if classification.checksum != entry.checksum {
            return Err(SemalumeError::ArtifactChecksumMismatch {
                kind: "language".to_string(),
                id: entry.id.clone(),
                expected: entry.checksum.clone(),
                actual: classification.checksum.clone(),
            });
        }
        if let Some(expected) = &entry.grammar_checksum {
            if &classification.grammar.checksum != expected {
                return Err(SemalumeError::ArtifactChecksumMismatch {
                    kind: "language".to_string(),
                    id: format!("{}/grammar", entry.id),
                    expected: expected.clone(),
                    actual: classification.grammar.checksum.clone(),
                });
            }
        }
        if let Some(expected) = &entry.source_hash {
            if &classification.grammar.source_hash != expected {
                return Err(SemalumeError::ArtifactChecksumMismatch {
                    kind: "language".to_string(),
                    id: format!("{}/source_hash", entry.id),
                    expected: expected.clone(),
                    actual: classification.grammar.source_hash.clone(),
                });
            }
        }

        // Canonical PARG verification (parsanol::PargArtifact verifies the
        // envelope checksum on load).
        let grammar_text = String::from_utf8(grammar_bytes)
            .map_err(|error| SemalumeError::Io(format!("{grammar_name}: {error}")))?;
        let grammar = LoadedGrammar::from_text(&grammar_text, grammar_path.clone())?;
        if let Some(expected) = &entry.grammar_checksum {
            if &grammar.checksum != expected {
                return Err(SemalumeError::ArtifactChecksumMismatch {
                    kind: "language".to_string(),
                    id: format!("{}/grammar", entry.id),
                    expected: expected.clone(),
                    actual: grammar.checksum.clone(),
                });
            }
        }
        if let Some(expected) = &entry.source_hash {
            if &grammar.source_hash != expected {
                return Err(SemalumeError::ArtifactChecksumMismatch {
                    kind: "language".to_string(),
                    id: format!("{}/source_hash", entry.id),
                    expected: expected.clone(),
                    actual: grammar.source_hash.clone(),
                });
            }
        }
        verify_pairing(&classification, &grammar)?;

        // Package manifest consistency checks (version is optional on legacy
        // packages built before language-package version metadata).
        if !package_bytes.is_empty() {
            if let Ok(package) = serde_json::from_slice::<serde_json::Value>(&package_bytes) {
                if let Some(id) = package.get("id").and_then(serde_json::Value::as_str) {
                    if id != entry.id {
                        return Err(SemalumeError::InvalidManifest {
                            kind: "semalume.cache-index".to_string(),
                            detail: format!("language `{}` package declares id `{id}`", entry.id),
                        });
                    }
                }
                if let Some(version) = package.get("version").and_then(serde_json::Value::as_str) {
                    if version != entry.version {
                        return Err(SemalumeError::InvalidManifest {
                            kind: "semalume.cache-index".to_string(),
                            detail: format!(
                                "language `{}` package declares version {version}, index has {}",
                                entry.id, entry.version
                            ),
                        });
                    }
                }
                let artifacts = package.get("artifacts");
                if let Some(grammar_field) = artifacts
                    .and_then(|value| value.get("grammar"))
                    .and_then(|value| value.get("checksum"))
                    .and_then(serde_json::Value::as_str)
                {
                    if let Some(expected) = &entry.grammar_checksum {
                        if grammar_field != expected {
                            return Err(SemalumeError::ArtifactChecksumMismatch {
                                kind: "language".to_string(),
                                id: format!("{}/package.grammar", entry.id),
                                expected: expected.clone(),
                                actual: grammar_field.to_string(),
                            });
                        }
                    }
                }
                if let Some(semantics_field) = artifacts
                    .and_then(|value| value.get("semantics"))
                    .and_then(|value| value.get("checksum"))
                    .and_then(serde_json::Value::as_str)
                {
                    if semantics_field != entry.checksum {
                        return Err(SemalumeError::ArtifactChecksumMismatch {
                            kind: "language".to_string(),
                            id: format!("{}/package.semantics", entry.id),
                            expected: entry.checksum.clone(),
                            actual: semantics_field.to_string(),
                        });
                    }
                }
            }
        }

        let compiled = if let Some(file_ref) = entry.files.get("compiled") {
            if file_ref.sha256.is_none() {
                return Err(SemalumeError::InvalidManifest {
                    kind: "semalume.cache-index".to_string(),
                    detail: format!(
                        "language `{}` compiled plan is missing `files.compiled.sha256`",
                        entry.id
                    ),
                });
            }
            let (path, bytes) = self.resolve_blob(entry, "compiled", None)?;
            let text = String::from_utf8(bytes)
                .map_err(|error| SemalumeError::Io(format!("compiled plan: {error}")))?;
            let plan = crate::compiled::CompiledPlan::from_json(&text).map_err(|detail| {
                SemalumeError::InvalidManifest {
                    kind: "semalume.compiled-plan".to_string(),
                    detail,
                }
            })?;
            plan.validate_for_language(
                &entry.id,
                entry.grammar_checksum.as_deref(),
                &entry.checksum,
                entry.source_hash.as_deref(),
            )
            .map_err(|detail| SemalumeError::InvalidManifest {
                kind: "semalume.compiled-plan".to_string(),
                detail,
            })?;
            Some(path)
        } else {
            None
        };

        let relative_directory = if entry.path.is_empty() {
            format!("languages/{}", entry.id)
        } else {
            entry.path.clone()
        };
        let directory = contained_join(&self.root, &relative_directory, "semalume.cache-index")?;
        Ok(ResolvedArtifact {
            kind: entry.kind.clone(),
            id: entry.id.clone(),
            version: entry.version.clone(),
            checksum: entry.checksum.clone(),
            grammar_checksum: entry.grammar_checksum.clone(),
            source_hash: entry.source_hash.clone(),
            embedded: classification.dependency_languages(),
            path: directory,
            package: Some(package_path),
            grammar: Some(grammar_path),
            semantics: Some(semantics_path),
            compiled,
            theme: None,
            formatting: None,
        })
    }

    fn resolve_theme_entry(&self, entry: &CacheIndexEntry) -> Result<ResolvedArtifact> {
        let fallback = if entry.path.ends_with(".json") {
            entry.path.clone()
        } else {
            format!("themes/{}.smlt.json", entry.id)
        };
        let (path, bytes) = if entry.files.contains_key("theme") {
            self.resolve_blob(entry, "theme", None)?
        } else {
            self.resolve_blob(entry, "theme", Some(&fallback))?
        };
        let text = String::from_utf8(bytes)
            .map_err(|error| SemalumeError::Io(format!("theme `{}`: {error}", entry.id)))?;
        let theme = ThemeArtifact::from_json(&text)?;
        if theme.id != entry.id {
            return Err(SemalumeError::InvalidManifest {
                kind: "semalume.cache-index".to_string(),
                detail: format!("theme `{}` declares id `{}`", entry.id, theme.id),
            });
        }
        if theme.checksum != entry.checksum {
            return Err(SemalumeError::ArtifactChecksumMismatch {
                kind: "theme".to_string(),
                id: entry.id.clone(),
                expected: entry.checksum.clone(),
                actual: theme.checksum.clone(),
            });
        }
        Ok(ResolvedArtifact {
            kind: entry.kind.clone(),
            id: entry.id.clone(),
            version: entry.version.clone(),
            checksum: entry.checksum.clone(),
            grammar_checksum: None,
            source_hash: None,
            embedded: Vec::new(),
            path: path.clone(),
            package: None,
            grammar: None,
            semantics: None,
            compiled: None,
            theme: Some(path),
            formatting: None,
        })
    }

    fn resolve_formatting_entry(&self, entry: &CacheIndexEntry) -> Result<ResolvedArtifact> {
        let fallback = if entry.path.ends_with(".json") {
            entry.path.clone()
        } else {
            format!("formatting/{}.smlf.json", entry.id)
        };
        let (path, bytes) = if entry.files.contains_key("formatting") {
            self.resolve_blob(entry, "formatting", None)?
        } else {
            self.resolve_blob(entry, "formatting", Some(&fallback))?
        };
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let value_kind = value
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if value_kind != "semalume.formatting" {
            return Err(SemalumeError::ArtifactKind {
                expected: "semalume.formatting".to_string(),
                actual: value_kind.to_string(),
            });
        }
        canonical::validate(&value).map_err(|detail| SemalumeError::InvalidCanonical { detail })?;
        let computed = canonical::checksum(&value, &["checksum"]);
        if computed != entry.checksum {
            return Err(SemalumeError::ArtifactChecksumMismatch {
                kind: "formatting".to_string(),
                id: entry.id.clone(),
                expected: entry.checksum.clone(),
                actual: computed,
            });
        }
        Ok(ResolvedArtifact {
            kind: entry.kind.clone(),
            id: entry.id.clone(),
            version: entry.version.clone(),
            checksum: entry.checksum.clone(),
            grammar_checksum: None,
            source_hash: None,
            embedded: Vec::new(),
            path: path.clone(),
            package: None,
            grammar: None,
            semantics: None,
            compiled: None,
            theme: None,
            formatting: Some(path),
        })
    }

    fn resolve_blob_with_fallback(
        &self,
        entry: &CacheIndexEntry,
        role: &str,
        fallback: &str,
    ) -> Result<(PathBuf, Vec<u8>)> {
        self.resolve_blob(entry, role, Some(fallback))
    }

    /// Verifies and returns the path to the cache vocabulary.
    pub fn vocabulary_path(&self) -> Result<PathBuf> {
        let path = self.root.join("vocabulary.json");
        let bytes = std::fs::read(&path).map_err(|error| {
            SemalumeError::Io(format!(
                "cannot read cache vocabulary {}: {error}",
                path.display()
            ))
        })?;
        let text =
            String::from_utf8(bytes).map_err(|error| SemalumeError::Io(error.to_string()))?;
        let vocabulary = Vocabulary::from_json(&text)?;
        if let Some(declared) = &self.index.vocabulary {
            let actual = sha256_prefixed(text.as_bytes());
            if actual != declared.sha256 {
                return Err(SemalumeError::BlobChecksumMismatch {
                    path: path.display().to_string(),
                    expected: declared.sha256.clone(),
                    actual,
                });
            }
            if vocabulary.version != declared.version {
                return Err(SemalumeError::VocabularyVersionMismatch {
                    expected: declared.version.clone(),
                    actual: vocabulary.version,
                });
            }
        }
        Ok(path)
    }

    /// Candidate list for collection/lock resolution (embedded closures are
    /// read from the stored semantics when the index entry omits them).
    pub fn candidates(&self) -> Result<Vec<CandidateRef>> {
        let mut candidates = Vec::with_capacity(self.index.artifacts.len());
        for entry in &self.index.artifacts {
            let mut embedded = entry.embedded.clone();
            if entry.kind == "language" && embedded.is_empty() {
                embedded = self.embedded_languages(entry)?;
            }
            candidates.push(CandidateRef {
                kind: entry.kind.clone(),
                id: entry.id.clone(),
                version: entry.version.clone(),
                checksum: entry.checksum.clone(),
                grammar_checksum: entry.grammar_checksum.clone(),
                source_hash: entry.source_hash.clone(),
                embedded,
            });
        }
        Ok(candidates)
    }

    fn embedded_languages(&self, entry: &CacheIndexEntry) -> Result<Vec<String>> {
        let fallback = self.fallback_relative(entry, &format!("{}.smls.json", entry.id));
        let (_, bytes) = self.resolve_blob(entry, "semantics", Some(&fallback))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let mut languages: Vec<String> = value
            .get("embedded")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("language").and_then(serde_json::Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(delegate) = value.get("delegate") {
            let keys: &[&str] = match delegate.get("kind").and_then(serde_json::Value::as_str) {
                Some("delegating") => &["root", "language"],
                Some("literate") => &["base", "tex"],
                _ => &[],
            };
            for key in keys {
                if let Some(language) = delegate
                    .get(*key)
                    .and_then(|reference| reference.get("language"))
                    .and_then(serde_json::Value::as_str)
                {
                    languages.push(language.to_string());
                }
            }
        }
        languages.sort();
        languages.dedup();
        Ok(languages)
    }
}

fn object_path_hex(relative: &str) -> Option<&str> {
    let normalized = relative.trim_start_matches("./");
    let parts: Vec<&str> = normalized.split('/').collect();
    if parts.len() >= 4 && parts[0] == "objects" && parts[1] == "sha256" {
        let hex = parts[2];
        if hex.len() == 64 && hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Some(hex);
        }
    }
    None
}

/// Convenience: resolves a language from the discovered shared cache and
/// returns its `(grammar_path, classification_path)`.
pub fn resolve_cached_language(id: &str, version: Option<&str>) -> Result<ResolvedArtifact> {
    let cache = Cache::discover()?;
    cache.resolve_language(id, version)
}

/// Formats an actionable missing-artifact message for callers that only have
/// the kind and id.
pub fn install_hint(kind: &str, id: &str) -> String {
    format!("run `{}`", install_command(kind, id))
}
