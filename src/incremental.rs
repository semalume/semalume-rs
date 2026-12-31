//! Incremental model engine: versioned documents, content-addressed memoized
//! queries (Salsa-style invalidation), edit application with UTF-8 boundary
//! validation, and conservative windowed incremental tokenization that falls
//! back to full re-tokenization unless the window is proven stable.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cst::{self, Cst};
use crate::error::{Result, SemalumeError};
use crate::position::{LineIndex, PositionEncoding};
use crate::semantic_lint::LintDiagnostic;
use crate::semtokens;
use crate::tokenize::{Diagnostic, Lexicon, Token, TokenStream};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TextChange {
    /// Byte offset in the pre-change text.
    pub start: usize,
    /// Byte offset (exclusive) in the pre-change text.
    pub end: usize,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Copy)]
struct SpliceInfo {
    window_start: usize,
    window_old_end: usize,
    delta: isize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EngineStats {
    pub queries: u64,
    pub memo_hits: u64,
    pub memo_misses: u64,
    pub invalidations: u64,
    pub edits_applied: u64,
    pub incremental_updates: u64,
    pub memo_reuse_updates: u64,
    pub full_fallbacks: u64,
    pub expanded_windows: u64,
    pub window_verifications: u64,
    pub cst_incremental_updates: u64,
    pub cst_full_rebuilds: u64,
    pub diagnostic_memo_hits: u64,
}

#[derive(Debug, Clone)]
struct MemoEntry {
    stream: Arc<TokenStream>,
    cst: Option<Weak<Cst>>,
    revision: u64,
    last_used: u64,
    has_recovery: bool,
}

const MEMO_MAX_ENTRIES: usize = 16;
const MEMO_MAX_TOKENS: usize = 128 * 1024;

fn stream_has_recovery(stream: &TokenStream) -> bool {
    stream.tokens.iter().any(|token| {
        matches!(&*token.role, "invalid" | "unparsed")
            || token.modifiers.iter().any(|modifier| modifier == "recovered")
    }) || stream.diagnostics.iter().any(|diagnostic| {
        matches!(diagnostic.code.as_str(), "parse-recovery" | "parse-failed")
    })
}

#[derive(Debug, Clone)]
pub struct DocumentSnapshot {
    pub uri: String,
    pub language: String,
    pub version: i64,
    pub text: String,
    pub text_hash: String,
    pub revision: u64,
    pub stream: Arc<TokenStream>,
    pub last_update: String,
    pub cst: Option<Arc<Cst>>,
    has_recovery: bool,
}

/// Content-addressed incremental engine for one language pair.
/// Queries are keyed by `(language, entry, text_hash)`; artifact changes bump
/// the revision and invalidate every dependent memo entry.
pub struct IncrementalEngine {
    lexicon: Lexicon,
    language: String,
    entry: Option<String>,
    documents: HashMap<String, DocumentSnapshot>,
    memo: HashMap<String, MemoEntry>,
    memo_clock: u64,
    memo_tokens: usize,
    diagnostic_memo: HashMap<String, Vec<Diagnostic>>,
    revision: u64,
    stats: EngineStats,
    defer_cst: bool,
}

impl IncrementalEngine {
    pub fn new(lexicon: Lexicon, language: &str, entry: Option<&str>) -> Self {
        Self {
            lexicon,
            language: language.to_string(),
            entry: entry.map(str::to_string),
            documents: HashMap::new(),
            memo: HashMap::new(),
            memo_clock: 0,
            memo_tokens: 0,
            diagnostic_memo: HashMap::new(),
            revision: 1,
            stats: EngineStats::default(),
            defer_cst: false,
        }
    }

    /// Defers CST construction to [`Self::ensure_cst`] (used by streaming
    /// sessions that only consume tokens on every chunk).
    pub(crate) fn defer_cst(&mut self) {
        self.defer_cst = true;
    }

