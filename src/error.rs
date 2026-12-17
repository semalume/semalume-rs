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
    UnknownDocument { uri: String },
    InvalidEdit { detail: String },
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
            SemalumeError::UnknownDocument { uri } => write!(f, "unknown document: {uri}"),
            SemalumeError::InvalidEdit { detail } => write!(f, "invalid edit: {detail}"),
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
