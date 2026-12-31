//! Tokenization: PARG parse tree -> total-coverage semantic token stream.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::Value;

use crate::artifact::{
    verify_pairing, ClassificationArtifact, Delegate, Embed, LanguageRef, LoadedGrammar,
};
use crate::error::{Result, SemalumeError};
use crate::semantic_lint::SemanticLintArtifact;
use crate::semantic_overlay::SemanticOverlayArtifact;
use crate::semantic_index::SemanticOverlay;

/// Maximum nesting depth for delegate composition (guards against cycles).
pub(crate) const MAX_DELEGATE_DEPTH: usize = 8;

/// Byte length + role of a composed token (before final offsets/positions
/// are assigned). Used by the `do_insertions` merge and the delegation
/// buffering algorithms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoleToken {
    pub length: usize,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub offset: usize,
    pub length: usize,
    pub line: usize,
    pub column: usize,
    pub role: Arc<str>,
    pub modifiers: Vec<String>,
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diagnostic {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub offset: Option<usize>,
    /// Exclusive end byte offset (present for semantic-lint diagnostics).
    pub end_offset: Option<usize>,
    /// Stable rule identifier (present for declarative semantic-lint
    /// diagnostics; equals the profile rule code).
    pub rule: Option<String>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub end_line: Option<usize>,
    pub end_column: Option<usize>,
}

