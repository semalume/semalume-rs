//! Streaming semantic-token API for LLM output fences and live editor edits.
//!
//! [`StreamingTokenizer`] wraps [`IncrementalEngine`] for one document and
//! accepts chunks (`append`) or editor replacements (`replace`,
//! `replace_range`). After every update the retained token stream is
//! token-identical to tokenizing the accumulated text from scratch: the
//! incremental engine either proves a window splice or falls back to a full
//! tokenization.
//!
//! Sessions support cooperative cancellation, resumable checkpoints, and
//! recovery while incomplete constructs (open strings, comments, fences) are
//! pending — each update reports the current diagnostics and recovered tokens.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Result, SemalumeError};
use crate::incremental::{DocumentSnapshot, IncrementalEngine, TextChange};
use crate::position::PositionEncoding;
use crate::semtokens;
use crate::tokenize::{Lexicon, TokenStream};

pub const STREAMING_UPDATE_KIND: &str = "semalume.stream-update";
pub const STREAMING_CHECKPOINT_KIND: &str = "semalume.stream-checkpoint";
pub const STREAMING_SCHEMA_VERSION: &str = "1.0.0";

/// Result of one streaming update (append or replace).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamUpdate {
    pub kind: String,
    pub schema_version: String,
    pub uri: String,
    pub version: i64,
    pub byte_length: usize,
    /// `full`, `incremental`, `full-fallback`, or `memo-hit`.
    pub update: String,
    pub token_count: usize,
    pub diagnostic_count: usize,
}

impl StreamUpdate {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

/// Resumable, serializable streaming session state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamerCheckpoint {
    pub kind: String,
    pub schema_version: String,
    pub language: String,
    #[serde(default)]
    pub entry: Option<String>,
    pub uri: String,
    pub version: i64,
    pub text: String,
}

impl StreamerCheckpoint {
    /// Validates the checkpoint envelope (kind, schema, URI, language).
    pub fn validate(&self) -> Result<()> {
        if self.kind != STREAMING_CHECKPOINT_KIND {
            return Err(SemalumeError::InvalidManifest {
                kind: "semalume.stream-checkpoint".to_string(),
                detail: format!("unexpected kind {}", self.kind),
            });
        }
        if self.schema_version != STREAMING_SCHEMA_VERSION {
            return Err(SemalumeError::UnsupportedManifestSchema {
                kind: "semalume.stream-checkpoint".to_string(),
                got: self.schema_version.clone(),
                supported: STREAMING_SCHEMA_VERSION.to_string(),
            });
        }
        if self.language.trim().is_empty() {
            return Err(SemalumeError::InvalidManifest {
                kind: "semalume.stream-checkpoint".to_string(),
                detail: "checkpoint language is empty".to_string(),
            });
        }
        if self.uri.trim().is_empty() {
            return Err(SemalumeError::InvalidManifest {
                kind: "semalume.stream-checkpoint".to_string(),
                detail: "checkpoint uri is empty".to_string(),
            });
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|error| SemalumeError::Json(error.to_string()))
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let checkpoint: Self =
            serde_json::from_str(text).map_err(|error| SemalumeError::Json(error.to_string()))?;
        checkpoint.validate()?;
        Ok(checkpoint)
    }
}

/// Chunk-oriented semantic tokenizer for one document.
pub struct StreamingTokenizer {
    engine: IncrementalEngine,
    uri: String,
    started: bool,
    cancelled: bool,
}

impl StreamingTokenizer {
    /// Creates a streaming session over `language` from `lexicon`.
    pub fn new(lexicon: Lexicon, language: &str, entry: Option<&str>) -> Self {
        Self::with_uri(lexicon, language, entry, default_uri(language))
    }

    /// Creates a streaming session bound to an explicit URI.
    pub fn with_uri(
        lexicon: Lexicon,
        language: &str,
        entry: Option<&str>,
        uri: impl Into<String>,
    ) -> Self {
        let mut engine = IncrementalEngine::new(lexicon, language, entry);
        engine.defer_cst();
        Self {
            engine,
            uri: uri.into(),
            started: false,
            cancelled: false,
        }
    }