    pub fn language(&self) -> &str {
        &self.language
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn stats(&self) -> &EngineStats {
        &self.stats
    }

    pub fn lexicon(&self) -> &Lexicon {
        &self.lexicon
    }

    /// Consumes the engine and returns its lexicon (used by adapters that
    /// temporarily hand the lexicon to a streaming session).
    pub fn into_lexicon(self) -> Lexicon {
        self.lexicon
    }

    pub fn entry(&self) -> Option<&str> {
        self.entry.as_deref()
    }

    /// Restores a previously captured snapshot (used by SMP transactions).
    pub fn restore_document(&mut self, snapshot: DocumentSnapshot) {
        self.documents.insert(snapshot.uri.clone(), snapshot);
    }

    pub fn drop_document(&mut self, uri: &str) -> Option<DocumentSnapshot> {
        self.documents.remove(uri)
    }

    pub fn document(&self, uri: &str) -> Option<&DocumentSnapshot> {
        self.documents.get(uri)
    }

    /// Sorted URIs of every currently open document.
    pub fn document_uris(&self) -> Vec<String> {
        let mut uris: Vec<String> = self.documents.keys().cloned().collect();
        uris.sort();
        uris
    }

    pub fn memo_size(&self) -> usize {
        self.memo.len()
    }

    fn memo_insert(
        &mut self,
        hash: String,
        stream: Arc<TokenStream>,
        cst: Option<Weak<Cst>>,
        has_recovery: bool,
    ) {
        let tokens = stream.tokens.len();
        if let Some(existing) = self.memo.get_mut(&hash) {
            if existing.revision == self.revision {
                self.memo_tokens = self
                    .memo_tokens
                    .saturating_sub(existing.stream.tokens.len());
                existing.stream = stream;
                existing.cst = cst;
                existing.has_recovery = has_recovery;
                self.memo_clock = self.memo_clock.wrapping_add(1);
                existing.last_used = self.memo_clock;
                self.memo_tokens += tokens;
                return;
            }
        }
        while !self.memo.is_empty()
            && (self.memo.len() >= MEMO_MAX_ENTRIES
                || self.memo_tokens.saturating_add(tokens) > MEMO_MAX_TOKENS)
        {
            let oldest = self
                .memo
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            let Some(key) = oldest else { break };
            if let Some(removed) = self.memo.remove(&key) {
                self.memo_tokens = self
                    .memo_tokens
                    .saturating_sub(removed.stream.tokens.len());
            }
        }
        self.memo_clock = self.memo_clock.wrapping_add(1);
        self.memo.insert(
            hash,
            MemoEntry {
                stream,
                cst,
                revision: self.revision,
                last_used: self.memo_clock,
                has_recovery,
            },
        );
        self.memo_tokens += tokens;
    }

    /// Salsa-style invalidation: a changed grammar/classification (or other
    /// artifact revision) bumps the revision and drops every memoized query so
    /// the next request re-derives from the current artifacts.
    pub fn invalidate_artifacts(&mut self) {
        self.revision += 1;
        self.stats.invalidations += 1;
        self.memo.clear();
        self.memo_tokens = 0;
        self.diagnostic_memo.clear();
        for document in self.documents.values_mut() {
            document.cst = None;
        }
    }

    fn compute(&mut self, text: &str) -> Result<(Arc<TokenStream>, Option<Arc<Cst>>, bool)> {
        let hash = cst::text_hash(text);
        if let Some(entry) = self.memo.get_mut(&hash) {
            if entry.revision == self.revision {
                self.stats.memo_hits += 1;
                self.stats.queries += 1;
                self.memo_clock = self.memo_clock.wrapping_add(1);
                entry.last_used = self.memo_clock;
                return Ok((
                    Arc::clone(&entry.stream),
                    entry.cst.as_ref().and_then(Weak::upgrade),
                    entry.has_recovery,
                ));
            }
        }
        self.stats.memo_misses += 1;
        self.stats.queries += 1;
        let stream = Arc::new(
            self.lexicon
                .tokenize(&self.language, self.entry.as_deref(), text)?,
        );
        let has_recovery = stream_has_recovery(&stream);
        let built = if self.defer_cst {
            None
        } else {
            self.build_cst(&stream, text).map(Arc::new)
        };
        self.memo_insert(
            hash,
            Arc::clone(&stream),
            built.as_ref().map(Arc::downgrade),
            has_recovery,
        );
        Ok((stream, built, has_recovery))
    }

    fn build_cst(&self, stream: &TokenStream, text: &str) -> Option<Cst> {
        let language = self.lexicon.language(&self.language)?;
        let entry = stream.entry.clone();
        let (shape, complete) = if language.classification.delegate.is_some() {
            // Delegate-composed languages tokenize through sub-lexers; the
            // wrapper grammar's parse tree does not describe those tokens.
            (None, true)
        } else {
            match language.grammar.artifact.parse_shape(&entry, text) {
                Ok(shape) => (Some(shape), true),
                Err(_) => match language.grammar.artifact.parse_shape_recovering(&entry, text) {
                    Ok(envelope) => {
                        if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
                            (envelope.get("shape").cloned(), true)
                        } else {
                            (
                                envelope
                                    .get("shape")
                                    .cloned()
                                    .or_else(|| envelope.get("partial").cloned()),
                                false,
                            )
                        }
                    }
                    Err(_) => (None, false),
                },
            }
        };
        Some(cst::build(
            stream,
            text,
            shape.as_ref(),
            complete,
            Some(&language.classification),
        ))
    }

