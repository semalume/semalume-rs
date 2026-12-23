use std::fmt;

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
