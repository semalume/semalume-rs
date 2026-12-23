use std::fmt;

/// Stable schema version for machine-readable engine error payloads.
pub const ERROR_SCHEMA_VERSION: &str = "1.0.0";

/// Core error taxonomy shared by every runtime surface.
#[derive(Debug, Clone)]
pub enum SemalumeError {
    Io(String),
    Json(String),
    ArtifactKind { expected: String, actual: String },
    UnsupportedSchema { got: String },
    ChecksumMismatch { stored: String, computed: String },
    GrammarPairing { detail: String },
    UnknownEntry { entry: String },
    UnknownLanguage { language: String },
    MissingField { field: String },
    ParseFailed { detail: String },
    InvalidTheme { detail: String },
    InvalidLint { detail: String },
    /// Delegate composition failed (bad spec, recursion depth limit, ...).
    InvalidDelegate { detail: String },
    UnknownDocument { uri: String },
    InvalidEdit { detail: String },
    UnsupportedEncoding { encoding: String },
    /// An artifact the caller needs is not installed locally. Carries the
    /// artifact identity plus a suggested install command (`semalume data
    /// install <id>`).
    ArtifactNotInstalled { kind: String, id: String, version: Option<String>, command: String },
    /// A blob's byte-level sha256 does not match the digest recorded in the
    /// shared cache index (or bundle/lock file_sha256).
    BlobChecksumMismatch { path: String, expected: String, actual: String },
    /// A verified artifact's canonical checksum does not match the identity
    /// recorded by the cache index / bundle entry / lock pin.
    ArtifactChecksumMismatch { kind: String, id: String, expected: String, actual: String },
    /// A manifest (cache index, bundle, collection, lock) is malformed or
    /// internally inconsistent.
    InvalidManifest { kind: String, detail: String },
    /// A manifest declares a schema major this runtime does not know.
    UnsupportedManifestSchema { kind: String, got: String, supported: String },
    /// The running engine version is outside a bundle's `runtime_compat`
    /// range.
    RuntimeIncompatible { runtime: String, min: Option<String>, max: Option<String> },
    /// The vocabulary a manifest declares differs from the vocabulary that
    /// would be loaded.
    VocabularyVersionMismatch { expected: String, actual: String },
    /// A version string or version constraint could not be parsed.
    VersionConstraint { constraint: String, detail: String },
    /// Lock pins disagree with what resolution finds.
    LockMismatch { detail: String },
    /// A value is outside the normative canonical JSON profile (float,
    /// out-of-range integer, lone surrogate).
    InvalidCanonical { detail: String },
}