    pub fn open(&mut self, uri: &str, version: i64, text: &str) -> Result<DocumentSnapshot> {
        let (stream, built, has_recovery) = self.compute(text)?;
        let snapshot = DocumentSnapshot {
            uri: uri.to_string(),
            language: self.language.clone(),
            version,
            text: text.to_string(),
            text_hash: cst::text_hash(text),
            revision: self.revision,
            stream,
            last_update: "full".to_string(),
            cst: built,
            has_recovery,
        };
        self.documents.insert(uri.to_string(), snapshot.clone());
        Ok(snapshot)
    }

    pub fn close(&mut self, uri: &str) -> bool {
        self.documents.remove(uri).is_some()
    }

    /// Applies edits sequentially (each edit's offsets refer to the text
    /// produced by the previous edit, matching LSP `contentChanges`).
    pub fn change(
        &mut self,
        uri: &str,
        version: i64,
        changes: &[TextChange],
    ) -> Result<DocumentSnapshot> {
        let Some(mut previous) = self.documents.remove(uri) else {
            return Err(SemalumeError::UnknownDocument {
                uri: uri.to_string(),
            });
        };
        let mut new_text = previous.text.clone();
        for change in changes {
            if change.start > change.end
                || change.end > new_text.len()
                || !new_text.is_char_boundary(change.start)
                || !new_text.is_char_boundary(change.end)
            {
                let error = SemalumeError::InvalidEdit {
                    detail: format!(
                        "edit {}..{} is not a valid UTF-8 byte range in {} bytes",
                        change.start,
                        change.end,
                        new_text.len()
                    ),
                };
                self.documents.insert(uri.to_string(), previous);
                return Err(error);
            }
            new_text.replace_range(change.start..change.end, &change.text);
            self.stats.edits_applied += 1;
        }
        let new_hash = cst::text_hash(&new_text);
        if new_text == previous.text {
            let mut snapshot = previous;
            snapshot.version = version;
            self.documents.insert(uri.to_string(), snapshot.clone());
            return Ok(snapshot);
        }

        if let Some(entry) = self.memo.get_mut(&new_hash) {
            if entry.revision == self.revision {
                self.stats.memo_hits += 1;
                self.stats.queries += 1;
                self.stats.memo_reuse_updates += 1;
                let stream = Arc::clone(&entry.stream);
                let cst = entry.cst.as_ref().and_then(Weak::upgrade);
                let has_recovery = entry.has_recovery;
                self.memo_clock = self.memo_clock.wrapping_add(1);
                entry.last_used = self.memo_clock;
                let snapshot = DocumentSnapshot {
                    uri: uri.to_string(),
                    language: self.language.clone(),
                    version,
                    text: new_text,
                    text_hash: new_hash,
                    revision: self.revision,
                    stream,
                    last_update: "memo-hit".to_string(),
                    cst,
                    has_recovery,
                };
                self.documents.insert(uri.to_string(), snapshot.clone());
                return Ok(snapshot);
            }
        }

        let (changed_start, changed_old_end, changed_new_end) =
            diff_span(&previous.text, &new_text);
        let outcome = self.try_incremental(
            &previous,
            &new_text,
            changed_start,
            changed_old_end,
            changed_new_end,
        );
        let (stream, cst, last_update, has_recovery) = match outcome {
            Some((stream, splice)) => {
                self.stats.incremental_updates += 1;
                // Reusing the retained CST mutates it in place; drop any memo
                // weak reference to the previous text so a later revert to
                // that text cannot observe the mutated tree.
                if let Some(entry) = self.memo.get_mut(&previous.text_hash) {
                    entry.cst = None;
                }
                let reused = if self.lexicon.semantic_lint(&self.language).is_none() {
                    previous.cst.take().and_then(|previous_cst| {
                        let classification = self.lexicon.classification(&self.language);
                        match Arc::try_unwrap(previous_cst) {
                            Ok(owned) => crate::cst::splice_owned(
                                owned,
                                &stream,
                                &new_text,
                                splice.window_start,
                                splice.window_old_end,
                                splice.delta,
                                classification,
                            ),
                            Err(shared) => crate::cst::splice(
                                &shared,
                                &stream,
                                &new_text,
                                splice.window_start,
                                splice.window_old_end,
                                splice.delta,
                                classification,
                            ),
                        }
                    })
                } else {
                    None
                };
                if reused.is_some() {
                    self.stats.cst_incremental_updates += 1;
                }
                (
                    Arc::new(stream),
                    reused.map(Arc::new),
                    "incremental".to_string(),
                    false,
                )
            }
            None => {
                self.stats.full_fallbacks += 1;
                let (stream, built, has_recovery) = match self.compute(&new_text) {
                    Ok(value) => value,
                    Err(error) => {
                        self.documents.insert(uri.to_string(), previous);
                        return Err(error);
                    }
                };
                (stream, built, "full-fallback".to_string(), has_recovery)
            }
        };
        if last_update != "full-fallback" {
            self.memo_insert(
                new_hash.clone(),
                Arc::clone(&stream),
                cst.as_ref().map(Arc::downgrade),
                has_recovery,
            );
        }
        let snapshot = DocumentSnapshot {
            uri: uri.to_string(),
            language: self.language.clone(),
            version,
            text: new_text,
            text_hash: new_hash,
            revision: self.revision,
            stream,
            last_update,
            cst,
            has_recovery,
        };
        self.documents.insert(uri.to_string(), snapshot.clone());
        Ok(snapshot)
    }