impl Diagnostic {
    pub fn to_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("code".to_string(), Value::String(self.code.clone()));
        map.insert("severity".to_string(), Value::String(self.severity.clone()));
        map.insert("message".to_string(), Value::String(self.message.clone()));
        if let Some(rule) = &self.rule {
            map.insert("rule".to_string(), Value::String(rule.clone()));
        }
        if let Some(offset) = self.offset {
            map.insert("offset".to_string(), Value::from(offset as u64));
            map.insert("start".to_string(), Value::from(offset as u64));
        }
        if let Some(end) = self.end_offset {
            map.insert("endOffset".to_string(), Value::from(end as u64));
            map.insert("end".to_string(), Value::from(end as u64));
        }
        if let Some(line) = self.line {
            map.insert("line".to_string(), Value::from(line as u64));
        }
        if let Some(column) = self.column {
            map.insert("column".to_string(), Value::from(column as u64));
        }
        if let Some(line) = self.end_line {
            map.insert("endLine".to_string(), Value::from(line as u64));
        }
        if let Some(column) = self.end_column {
            map.insert("endColumn".to_string(), Value::from(column as u64));
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone)]
pub struct TokenStream {
    pub language: String,
    pub entry: String,
    pub tokens: Vec<Token>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Tokenization backend selection for [`Lexicon::tokenize_with_backend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenizeBackend {
    /// Use a compiled fast path when available, otherwise the interpreter.
    Auto,
    /// Always use the PARG interpreter.
    Interpreter,
    /// Require a compiled fast path and fail when none covers the request.
    Compiled,
}

impl TokenStream {
    pub fn to_value(&self) -> Value {
        let tokens = self
            .tokens
            .iter()
            .map(|token| {
                let mut map = serde_json::Map::new();
                map.insert("offset".to_string(), Value::from(token.offset as u64));
                map.insert("length".to_string(), Value::from(token.length as u64));
                map.insert("line".to_string(), Value::from(token.line as u64));
                map.insert("column".to_string(), Value::from(token.column as u64));
                map.insert("role".to_string(), Value::String(token.role.to_string()));
                map.insert(
                    "modifiers".to_string(),
                    Value::Array(token.modifiers.iter().cloned().map(Value::String).collect()),
                );
                if let Some(language) = &token.language {
                    map.insert("language".to_string(), Value::String(language.clone()));
                }
                Value::Object(map)
            })
            .collect();
        let diagnostics = self.diagnostics.iter().map(Diagnostic::to_value).collect();
        let mut map = serde_json::Map::new();
        map.insert("language".to_string(), Value::String(self.language.clone()));
        map.insert("entry".to_string(), Value::String(self.entry.clone()));
        map.insert("tokens".to_string(), Value::Array(tokens));
        map.insert("diagnostics".to_string(), Value::Array(diagnostics));
        Value::Object(map)
    }

    /// Canonical JSON encoding (sorted object keys, no insignificant
    /// whitespace) written directly without building a `serde_json::Value`
    /// DOM, keeping cold-start memory and latency bounded for large streams.
    pub fn canonical_json(&self) -> String {
        let mut out =
            String::with_capacity(64 + self.tokens.len() * 96 + self.diagnostics.len() * 96);
        write_token_stream_json(self, &mut out);
        out
    }

    /// Writes the same canonical JSON encoding to an I/O sink in bounded
    /// buffered chunks, avoiding a full-document temporary string for large
    /// token streams.
    pub fn write_canonical_json<W: std::io::Write>(&self, writer: &mut W) -> std::io::Result<()> {
        let mut sink = BufferedJsonSink::new(writer);
        write_token_stream_json(self, &mut sink);
        sink.finish()
    }

    pub fn reconstructs(&self, input: &str) -> bool {
        let mut cursor = 0usize;
        for token in &self.tokens {
            if token.offset != cursor {
                return false;
            }
            cursor += token.length;
        }
        cursor == input.len()
    }
}

trait JsonSink {
    fn push_str(&mut self, text: &str);
    fn push_byte(&mut self, byte: u8);
    fn push_bytes(&mut self, bytes: &[u8]);
}

impl JsonSink for String {
    fn push_str(&mut self, text: &str) {
        String::push_str(self, text);
    }

    fn push_byte(&mut self, byte: u8) {
        debug_assert!(byte.is_ascii());
        self.push(byte as char);
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.is_ascii());
        for &byte in bytes {
            self.push(byte as char);
        }
    }
}

const JSON_SINK_CHUNK: usize = 64 * 1024;

struct BufferedJsonSink<'a, W: std::io::Write> {
    writer: &'a mut W,
    buffer: Vec<u8>,
    error: Option<std::io::Error>,
}

impl<'a, W: std::io::Write> BufferedJsonSink<'a, W> {
    fn new(writer: &'a mut W) -> Self {
        Self {
            writer,
            buffer: Vec::with_capacity(JSON_SINK_CHUNK),
            error: None,
        }
    }

    fn maybe_flush(&mut self) {
        if self.error.is_none() && self.buffer.len() >= JSON_SINK_CHUNK {
            if let Err(error) = self.writer.write_all(&self.buffer) {
                self.error = Some(error);
            }
            self.buffer.clear();
        }
    }

    fn finish(mut self) -> std::io::Result<()> {
        if self.error.is_none() && !self.buffer.is_empty() {
            if let Err(error) = self.writer.write_all(&self.buffer) {
                self.error = Some(error);
            }
        }
        match self.error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl<W: std::io::Write> JsonSink for BufferedJsonSink<'_, W> {
    fn push_str(&mut self, text: &str) {
        if self.error.is_some() {
            return;
        }
        self.buffer.extend_from_slice(text.as_bytes());
        self.maybe_flush();
    }

    fn push_byte(&mut self, byte: u8) {
        if self.error.is_some() {
            return;
        }
        self.buffer.push(byte);
        self.maybe_flush();
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.error.is_some() {
            return;
        }
        self.buffer.extend_from_slice(bytes);
        self.maybe_flush();
    }
}

fn push_usize<S: JsonSink + ?Sized>(value: usize, sink: &mut S) {
    let mut digits = [0u8; 20];
    let mut cursor = digits.len();
    let mut remaining = value;
    loop {
        cursor -= 1;
        digits[cursor] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        if remaining == 0 {
            break;
        }
    }
    sink.push_bytes(&digits[cursor..]);
}

fn write_json_string<S: JsonSink + ?Sized>(text: &str, sink: &mut S) {
    sink.push_byte(b'"');
    let bytes = text.as_bytes();
    let mut segment_start = 0usize;
    for (index, &byte) in bytes.iter().enumerate() {
        let escape = match byte {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            0x08 => Some("\\b"),
            0x0c => Some("\\f"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            other if other < 0x20 => None,
            _ => continue,
        };
        if segment_start < index {
            sink.push_str(&text[segment_start..index]);
        }
        match escape {
            Some(escaped) => sink.push_str(escaped),
            None => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let escaped = [
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(byte >> 4) as usize],
                    HEX[(byte & 0x0f) as usize],
                ];
                sink.push_bytes(&escaped);
            }
        }
        segment_start = index + 1;
    }
    if segment_start < bytes.len() {
        sink.push_str(&text[segment_start..]);
    }
    sink.push_byte(b'"');
}

fn write_string_array<S: JsonSink + ?Sized>(items: &[String], sink: &mut S) {
    sink.push_byte(b'[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            sink.push_byte(b',');
        }
        write_json_string(item, sink);
    }
    sink.push_byte(b']');
}

fn write_token_json<S: JsonSink + ?Sized>(token: &Token, sink: &mut S) {
    sink.push_str("{\"column\":");
    push_usize(token.column, sink);
    if let Some(language) = &token.language {
        sink.push_str(",\"language\":");
        write_json_string(language, sink);
    }
    sink.push_str(",\"length\":");
    push_usize(token.length, sink);
    sink.push_str(",\"line\":");
    push_usize(token.line, sink);
    sink.push_str(",\"modifiers\":");
    write_string_array(&token.modifiers, sink);
    sink.push_str(",\"offset\":");
    push_usize(token.offset, sink);
    sink.push_str(",\"role\":");
    write_json_string(&token.role, sink);
    sink.push_byte(b'}');
}

fn write_diagnostic_json<S: JsonSink + ?Sized>(diagnostic: &Diagnostic, sink: &mut S) {
    sink.push_str("{\"code\":");
    write_json_string(&diagnostic.code, sink);
    if let Some(value) = diagnostic.column {
        sink.push_str(",\"column\":");
        push_usize(value, sink);
    }
    if let Some(value) = diagnostic.end_offset {
        sink.push_str(",\"end\":");
        push_usize(value, sink);
    }
    if let Some(value) = diagnostic.end_column {
        sink.push_str(",\"endColumn\":");
        push_usize(value, sink);
    }
    if let Some(value) = diagnostic.end_line {
        sink.push_str(",\"endLine\":");
        push_usize(value, sink);
    }
    if let Some(value) = diagnostic.end_offset {
        sink.push_str(",\"endOffset\":");
        push_usize(value, sink);
    }
    if let Some(value) = diagnostic.line {
        sink.push_str(",\"line\":");
        push_usize(value, sink);
    }
    sink.push_str(",\"message\":");
    write_json_string(&diagnostic.message, sink);
    if let Some(value) = diagnostic.offset {
        sink.push_str(",\"offset\":");
        push_usize(value, sink);
    }
    if let Some(rule) = &diagnostic.rule {
        sink.push_str(",\"rule\":");
        write_json_string(rule, sink);
    }
    sink.push_str(",\"severity\":");
    write_json_string(&diagnostic.severity, sink);
    if let Some(value) = diagnostic.offset {
        sink.push_str(",\"start\":");
        push_usize(value, sink);
    }
    sink.push_byte(b'}');
}

fn write_token_stream_json<S: JsonSink + ?Sized>(stream: &TokenStream, sink: &mut S) {
    sink.push_str("{\"diagnostics\":[");
    for (index, diagnostic) in stream.diagnostics.iter().enumerate() {
        if index > 0 {
            sink.push_byte(b',');
        }
        write_diagnostic_json(diagnostic, sink);
    }
    sink.push_str("],\"entry\":");
    write_json_string(&stream.entry, sink);
    sink.push_str(",\"language\":");
    write_json_string(&stream.language, sink);
    sink.push_str(",\"tokens\":[");
    for (index, token) in stream.tokens.iter().enumerate() {
        if index > 0 {
            sink.push_byte(b',');
        }
        write_token_json(token, sink);
    }
    sink.push_str("]}");
}

pub struct LoadedLanguage {
    pub id: String,
    pub classification: ClassificationArtifact,
    pub grammar: LoadedGrammar,
    pub semantic_lint: Option<SemanticLintArtifact>,
    pub semantic_overlay: Option<SemanticOverlayArtifact>,
}

#[derive(Default)]
pub struct Lexicon {
    languages: HashMap<String, LoadedLanguage>,
    compiled_plans: Vec<std::sync::Arc<crate::compiled::CompiledPlan>>,
}

impl Lexicon {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_language(
        &mut self,
        language_id: &str,
        grammar_path: &std::path::Path,
        classification_path: &std::path::Path,
    ) -> Result<()> {
        let classification = ClassificationArtifact::load(classification_path)?;
        let grammar = LoadedGrammar::load(grammar_path)?;
        verify_pairing(&classification, &grammar)?;
        if classification.language != language_id {
            return Err(SemalumeError::UnknownLanguage {
                language: language_id.to_string(),
            });
        }
        self.languages.insert(
            language_id.to_string(),
            LoadedLanguage {
                id: language_id.to_string(),
                classification,
                grammar,
                semantic_lint: None,
                semantic_overlay: None,
            },
        );
        Ok(())
    }

    /// Loads a language and resolves every embedded language it declares from
    /// sibling language directories (`<languages_dir>/<lang>/<lang>.parg.json`
    /// + `<lang>.smls.json`). Unresolvable embedded languages are skipped
    /// (delegation reports `embedded-language-missing` diagnostics at runtime).
    pub fn load_language_with_embedded(
        &mut self,
        language_id: &str,
        grammar_path: &std::path::Path,
        classification_path: &std::path::Path,
    ) -> Result<()> {
        self.load_language(language_id, grammar_path, classification_path)?;
        self.load_sibling_compiled_plan(language_id, classification_path)?;
        self.load_sibling_semantic_overlay(language_id, classification_path)?;
        let mut visited = std::collections::HashSet::new();
        let mut queue: Vec<(String, std::path::PathBuf)> =
            vec![(language_id.to_string(), classification_path.to_path_buf())];
        while let Some((id, cp)) = queue.pop() {
            if !visited.insert(id.clone()) {
                continue;
            }
            let dependencies = match self.languages.get(&id) {
                Some(language) => language.classification.dependency_languages(),
                None => continue,
            };
            let base = cp
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            for dependency in dependencies {
                if self.languages.contains_key(&dependency) {
                    continue;
                }
                let mut candidates = vec![base.join(format!("{}.parg.json", dependency))];
                if let Some(parent) = base.parent() {
                    candidates.push(
                        parent
                            .join(&dependency)
                            .join(format!("{}.parg.json", dependency)),
                    );
                }
                for grammar_candidate in candidates {
                    if !grammar_candidate.exists() {
                        continue;
                    }
                    let Some(class_candidate) = grammar_candidate
                        .parent()
                        .map(|dir| dir.join(format!("{}.smls.json", dependency)))
                    else {
                        continue;
                    };
                    if !class_candidate.exists() {
                        continue;
                    }
                    if self
                        .load_language(&dependency, &grammar_candidate, &class_candidate)
                        .is_ok()
                    {
                        self.load_sibling_compiled_plan(&dependency, &class_candidate)?;
                        self.load_sibling_semantic_overlay(&dependency, &class_candidate)?;
                        queue.push((dependency.clone(), class_candidate));
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn load_language_from_json(
        &mut self,
        language_id: &str,
        grammar_json: &str,
        classification_json: &str,
    ) -> Result<()> {
        let classification = ClassificationArtifact::from_json(classification_json)?;
        let grammar = LoadedGrammar::from_text(grammar_json, std::path::PathBuf::from("<inline>"))?;
        verify_pairing(&classification, &grammar)?;
        if classification.language != language_id {
            return Err(SemalumeError::UnknownLanguage {
                language: language_id.to_string(),
            });
        }
        self.languages.insert(
            language_id.to_string(),
            LoadedLanguage {
                id: language_id.to_string(),
                classification,
                grammar,
                semantic_lint: None,
                semantic_overlay: None,
            },
        );
        Ok(())
    }

    /// Attaches a declarative semantic-lint profile (`*.smll.json`) to an
    /// already-loaded language. Rules are evaluated from the artifact data
    /// only; the profile language must match the loaded language id.
    pub fn load_semantic_lint(&mut self, language_id: &str, path: &std::path::Path) -> Result<()> {
        let artifact = SemanticLintArtifact::load(path)?;
        self.attach_semantic_lint(language_id, artifact)
    }

    pub fn load_semantic_lint_from_json(&mut self, language_id: &str, json: &str) -> Result<()> {
        let artifact = SemanticLintArtifact::from_json(json)?;
        self.attach_semantic_lint(language_id, artifact)
    }

    pub fn attach_semantic_lint(
        &mut self,
        language_id: &str,
        artifact: SemanticLintArtifact,
    ) -> Result<()> {
        if artifact.language != language_id {
            return Err(SemalumeError::InvalidLint {
                detail: format!(
                    "semantic-lint profile language {} does not match {}",
                    artifact.language, language_id
                ),
            });
        }
        let language =
            self.languages
                .get_mut(language_id)
                .ok_or_else(|| SemalumeError::UnknownLanguage {
                    language: language_id.to_string(),
                })?;
        language.semantic_lint = Some(artifact);
        Ok(())
    }

    pub fn semantic_lint(&self, language_id: &str) -> Option<&SemanticLintArtifact> {
        self.languages
            .get(language_id)
            .and_then(|language| language.semantic_lint.as_ref())
    }

    /// Loads a semantic-overlay artifact (`*.smlo.json`) and attaches it to
    /// an already-loaded language. The artifact must be sealed and paired
    /// with the loaded grammar and semantics checksums.
    pub fn load_semantic_overlay(
        &mut self,
        language_id: &str,
        path: &std::path::Path,
    ) -> Result<()> {
        let artifact = SemanticOverlayArtifact::load(path)?;
        self.attach_semantic_overlay(language_id, artifact)
    }

    pub fn load_semantic_overlay_from_json(
        &mut self,
        language_id: &str,
        json: &str,
    ) -> Result<()> {
        let artifact = SemanticOverlayArtifact::from_json(json)?;
        self.attach_semantic_overlay(language_id, artifact)
    }

    pub fn attach_semantic_overlay(
        &mut self,
        language_id: &str,
        artifact: SemanticOverlayArtifact,
    ) -> Result<()> {
        artifact.validate()?;
        let language =
            self.languages
                .get_mut(language_id)
                .ok_or_else(|| SemalumeError::UnknownLanguage {
                    language: language_id.to_string(),
                })?;
        artifact.verify_pairing(
            language_id,
            &language.classification.grammar.checksum,
            &language.classification.checksum,
        )?;
        language.semantic_overlay = Some(artifact);
        Ok(())
    }

    pub fn semantic_overlay(&self, language_id: &str) -> Option<&SemanticOverlay> {
        self.languages
            .get(language_id)
            .and_then(|language| language.semantic_overlay.as_ref())
            .map(|artifact| &artifact.overlay)
    }

    pub fn semantic_overlay_artifact(
        &self,
        language_id: &str,
    ) -> Option<&SemanticOverlayArtifact> {
        self.languages
            .get(language_id)
            .and_then(|language| language.semantic_overlay.as_ref())
    }

    /// Iterates `(language_id, overlay)` for every loaded language that has a
    /// semantic overlay attached, in deterministic language-id order.
    pub fn semantic_overlays(&self) -> Vec<(&str, &SemanticOverlay)> {
        let mut ids: Vec<&str> = self
            .languages
            .iter()
            .filter(|(_, language)| language.semantic_overlay.is_some())
            .map(|(id, _)| id.as_str())
            .collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| {
                self.semantic_overlay(id)
                    .map(|overlay| (id, overlay))
            })
            .collect()
    }

    /// Registers a verified compiled plan for this lexicon. Plans loaded here
    /// take precedence over embedded plans for the languages they cover.
    pub fn register_compiled_plan(&mut self, plan: crate::compiled::CompiledPlan) {
        self.compiled_plans.push(std::sync::Arc::new(plan));
    }

    /// Loads and validates a compiled plan file into this lexicon.
    pub fn load_compiled_plan(&mut self, path: &std::path::Path) -> Result<()> {
        let plan = crate::compiled::load_plan_file(path).map_err(|detail| {
            SemalumeError::InvalidManifest {
                kind: "semalume.compiled-plan".to_string(),
                detail,
            }
        })?;
        self.register_compiled_plan(plan);
        Ok(())
    }

    /// Loads and validates compiled plan JSON into this lexicon.
    pub fn load_compiled_plan_json(&mut self, text: &str) -> Result<()> {
        let plan = crate::compiled::CompiledPlan::from_json(text).map_err(|detail| {
            SemalumeError::InvalidManifest {
                kind: "semalume.compiled-plan".to_string(),
                detail,
            }
        })?;
        self.register_compiled_plan(plan);
        Ok(())
    }

    fn load_sibling_compiled_plan(
        &mut self,
        language_id: &str,
        classification_path: &std::path::Path,
    ) -> Result<()> {
        let Some(parent) = classification_path.parent() else {
            return Ok(());
        };
        let plan_path = parent.join(format!("{language_id}.compiled.json"));
        if plan_path.is_file() {
            self.load_compiled_plan(&plan_path)?;
        }
        Ok(())
    }

    fn compiled_plan_mismatch(
        &self,
        plan: &crate::compiled::CompiledPlan,
        language_id: &str,
    ) -> Option<String> {
        let loaded = self.languages.get(language_id)?;
        plan.validate_for_language(
            language_id,
            Some(&loaded.grammar.checksum),
            &loaded.classification.checksum,
            Some(&loaded.grammar.source_hash),
        )
        .err()
    }

    /// A plan is only valid when it covers the requested language and, if the
    /// language artifacts were explicitly loaded, they match the plan's
    /// grammar/semantics checksums and source hash.
    fn plan_matches_loaded_artifacts(
        &self,
        plan: &crate::compiled::CompiledPlan,
        language_id: &str,
    ) -> bool {
        plan.language(language_id).is_some()
            && self.compiled_plan_mismatch(plan, language_id).is_none()
    }

    /// Auto-discovers `<language_id>.smlo.json` beside the classification
    /// artifact and attaches it when present.
    fn load_sibling_semantic_overlay(
        &mut self,
        language_id: &str,
        classification_path: &std::path::Path,
    ) -> Result<()> {
        let Some(parent) = classification_path.parent() else {
            return Ok(());
        };
        let overlay_path = parent.join(format!("{language_id}.smlo.json"));
        if overlay_path.is_file() {
            self.load_semantic_overlay(language_id, &overlay_path)?;
        }
        Ok(())
    }

    fn registered_compiled_plan(
        &self,
        language_id: &str,
    ) -> Option<&crate::compiled::CompiledPlan> {
        self.compiled_plans
            .iter()
            .rev()
            .find(|plan| self.plan_matches_loaded_artifacts(plan, language_id))
            .map(|plan| plan.as_ref())
    }

    fn compiled_backend_mismatch(&self, language_id: &str) -> Option<String> {
        if self.languages.get(language_id).is_none() {
            return None;
        }
        if let Some(detail) = self
            .compiled_plans
            .iter()
            .rev()
            .filter(|plan| plan.language(language_id).is_some())
            .find_map(|plan| self.compiled_plan_mismatch(plan, language_id))
        {
            return Some(detail);
        }
        #[cfg(feature = "compiled")]
        if let Some(plan) = crate::compiled::embedded_plan(language_id) {
            return self.compiled_plan_mismatch(plan, language_id);
        }
        None
    }

    #[cfg(feature = "compiled")]
    fn embedded_plan_if_matching(
        &self,
        language_id: &str,
    ) -> Option<&'static crate::compiled::CompiledPlan> {
        let plan = crate::compiled::embedded_plan(language_id)?;
        self.plan_matches_loaded_artifacts(plan, language_id)
            .then_some(plan)
    }

    pub fn language(&self, language_id: &str) -> Option<&LoadedLanguage> {
        self.languages.get(language_id)
    }

    pub fn classification(&self, language_id: &str) -> Option<&ClassificationArtifact> {
        self.languages
            .get(language_id)
            .map(|language| &language.classification)
    }

    pub fn language_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.languages.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn tokenize(
        &self,
        language_id: &str,
        entry: Option<&str>,
        input: &str,
    ) -> Result<TokenStream> {
        self.tokenize_with_backend(language_id, entry, input, TokenizeBackend::Auto)
    }

    /// Tokenizes with an explicit backend. `Auto` uses a compiled fast path
    /// when one is available and falls back to the interpreter on unsupported
    /// generated constructs; `Interpreter` always uses the PARG interpreter;
    /// `Compiled` requires the compiled path and returns an error otherwise.
    pub fn tokenize_with_backend(
        &self,
        language_id: &str,
        entry: Option<&str>,
        input: &str,
        backend: TokenizeBackend,
    ) -> Result<TokenStream> {
        match backend {
            TokenizeBackend::Auto => {
                if let Some(plan) = self.registered_compiled_plan(language_id) {
                    if let Some(stream) =
                        crate::compiled::tokenize_plan(plan, language_id, entry, input)
                    {
                        return Ok(stream);
                    }
                }
                #[cfg(feature = "compiled")]
                if let Some(plan) = self.embedded_plan_if_matching(language_id) {
                    if let Some(stream) =
                        crate::compiled::tokenize_plan(plan, language_id, entry, input)
                    {
                        return Ok(stream);
                    }
                }
                self.tokenize_composed(language_id, entry, input, 0)
            }
            TokenizeBackend::Interpreter => self.tokenize_composed(language_id, entry, input, 0),
            TokenizeBackend::Compiled => {
                if let Some(plan) = self.registered_compiled_plan(language_id) {
                    if let Some(stream) =
                        crate::compiled::tokenize_plan(plan, language_id, entry, input)
                    {
                        return Ok(stream);
                    }
                }
                #[cfg(feature = "compiled")]
                if let Some(plan) = self.embedded_plan_if_matching(language_id) {
                    if let Some(stream) =
                        crate::compiled::tokenize_plan(plan, language_id, entry, input)
                    {
                        return Ok(stream);
                    }
                }
                if let Some(detail) = self.compiled_backend_mismatch(language_id) {
                    return Err(SemalumeError::InvalidManifest {
                        kind: "semalume.compiled-plan".to_string(),
                        detail,
                    });
                }
                Err(SemalumeError::UnknownLanguage {
                    language: format!("{language_id} (compiled backend unavailable)"),
                })
            }
        }
    }

    /// Eagerly prepares compiled fast-parse plans for every loaded language
    /// entry and returns the number of prepared plans. Call after loading
    /// languages to move grammar decode/analysis off the first-tokenize path.
    pub fn precompile(&self) -> usize {
        self.languages
            .values()
            .map(|language| language.grammar.precompile())
            .sum()
    }

    /// Tokenizes independent documents in parallel while preserving request
    /// order. Each worker shares the loaded grammar and the thread-safe fast
    /// parse cache; a single request falls back to the sequential path.
    pub fn tokenize_batch<'a>(
        &self,
        requests: &[(&'a str, Option<&'a str>, &'a str)],
    ) -> Vec<Result<TokenStream>> {
        let workers = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1);
        if workers <= 1 || requests.len() < 2 {
            return requests
                .iter()
                .map(|(language, entry, input)| self.tokenize(language, *entry, input))
                .collect();
        }
        let chunk_size = requests.len().div_ceil(workers);
        let mut results = Vec::with_capacity(requests.len());
        std::thread::scope(|scope| {
            let handles: Vec<_> = requests
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(move || {
                        chunk
                            .iter()
                            .map(|(language, entry, input)| self.tokenize(language, *entry, input))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for handle in handles {
                results.extend(handle.join().expect("tokenize worker panicked"));
            }
        });
        results
    }

    /// Explain how the token covering `offset` was produced: the grammar
    /// capture and capture path, the SMLS binding that assigned its role (or
    /// null when the language defaults applied), and the resulting token.
    /// This is the CST capture path -> SMLS selector -> role chain an editor
    /// or playground inspector shows.
    pub fn explain(
        &self,
        language_id: &str,
        entry: Option<&str>,
        input: &str,
        offset: usize,
    ) -> Result<Value> {
        let language =
            self.languages
                .get(language_id)
                .ok_or_else(|| SemalumeError::UnknownLanguage {
                    language: language_id.to_string(),
                })?;
        let entry = language.classification.grammar_entry_for(entry)?;
        let mut diagnostics = Vec::new();
        let mut stack = vec![language_id.to_string()];
        let work = self.tokenize_region(
            language_id,
            &entry,
            input,
            0,
            0,
            &mut stack,
            &mut diagnostics,
        )?;
        let token = work
            .iter()
            .find(|item| offset >= item.offset && offset < item.offset + item.length)
            .or_else(|| {
                work.iter()
                    .find(|item| item.offset <= offset && offset <= item.offset + item.length)
            });
        let Some(token) = token else {
            return Ok(serde_json::json!({
                "kind": "semalume.explain",
                "schema_version": "1.0.0",
                "language": language_id,
                "offset": offset,
                "token": null,
            }));
        };
        let path = token.path.clone().unwrap_or_default();
        let capture = token.capture.clone().unwrap_or_default();
        let binding = explain_binding(&language.classification, &path, &capture);
        Ok(serde_json::json!({
            "kind": "semalume.explain",
            "schema_version": "1.0.0",
            "language": language_id,
            "offset": offset,
            "text": input.get(token.offset..token.offset + token.length).unwrap_or(""),
            "capture": capture,
            "path": path,
            "binding": binding,
            "defaulted": binding.is_none(),
            "token": {
                "offset": token.offset,
                "length": token.length,
                "role": token.role,
                "modifiers": token.modifiers,
                "language": token.language,
            },
        }))
    }

    fn tokenize_composed(
        &self,
        language_id: &str,
        entry: Option<&str>,
        input: &str,
        depth: usize,
    ) -> Result<TokenStream> {
        let language =
            self.languages
                .get(language_id)
                .ok_or_else(|| SemalumeError::UnknownLanguage {
                    language: language_id.to_string(),
                })?;
        let entry = language.classification.grammar_entry_for(entry)?;
        if let Some(delegate) = &language.classification.delegate {
            if depth >= MAX_DELEGATE_DEPTH {
                return Err(SemalumeError::InvalidDelegate {
                    detail: format!(
                        "delegate composition for language {language_id} exceeded the depth limit ({MAX_DELEGATE_DEPTH})"
                    ),
                });
            }
            if !language.grammar.entries.iter().any(|value| value == &entry) {
                return Err(SemalumeError::UnknownEntry { entry });
            }
            let (composed, diagnostics) = match delegate {
                Delegate::Delegating {
                    root,
                    language: inner,
                    needle,
                } => self.delegating_tokens(root, inner, needle, input, depth)?,
                Delegate::Literate { base, tex, style } => {
                    self.literate_tokens(base, tex, style, input, depth)?
                }
            };
            return Ok(self.delegate_stream(language_id, entry, input, composed, diagnostics));
        }
        let mut diagnostics = Vec::new();
        let mut stack = vec![language_id.to_string()];
        let work = self.tokenize_region(
            language_id,
            &entry,
            input,
            0,
            0,
            &mut stack,
            &mut diagnostics,
        )?;
        let ordered = resolve_and_order(work, input, &mut diagnostics);
        let index = crate::position::LineIndex::new(input);
        let mut tokens = Vec::with_capacity(ordered.len());
        // Tokens are emitted in source order. Advancing a single cursor avoids
        // rescanning the line for every token (quadratic on one-line inputs).
        let mut cursor = 0usize;
        let mut line = 0usize;
        let mut character = 0usize;
        for raw in ordered {
            if raw.offset < cursor {
                let position =
                    index.position_of(input, raw.offset, crate::position::PositionEncoding::Utf32);
                line = position.line as usize;
                character = position.character as usize;
            } else {
                for (_, value) in input[cursor..raw.offset].char_indices() {
                    if value == '\n' {
                        line += 1;
                        character = 0;
                    } else {
                        character += 1;
                    }
                }
                cursor = raw.offset;
            }
            tokens.push(Token {
                offset: raw.offset,
                length: raw.length,
                line: line + 1,
                column: character + 1,
                role: Arc::from(raw.role),
                modifiers: raw.modifiers,
                language: raw.language,
            });
        }
        for diagnostic in &mut diagnostics {
            if let Some(offset) = diagnostic.offset {
                let position =
                    index.position_of(input, offset, crate::position::PositionEncoding::Utf32);
                diagnostic.line = Some(position.line as usize + 1);
                diagnostic.column = Some(position.character as usize + 1);
            }
        }
        Ok(TokenStream {
            language: language.id.clone(),
            entry,
            tokens,
            diagnostics,
        })
    }

    /// Pygments `DelegatingLexer.get_tokens_unprocessed`: the language lexer
    /// runs over the full input; tokens whose role is `needle` buffer into the
    /// root lexer's input, and all other tokens are inserted back at their
    /// buffered positions.
    fn delegating_tokens(
        &self,
        root: &LanguageRef,
        inner: &LanguageRef,
        needle: &str,
        input: &str,
        depth: usize,
    ) -> Result<(Vec<RoleToken>, Vec<Diagnostic>)> {
        let language_stream =
            self.tokenize_composed(&inner.language, Some(&inner.entry), input, depth + 1)?;
        let language_tokens: Vec<RoleToken> = language_stream
            .tokens
            .iter()
            .map(|token| RoleToken {
                length: token.length,
                role: token.role.to_string(),
            })
            .collect();
        let (insertions, buffered) = delegating_buffers(input, &language_tokens, needle)?;
        let buffered_text =
            std::str::from_utf8(&buffered).map_err(|error| SemalumeError::InvalidDelegate {
                detail: format!("delegate buffer is not valid UTF-8: {error}"),
            })?;
        let root_stream =
            self.tokenize_composed(&root.language, Some(&root.entry), buffered_text, depth + 1)?;
        let root_tokens: Vec<RoleToken> = root_stream
            .tokens
            .iter()
            .map(|token| RoleToken {
                length: token.length,
                role: token.role.to_string(),
            })
            .collect();
        let merged = do_insertions(&insertions, &root_tokens);
        let mut diagnostics = language_stream.diagnostics;
        diagnostics.extend(root_stream.diagnostics);
        Ok((merged, diagnostics))
    }

    /// Pygments `LiterateLexer.get_tokens_unprocessed`: bird-style lines
    /// produce `comment.special` markers and `text` lines around base-code
    /// buffering; latex-style splits `\begin{code}` ... `\end{code}` blocks
    /// into tex-lexed insertions around base-code buffering.
    fn literate_tokens(
        &self,
        base: &LanguageRef,
        tex: &LanguageRef,
        style: &str,
        input: &str,
        depth: usize,
    ) -> Result<(Vec<RoleToken>, Vec<Diagnostic>)> {
        let style = resolve_literate_style(input, style)?;
        let mut diagnostics = Vec::new();
        let (code, insertions) = if style == "bird" {
            literate_bird_buffers(input)
        } else {
            let mut tex_diagnostics = Vec::new();
            let mut tokenize_tex = |chunk: &str| -> Result<Vec<RoleToken>> {
                let stream =
                    self.tokenize_composed(&tex.language, Some(&tex.entry), chunk, depth + 1)?;
                tex_diagnostics.extend(stream.diagnostics);
                Ok(stream
                    .tokens
                    .iter()
                    .map(|token| RoleToken {
                        length: token.length,
                        role: token.role.to_string(),
                    })
                    .collect())
            };
            let result = literate_latex_buffers(input, &mut tokenize_tex)?;
            diagnostics.extend(tex_diagnostics);
            result
        };
        let code_text =
            std::str::from_utf8(&code).map_err(|error| SemalumeError::InvalidDelegate {
                detail: format!("literate code buffer is not valid UTF-8: {error}"),
            })?;
        let base_stream =
            self.tokenize_composed(&base.language, Some(&base.entry), code_text, depth + 1)?;
        let base_tokens: Vec<RoleToken> = base_stream
            .tokens
            .iter()
            .map(|token| RoleToken {
                length: token.length,
                role: token.role.to_string(),
            })
            .collect();
        let merged = do_insertions(&insertions, &base_tokens);
        diagnostics.extend(base_stream.diagnostics);
        Ok((merged, diagnostics))
    }

    fn delegate_stream(
        &self,
        language_id: &str,
        entry: String,
        input: &str,
        composed: Vec<RoleToken>,
        diagnostics: Vec<Diagnostic>,
    ) -> TokenStream {
        let index = crate::position::LineIndex::new(input);
        let mut tokens = Vec::with_capacity(composed.len());
        let mut offset = 0usize;
        for role_token in composed {
            if role_token.length == 0 {
                continue;
            }
            let position =
                index.position_of(input, offset, crate::position::PositionEncoding::Utf32);
            tokens.push(Token {
                offset,
                length: role_token.length,
                line: position.line as usize + 1,
                column: position.character as usize + 1,
                role: Arc::from(role_token.role),
                modifiers: Vec::new(),
                language: None,
            });
            offset += role_token.length;
        }
        TokenStream {
            language: language_id.to_string(),
            entry,
            tokens,
            diagnostics,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tokenize_region(
        &self,
        language_id: &str,
        entry: &str,
        input: &str,
        base_offset: usize,
        depth: usize,
        stack: &mut Vec<String>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<Vec<WorkToken>> {
        let language =
            self.languages
                .get(language_id)
                .ok_or_else(|| SemalumeError::UnknownLanguage {
                    language: language_id.to_string(),
                })?;
        if !language.grammar.entries.iter().any(|value| value == entry) {
            return Err(SemalumeError::UnknownEntry {
                entry: entry.to_string(),
            });
        }

        let mut leaves = Vec::new();
        let mut parsed_ok = false;
        let mut fast_path = false;
        if let Some(Ok(fast_leaves)) = language.grammar.parse_leaves_fast(entry, input) {
            leaves = fast_leaves
                .into_iter()
                .map(|leaf| Leaf {
                    offset: leaf.offset,
                    length: leaf.length,
                    path: leaf.path,
                    capture: leaf.capture,
                })
                .collect();
            parsed_ok = true;
            fast_path = true;
        }
        if !fast_path {
            parsed_ok = match language.grammar.artifact.parse_shape(entry, input) {
                Ok(shape) => {
                    collect_leaves(&shape, &mut Vec::new(), &mut leaves);
                    true
                }
                Err(_) => {
                    match language
                        .grammar
                        .artifact
                        .parse_shape_recovering(entry, input)
                    {
                        Ok(envelope) => {
                            if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
                                if let Some(shape) = envelope.get("shape") {
                                    collect_leaves(shape, &mut Vec::new(), &mut leaves);
                                }
                                true
                            } else {
                                for key in ["captures", "partial", "shape"] {
                                    if let Some(subtree) = envelope.get(key) {
                                        collect_leaves(subtree, &mut Vec::new(), &mut leaves);
                                    }
                                }
                                if let Some(error) = envelope.get("error") {
                                    let offset = error
                                        .get("offset")
                                        .and_then(Value::as_u64)
                                        .map(|value| value as usize);
                                    let message = error
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("parse failed")
                                        .to_string();
                                    diagnostics.push(Diagnostic {
                                        code: "parse-recovery".to_string(),
                                        severity: "warning".to_string(),
                                        message,
                                        offset: offset.map(|value| value + base_offset),
                                        ..Diagnostic::default()
                                    });
                                }
                                false
                            }
                        }
                        Err(error) => {
                            diagnostics.push(Diagnostic {
                                code: "parse-failed".to_string(),
                                severity: "error".to_string(),
                                message: error.to_string(),
                                offset: None,
                                ..Diagnostic::default()
                            });
                            false
                        }
                    }
                }
            };
        }

        let accepted = resolve_overlaps(&mut leaves, input, diagnostics, base_offset);
        let mut work: Vec<WorkToken> = Vec::new();
        let mut covered_until = 0usize;
        let defaults = &language.classification.defaults;

        for leaf in accepted {
            if leaf.offset > covered_until {
                push_gap(
                    &mut work,
                    covered_until,
                    leaf.offset,
                    input,
                    parsed_ok,
                    defaults,
                    base_offset,
                    diagnostics,
                );
            }
            let (role, modifiers) = language.classification.bind_role(&leaf.path, &leaf.capture);
            let token = WorkToken {
                offset: leaf.offset + base_offset,
                length: leaf.length,
                role,
                modifiers,
                language: None,
                path: Some(leaf.path.clone()),
                capture: Some(leaf.capture.clone()),
            };
            if let Some(embed) = language
                .classification
                .embedded_language_for(&leaf.path, &leaf.capture)
            {
                if let Some(replacement) =
                    self.delegate(embed, &token, input, base_offset, depth, stack, diagnostics)
                {
                    work.extend(replacement);
                    covered_until = leaf.offset + leaf.length;
                    continue;
                }
            }
            work.push(token);
            covered_until = leaf.offset + leaf.length;
        }
        if covered_until < input.len() {
            push_gap(
                &mut work,
                covered_until,
                input.len(),
                input,
                parsed_ok,
                defaults,
                base_offset,
                diagnostics,
            );
        }
        Ok(work)
    }

    #[allow(clippy::too_many_arguments)]
    fn delegate(
        &self,
        embed: &Embed,
        token: &WorkToken,
        region_input: &str,
        base_offset: usize,
        depth: usize,
        stack: &mut Vec<String>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<Vec<WorkToken>> {
        let next_depth = depth + 1;
        if next_depth > embed.max_depth || stack.iter().any(|value| value == &embed.language) {
            diagnostics.push(Diagnostic {
                code: "embedded-depth-limit".to_string(),
                severity: "warning".to_string(),
                message: format!(
                    "embedded language {} not entered: depth/cycle limit reached",
                    embed.language
                ),
                offset: Some(token.offset),
                ..Diagnostic::default()
            });
            return None;
        }
        if self.languages.get(&embed.language).is_none() {
            diagnostics.push(Diagnostic {
                code: "embedded-language-missing".to_string(),
                severity: "warning".to_string(),
                message: format!("embedded language {} is not loaded", embed.language),
                offset: Some(token.offset),
                ..Diagnostic::default()
            });
            return None;
        }
        let relative_start = token.offset - base_offset;
        let relative_end = relative_start + token.length;
        let Some(slice) = region_input.get(relative_start..relative_end) else {
            return None;
        };
        stack.push(embed.language.clone());
        let nested = self.tokenize_region(
            &embed.language,
            &embed.entry,
            slice,
            token.offset,
            next_depth,
            stack,
            diagnostics,
        );
        stack.pop();
        match nested {
            Ok(mut tokens) => {
                for nested_token in &mut tokens {
                    nested_token.language = Some(embed.language.clone());
                    nested_token.path = None;
                    nested_token.capture = None;
                }
                Some(tokens)
            }
            Err(error) => {
                diagnostics.push(Diagnostic {
                    code: "embedded-parse-failed".to_string(),
                    severity: "warning".to_string(),
                    message: error.to_string(),
                    offset: Some(token.offset),
                    ..Diagnostic::default()
                });
                None
            }
        }
    }
}

#[derive(Debug, Clone)]
struct WorkToken {
    offset: usize,
    length: usize,
    role: String,
    modifiers: Vec<String>,
    language: Option<String>,
    path: Option<String>,
    capture: Option<String>,
}

#[derive(Debug, Clone)]
struct Leaf {
    offset: usize,
    length: usize,
    path: String,
    capture: String,
}

fn push_gap(
    out: &mut Vec<WorkToken>,
    start: usize,
    end: usize,
    input: &str,
    parsed_ok: bool,
    defaults: &crate::artifact::Defaults,
    base_offset: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if end <= start {
        return;
    }
    let Some(text) = input.get(start..end) else {
        return;
    };
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    let mut run_start = 0usize;
    let mut run_whitespace: Option<bool> = None;
    for (index, character) in text.char_indices() {
        let whitespace = character.is_whitespace();
        match run_whitespace {
            None => {
                run_whitespace = Some(whitespace);
            }
            Some(current) if current != whitespace => {
                runs.push((run_start, index, current));
                run_start = index;
                run_whitespace = Some(whitespace);
            }
            _ => {}
        }
    }
    runs.push((run_start, text.len(), run_whitespace.unwrap_or(false)));

    let recovered_modifiers = {
        let mut modifiers = defaults.modifiers.clone();
        if !modifiers.iter().any(|value| value == "recovered") {
            modifiers.push("recovered".to_string());
            modifiers.sort();
        }
        modifiers
    };

    for (run_start, run_end, whitespace) in runs {
        if run_end <= run_start {
            continue;
        }
        let (role, modifiers) = if whitespace {
            (defaults.whitespace_role.clone(), defaults.modifiers.clone())
        } else if parsed_ok {
            diagnostics.push(Diagnostic {
                code: "unparsed-region".to_string(),
                severity: "warning".to_string(),
                message: "grammar parse left a non-whitespace span uncovered (unparsed); check for duplicate capture names across nested scopes".to_string(),
                offset: Some(start + run_start + base_offset),
                end_offset: Some(start + run_end + base_offset),
                ..Diagnostic::default()
            });
            (defaults.unparsed_role.clone(), defaults.modifiers.clone())
        } else {
            (defaults.invalid_role.clone(), recovered_modifiers.clone())
        };
        out.push(WorkToken {
            offset: start + run_start + base_offset,
            length: run_end - run_start,
            role,
            modifiers,
            language: None,
            path: None,
            capture: None,
        });
    }
}

/// The binding that `bind_role` would pick for `(path, capture)`, as the
/// explanation payload entry (None when the language defaults apply).
fn explain_binding(artifact: &ClassificationArtifact, path: &str, capture: &str) -> Option<Value> {
    let mut chosen: Option<(&crate::artifact::Binding, u8)> = None;
    for binding in &artifact.bindings {
        let score = if binding.kind == "path" && binding.selector == path {
            2
        } else if binding.kind == "rule" && binding.selector == capture {
            1
        } else {
            0
        };
        if score == 0 {
            continue;
        }
        match chosen {
            Some((_, best)) if best >= score => {}
            _ => chosen = Some((binding, score)),
        }
    }
    chosen.map(|(binding, _)| {
        serde_json::json!({
            "kind": binding.kind,
            "selector": binding.selector,
            "role": binding.role,
            "modifiers": binding.modifiers,
            "language": binding.language,
        })
    })
}

pub(crate) fn bind_role(
    artifact: &ClassificationArtifact,
    path: &str,
    capture: &str,
) -> (String, Vec<String>) {
    artifact.bind_role(path, capture)
}

fn collect_leaves(value: &Value, path: &mut Vec<String>, out: &mut Vec<Leaf>) {
    match value {
        Value::Object(map) => {
            if let Some(slice) = slice_of(map) {
                let capture = path.last().cloned().unwrap_or_default();
                out.push(Leaf {
                    offset: slice.0,
                    length: slice.1,
                    path: path.join("."),
                    capture,
                });
                return;
            }
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                path.push(key.clone());
                collect_leaves(&map[key], path, out);
                path.pop();
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_leaves(item, path, out);
            }
        }
        _ => {}
    }
}

fn slice_of(map: &serde_json::Map<String, Value>) -> Option<(usize, usize)> {
    let value = map.get("value")?.as_str()?;
    let offset = map.get("offset")?.as_u64()? as usize;
    let _declared_length = map.get("length")?.as_u64()? as usize;
    Some((offset, value.len()))
}

fn resolve_overlaps(
    leaves: &mut Vec<Leaf>,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
    base_offset: usize,
) -> Vec<Leaf> {
    let mut deduped: Vec<Leaf> = Vec::new();
    leaves.sort_by(|a, b| {
        (a.offset, a.length, a.path.clone(), a.capture.clone()).cmp(&(
            b.offset,
            b.length,
            b.path.clone(),
            b.capture.clone(),
        ))
    });
    for leaf in leaves.drain(..) {
        if leaf.length == 0 {
            continue;
        }
        if leaf.offset + leaf.length > input.len() {
            diagnostics.push(Diagnostic {
                code: "invalid-span".to_string(),
                severity: "warning".to_string(),
                message: "parser produced a span outside the input".to_string(),
                offset: Some(leaf.offset + base_offset),
                ..Diagnostic::default()
            });
            continue;
        }
        let duplicate = deduped
            .iter()
            .any(|existing| existing.offset == leaf.offset && existing.length == leaf.length);
        if !duplicate {
            deduped.push(leaf);
        }
    }
    // Innermost (shortest) spans win when a grammar nests captures.
    let mut by_length = deduped.clone();
    by_length.sort_by(|a, b| {
        (a.length, a.offset, a.path.clone()).cmp(&(b.length, b.offset, b.path.clone()))
    });
    let mut accepted: Vec<Leaf> = Vec::new();
    let mut intervals: BTreeMap<usize, usize> = BTreeMap::new();
    for leaf in by_length {
        let start = leaf.offset;
        let end = leaf.offset + leaf.length;
        let overlaps_prev = intervals
            .range(..=start)
            .next_back()
            .map(|(_prev_start, prev_end)| *prev_end > start)
            .unwrap_or(false);
        let overlaps_next = intervals
            .range(start..)
            .next()
            .map(|(next_start, _)| next_start < &end)
            .unwrap_or(false);
        if overlaps_prev || overlaps_next {
            continue;
        }
        intervals.insert(start, end);
        accepted.push(leaf);
    }
    accepted.sort_by(|a, b| (a.offset, a.length).cmp(&(b.offset, b.length)));
    accepted
}

fn resolve_and_order(
    mut work: Vec<WorkToken>,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<WorkToken> {
    work.sort_by(|a, b| {
        (a.offset, a.length, a.role.clone()).cmp(&(b.offset, b.length, b.role.clone()))
    });
    let mut cursor = 0usize;
    let mut ordered = Vec::with_capacity(work.len());
    for token in work {
        if token.offset < cursor {
            diagnostics.push(Diagnostic {
                code: "overlapping-token".to_string(),
                severity: "warning".to_string(),
                message: "overlapping token dropped".to_string(),
                offset: Some(token.offset),
                ..Diagnostic::default()
            });
            continue;
        }
        if token.offset > cursor {
            continue;
        }
        cursor = token.offset + token.length;
        ordered.push(token);
    }
    let _ = input;
    ordered
}

pub fn line_column(input: &str, offset: usize) -> (usize, usize) {
    let bytes = input.as_bytes();
    let limit = offset.min(bytes.len());
    let mut line = 1usize;
    let mut line_start = 0usize;
    for (index, byte) in bytes.iter().enumerate().take(limit) {
        if *byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    let column = input
        .get(line_start..limit)
        .map(|slice| slice.chars().count())
        .unwrap_or(0)
        + 1;
    (line, column)
}

/// Port of Pygments `do_insertions`: merges insertion token lists at byte
/// positions in the root token stream. All lengths are byte lengths.
pub(crate) fn do_insertions(
    insertions: &[(usize, Vec<RoleToken>)],
    root_tokens: &[RoleToken],
) -> Vec<RoleToken> {
    let mut out: Vec<RoleToken> = Vec::new();
    let mut current = 0usize;
    let mut insleft = !insertions.is_empty();
    let mut root_offset = 0usize;
    for tok in root_tokens {
        let i = root_offset;
        let vlen = tok.length;
        let mut oldi = 0usize;
        while insleft && i + vlen >= insertions[current].0 {
            let cut = insertions[current].0.saturating_sub(i);
            if cut > oldi {
                let length = cut - oldi;
                if length > 0 {
                    out.push(RoleToken {
                        length,
                        role: tok.role.clone(),
                    });
                }
            }
            for inserted in &insertions[current].1 {
                if inserted.length > 0 {
                    out.push(inserted.clone());
                }
            }
            oldi = cut;
            current += 1;
            if current >= insertions.len() {
                insleft = false;
                break;
            }
        }
        if oldi < vlen {
            let length = vlen - oldi;
            if length > 0 {
                out.push(RoleToken {
                    length,
                    role: tok.role.clone(),
                });
            }
        }
        root_offset += vlen;
    }
    while insleft {
        for inserted in &insertions[current].1 {
            if inserted.length > 0 {
                out.push(inserted.clone());
            }
        }
        current += 1;
        if current >= insertions.len() {
            insleft = false;
        }
    }
    out
}

/// Pygments `DelegatingLexer` buffering pass: language tokens whose role is
/// `needle` accumulate into the root lexer's input buffer; all other tokens
/// are queued as insertions at their buffered byte position.
pub(crate) fn delegating_buffers(
    input: &str,
    language_tokens: &[RoleToken],
    needle: &str,
) -> Result<(Vec<(usize, Vec<RoleToken>)>, Vec<u8>)> {
    let mut buffered: Vec<u8> = Vec::new();
    let mut insertions: Vec<(usize, Vec<RoleToken>)> = Vec::new();
    let mut lng_buffer: Vec<RoleToken> = Vec::new();
    let mut offset = 0usize;
    for token in language_tokens {
        if token.length == 0 {
            continue;
        }
        let end =
            offset
                .checked_add(token.length)
                .ok_or_else(|| SemalumeError::InvalidDelegate {
                    detail: "delegate token stream overflows the input".to_string(),
                })?;
        let bytes = input
            .as_bytes()
            .get(offset..end)
            .ok_or_else(|| SemalumeError::InvalidDelegate {
                detail: format!(
                    "delegate language lexer produced a span outside the input ({offset}..{end} of {})",
                    input.len()
                ),
            })?;
        if token.role.as_str() == needle {
            if !lng_buffer.is_empty() {
                insertions.push((buffered.len(), std::mem::take(&mut lng_buffer)));
            }
            buffered.extend_from_slice(bytes);
        } else {
            lng_buffer.push(token.clone());
        }
        offset = end;
    }
    if offset != input.len() {
        return Err(SemalumeError::InvalidDelegate {
            detail: format!(
                "delegate language lexer covered {offset} of {} input bytes",
                input.len()
            ),
        });
    }
    if !lng_buffer.is_empty() {
        insertions.push((buffered.len(), lng_buffer));
    }
    Ok((insertions, buffered))
}

/// Resolves a literate style (`auto`, `bird`, `latex`). `auto` inspects the
/// first non-whitespace character: `%` or `\` means latex, anything else
/// (including empty input) means bird.
pub(crate) fn resolve_literate_style(input: &str, style: &str) -> Result<&'static str> {
    match style {
        "auto" => match input.trim_start().chars().next() {
            Some('%') | Some('\\') => Ok("latex"),
            _ => Ok("bird"),
        },
        "bird" => Ok("bird"),
        "latex" => Ok("latex"),
        other => Err(SemalumeError::InvalidDelegate {
            detail: format!("unknown literate style {other:?}"),
        }),
    }
}

/// Splits text into lines exactly like Python's `re.compile(r'.*?\n')`:
/// each line runs through the next `'\n'` inclusive, and a trailing final
/// segment without a newline is not matched.
fn pygments_lines(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    while start < bytes.len() {
        match bytes[start..].iter().position(|byte| *byte == b'\n') {
            Some(relative) => {
                let end = start + relative + 1;
                lines.push(&text[start..end]);
                start = end;
            }
            None => break,
        }
    }
    lines
}

/// Matches Pygments `bird_re = re.compile(r'(>[ \t]*)(.*\n)')` at line
/// start. Returns the byte lengths of group1 and group2.
fn match_bird_line(line: &str) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    if bytes.last() != Some(&b'\n') || bytes.first() != Some(&b'>') {
        return None;
    }
    let mut group1 = 1usize;
    while group1 < bytes.len() && (bytes[group1] == b' ' || bytes[group1] == b'\t') {
        group1 += 1;
    }
    Some((group1, bytes.len() - group1))
}

/// Pygments `LiterateLexer` bird-style pass: `>` lines contribute their
/// remainder (group2) to the base-code buffer and their marker (group1) as a
/// `comment.special` insertion; all other lines are `text` insertions.
pub(crate) fn literate_bird_buffers(text: &str) -> (Vec<u8>, Vec<(usize, Vec<RoleToken>)>) {
    let mut code: Vec<u8> = Vec::new();
    let mut insertions: Vec<(usize, Vec<RoleToken>)> = Vec::new();
    for line in pygments_lines(text) {
        match match_bird_line(line) {
            Some((group1, group2)) => {
                insertions.push((
                    code.len(),
                    vec![RoleToken {
                        length: group1,
                        role: "comment.special".to_string(),
                    }],
                ));
                code.extend_from_slice(&line.as_bytes()[group1..group1 + group2]);
            }
            None => {
                insertions.push((
                    code.len(),
                    vec![RoleToken {
                        length: line.len(),
                        role: "text".to_string(),
                    }],
                ));
            }
        }
    }
    (code, insertions)
}

/// Pygments `LiterateLexer` latex-style pass: `\begin{code}` ... `\end{code}`
/// blocks are buffered as latex and tokenized by `tokenize_tex` into
/// insertions; the lines in between accumulate into the base-code buffer.
pub(crate) fn literate_latex_buffers<F, E>(
    text: &str,
    tokenize_tex: &mut F,
) -> std::result::Result<(Vec<u8>, Vec<(usize, Vec<RoleToken>)>), E>
where
    F: FnMut(&str) -> std::result::Result<Vec<RoleToken>, E>,
{
    let mut code: Vec<u8> = Vec::new();
    let mut insertions: Vec<(usize, Vec<RoleToken>)> = Vec::new();
    let mut codelines = false;
    let mut latex = String::new();
    for line in pygments_lines(text) {
        if codelines {
            if line.trim_start().starts_with("\\end{code}") {
                codelines = false;
                latex.push_str(line);
            } else {
                code.extend_from_slice(line.as_bytes());
            }
        } else if line.trim_start().starts_with("\\begin{code}") {
            codelines = true;
            latex.push_str(line);
            let tokens = tokenize_tex(&latex)?;
            insertions.push((code.len(), tokens));
            latex.clear();
        } else {
            latex.push_str(line);
        }
    }
    if !latex.is_empty() {
        let tokens = tokenize_tex(&latex)?;
        insertions.push((code.len(), tokens));
    }
    Ok((code, insertions))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role_token(length: usize, role: &str) -> RoleToken {
        RoleToken {
            length,
            role: role.to_string(),
        }
    }

    #[test]
    fn do_insertions_without_insertions_returns_root_tokens() {
        let root = vec![role_token(3, "a"), role_token(4, "b")];
        let merged = do_insertions(&[], &root);
        assert_eq!(merged, root);
    }

    #[test]
    fn do_insertions_splits_root_tokens_at_insertion_points() {
        let root = vec![role_token(3, "root"), role_token(3, "root")];
        let insertions = vec![
            (1usize, vec![role_token(2, "ins")]),
            (5usize, vec![role_token(4, "ins2")]),
        ];
        let merged = do_insertions(&insertions, &root);
        let total: usize = merged.iter().map(|token| token.length).sum();
        assert_eq!(total, 6 + 2 + 4);
        assert_eq!(
            merged,
            vec![
                role_token(1, "root"),
                role_token(2, "ins"),
                role_token(2, "root"),
                role_token(2, "root"),
                role_token(4, "ins2"),
                role_token(1, "root"),
            ]
        );
    }

    #[test]
    fn do_insertions_handles_empty_root_and_trailing_insertion() {
        let insertions = vec![(0usize, vec![role_token(2, "a"), role_token(3, "b")])];
        let merged = do_insertions(&insertions, &[]);
        assert_eq!(merged, vec![role_token(2, "a"), role_token(3, "b")]);

        let root = vec![role_token(4, "root")];
        let insertions = vec![(4usize, vec![role_token(1, "tail")])];
        let merged = do_insertions(&insertions, &root);
        assert_eq!(merged, vec![role_token(4, "root"), role_token(1, "tail")]);
    }

    #[test]
    fn delegating_buffers_matches_pygments_insertion_algorithm() {
        let input = "a<x>b<y>c";
        let tokens = vec![
            role_token(1, "keyword"),
            role_token(3, "other"),
            role_token(1, "keyword"),
            role_token(3, "other"),
            role_token(1, "operator"),
        ];
        let (insertions, buffered) = delegating_buffers(input, &tokens, "other").unwrap();
        assert_eq!(String::from_utf8(buffered).unwrap(), "<x><y>");
        assert_eq!(
            insertions,
            vec![
                (0, vec![role_token(1, "keyword")]),
                (3, vec![role_token(1, "keyword")]),
                (6, vec![role_token(1, "operator")]),
            ]
        );

        let root = vec![role_token(3, "root.a"), role_token(3, "root.b")];
        let merged = do_insertions(&insertions, &root);
        assert_eq!(
            merged,
            vec![
                role_token(1, "keyword"),
                role_token(3, "root.a"),
                role_token(1, "keyword"),
                role_token(3, "root.b"),
                role_token(1, "operator"),
            ]
        );
    }

    #[test]
    fn delegating_buffers_requires_full_coverage() {
        let tokens = vec![role_token(2, "keyword")];
        assert!(delegating_buffers("abc", &tokens, "other").is_err());
    }

    #[test]
    fn resolve_literate_style_auto_detection() {
        assert_eq!(
            resolve_literate_style("% latex\n", "auto").unwrap(),
            "latex"
        );
        assert_eq!(
            resolve_literate_style("  \\begin{code}\n", "auto").unwrap(),
            "latex"
        );
        assert_eq!(resolve_literate_style("> code\n", "auto").unwrap(), "bird");
        assert_eq!(resolve_literate_style("", "auto").unwrap(), "bird");
        assert_eq!(resolve_literate_style("whatever", "bird").unwrap(), "bird");
        assert!(resolve_literate_style("whatever", "fancy").is_err());
    }

    #[test]
    fn pygments_lines_ignores_trailing_segment_without_newline() {
        assert_eq!(pygments_lines("a\nb\nc"), vec!["a\n", "b\n"]);
        assert_eq!(pygments_lines("a\nb\n"), vec!["a\n", "b\n"]);
        assert!(pygments_lines("no newline").is_empty());
    }

    #[test]
    fn bird_line_matcher_matches_pygments_regex() {
        assert_eq!(match_bird_line("> code\n"), Some((2, 5)));
        assert_eq!(match_bird_line(">\t x\n"), Some((3, 2)));
        assert_eq!(match_bird_line(">\n"), Some((1, 1)));
        assert_eq!(match_bird_line("  > code\n"), None);
        assert_eq!(match_bird_line("plain\n"), None);
        assert_eq!(match_bird_line("> no newline"), None);
    }

    #[test]
    fn literate_bird_buffers_matches_pygments() {
        let text = "prose line\n> code line\n>   indented\nend\n";
        let (code, insertions) = literate_bird_buffers(text);
        assert_eq!(String::from_utf8(code).unwrap(), "code line\nindented\n");
        assert_eq!(
            insertions,
            vec![
                (0, vec![role_token(11, "text")]),
                (0, vec![role_token(2, "comment.special")]),
                (10, vec![role_token(4, "comment.special")]),
                (19, vec![role_token(4, "text")]),
            ]
        );
    }

    #[test]
    fn literate_latex_buffers_matches_pygments() {
        let text = "\\documentclass{article}\n\\begin{code}\nmain = 1\n\\end{code}\nmore tex\n";
        let mut chunks: Vec<String> = Vec::new();
        let (code, insertions) =
            literate_latex_buffers(text, &mut |chunk: &str| -> Result<Vec<RoleToken>> {
                chunks.push(chunk.to_string());
                Ok(chunk
                    .bytes()
                    .map(|byte| RoleToken {
                        length: 1,
                        role: format!("tex.{}", byte as char),
                    })
                    .collect())
            })
            .unwrap();
        assert_eq!(String::from_utf8(code).unwrap(), "main = 1\n");
        assert_eq!(
            chunks,
            vec![
                "\\documentclass{article}\n\\begin{code}\n".to_string(),
                "\\end{code}\nmore tex\n".to_string(),
            ]
        );
        assert_eq!(insertions.len(), 2);
        assert_eq!(insertions[0].0, 0);
        assert_eq!(
            insertions[0]
                .1
                .iter()
                .map(|token| token.length)
                .sum::<usize>(),
            chunks[0].len()
        );
        assert_eq!(insertions[1].0, 9);
        assert_eq!(
            insertions[1]
                .1
                .iter()
                .map(|token| token.length)
                .sum::<usize>(),
            chunks[1].len()
        );
    }

    fn gap_defaults() -> crate::artifact::Defaults {
        crate::artifact::Defaults {
            role: "text".to_string(),
            whitespace_role: "whitespace".to_string(),
            unparsed_role: "unparsed".to_string(),
            invalid_role: "invalid".to_string(),
            modifiers: Vec::new(),
        }
    }

    #[test]
    fn unparsed_gap_emits_warning_only_when_parse_succeeded() {
        let defaults = gap_defaults();
        let mut tokens = Vec::new();
        let mut diagnostics = Vec::new();
        push_gap(
            &mut tokens,
            0,
            3,
            "a: ",
            true,
            &defaults,
            10,
            &mut diagnostics,
        );
        assert_eq!(tokens.len(), 2);
        assert_eq!(&*tokens[0].role, "unparsed");
        assert_eq!(tokens[0].offset, 10);
        assert_eq!(&*tokens[1].role, "whitespace");
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "unparsed-region");
        assert_eq!(diagnostics[0].severity, "warning");
        assert_eq!(diagnostics[0].offset, Some(10));
        assert_eq!(diagnostics[0].end_offset, Some(12));

        let mut failed_tokens = Vec::new();
        let mut failed_diagnostics = Vec::new();
        push_gap(
            &mut failed_tokens,
            0,
            2,
            "a:",
            false,
            &defaults,
            0,
            &mut failed_diagnostics,
        );
        assert!(failed_diagnostics.is_empty());
        assert_eq!(&*failed_tokens[0].role, "invalid");

        let mut whitespace_tokens = Vec::new();
        let mut whitespace_diagnostics = Vec::new();
        push_gap(
            &mut whitespace_tokens,
            0,
            1,
            " ",
            true,
            &defaults,
            0,
            &mut whitespace_diagnostics,
        );
        assert!(whitespace_diagnostics.is_empty());
    }
}