impl fmt::Display for SemalumeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SemalumeError::Io(msg) => write!(f, "io error: {msg}"),
            SemalumeError::Json(msg) => write!(f, "json error: {msg}"),
            SemalumeError::ArtifactKind { expected, actual } => {
                write!(f, "artifact kind mismatch: expected {expected}, got {actual}")
            }
            SemalumeError::UnsupportedSchema { got } => {
                write!(f, "unsupported schema_version: {got}")
            }
            SemalumeError::ChecksumMismatch { stored, computed } => {
                write!(f, "artifact checksum mismatch: stored {stored}, computed {computed}")
            }
            SemalumeError::GrammarPairing { detail } => {
                write!(f, "grammar pairing error: {detail}")
            }
            SemalumeError::UnknownEntry { entry } => write!(f, "unknown entry: {entry}"),
            SemalumeError::UnknownLanguage { language } => {
                write!(f, "unknown language: {language}")
            }
            SemalumeError::MissingField { field } => write!(f, "missing field: {field}"),
            SemalumeError::ParseFailed { detail } => write!(f, "parse failed: {detail}"),
            SemalumeError::InvalidTheme { detail } => write!(f, "invalid theme: {detail}"),
            SemalumeError::InvalidLint { detail } => write!(f, "invalid semantic-lint artifact: {detail}"),
            SemalumeError::InvalidDelegate { detail } => {
                write!(f, "invalid delegate composition: {detail}")
            }
            SemalumeError::UnknownDocument { uri } => write!(f, "unknown document: {uri}"),
            SemalumeError::InvalidEdit { detail } => write!(f, "invalid edit: {detail}"),
            SemalumeError::UnsupportedEncoding { encoding } => {
                write!(f, "unsupported encoding: {encoding}")
            }
            SemalumeError::ArtifactNotInstalled { kind, id, version, command } => match version {
                Some(version) => {
                    write!(f, "{kind} `{id}` version {version} is not installed; run `{command}`")
                }
                None => write!(f, "{kind} `{id}` is not installed; run `{command}`"),
            },
            SemalumeError::BlobChecksumMismatch { path, expected, actual } => write!(
                f,
                "blob checksum mismatch for {path}: expected {expected}, computed {actual}"
            ),
            SemalumeError::ArtifactChecksumMismatch { kind, id, expected, actual } => write!(
                f,
                "{kind} `{id}` checksum mismatch: expected {expected}, computed {actual}"
            ),
            SemalumeError::InvalidManifest { kind, detail } => {
                write!(f, "invalid {kind} manifest: {detail}")
            }
            SemalumeError::UnsupportedManifestSchema { kind, got, supported } => write!(
                f,
                "unsupported {kind} schema_version {got} (this runtime supports {supported})"
            ),
            SemalumeError::RuntimeIncompatible { runtime, min, max } => {
                let mut range = String::new();
                if let Some(min) = min {
                    range.push_str(&format!(">={min}"));
                }
                if let Some(max) = max {
                    if !range.is_empty() {
                        range.push_str(", ");
                    }
                    range.push_str(&format!("<{max}"));
                }
                if range.is_empty() {
                    range.push_str("(any)");
                }
                write!(
                    f,
                    "runtime version {runtime} is outside the bundle runtime_compat range ({range}); install a Semalume runtime in this range"
                )
            }
            SemalumeError::VocabularyVersionMismatch { expected, actual } => write!(
                f,
                "vocabulary_version mismatch: manifest requires {expected}, loaded vocabulary is {actual}"
            ),
            SemalumeError::VersionConstraint { constraint, detail } => {
                write!(f, "invalid version constraint `{constraint}`: {detail}")
            }
            SemalumeError::LockMismatch { detail } => write!(f, "lockfile mismatch: {detail}"),
            SemalumeError::InvalidCanonical { detail } => {
                write!(f, "invalid canonical JSON: {detail}")
            }
        }
    }
}

impl std::error::Error for SemalumeError {}