    /// Returns the CST for the document, deriving and caching it lazily after
    /// an incremental update.
    pub fn ensure_cst(&mut self, uri: &str) -> Result<Arc<Cst>> {
        let Some(document) = self.documents.get(uri).cloned() else {
            return Err(SemalumeError::UnknownDocument {
                uri: uri.to_string(),
            });
        };
        if let Some(cst) = &document.cst {
            return Ok(Arc::clone(cst));
        }
        self.stats.cst_full_rebuilds += 1;
        let built = Arc::new(
            self.build_cst(&document.stream, &document.text)
                .ok_or_else(|| SemalumeError::UnknownLanguage {
                    language: self.language.clone(),
                })?,
        );
        if let Some(entry) = self.memo.get_mut(&document.text_hash) {
            entry.cst = Some(Arc::downgrade(&built));
        }
        if let Some(snapshot) = self.documents.get_mut(uri) {
            snapshot.cst = Some(Arc::clone(&built));
        }
        Ok(built)
    }

    /// Evaluates the semantic-lint profile attached to the language (if any)
    /// against the document's lossless CST, rebuilding the CST lazily.
    pub fn semantic_diagnostics(&mut self, uri: &str) -> Vec<LintDiagnostic> {
        let Some(document) = self.documents.get(uri).cloned() else {
            return Vec::new();
        };
        let Some(lint) = self.lexicon.semantic_lint(&self.language).cloned() else {
            return Vec::new();
        };
        let Ok(cst) = self.ensure_cst(uri) else {
            return Vec::new();
        };
        lint.evaluate(&cst, &document.text)
    }

