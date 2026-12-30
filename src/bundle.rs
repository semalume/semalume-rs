//! Shared data distribution manifests: `semalume.bundle`,
//! `semalume.collection`, `semalume.lock`, semver constraint evaluation, and
//! collection/lock resolution over a bundle or the shared cache.
//!
//! The resolver is strictly local and side-effect free: it never touches the
//! network and never writes files. Missing artifacts surface actionable
//! errors naming the artifact and the suggested `semalume data install`
//! command.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cache::{sha256_prefixed, Cache};
use crate::canonical;
use crate::error::{Result, SemalumeError};
use crate::path::contained_join;

// ---------------------------------------------------------------------------
// Semver versions and constraints
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    pub fn parse(text: &str) -> std::result::Result<Self, String> {
        let trimmed = text.trim();
        let parts: Vec<&str> = trimmed.split('.').collect();
        if parts.len() != 3 {
            return Err(format!("expected a 3-part version x.y.z, got `{text}`"));
        }
        let mut numbers = [0u64; 3];
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()) {
                return Err(format!("expected a 3-part version x.y.z, got `{text}`"));
            }
            numbers[index] = part
                .parse::<u64>()
                .map_err(|_| format!("version component out of range in `{text}`"))?;
        }
        Ok(Self {
            major: numbers[0],
            minor: numbers[1],
            patch: numbers[2],
        })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComparatorOp {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

#[derive(Debug, Clone)]
struct Comparator {
    op: ComparatorOp,
    version: Version,
}

impl Comparator {
    fn matches(&self, version: &Version) -> bool {
        match self.op {
            ComparatorOp::Eq => version == &self.version,
            ComparatorOp::Ne => version != &self.version,
            ComparatorOp::Gt => version > &self.version,
            ComparatorOp::Ge => version >= &self.version,
            ComparatorOp::Lt => version < &self.version,
            ComparatorOp::Le => version <= &self.version,
        }
    }
}

/// A version constraint from `semalume.collection` (contract §4): `*`, an
/// exact 3-part version, or a comma-separated conjunction of comparators
/// `>=`, `<=`, `>`, `<`, `=`, `!=`, plus the shorthands `^x.y.z`
/// (`>=x.y.z <(x+1).0.0`) and `~x.y.z` (`>=x.y.z <x.(y+1).0`).
#[derive(Debug, Clone)]
pub struct VersionConstraint {
    raw: String,
    comparators: Vec<Comparator>,
    wildcard: bool,
}

impl VersionConstraint {
    pub fn parse(text: &str) -> Result<Self> {
        let raw = text.trim().to_string();
        if raw.is_empty() || raw == "*" {
            return Ok(Self {
                raw,
                comparators: Vec::new(),
                wildcard: true,
            });
        }
        let mut comparators = Vec::new();
        for item in raw.split(',') {
            let item = item.trim();
            if item.is_empty() {
                return Err(SemalumeError::VersionConstraint {
                    constraint: raw.clone(),
                    detail: "empty comparator in conjunction".to_string(),
                });
            }
            parse_comparator(&raw, item, &mut comparators)?;
        }
        Ok(Self {
            raw,
            comparators,
            wildcard: false,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn is_wildcard(&self) -> bool {
        self.wildcard
    }

    pub fn matches(&self, version: &Version) -> bool {
        self.comparators.iter().all(|item| item.matches(version))
    }

    pub fn matches_str(&self, version: &str) -> bool {
        match Version::parse(version) {
            Ok(parsed) => self.matches(&parsed),
            Err(_) => false,
        }
    }
}

fn parse_comparator(raw: &str, item: &str, out: &mut Vec<Comparator>) -> Result<()> {
    let constraint_error = |detail: String| SemalumeError::VersionConstraint {
        constraint: raw.to_string(),
        detail,
    };
    if let Some(rest) = item.strip_prefix('^') {
        let version = Version::parse(rest.trim())
            .map_err(|detail| constraint_error(format!("caret shorthand: {detail}")))?;
        out.push(Comparator {
            op: ComparatorOp::Ge,
            version,
        });
        out.push(Comparator {
            op: ComparatorOp::Lt,
            version: Version {
                major: version.major + 1,
                minor: 0,
                patch: 0,
            },
        });
        return Ok(());
    }
    if let Some(rest) = item.strip_prefix('~') {
        let version = Version::parse(rest.trim())
            .map_err(|detail| constraint_error(format!("tilde shorthand: {detail}")))?;
        out.push(Comparator {
            op: ComparatorOp::Ge,
            version,
        });
        out.push(Comparator {
            op: ComparatorOp::Lt,
            version: Version {
                major: version.major,
                minor: version.minor + 1,
                patch: 0,
            },
        });
        return Ok(());
    }
    let operators: [(&str, ComparatorOp); 6] = [
        (">=", ComparatorOp::Ge),
        ("<=", ComparatorOp::Le),
        ("!=", ComparatorOp::Ne),
        (">", ComparatorOp::Gt),
        ("<", ComparatorOp::Lt),
        ("=", ComparatorOp::Eq),
    ];
    for (prefix, op) in operators {
        if let Some(rest) = item.strip_prefix(prefix) {
            let version = Version::parse(rest.trim())
                .map_err(|detail| constraint_error(format!("comparator {prefix}: {detail}")))?;
            out.push(Comparator { op, version });
            return Ok(());
        }
    }
    // Bare 3-part version: exact match.
    let version = Version::parse(item)
        .map_err(|detail| constraint_error(format!("unsupported comparator: {detail}")))?;
    out.push(Comparator {
        op: ComparatorOp::Eq,
        version,
    });
    Ok(())
}

/// Checks a manifest `schema_version` against the majors this runtime knows
/// (currently major 1). Rejects unknown majors with a diagnostic naming both.
pub fn check_schema_major(kind: &str, got: &str) -> Result<()> {
    let supported = "1.x";
    match Version::parse(got) {
        Ok(version) if version.major == 1 => Ok(()),
        _ => Err(SemalumeError::UnsupportedManifestSchema {
            kind: kind.to_string(),
            got: got.to_string(),
            supported: supported.to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Shared artifact reference (contract §2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ArtifactRef {
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub schema_version: Option<String>,
    #[serde(default)]
    pub checksum: String,
    #[serde(default)]
    pub grammar_checksum: Option<String>,
    #[serde(default)]
    pub source_hash: Option<String>,
    #[serde(default)]
    pub embedded: Vec<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub file_sha256: BTreeMap<String, String>,
    #[serde(default)]
    pub urls: BTreeMap<String, String>,
    #[serde(default)]
    pub provenance: Option<Value>,
    #[serde(default)]
    pub license: Option<Value>,
}

impl ArtifactRef {
    pub fn to_candidate(&self) -> CandidateRef {
        CandidateRef {
            kind: self.kind.clone(),
            id: self.id.clone(),
            version: self.version.clone(),
            checksum: self.checksum.clone(),
            grammar_checksum: self.grammar_checksum.clone(),
            source_hash: self.source_hash.clone(),
            embedded: self.embedded.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Bundle (`semalume.bundle`) — contract §3
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct RuntimeCompat {
    #[serde(default)]
    pub min: Option<String>,
    #[serde(default)]
    pub max: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BundleVocabulary {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BundleManifest {
    pub kind: String,
    pub schema_version: String,
    pub bundle_version: String,
    pub vocabulary_version: String,
    #[serde(default)]
    pub runtime_compat: Option<RuntimeCompat>,
    #[serde(default)]
    pub vocabulary: Option<BundleVocabulary>,
    #[serde(default)]
    pub entries: Vec<ArtifactRef>,
    #[serde(default)]
    pub checksum: Option<String>,
}

#[derive(Debug)]
pub struct Bundle {
    root: PathBuf,
    manifest_path: PathBuf,
    manifest: BundleManifest,
    vocabulary_path: Option<PathBuf>,
}

/// A bundle entry resolved to verified local files under the bundle root.
#[derive(Debug, Clone)]
pub struct ResolvedBundleArtifact {
    pub kind: String,
    pub id: String,
    pub version: String,
    pub checksum: String,
    pub grammar_checksum: Option<String>,
    pub source_hash: Option<String>,
    pub embedded: Vec<String>,
    pub root: PathBuf,
    pub files: BTreeMap<String, PathBuf>,
    pub entry: ArtifactRef,
}

impl ResolvedBundleArtifact {
    pub fn file(&self, role: &str) -> Option<&PathBuf> {
        self.files.get(role)
    }

    /// Returns `(grammar_path, classification_path)` for a language entry.
    pub fn language_paths(&self) -> Result<(&Path, &Path)> {
        if self.kind != "language" {
            return Err(SemalumeError::InvalidManifest {
                kind: "semalume.bundle".to_string(),
                detail: format!(
                    "entry `{}` has kind `{}`, expected `language`",
                    self.id, self.kind
                ),
            });
        }
        let grammar = self
            .files
            .get("grammar")
            .ok_or_else(|| SemalumeError::InvalidManifest {
                kind: "semalume.bundle".to_string(),
                detail: format!("language `{}` has no `grammar` file", self.id),
            })?;
        let semantics =
            self.files
                .get("semantics")
                .ok_or_else(|| SemalumeError::InvalidManifest {
                    kind: "semalume.bundle".to_string(),
                    detail: format!("language `{}` has no `semantics` file", self.id),
                })?;
        Ok((grammar.as_path(), semantics.as_path()))
    }

    pub fn theme_path(&self) -> Option<&PathBuf> {
        self.files.get("theme")
    }

    pub fn formatting_path(&self) -> Option<&PathBuf> {
        self.files.get("formatting")
    }

    pub fn compiled_plan_path(&self) -> Option<&PathBuf> {
        self.files.get("compiled")
    }
}

pub fn runtime_version() -> &'static str {
    crate::VERSION
}

/// Validates a `runtime_compat` range against a concrete runtime version
/// (`min` inclusive, `max` exclusive).
pub fn check_runtime_compat(compat: &RuntimeCompat, runtime: &str) -> Result<()> {
    let runtime_version =
        Version::parse(runtime).map_err(|detail| SemalumeError::InvalidManifest {
            kind: "semalume.bundle".to_string(),
            detail: format!("runtime_compat: invalid version `{runtime}`: {detail}"),
        })?;
    let min = compat
        .min
        .as_deref()
        .map(Version::parse)
        .transpose()
        .map_err(|detail| SemalumeError::InvalidManifest {
            kind: "semalume.bundle".to_string(),
            detail: format!("runtime_compat.min: {detail}"),
        })?;
    let max = compat
        .max
        .as_deref()
        .map(Version::parse)
        .transpose()
        .map_err(|detail| SemalumeError::InvalidManifest {
            kind: "semalume.bundle".to_string(),
            detail: format!("runtime_compat.max: {detail}"),
        })?;
    let below_min = min.is_some_and(|min| runtime_version < min);
    let above_max = max.is_some_and(|max| runtime_version >= max);
    if below_min || above_max {
        return Err(SemalumeError::RuntimeIncompatible {
            runtime: runtime.to_string(),
            min: compat.min.clone(),
            max: compat.max.clone(),
        });
    }
    Ok(())
}

impl Bundle {
    /// Loads a bundle manifest. `path` may be the manifest file
    /// (`semalume.bundle.json`) or the bundle root directory. Validates the
    /// manifest kind/schema/checksum, entry schema majors, runtime
    /// compatibility against this engine version, and vocabulary version.
    pub fn load(path: &Path) -> Result<Self> {
        let (manifest_path, root) = if path.is_dir() {
            (path.join("semalume.bundle.json"), path.to_path_buf())
        } else {
            (
                path.to_path_buf(),
                path.parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from(".")),
            )
        };
        let text = std::fs::read_to_string(&manifest_path).map_err(|error| {
            SemalumeError::Io(format!(
                "cannot read bundle manifest {}: {error}",
                manifest_path.display()
            ))
        })?;
        let value: Value = serde_json::from_str(&text)?;
        let kind = value.get("kind").and_then(Value::as_str).ok_or_else(|| {
            SemalumeError::MissingField {
                field: "kind".to_string(),
            }
        })?;
        if kind != "semalume.bundle" {
            return Err(SemalumeError::ArtifactKind {
                expected: "semalume.bundle".to_string(),
                actual: kind.to_string(),
            });
        }
        let schema = value
            .get("schema_version")
            .and_then(Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField {
                field: "schema_version".to_string(),
            })?;
        check_schema_major("semalume.bundle", schema)?;
        if let Some(stored) = value.get("checksum").and_then(Value::as_str) {
            canonical::validate(&value)
                .map_err(|detail| SemalumeError::InvalidCanonical { detail })?;
            let computed = canonical::checksum(&value, &["checksum"]);
            if stored != computed {
                return Err(SemalumeError::ChecksumMismatch {
                    stored: stored.to_string(),
                    computed,
                });
            }
        } else {
            return Err(SemalumeError::MissingField {
                field: "checksum".to_string(),
            });
        }
        let manifest: BundleManifest =
            serde_json::from_value(value).map_err(|error| SemalumeError::InvalidManifest {
                kind: "semalume.bundle".to_string(),
                detail: error.to_string(),
            })?;

        // Entry schema majors and self-containment (embedded closure).
        for entry in &manifest.entries {
            if let Some(schema) = &entry.schema_version {
                check_schema_major(&format!("{} entry `{}`", entry.kind, entry.id), schema)?;
            }
        }
        validate_embedded_closure(&manifest)?;

        if let Some(compat) = &manifest.runtime_compat {
            check_runtime_compat(compat, runtime_version())?;
        }

        // Vocabulary: verify bytes, load, and compare versions.
        let vocabulary_path = resolve_vocabulary(&root, &manifest)?;

        Ok(Self {
            root,
            manifest_path,
            manifest,
            vocabulary_path: Some(vocabulary_path),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    pub fn manifest(&self) -> &BundleManifest {
        &self.manifest
    }

    pub fn entries(&self) -> &[ArtifactRef] {
        &self.manifest.entries
    }

    pub fn bundle_version(&self) -> &str {
        &self.manifest.bundle_version
    }

    pub fn vocabulary_version(&self) -> &str {
        &self.manifest.vocabulary_version
    }

    pub fn vocabulary_path(&self) -> Option<&Path> {
        self.vocabulary_path.as_deref()
    }

    pub fn candidates(&self) -> Vec<CandidateRef> {
        self.manifest
            .entries
            .iter()
            .map(ArtifactRef::to_candidate)
            .collect()
    }

    /// Resolves `kind` + `id` (optionally an exact `version`) to verified
    /// local file paths under the bundle root.
    pub fn resolve(
        &self,
        kind: &str,
        id: &str,
        version: Option<&str>,
    ) -> Result<ResolvedBundleArtifact> {
        let entry = select_entry(&self.manifest.entries, kind, id, version)?;
        let mut files = BTreeMap::new();
        for (role, relative) in &entry.files {
            let full = contained_join(&self.root, relative, "semalume.bundle")?;
            if !full.is_file() {
                return Err(SemalumeError::Io(format!(
                    "bundle file `{role}` for {kind} `{id}` is missing: {}",
                    full.display()
                )));
            }
            if role == "compiled" && !entry.file_sha256.contains_key("compiled") {
                return Err(SemalumeError::InvalidManifest {
                    kind: "semalume.bundle".to_string(),
                    detail: format!(
                        "language `{id}` compiled plan is missing `file_sha256.compiled`"
                    ),
                });
            }
            if let Some(expected) = entry.file_sha256.get(role) {
                let bytes = std::fs::read(&full)?;
                let actual = sha256_prefixed(&bytes);
                if &actual != expected {
                    return Err(SemalumeError::BlobChecksumMismatch {
                        path: full.display().to_string(),
                        expected: expected.clone(),
                        actual,
                    });
                }
            }
            files.insert(role.clone(), full);
        }
        verify_entry_artifacts(entry, &files)?;
        Ok(ResolvedBundleArtifact {
            kind: entry.kind.clone(),
            id: entry.id.clone(),
            version: entry.version.clone(),
            checksum: entry.checksum.clone(),
            grammar_checksum: entry.grammar_checksum.clone(),
            source_hash: entry.source_hash.clone(),
            embedded: entry.embedded.clone(),
            root: self.root.clone(),
            files,
            entry: entry.clone(),
        })
    }

    pub fn resolve_language(
        &self,
        id: &str,
        version: Option<&str>,
    ) -> Result<ResolvedBundleArtifact> {
        self.resolve("language", id, version)
    }

    pub fn resolve_theme(&self, id: &str, version: Option<&str>) -> Result<ResolvedBundleArtifact> {
        self.resolve("theme", id, version)
    }

    pub fn resolve_formatting(
        &self,
        id: &str,
        version: Option<&str>,
    ) -> Result<ResolvedBundleArtifact> {
        self.resolve("formatting", id, version)
    }

    /// Resolves a collection against the bundle (optionally verifying a
    /// lockfile's pins) into verified local paths.
    pub fn resolve_collection(
        &self,
        collection: &CollectionManifest,
        lock: Option<&Lockfile>,
    ) -> Result<ResolvedCollection> {
        let candidates = self.candidates();
        let resolution = resolve_collection_candidates(collection, &candidates)?;
        if let Some(lock) = lock {
            verify_lock(collection, lock, &resolution)?;
        }
        let mut languages = BTreeMap::new();
        let mut themes = BTreeMap::new();
        let mut formatting = BTreeMap::new();
        for entry in &resolution.entries {
            let resolved = self.resolve(&entry.kind, &entry.id, Some(&entry.version))?;
            match entry.kind.as_str() {
                "language" => {
                    let (grammar, semantics) = resolved.language_paths()?;
                    languages.insert(
                        entry.id.clone(),
                        LanguagePaths {
                            directory: resolved
                                .files
                                .get("grammar")
                                .and_then(|path| path.parent().map(Path::to_path_buf))
                                .unwrap_or_else(|| self.root.clone()),
                            package: resolved.files.get("package").cloned(),
                            grammar: grammar.to_path_buf(),
                            semantics: semantics.to_path_buf(),
                            compiled: resolved.compiled_plan_path().cloned(),
                        },
                    );
                }
                "theme" => {
                    let path = resolved.theme_path().cloned().ok_or_else(|| {
                        SemalumeError::InvalidManifest {
                            kind: "semalume.bundle".to_string(),
                            detail: format!("theme `{}` has no `theme` file", entry.id),
                        }
                    })?;
                    themes.insert(entry.id.clone(), path);
                }
                "formatting" => {
                    let path = resolved.formatting_path().cloned().ok_or_else(|| {
                        SemalumeError::InvalidManifest {
                            kind: "semalume.bundle".to_string(),
                            detail: format!("formatting `{}` has no `formatting` file", entry.id),
                        }
                    })?;
                    formatting.insert(entry.id.clone(), path);
                }
                _ => {}
            }
        }
        Ok(ResolvedCollection {
            collection_id: collection.id.clone(),
            collection_version: collection.version.clone(),
            entries: resolution.entries,
            languages,
            themes,
            formatting,
        })
    }

    /// Checks an explicit vocabulary version against the bundle's declared
    /// `vocabulary_version`.
    pub fn check_vocabulary_version(&self, loaded: &str) -> Result<()> {
        if loaded != self.manifest.vocabulary_version {
            return Err(SemalumeError::VocabularyVersionMismatch {
                expected: self.manifest.vocabulary_version.clone(),
                actual: loaded.to_string(),
            });
        }
        Ok(())
    }
}

fn validate_embedded_closure(manifest: &BundleManifest) -> Result<()> {
    let languages: BTreeSet<&str> = manifest
        .entries
        .iter()
        .filter(|entry| entry.kind == "language")
        .map(|entry| entry.id.as_str())
        .collect();
    for entry in &manifest.entries {
        if entry.kind != "language" {
            continue;
        }
        for embedded in &entry.embedded {
            if !languages.contains(embedded.as_str()) {
                return Err(SemalumeError::InvalidManifest {
                    kind: "semalume.bundle".to_string(),
                    detail: format!(
                        "language `{}` embeds `{}`, which is not present in the bundle (a bundle must be self-contained)",
                        entry.id, embedded
                    ),
                });
            }
        }
    }
    Ok(())
}

fn resolve_vocabulary(root: &Path, manifest: &BundleManifest) -> Result<PathBuf> {
    let (path, expected_sha) = match &manifest.vocabulary {
        Some(reference) => (
            contained_join(root, &reference.path, "semalume.bundle")?,
            Some(reference.sha256.clone()),
        ),
        None => (root.join("vocabulary.json"), None),
    };
    let bytes = std::fs::read(&path).map_err(|error| {
        SemalumeError::Io(format!(
            "cannot read bundle vocabulary {}: {error}",
            path.display()
        ))
    })?;
    if let Some(expected) = &expected_sha {
        let actual = sha256_prefixed(&bytes);
        if &actual != expected {
            return Err(SemalumeError::BlobChecksumMismatch {
                path: path.display().to_string(),
                expected: expected.clone(),
                actual,
            });
        }
    }
    let text = String::from_utf8(bytes).map_err(|error| SemalumeError::Io(error.to_string()))?;
    let vocabulary = crate::vocabulary::Vocabulary::from_json(&text)?;
    if vocabulary.version != manifest.vocabulary_version {
        return Err(SemalumeError::VocabularyVersionMismatch {
            expected: manifest.vocabulary_version.clone(),
            actual: vocabulary.version,
        });
    }
    Ok(path)
}

/// Selects the highest-version matching entry of `kind`/`id` (or the exact
/// `version` when given). Produces an actionable missing-artifact error.
fn select_entry<'a>(
    entries: &'a [ArtifactRef],
    kind: &str,
    id: &str,
    version: Option<&str>,
) -> Result<&'a ArtifactRef> {
    let matching: Vec<&ArtifactRef> = entries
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
            let mut best: Option<(&ArtifactRef, Version)> = None;
            for entry in matching {
                let parsed = Version::parse(&entry.version).map_err(|detail| {
                    SemalumeError::InvalidManifest {
                        kind: "semalume.bundle".to_string(),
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

pub fn install_command(kind: &str, id: &str) -> String {
    match kind {
        "language" => format!("semalume data install {id}"),
        "theme" => format!("semalume data install theme:{id}"),
        "formatting" => format!("semalume data install formatting:{id}"),
        _ => format!("semalume data install {id}"),
    }
}

pub fn missing_artifact(kind: &str, id: &str, version: Option<&str>) -> SemalumeError {
    SemalumeError::ArtifactNotInstalled {
        kind: kind.to_string(),
        id: id.to_string(),
        version: version.map(str::to_string),
        command: install_command(kind, id),
    }
}

fn verify_entry_artifacts(entry: &ArtifactRef, files: &BTreeMap<String, PathBuf>) -> Result<()> {
    match entry.kind.as_str() {
        "language" => {
            let grammar_path =
                files
                    .get("grammar")
                    .ok_or_else(|| SemalumeError::InvalidManifest {
                        kind: "semalume.bundle".to_string(),
                        detail: format!("language `{}` has no `grammar` file", entry.id),
                    })?;
            let semantics_path =
                files
                    .get("semantics")
                    .ok_or_else(|| SemalumeError::InvalidManifest {
                        kind: "semalume.bundle".to_string(),
                        detail: format!("language `{}` has no `semantics` file", entry.id),
                    })?;
            let grammar_text = std::fs::read_to_string(grammar_path)?;
            let semantics_text = std::fs::read_to_string(semantics_path)?;
            let classification =
                crate::artifact::ClassificationArtifact::from_json(&semantics_text)?;
            if classification.language != entry.id {
                return Err(SemalumeError::InvalidManifest {
                    kind: "semalume.bundle".to_string(),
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
            let grammar =
                crate::artifact::LoadedGrammar::from_text(&grammar_text, grammar_path.clone())?;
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
            crate::artifact::verify_pairing(&classification, &grammar)?;
            if let Some(compiled_path) = files.get("compiled") {
                let text = std::fs::read_to_string(compiled_path)?;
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
            }
            Ok(())
        }
        "theme" => {
            let theme_path = files
                .get("theme")
                .ok_or_else(|| SemalumeError::InvalidManifest {
                    kind: "semalume.bundle".to_string(),
                    detail: format!("theme `{}` has no `theme` file", entry.id),
                })?;
            let text = std::fs::read_to_string(theme_path)?;
            let theme = crate::artifact::ThemeArtifact::from_json(&text)?;
            if theme.id != entry.id {
                return Err(SemalumeError::InvalidManifest {
                    kind: "semalume.bundle".to_string(),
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
            Ok(())
        }
        "formatting" => {
            let formatting_path =
                files
                    .get("formatting")
                    .ok_or_else(|| SemalumeError::InvalidManifest {
                        kind: "semalume.bundle".to_string(),
                        detail: format!("formatting `{}` has no `formatting` file", entry.id),
                    })?;
            let text = std::fs::read_to_string(formatting_path)?;
            let value: Value = serde_json::from_str(&text)?;
            verify_formatting_value(entry, &value)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

pub(crate) fn verify_formatting_value(entry: &ArtifactRef, value: &Value) -> Result<()> {
    let kind = value
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind != "semalume.formatting" {
        return Err(SemalumeError::ArtifactKind {
            expected: "semalume.formatting".to_string(),
            actual: kind.to_string(),
        });
    }
    canonical::validate(value).map_err(|detail| SemalumeError::InvalidCanonical { detail })?;
    if let Some(stored) = value.get("checksum").and_then(Value::as_str) {
        let computed = canonical::checksum(value, &["checksum"]);
        if stored != computed {
            return Err(SemalumeError::ChecksumMismatch {
                stored: stored.to_string(),
                computed,
            });
        }
    }
    let computed = canonical::checksum(value, &["checksum"]);
    if !entry.checksum.is_empty() && computed != entry.checksum {
        return Err(SemalumeError::ArtifactChecksumMismatch {
            kind: "formatting".to_string(),
            id: entry.id.clone(),
            expected: entry.checksum.clone(),
            actual: computed,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Collection (`semalume.collection`) — contract §4
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Requirement {
    pub id: String,
    #[serde(default = "wildcard_constraint")]
    pub version: String,
}

fn wildcard_constraint() -> String {
    "*".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct CollectionManifest {
    pub kind: String,
    pub schema_version: String,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub languages: Vec<Requirement>,
    #[serde(default)]
    pub themes: Vec<Requirement>,
    #[serde(default)]
    pub formatting: Vec<Requirement>,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub include_embedded: bool,
}

impl CollectionManifest {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            SemalumeError::Io(format!(
                "cannot read collection manifest {}: {error}",
                path.display()
            ))
        })?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let kind = value.get("kind").and_then(Value::as_str).ok_or_else(|| {
            SemalumeError::MissingField {
                field: "kind".to_string(),
            }
        })?;
        if kind != "semalume.collection" {
            return Err(SemalumeError::ArtifactKind {
                expected: "semalume.collection".to_string(),
                actual: kind.to_string(),
            });
        }
        let schema = value
            .get("schema_version")
            .and_then(Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField {
                field: "schema_version".to_string(),
            })?;
        check_schema_major("semalume.collection", schema)?;
        let manifest: CollectionManifest =
            serde_json::from_value(value).map_err(|error| SemalumeError::InvalidManifest {
                kind: "semalume.collection".to_string(),
                detail: error.to_string(),
            })?;
        if manifest.languages.is_empty()
            && manifest.themes.is_empty()
            && manifest.formatting.is_empty()
        {
            return Err(SemalumeError::InvalidManifest {
                kind: "semalume.collection".to_string(),
                detail: "collection must require at least one of languages, themes, or formatting"
                    .to_string(),
            });
        }
        // Eagerly validate constraint syntax so malformed manifests fail fast.
        for (kind_name, requirements) in [
            ("language", &manifest.languages),
            ("theme", &manifest.themes),
            ("formatting", &manifest.formatting),
        ] {
            for requirement in requirements {
                VersionConstraint::parse(&requirement.version).map_err(|error| match error {
                    SemalumeError::VersionConstraint { constraint, detail } => {
                        SemalumeError::VersionConstraint {
                            constraint,
                            detail: format!("{kind_name} `{}`: {detail}", requirement.id),
                        }
                    }
                    other => other,
                })?;
            }
        }
        Ok(manifest)
    }
}

// ---------------------------------------------------------------------------
// Lockfile (`semalume.lock`) — contract §5
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct LockCollection {
    pub id: String,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LockEntry {
    pub kind: String,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub schema_version: Option<String>,
    pub checksum: String,
    #[serde(default)]
    pub grammar_checksum: Option<String>,
    #[serde(default)]
    pub source_hash: Option<String>,
    #[serde(default)]
    pub embedded: Vec<String>,
}

impl LockEntry {
    pub fn to_candidate(&self) -> CandidateRef {
        CandidateRef {
            kind: self.kind.clone(),
            id: self.id.clone(),
            version: self.version.clone(),
            checksum: self.checksum.clone(),
            grammar_checksum: self.grammar_checksum.clone(),
            source_hash: self.source_hash.clone(),
            embedded: self.embedded.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Lockfile {
    pub kind: String,
    pub schema_version: String,
    pub collection: LockCollection,
    #[serde(default)]
    pub bundle_version: Option<String>,
    #[serde(default)]
    pub vocabulary_version: Option<String>,
    pub entries: Vec<LockEntry>,
}

impl Lockfile {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            SemalumeError::Io(format!("cannot read lockfile {}: {error}", path.display()))
        })?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let kind = value.get("kind").and_then(Value::as_str).ok_or_else(|| {
            SemalumeError::MissingField {
                field: "kind".to_string(),
            }
        })?;
        if kind != "semalume.lock" {
            return Err(SemalumeError::ArtifactKind {
                expected: "semalume.lock".to_string(),
                actual: kind.to_string(),
            });
        }
        let schema = value
            .get("schema_version")
            .and_then(Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField {
                field: "schema_version".to_string(),
            })?;
        check_schema_major("semalume.lock", schema)?;
        let lock: Lockfile =
            serde_json::from_value(value).map_err(|error| SemalumeError::InvalidManifest {
                kind: "semalume.lock".to_string(),
                detail: error.to_string(),
            })?;
        for entry in &lock.entries {
            if let Some(schema) = &entry.schema_version {
                check_schema_major(&format!("{} entry `{}`", entry.kind, entry.id), schema)?;
            }
        }
        Ok(lock)
    }
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateRef {
    pub kind: String,
    pub id: String,
    pub version: String,
    pub checksum: String,
    pub grammar_checksum: Option<String>,
    pub source_hash: Option<String>,
    pub embedded: Vec<String>,
}

impl CandidateRef {
    pub fn key(&self) -> (String, String) {
        (self.kind.clone(), self.id.clone())
    }
}

#[derive(Debug, Clone)]
pub struct CollectionResolution {
    pub entries: Vec<CandidateRef>,
}

impl CollectionResolution {
    pub fn entry(&self, kind: &str, id: &str) -> Option<&CandidateRef> {
        self.entries
            .iter()
            .find(|entry| entry.kind == kind && entry.id == id)
    }

    pub fn language_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == "language")
            .map(|entry| entry.id.clone())
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct LanguagePaths {
    pub directory: PathBuf,
    pub package: Option<PathBuf>,
    pub grammar: PathBuf,
    pub semantics: PathBuf,
    pub compiled: Option<PathBuf>,
}

/// Collection resolution plus verified local paths (bundle or cache).
#[derive(Debug, Clone)]
pub struct ResolvedCollection {
    pub collection_id: String,
    pub collection_version: String,
    pub entries: Vec<CandidateRef>,
    pub languages: BTreeMap<String, LanguagePaths>,
    pub themes: BTreeMap<String, PathBuf>,
    pub formatting: BTreeMap<String, PathBuf>,
}

/// Resolves a collection's requirements against available candidates: picks
/// the highest version satisfying each constraint (conjoining duplicate
/// requirements) and pulls in the transitive embedded-language closure when
/// `include_embedded` is enabled. Result is sorted by (`kind`, `id`).
pub fn resolve_collection_candidates(
    collection: &CollectionManifest,
    available: &[CandidateRef],
) -> Result<CollectionResolution> {
    // Group constraints by (kind, resolved id).
    let mut required: BTreeMap<(String, String), Vec<VersionConstraint>> = BTreeMap::new();
    let groups: [(&str, &Vec<Requirement>); 3] = [
        ("language", &collection.languages),
        ("theme", &collection.themes),
        ("formatting", &collection.formatting),
    ];
    for (kind, requirements) in groups {
        for requirement in requirements {
            let id = collection
                .aliases
                .get(&requirement.id)
                .cloned()
                .unwrap_or_else(|| requirement.id.clone());
            let constraint = VersionConstraint::parse(&requirement.version)?;
            required
                .entry((kind.to_string(), id))
                .or_default()
                .push(constraint);
        }
    }

    let mut selected: BTreeMap<(String, String), CandidateRef> = BTreeMap::new();
    for ((kind, id), constraints) in &required {
        let candidate = select_candidate(kind, id, constraints, available, true)?;
        selected.insert((kind.clone(), id.clone()), candidate);
    }

    if collection.include_embedded {
        let mut queue: VecDeque<(String, String)> = selected
            .values()
            .filter(|entry| entry.kind == "language")
            .map(|entry| (entry.kind.clone(), entry.id.clone()))
            .collect();
        let mut visited: BTreeSet<(String, String)> = BTreeSet::new();
        while let Some(key) = queue.pop_front() {
            if !visited.insert(key.clone()) {
                continue;
            }
            let Some(entry) = selected.get(&key).cloned() else {
                continue;
            };
            if entry.kind != "language" {
                continue;
            }
            let mut embedded_ids = entry.embedded.clone();
            embedded_ids.sort();
            embedded_ids.dedup();
            for embedded in embedded_ids {
                let embed_key = ("language".to_string(), embedded.clone());
                if !selected.contains_key(&embed_key) {
                    let constraints = vec![VersionConstraint::parse("*")?];
                    let candidate =
                        select_candidate("language", &embedded, &constraints, available, false)?;
                    selected.insert(embed_key.clone(), candidate);
                }
                queue.push_back(embed_key);
            }
        }
    }

    Ok(CollectionResolution {
        entries: selected.into_values().collect(),
    })
}

fn select_candidate(
    kind: &str,
    id: &str,
    constraints: &[VersionConstraint],
    available: &[CandidateRef],
    report_constraint: bool,
) -> Result<CandidateRef> {
    let mut best: Option<(CandidateRef, Version)> = None;
    for candidate in available {
        if candidate.kind != kind || candidate.id != id {
            continue;
        }
        let parsed = Version::parse(&candidate.version).map_err(|detail| {
            SemalumeError::InvalidManifest {
                kind: format!("{kind} `{id}`"),
                detail: format!("invalid version `{}`: {detail}", candidate.version),
            }
        })?;
        if !constraints
            .iter()
            .all(|constraint| constraint.matches(&parsed))
        {
            continue;
        }
        match &best {
            Some((_, current)) if current >= &parsed => {}
            _ => best = Some((candidate.clone(), parsed)),
        }
    }
    match best {
        Some((candidate, _)) => Ok(candidate),
        None => {
            let constraint_text = if report_constraint {
                constraints
                    .iter()
                    .map(|constraint| constraint.as_str())
                    .filter(|text| !text.is_empty() && *text != "*")
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                String::new()
            };
            Err(SemalumeError::ArtifactNotInstalled {
                kind: kind.to_string(),
                id: id.to_string(),
                version: if constraint_text.is_empty() {
                    None
                } else {
                    Some(constraint_text)
                },
                command: install_command(kind, id),
            })
        }
    }
}

/// Verifies lock pins against a resolution: same collection identity, the
/// exact set of (kind, id) entries, and matching version/checksum/grammar
/// pins. Errors are deterministic (sorted by kind, id).
pub fn verify_lock(
    collection: &CollectionManifest,
    lock: &Lockfile,
    resolution: &CollectionResolution,
) -> Result<()> {
    if lock.collection.id != collection.id || lock.collection.version != collection.version {
        return Err(SemalumeError::LockMismatch {
            detail: format!(
                "lockfile is for collection `{}` version {}, but collection is `{}` version {}",
                lock.collection.id, lock.collection.version, collection.id, collection.version
            ),
        });
    }
    let mut locked: BTreeMap<(String, String), &LockEntry> = BTreeMap::new();
    for entry in &lock.entries {
        let key = (entry.kind.clone(), entry.id.clone());
        if locked.insert(key.clone(), entry).is_some() {
            return Err(SemalumeError::LockMismatch {
                detail: format!("duplicate lockfile entry {} `{}`", key.0, key.1),
            });
        }
    }
    let resolved: BTreeMap<(String, String), &CandidateRef> = resolution
        .entries
        .iter()
        .map(|entry| (entry.key(), entry))
        .collect();

    for (key, entry) in &resolved {
        let (kind, id) = key;
        let Some(pin) = locked.get(key) else {
            return Err(SemalumeError::LockMismatch {
                detail: format!(
                    "lockfile is missing {kind} `{id}` (resolved version {}); refresh the lockfile",
                    entry.version
                ),
            });
        };
        if pin.version != entry.version {
            return Err(SemalumeError::LockMismatch {
                detail: format!(
                    "{kind} `{id}` version mismatch: lockfile pins {}, resolved {}",
                    pin.version, entry.version
                ),
            });
        }
        if pin.checksum != entry.checksum {
            return Err(SemalumeError::LockMismatch {
                detail: format!(
                    "{kind} `{id}` checksum mismatch: lockfile pins {}, resolved {}",
                    pin.checksum, entry.checksum
                ),
            });
        }
        if kind == "language" {
            if pin.grammar_checksum != entry.grammar_checksum {
                return Err(SemalumeError::LockMismatch {
                    detail: format!(
                        "{kind} `{id}` grammar_checksum mismatch: lockfile pins {}, resolved {}",
                        format_option(&pin.grammar_checksum),
                        format_option(&entry.grammar_checksum)
                    ),
                });
            }
            if pin.source_hash != entry.source_hash {
                return Err(SemalumeError::LockMismatch {
                    detail: format!(
                        "{kind} `{id}` source_hash mismatch: lockfile pins {}, resolved {}",
                        format_option(&pin.source_hash),
                        format_option(&entry.source_hash)
                    ),
                });
            }
            let mut pin_embedded = pin.embedded.clone();
            pin_embedded.sort();
            let mut entry_embedded = entry.embedded.clone();
            entry_embedded.sort();
            if pin_embedded != entry_embedded {
                return Err(SemalumeError::LockMismatch {
                    detail: format!(
                        "{kind} `{id}` embedded mismatch: lockfile pins [{}], resolved [{}]",
                        pin_embedded.join(", "),
                        entry_embedded.join(", ")
                    ),
                });
            }
        }
    }
    for key in locked.keys() {
        if !resolved.contains_key(key) {
            return Err(SemalumeError::LockMismatch {
                detail: format!(
                    "lockfile contains {} `{}`, which the collection does not require",
                    key.0, key.1
                ),
            });
        }
    }
    Ok(())
}

fn format_option(value: &Option<String>) -> String {
    match value {
        Some(value) => value.clone(),
        None => "<none>".to_string(),
    }
}

/// Resolves a collection (and optional lockfile) against the shared cache:
/// returns pinned entries plus verified local paths.
impl Cache {
    pub fn resolve_collection(
        &self,
        collection: &CollectionManifest,
        lock: Option<&Lockfile>,
    ) -> Result<ResolvedCollection> {
        let candidates = self.candidates()?;
        let resolution = resolve_collection_candidates(collection, &candidates)?;
        if let Some(lock) = lock {
            verify_lock(collection, lock, &resolution)?;
        }
        let mut languages = BTreeMap::new();
        let mut themes = BTreeMap::new();
        let mut formatting = BTreeMap::new();
        for entry in &resolution.entries {
            let resolved = self.resolve(&entry.kind, &entry.id, Some(&entry.version))?;
            match entry.kind.as_str() {
                "language" => {
                    if let (Some(grammar), Some(semantics)) =
                        (resolved.grammar.clone(), resolved.semantics.clone())
                    {
                        let directory = grammar
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(|| self.root().to_path_buf());
                        languages.insert(
                            entry.id.clone(),
                            LanguagePaths {
                                directory,
                                package: resolved.package.clone(),
                                grammar,
                                semantics,
                                compiled: resolved.compiled.clone(),
                            },
                        );
                    } else {
                        return Err(SemalumeError::InvalidManifest {
                            kind: "semalume.cache-index".to_string(),
                            detail: format!(
                                "language `{}` has no grammar/semantics files",
                                entry.id
                            ),
                        });
                    }
                }
                "theme" => {
                    if let Some(path) = resolved.theme.clone() {
                        themes.insert(entry.id.clone(), path);
                    }
                }
                "formatting" => {
                    if let Some(path) = resolved.formatting.clone() {
                        formatting.insert(entry.id.clone(), path);
                    }
                }
                _ => {}
            }
        }
        Ok(ResolvedCollection {
            collection_id: collection.id.clone(),
            collection_version: collection.version.clone(),
            entries: resolution.entries,
            languages,
            themes,
            formatting,
        })
    }
}