impl SemalumeError {
    /// Stable machine-readable error code shared by every binding and CLI.
    pub fn code(&self) -> &'static str {
        match self {
            SemalumeError::Io(_) => "io",
            SemalumeError::Json(_) => "json",
            SemalumeError::ArtifactKind { .. } => "artifact_kind",
            SemalumeError::UnsupportedSchema { .. } => "unsupported_schema",
            SemalumeError::ChecksumMismatch { .. } => "checksum_mismatch",
            SemalumeError::GrammarPairing { .. } => "grammar_pairing",
            SemalumeError::UnknownEntry { .. } => "unknown_entry",
            SemalumeError::UnknownLanguage { .. } => "unknown_language",
            SemalumeError::MissingField { .. } => "missing_field",
            SemalumeError::ParseFailed { .. } => "parse_failed",
            SemalumeError::InvalidTheme { .. } => "invalid_theme",
            SemalumeError::InvalidLint { .. } => "invalid_lint",
            SemalumeError::InvalidDelegate { .. } => "invalid_delegate",
            SemalumeError::UnknownDocument { .. } => "unknown_document",
            SemalumeError::InvalidEdit { .. } => "invalid_edit",
            SemalumeError::UnsupportedEncoding { .. } => "unsupported_encoding",
            SemalumeError::ArtifactNotInstalled { .. } => "artifact_not_installed",
            SemalumeError::BlobChecksumMismatch { .. } => "blob_checksum_mismatch",
            SemalumeError::ArtifactChecksumMismatch { .. } => "artifact_checksum_mismatch",
            SemalumeError::InvalidManifest { .. } => "invalid_manifest",
            SemalumeError::UnsupportedManifestSchema { .. } => "unsupported_manifest_schema",
            SemalumeError::RuntimeIncompatible { .. } => "runtime_incompatible",
            SemalumeError::VocabularyVersionMismatch { .. } => "vocabulary_version_mismatch",
            SemalumeError::VersionConstraint { .. } => "version_constraint",
            SemalumeError::LockMismatch { .. } => "lock_mismatch",
            SemalumeError::InvalidCanonical { .. } => "invalid_canonical",
        }
    }

    /// Variant fields for the stable error payload.
    pub fn details(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            SemalumeError::Io(detail) | SemalumeError::Json(detail) => json!({ "detail": detail }),
            SemalumeError::ArtifactKind { expected, actual } => {
                json!({ "expected": expected, "actual": actual })
            }
            SemalumeError::UnsupportedSchema { got } => json!({ "got": got }),
            SemalumeError::ChecksumMismatch { stored, computed } => {
                json!({ "stored": stored, "computed": computed })
            }
            SemalumeError::GrammarPairing { detail }
            | SemalumeError::ParseFailed { detail }
            | SemalumeError::InvalidTheme { detail }
            | SemalumeError::InvalidLint { detail }
            | SemalumeError::InvalidDelegate { detail }
            | SemalumeError::InvalidEdit { detail }
            | SemalumeError::InvalidCanonical { detail } => json!({ "detail": detail }),
            SemalumeError::UnknownEntry { entry } => json!({ "entry": entry }),
            SemalumeError::UnknownLanguage { language } => json!({ "language": language }),
            SemalumeError::MissingField { field } => json!({ "field": field }),
            SemalumeError::UnknownDocument { uri } => json!({ "uri": uri }),
            SemalumeError::UnsupportedEncoding { encoding } => json!({ "encoding": encoding }),
            SemalumeError::ArtifactNotInstalled {
                kind,
                id,
                version,
                command,
            } => json!({
                "kind": kind,
                "id": id,
                "version": version,
                "command": command,
            }),
            SemalumeError::BlobChecksumMismatch {
                path,
                expected,
                actual,
            } => json!({ "path": path, "expected": expected, "actual": actual }),
            SemalumeError::ArtifactChecksumMismatch {
                kind,
                id,
                expected,
                actual,
            } => json!({
                "kind": kind,
                "id": id,
                "expected": expected,
                "actual": actual,
            }),
            SemalumeError::InvalidManifest { kind, detail } => {
                json!({ "kind": kind, "detail": detail })
            }
            SemalumeError::UnsupportedManifestSchema {
                kind,
                got,
                supported,
            } => json!({ "kind": kind, "got": got, "supported": supported }),
            SemalumeError::RuntimeIncompatible { runtime, min, max } => {
                json!({ "runtime": runtime, "min": min, "max": max })
            }
            SemalumeError::VocabularyVersionMismatch { expected, actual } => {
                json!({ "expected": expected, "actual": actual })
            }
            SemalumeError::VersionConstraint { constraint, detail } => {
                json!({ "constraint": constraint, "detail": detail })
            }
            SemalumeError::LockMismatch { detail } => json!({ "detail": detail }),
        }
    }

    /// Stable JSON error payload emitted by bindings and the CLI.
    pub fn payload(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": ERROR_SCHEMA_VERSION,
            "code": self.code(),
            "message": self.to_string(),
            "details": self.details(),
        })
    }

    /// Serialized JSON form of [`Self::payload`].
    pub fn payload_json(&self) -> String {
        self.payload().to_string()
    }
}

impl From<std::io::Error> for SemalumeError {
    fn from(value: std::io::Error) -> Self {
        SemalumeError::Io(value.to_string())
    }
}

impl From<serde_json::Error> for SemalumeError {
    fn from(value: serde_json::Error) -> Self {
        SemalumeError::Json(value.to_string())
    }
}

pub type Result<T> = std::result::Result<T, SemalumeError>;