    /// Merged diagnostics for a document: stream diagnostics plus structured
    /// semantic-lint diagnostics produced by the loaded declarative profile.
    pub fn diagnostics(&mut self, uri: &str) -> Vec<Diagnostic> {
        let Some(document) = self.documents.get(uri).cloned() else {
            return Vec::new();
        };
        if let Some(cached) = self.diagnostic_memo.get(&document.text_hash) {
            self.stats.diagnostic_memo_hits += 1;
            return cached.clone();
        }
        let mut out = document.stream.diagnostics.clone();
        let lint = self.semantic_diagnostics(uri);
        if lint.is_empty() {
            if self.diagnostic_memo.len() >= 64 {
                self.diagnostic_memo.clear();
            }
            self.diagnostic_memo.insert(document.text_hash.clone(), out.clone());
            return out;
        }
        let index = LineIndex::new(&document.text);
        for item in lint {
            let start = item.start.min(document.text.len());
            let end = item.end.min(document.text.len());
            let start_pos = index.position_of(&document.text, start, PositionEncoding::Utf32);
            let end_pos = index.position_of(&document.text, end, PositionEncoding::Utf32);
            out.push(Diagnostic {
                code: item.code,
                severity: item.severity,
                message: item.message,
                offset: Some(start),
                end_offset: Some(end),
                rule: Some(item.rule),
                line: Some(start_pos.line as usize + 1),
                column: Some(start_pos.character as usize + 1),
                end_line: Some(end_pos.line as usize + 1),
                end_column: Some(end_pos.character as usize + 1),
            });
        }
        if self.diagnostic_memo.len() >= 64 {
            self.diagnostic_memo.clear();
        }
        self.diagnostic_memo.insert(document.text_hash.clone(), out.clone());
        out
    }

    pub fn semantic_tokens_full(&self, uri: &str, encoding: PositionEncoding) -> Result<Vec<u32>> {
        let document = self
            .documents
            .get(uri)
            .ok_or_else(|| SemalumeError::UnknownDocument { uri: uri.to_string() })?;
        Ok(semtokens::encode_full(&document.stream.tokens, &document.text, encoding))
    }

    pub fn semantic_tokens_range(
        &self,
        uri: &str,
        encoding: PositionEncoding,
        start_offset: usize,
        end_offset: usize,
    ) -> Result<Vec<u32>> {
        let document = self
            .documents
            .get(uri)
            .ok_or_else(|| SemalumeError::UnknownDocument { uri: uri.to_string() })?;
        Ok(semtokens::encode_range(
            &document.stream.tokens,
            &document.text,
            encoding,
            start_offset,
            end_offset,
        ))
    }

    pub fn semantic_tokens_delta(
        &self,
        uri: &str,
        encoding: PositionEncoding,
        previous: &[u32],
    ) -> Result<Vec<semtokens::SemanticTokensEdit>> {
        let current = self.semantic_tokens_full(uri, encoding)?;
        Ok(semtokens::delta(previous, &current))
    }