    /// Wraps an existing incremental engine over `uri` (used by adapters that
    /// own an engine, such as SMP).
    pub fn from_engine(mut engine: IncrementalEngine, uri: impl Into<String>) -> Self {
        engine.defer_cst();
        let uri = uri.into();
        let started = engine.document(&uri).is_some();
        Self {
            engine,
            uri,
            started,
            cancelled: false,
        }
    }

    /// Returns the underlying incremental engine.
    pub fn into_engine(self) -> IncrementalEngine {
        self.engine
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn language(&self) -> &str {
        self.engine.language()
    }

    pub fn entry(&self) -> Option<&str> {
        self.engine.entry()
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Cancels pending and subsequent updates until [`Self::reset_cancellation`].
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    /// Clears cancellation so the session can accept updates again.
    pub fn reset_cancellation(&mut self) {
        self.cancelled = false;
    }

    fn ensure_active(&self) -> Result<()> {
        if self.cancelled {
            return Err(SemalumeError::InvalidEdit {
                detail: "streaming session cancelled".to_string(),
            });
        }
        Ok(())
    }

    /// Current accumulated text (empty before the first update).
    pub fn text(&self) -> &str {
        self.engine
            .document(&self.uri)
            .map(|document| document.text.as_str())
            .unwrap_or("")
    }

    /// Current document snapshot, if any update has been applied.
    pub fn document(&self) -> Option<&DocumentSnapshot> {
        self.engine.document(&self.uri)
    }

    /// Current token stream, if any update has been applied.
    pub fn tokens(&self) -> Option<&TokenStream> {
        self.document().map(|document| document.stream.as_ref())
    }

    /// Full LSP semantic-token data for the current text.
    pub fn semantic_tokens(&self, encoding: PositionEncoding) -> Result<Vec<u32>> {
        if !self.started {
            return Ok(Vec::new());
        }
        self.engine.semantic_tokens_full(&self.uri, encoding)
    }

    /// Appends `chunk` to the accumulated text and returns the update summary.
    pub fn append(&mut self, chunk: &str) -> Result<StreamUpdate> {
        self.ensure_active()?;
        if !self.started {
            return self.open_text(chunk);
        }
        let end = self.text().len();
        self.apply_change(TextChange {
            start: end,
            end,
            text: chunk.to_string(),
        })
    }

    /// Appends `chunk` unless `cancelled` is set before the update starts.
    pub fn append_with_cancel(&mut self, chunk: &str, cancelled: &AtomicBool) -> Result<StreamUpdate> {
        if cancelled.load(Ordering::Relaxed) {
            self.cancelled = true;
        }
        self.append(chunk)
    }

    /// Replaces the whole accumulated text with `text`.
    pub fn replace(&mut self, text: &str) -> Result<StreamUpdate> {
        self.ensure_active()?;
        if !self.started {
            return self.open_text(text);
        }
        let end = self.text().len();
        self.apply_change(TextChange {
            start: 0,
            end,
            text: text.to_string(),
        })
    }

    /// Applies one editor-style replacement on UTF-8 byte offsets.
    pub fn replace_range(&mut self, start: usize, end: usize, text: &str) -> Result<StreamUpdate> {
        self.ensure_active()?;
        if !self.started {
            if start != 0 || end != 0 {
                return Err(SemalumeError::InvalidEdit {
                    detail: format!(
                        "replace_range {start}..{end} on an empty unopened stream"
                    ),
                });
            }
            return self.open_text(text);
        }
        self.apply_change(TextChange {
            start,
            end,
            text: text.to_string(),
        })
    }

    fn open_text(&mut self, text: &str) -> Result<StreamUpdate> {
        let snapshot = self.engine.open(&self.uri, 1, text)?;
        self.started = true;
        Ok(self.update_from_snapshot(&snapshot, "full"))
    }

    fn apply_change(&mut self, change: TextChange) -> Result<StreamUpdate> {
        let version = self
            .engine
            .document(&self.uri)
            .map(|document| document.version + 1)
            .unwrap_or(1);
        let snapshot = self.engine.change(&self.uri, version, &[change])?;
        Ok(self.update_from_snapshot(&snapshot, &snapshot.last_update.clone()))
    }

    fn update_from_snapshot(&self, snapshot: &DocumentSnapshot, update: &str) -> StreamUpdate {
        StreamUpdate {
            kind: STREAMING_UPDATE_KIND.to_string(),
            schema_version: STREAMING_SCHEMA_VERSION.to_string(),
            uri: snapshot.uri.clone(),
            version: snapshot.version,
            byte_length: snapshot.text.len(),
            update: update.to_string(),
            token_count: snapshot.stream.tokens.len(),
            diagnostic_count: snapshot.stream.diagnostics.len(),
        }
    }

    /// Captures resumable session state (text + version + language/entry).
    pub fn checkpoint(&self) -> StreamerCheckpoint {
        match self.engine.document(&self.uri) {
            Some(document) => StreamerCheckpoint {
                kind: STREAMING_CHECKPOINT_KIND.to_string(),
                schema_version: STREAMING_SCHEMA_VERSION.to_string(),
                language: document.language.clone(),
                entry: self.engine.entry().map(str::to_string),
                uri: document.uri.clone(),
                version: document.version,
                text: document.text.clone(),
            },
            None => StreamerCheckpoint {
                kind: STREAMING_CHECKPOINT_KIND.to_string(),
                schema_version: STREAMING_SCHEMA_VERSION.to_string(),
                language: self.engine.language().to_string(),
                entry: self.engine.entry().map(str::to_string),
                uri: self.uri.clone(),
                version: 0,
                text: String::new(),
            },
        }
    }

    /// Restores a streaming session from a validated checkpoint.
    pub fn resume(lexicon: Lexicon, checkpoint: &StreamerCheckpoint) -> Result<Self> {
        checkpoint.validate()?;
        let mut session = Self::with_uri(
            lexicon,
            &checkpoint.language,
            checkpoint.entry.as_deref(),
            checkpoint.uri.clone(),
        );
        if checkpoint.version > 0 || !checkpoint.text.is_empty() {
            let version = checkpoint.version.max(1);
            let snapshot = session
                .engine
                .open(&checkpoint.uri, version, &checkpoint.text)?;
            let _ = snapshot;
            session.started = true;
        }
        Ok(session)
    }

    /// Restores a session from checkpoint JSON.
    pub fn resume_json(lexicon: Lexicon, json: &str) -> Result<Self> {
        let checkpoint = StreamerCheckpoint::from_json(json)?;
        Self::resume(lexicon, &checkpoint)
    }

    /// Machine-readable geometry of the current stream state.
    pub fn state_value(&self) -> Value {
        let update = self.tokens().map(|stream| {
            json!({
                "token_count": stream.tokens.len(),
                "diagnostic_count": stream.diagnostics.len(),
                "entry": stream.entry,
                "language": stream.language,
            })
        });
        json!({
            "kind": "semalume.stream-state",
            "schema_version": STREAMING_SCHEMA_VERSION,
            "uri": self.uri,
            "language": self.engine.language(),
            "entry": self.engine.entry(),
            "started": self.started,
            "cancelled": self.cancelled,
            "version": self.document().map(|document| document.version).unwrap_or(0),
            "byte_length": self.text().len(),
            "stream": update,
        })
    }
}

fn default_uri(language: &str) -> String {
    format!("file:///stream.{}", language)
}

/// Convenience helper mirroring LSP semantic-token data for a stream update.
pub fn semantic_tokens_for_text(
    lexicon: &Lexicon,
    language: &str,
    entry: Option<&str>,
    text: &str,
    encoding: PositionEncoding,
) -> Result<Vec<u32>> {
    let stream = lexicon.tokenize(language, entry, text)?;
    Ok(semtokens::encode_full(&stream.tokens, text, encoding))
}