    /// Conservative windowed incremental tokenization. Returns `None` when a
    /// safe splice cannot be proven (caller falls back to a full tokenize).
    fn try_incremental(
        &mut self,
        previous: &DocumentSnapshot,
        new_text: &str,
        changed_start: usize,
        changed_old_end: usize,
        _changed_new_end: usize,
    ) -> Option<(TokenStream, SpliceInfo)> {
        let old_text = &previous.text;
        if old_text.is_empty() || new_text.is_empty() {
            return None;
        }
        let delta: isize = new_text.len() as isize - old_text.len() as isize;
        // Pure suffix append: standalone line/delimiter window proofs are
        // usually invalid for a partial top-level construct and their
        // verification tokenization can cost more than one direct full
        // tokenize, so fall back immediately (streaming stays linear in the
        // number of chunks rather than attempting doomed window proofs).
        if changed_start == old_text.len() && changed_old_end == old_text.len() {
            return None;
        }
        let anchor = changed_start.min(old_text.len());
        let line_start = old_text[..anchor]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let old_end_anchor = changed_old_end.min(old_text.len());
        let line_end = old_text[old_end_anchor..]
            .find('\n')
            .map(|index| old_end_anchor + index + 1)
            .unwrap_or(old_text.len());

        // Try the line-aligned window first, then progressively enclosing
        // delimiter pairs. Single-line documents have only one line, so a
        // delimiter pair (for example one JSON object in a large array) is the
        // window that can be proven stable without re-tokenizing the document.
        let mut candidates: Vec<(usize, usize)> = vec![(line_start, line_end)];
        for pair in delimiter_window_candidates(old_text, changed_start, changed_old_end) {
            if !candidates.contains(&pair) {
                candidates.push(pair);
            }
        }
        let mut tried: Vec<(usize, usize)> = Vec::new();
        for (mut window_start, mut window_old_end) in candidates {
            // Expand until no old token crosses either window boundary. Tokens
            // are sorted by offset, so binary search locates each boundary in
            // O(log tokens) instead of scanning the whole stream.
            let mut expansions = 0usize;
            loop {
                let mut changed = false;
                let before_start = previous
                    .stream
                    .tokens
                    .partition_point(|token| token.offset < window_start);
                if before_start > 0 {
                    let token = &previous.stream.tokens[before_start - 1];
                    if token.offset + token.length > window_start {
                        window_start = token.offset;
                        changed = true;
                    }
                }
                let before_end = previous
                    .stream
                    .tokens
                    .partition_point(|token| token.offset < window_old_end);
                if before_end > 0 {
                    let token = &previous.stream.tokens[before_end - 1];
                    if token.offset + token.length > window_old_end {
                        window_old_end = token.offset + token.length;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
                expansions += 1;
                if expansions > 64 {
                    return None;
                }
            }
            if window_start == 0 && window_old_end == old_text.len() {
                continue;
            }
            if tried.contains(&(window_start, window_old_end)) {
                continue;
            }
            tried.push((window_start, window_old_end));
            if let Some(result) = self.splice_window(
                previous,
                new_text,
                window_start,
                window_old_end,
                delta,
            ) {
                return Some(result);
            }
        }
        None
    }

    fn splice_window(
        &mut self,
        previous: &DocumentSnapshot,
        new_text: &str,
        window_start: usize,
        window_old_end: usize,
        delta: isize,
    ) -> Option<(TokenStream, SpliceInfo)> {
        let old_text = &previous.text;
        let window_new_end =
            (window_old_end as isize + delta).clamp(0, new_text.len() as isize) as usize;
        if !old_text.is_char_boundary(window_start)
            || !old_text.is_char_boundary(window_old_end)
            || !new_text.is_char_boundary(window_start)
            || !new_text.is_char_boundary(window_new_end)
        {
            return None;
        }
        let old_window = old_text.get(window_start..window_old_end)?;
        let new_window = new_text.get(window_start..window_new_end)?;
        if old_window == new_window {
            return None;
        }

        // Prove boundary stability: tokenizing the old window standalone must
        // reproduce the old tokens restricted to the window.
        let expected_start = previous
            .stream
            .tokens
            .partition_point(|token| token.offset < window_start);
        let expected = &previous.stream.tokens[expected_start..];
        let expected_count = expected
            .iter()
            .position(|token| token.offset + token.length > window_old_end)
            .unwrap_or(expected.len());
        let verify = self
            .lexicon
            .tokenize(&self.language, self.entry.as_deref(), old_window)
            .ok()?;
        self.stats.window_verifications += 1;
        if verify.tokens.len() != expected_count {
            self.stats.expanded_windows += 1;
            return None;
        }
        for (local, original) in verify.tokens.iter().zip(expected[..expected_count].iter()) {
            if local.offset + window_start != original.offset
                || local.length != original.length
                || local.role != original.role
                || local.modifiers != original.modifiers
            {
                self.stats.expanded_windows += 1;
                return None;
            }
        }

        let new_tokens = self
            .lexicon
            .tokenize(&self.language, self.entry.as_deref(), new_window)
            .ok()?;
        // When the previous document was clean, an edit that introduces
        // recovery tokens can make the full-document parse fail outside the
        // window too (recovery spans are context-sensitive): fall back.
        if previous.has_recovery || stream_has_recovery(&new_tokens) {
            return None;
        }
        // Splice: unchanged prefix tokens, re-tokenized window, shifted suffix.
        let prefix_end = previous
            .stream
            .tokens
            .partition_point(|token| token.offset + token.length <= window_start);
        let suffix_start = previous
            .stream
            .tokens
            .partition_point(|token| token.offset < window_old_end);
        let mut tokens: Vec<Token> = Vec::with_capacity(
            prefix_end + new_tokens.tokens.len() + previous.stream.tokens.len() - suffix_start,
        );
        tokens.extend_from_slice(&previous.stream.tokens[..prefix_end]);
        tokens.extend(new_tokens.tokens.iter().cloned().map(|mut shifted| {
            shifted.offset += window_start;
            shifted
        }));
        tokens.extend(
            previous.stream.tokens[suffix_start..]
                .iter()
                .cloned()
                .map(|mut shifted| {
                    shifted.offset = (shifted.offset as isize + delta) as usize;
                    shifted
                }),
        );
        // Diagnostics: prefix + window + suffix, offsets shifted.
        let mut diagnostics: Vec<Diagnostic> = Vec::with_capacity(
            previous.stream.diagnostics.len() + new_tokens.diagnostics.len(),
        );
        for diagnostic in &previous.stream.diagnostics {
            if let Some(offset) = diagnostic.offset {
                if offset + 0 < window_start {
                    diagnostics.push(diagnostic.clone());
                }
            } else {
                diagnostics.push(diagnostic.clone());
            }
        }
        for diagnostic in &new_tokens.diagnostics {
            let mut copy = diagnostic.clone();
            if let Some(offset) = copy.offset {
                copy.offset = Some(offset + window_start);
            }
            diagnostics.push(copy);
        }
        for diagnostic in &previous.stream.diagnostics {
            if let Some(offset) = diagnostic.offset {
                if offset >= window_old_end {
                    let mut copy = diagnostic.clone();
                    copy.offset = Some((offset as isize + delta) as usize);
                    diagnostics.push(copy);
                }
            }
        }
        let mut stream = TokenStream {
            language: previous.language.clone(),
            entry: previous.stream.entry.clone(),
            tokens,
            diagnostics,
        };
        refresh_spliced_positions(
            &mut stream,
            old_text,
            new_text,
            window_start,
            window_old_end,
            window_new_end,
            prefix_end,
            new_tokens.tokens.len(),
        );
        // A splice is only valid if the resulting stream covers the new text.
        if !stream.reconstructs(new_text) {
            return None;
        }
        Some((
            stream,
            SpliceInfo {
                window_start,
                window_old_end,
                delta,
            },
        ))
    }

    pub fn memo_json(&self) -> Value {
        json!({
            "revision": self.revision,
            "entries": self.memo.len(),
            "documents": self.documents.len(),
            "stats": self.stats,
        })
    }
}

/// Common prefix/suffix diff: returns (start, old_end, new_end) where the
/// changed span lives in old/new text.
pub fn diff_span(old_text: &str, new_text: &str) -> (usize, usize, usize) {
    let old_bytes = old_text.as_bytes();
    let new_bytes = new_text.as_bytes();
    let limit = old_bytes.len().min(new_bytes.len());
    let mut prefix = 0usize;
    while prefix < limit && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old_text.is_char_boundary(prefix) || !new_text.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let mut suffix = 0usize;
    while suffix < old_bytes.len() - prefix
        && suffix < new_bytes.len() - prefix
        && old_bytes[old_bytes.len() - 1 - suffix] == new_bytes[new_bytes.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!old_text.is_char_boundary(old_bytes.len() - suffix)
            || !new_text.is_char_boundary(new_bytes.len() - suffix))
    {
        suffix -= 1;
    }
    (
        prefix,
        old_bytes.len() - suffix,
        new_bytes.len() - suffix,
    )
}

fn delimiter_window_candidates(
    text: &str,
    changed_start: usize,
    changed_old_end: usize,
) -> Vec<(usize, usize)> {
    let mut stack: Vec<(u8, usize)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (index, &byte) in text.as_bytes().iter().enumerate() {
        match byte {
            b'{' | b'[' | b'(' => stack.push((byte, index)),
            b'}' | b']' | b')' => {
                let opening = match byte {
                    b'}' => b'{',
                    b']' => b'[',
                    b')' => b'(',
                    _ => unreachable!(),
                };
                if let Some(position) = stack.iter().rposition(|&(open, _)| open == opening) {
                    let (_, start) = stack[position];
                    stack.truncate(position);
                    if start <= changed_start && changed_old_end <= index + 1 {
                        pairs.push((start, index + 1));
                    }
                }
            }
            _ => {}
        }
    }
    pairs.sort_by_key(|&(start, end)| end - start);
    pairs.truncate(32);
    pairs
}

fn advance_position(text: &str, line: &mut usize, column: &mut usize) {
    for ch in text.chars() {
        if ch == '\n' {
            *line += 1;
            *column = 0;
        } else {
            *column += 1;
        }
    }
}

/// Updates only the positions affected by a windowed splice: the prefix keeps
/// its positions, the window tokens are placed by scanning the replacement
/// window once, and the suffix positions shift by the window's line/column
/// delta instead of rescanning the whole document.
#[allow(clippy::too_many_arguments)]
fn refresh_spliced_positions(
    stream: &mut TokenStream,
    old_text: &str,
    new_text: &str,
    window_start: usize,
    window_old_end: usize,
    window_new_end: usize,
    prefix_end: usize,
    window_token_count: usize,
) {
    if !stream.diagnostics.is_empty() {
        refresh_positions(stream, new_text);
        return;
    }
    let mut line = 0usize;
    let mut column = 0usize;
    if prefix_end > 0 {
        let previous = &stream.tokens[prefix_end - 1];
        line = previous.line.saturating_sub(1);
        column = previous.column.saturating_sub(1);
        let cursor = previous.offset.min(window_start);
        advance_position(&old_text[cursor..window_start], &mut line, &mut column);
    } else if window_start > 0 {
        advance_position(&old_text[..window_start], &mut line, &mut column);
    }
    let (start_line, start_column) = (line, column);
    let old_window = &old_text[window_start..window_old_end];
    let new_window = &new_text[window_start..window_new_end];
    let mut old_line = line;
    let mut old_column = column;
    advance_position(old_window, &mut old_line, &mut old_column);
    let mut new_line = start_line;
    let mut new_column = start_column;
    let mut cursor = 0usize;
    let new_end = prefix_end + window_token_count;
    for token in &mut stream.tokens[prefix_end..new_end] {
        let local_offset = token.offset.saturating_sub(window_start).min(new_window.len());
        if local_offset >= cursor {
            advance_position(&new_window[cursor..local_offset], &mut new_line, &mut new_column);
            cursor = local_offset;
        }
        token.line = new_line + 1;
        token.column = new_column + 1;
    }
    advance_position(&new_window[cursor..], &mut new_line, &mut new_column);
    let (new_end_line, new_end_column) = (new_line, new_column);
    let line_delta = new_end_line as isize - old_line as isize;
    for token in &mut stream.tokens[new_end..] {
        let token_line = token.line.saturating_sub(1);
        let token_column = token.column.saturating_sub(1);
        if token_line == old_line {
            let adjusted =
                new_end_column as isize + (token_column as isize - old_column as isize);
            token.line = new_end_line + 1;
            token.column = adjusted.max(0) as usize + 1;
        } else {
            token.line = (token_line as isize + line_delta).max(0) as usize + 1;
            token.column = token_column + 1;
        }
    }
}

fn refresh_positions(stream: &mut TokenStream, text: &str) {
    let index = LineIndex::new(text);
    let sorted = stream
        .tokens
        .windows(2)
        .all(|pair| pair[0].offset <= pair[1].offset);
    if sorted {
        // Tokens are ordered by offset, so one forward scan over the text
        // computes every line/column without re-walking each line per token.
        let mut cursor = 0usize;
        let mut line = 0usize;
        let mut column = 0usize;
        for token in &mut stream.tokens {
            let offset = token.offset.min(text.len());
            if offset >= cursor && text.is_char_boundary(offset) {
                for ch in text[cursor..offset].chars() {
                    if ch == '\n' {
                        line += 1;
                        column = 0;
                    } else {
                        column += 1;
                    }
                }
                cursor = offset;
                token.line = line + 1;
                token.column = column + 1;
            } else {
                let position = index.position_of(text, offset, PositionEncoding::Utf32);
                token.line = position.line as usize + 1;
                token.column = position.character as usize + 1;
            }
        }
    } else {
        for token in &mut stream.tokens {
            let position = index.position_of(text, token.offset, PositionEncoding::Utf32);
            token.line = position.line as usize + 1;
            token.column = position.character as usize + 1;
        }
    }
    for diagnostic in &mut stream.diagnostics {
        if let Some(offset) = diagnostic.offset {
            let position = index.position_of(text, offset, PositionEncoding::Utf32);
            diagnostic.line = Some(position.line as usize + 1);
            diagnostic.column = Some(position.character as usize + 1);
        }
    }
}
