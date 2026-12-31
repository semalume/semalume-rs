//! LSP 3.18 stdio adapter over the shared Semalume model engine.
//!
//! Every response is derived from model queries (`IncrementalEngine`,
//! semantic tokens, CST, formatting model); there is no language-specific
//! logic here. LSP 3.19 extensions are capability-gated behind the client's
//! `experimental.semalume.lsp319` / `initializationOptions.lspVersion`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::format::{format_document, format_on_type, format_range, FormattingModel};
use crate::incremental::{IncrementalEngine, TextChange};
use crate::position::{LineIndex, Position, PositionCursor, PositionEncoding};
use crate::semtokens;
use crate::vocabulary::Vocabulary;
use crate::workspace::WorkspaceManifest;

struct LspState {
    engine: IncrementalEngine,
    language: String,
    encoding: PositionEncoding,
    format_model: Option<FormattingModel>,
    vocabulary: Option<Vocabulary>,
    semantic_cache: HashMap<String, (String, Vec<u32>)>,
    open_docs: Vec<String>,
    cancelled: HashSet<String>,
    lsp319: bool,
    shutdown: bool,
    /// Optional on-disk semantic-index snapshot restored at startup and
    /// updated after document lifecycle changes.
    index_cache: Option<PathBuf>,
    index_snapshot: RefCell<Option<Value>>,
    /// Supported `CompletionList.itemDefaults` property names advertised by
    /// the client (`completionList.itemDefaults`, LSP 3.17+).
    completion_item_defaults: Vec<String>,
    /// Whether the client supports `CompletionList.applyKind` (LSP 3.18).
    completion_apply_kind: bool,
    /// Whether the client supports `workspace/foldingRange/refresh` (LSP 3.18).
    folding_refresh: bool,
    /// Monotonic id counter for server-to-client requests.
    next_request_id: u64,
    /// Client supports completion item snippets (`completionItem.snippetSupport`).
    snippet_support: bool,
    /// Client supports `SnippetTextEdit` inside workspace edits (LSP 3.18).
    workspace_snippet_edits: bool,
    /// Client supports versioned `WorkspaceEdit.documentChanges`.
    workspace_document_changes: bool,
    /// Client supports code action kind documentation (LSP 3.18).
    code_action_documentation: bool,
}

fn invalid_request(id: Value, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": -32600, "message": message}
    })
}

fn lsp_range_json(range: &crate::position::Range) -> Value {
    json!({
        "start": {"line": range.start.line, "character": range.start.character},
        "end": {"line": range.end.line, "character": range.end.character},
    })
}

fn parse_pairs(model: &FormattingModel) -> (Vec<String>, Vec<String>) {
    (
        model
            .constructs
            .pairs
            .iter()
            .map(|pair| pair.open.clone())
            .collect(),
        model
            .constructs
            .pairs
            .iter()
            .map(|pair| pair.close.clone())
            .collect(),
    )
}

/// Markdown hover description shared by the LSP and MCP adapters.
pub(crate) fn hover_markdown(token: &crate::Token, token_text: &str) -> String {
    let modifiers = if token.modifiers.is_empty() {
        String::new()
    } else {
        format!(" +{}", token.modifiers.join(" +"))
    };
    format!(
        "```text\n{}\n```\nSemalume role: **{}{}**{}",
        token_text,
        token.role,
        modifiers,
        token
            .language
            .as_ref()
            .map(|lang| format!("\nEmbedded language: `{lang}`"))
            .unwrap_or_default(),
    )
}

fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Extracts identifier-like word runs from arbitrary token text (so quoted
/// keys such as `"alpha"` yield `alpha`).
fn identifier_runs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (index, character) in text.char_indices() {
        if is_word_char(character) {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(begin) = start.take() {
            out.push(text[begin..index].to_string());
        }
    }
    if let Some(begin) = start {
        out.push(text[begin..].to_string());
    }
    out.into_iter()
        .filter(|word| {
            word.chars()
                .next()
                .map(|character| character.is_alphabetic() || character == '_')
                .unwrap_or(false)
        })
        .collect()
}

/// Byte offset where the identifier-like word ending at `offset` starts.
fn word_start_offset(text: &str, offset: usize) -> usize {
    let mut cursor = offset.min(text.len());
    while cursor > 0 && !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let mut start = cursor;
    for (index, character) in text[..cursor].char_indices().rev() {
        if is_word_char(character) {
            start = index;
        } else {
            break;
        }
    }
    start
}

fn role_family(role: &str) -> &str {
    role.split('.').next().unwrap_or(role)
}

fn is_textual_role_family(family: &str) -> bool {
    matches!(family, "comment" | "string" | "documentation")
}

/// Model-aware inline-completion candidates: identifier runs come from the
/// semantic token stream, so candidates are ranked by the role family of the
/// token at the cursor (e.g. member access prefers `entity.*` names), and
/// identifiers that occur only in comments/strings are not suggested in code
/// context (and vice versa). Returns `(word_start, cursor, candidate)` tuples
/// sorted best-first.
fn ranked_inline_candidates(
    text: &str,
    offset: usize,
    identifiers: &[(String, String)],
    context_role: Option<&str>,
    member_access: bool,
) -> Vec<(usize, usize, String)> {
    let mut cursor = offset.min(text.len());
    while cursor > 0 && !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let start = word_start_offset(text, cursor);
    if start >= cursor {
        return Vec::new();
    }
    let prefix = &text[start..cursor];
    let context_family = context_role.map(role_family);
    let mut seen: HashSet<String> = HashSet::new();
    let mut scored: Vec<(u8, usize, String)> = Vec::new();
    for (identifier, role) in identifiers {
        if identifier.len() <= prefix.len()
            || !identifier.starts_with(prefix)
            || !identifier.chars().all(is_word_char)
        {
            continue;
        }
        let family = role_family(role);
        let allowed = match context_family {
            Some(context) if is_textual_role_family(context) => {
                family == context || is_textual_role_family(family)
            }
            _ => !is_textual_role_family(family),
        };
        if !allowed || !seen.insert(identifier.clone()) {
            continue;
        }
        let priority = if (member_access && family == "entity")
            || context_family
                .map(|context| context == family)
                .unwrap_or(false)
        {
            0
        } else {
            1
        };
        scored.push((priority, identifier.len(), identifier.clone()));
    }
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored.truncate(5);
    scored
        .into_iter()
        .map(|(_, _, word)| (start, cursor, word))
        .collect()
}

/// Escapes `\\`, `$` and `}` for use inside a snippet placeholder default.
fn escape_snippet_placeholder(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '$' => out.push_str("\\$"),
            '}' => out.push_str("\\}"),
            _ => out.push(character),
        }
    }
    out
}

/// Builds a `CompletionList` honoring the client's `itemDefaults` /
/// `applyKind` capabilities (LSP 3.17/3.18). Defaults are only emitted when
/// the client advertises support for the specific property.
fn completion_list_payload(
    items: Vec<Value>,
    supported_defaults: &[String],
    apply_kind_support: bool,
    edit_range: Option<Value>,
) -> Value {
    let mut result = json!({"isIncomplete": false, "items": items});
    let supports = |name: &str| supported_defaults.iter().any(|item| item == name);
    let mut defaults = serde_json::Map::new();
    let mut apply_kind = serde_json::Map::new();
    if supports("editRange") {
        if let Some(range) = edit_range {
            defaults.insert("editRange".to_string(), range);
        }
    }
    if supports("commitCharacters") {
        defaults.insert("commitCharacters".to_string(), json!([".", ":", "("]));
        if apply_kind_support {
            // ApplyKind.Replace
            apply_kind.insert("commitCharacters".to_string(), json!(1));
        }
    }
    if supports("insertTextFormat") {
        defaults.insert("insertTextFormat".to_string(), json!(1));
    }
    if supports("insertTextMode") {
        defaults.insert("insertTextMode".to_string(), json!(1));
    }
    if supports("data") {
        defaults.insert("data".to_string(), json!({"semalume": true}));
        if apply_kind_support {
            // ApplyKind.Merge (shallow) with the per-item data.
            apply_kind.insert("data".to_string(), json!(2));
        }
    }
    if !defaults.is_empty() {
        result["itemDefaults"] = Value::Object(defaults);
    }
    if !apply_kind.is_empty() {
        result["applyKind"] = Value::Object(apply_kind);
    }
    result
}

/// Server-to-client `workspace/foldingRange/refresh` request (LSP 3.18).
fn folding_refresh_request(sequence: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": format!("semalume/foldingRange/refresh/{sequence}"),
        "method": "workspace/foldingRange/refresh",
    })
}

impl LspState {
    fn new(
        lexicon: crate::Lexicon,
        language: &str,
        entry: Option<&str>,
        format_model: Option<FormattingModel>,
        vocabulary: Option<Vocabulary>,
        index_cache: Option<PathBuf>,
    ) -> Self {
        let index_snapshot = index_cache
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        Self {
            engine: IncrementalEngine::new(lexicon, language, entry),
            language: language.to_string(),
            encoding: PositionEncoding::Utf16,
            format_model,
            vocabulary,
            semantic_cache: HashMap::new(),
            open_docs: Vec::new(),
            cancelled: HashSet::new(),
            lsp319: false,
            shutdown: false,
            index_cache,
            index_snapshot: RefCell::new(index_snapshot),
            completion_item_defaults: Vec::new(),
            completion_apply_kind: false,
            folding_refresh: false,
            next_request_id: 0,
            snippet_support: false,
            workspace_snippet_edits: false,
            workspace_document_changes: false,
            code_action_documentation: false,
        }
    }

    fn model_for(&self) -> FormattingModel {
        self.format_model
            .clone()
            .unwrap_or_else(|| FormattingModel::generic(&self.language))
    }

    fn offset_of(&self, text: &str, position: &Value) -> usize {
        let line = position.get("line").and_then(Value::as_u64).unwrap_or(0) as u32;
        let character = position
            .get("character")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        LineIndex::new(text).offset_of(text, Position { line, character }, self.encoding)
    }

    fn position_value(&self, text: &str, offset: usize) -> Value {
        let position = LineIndex::new(text).position_of(text, offset, self.encoding);
        json!({"line": position.line, "character": position.character})
    }

    fn range_value(&self, text: &str, start: usize, end: usize) -> Value {
        json!({
            "start": self.position_value(text, start),
            "end": self.position_value(text, end),
        })
    }

    fn range_offsets(&self, text: &str, range: &Value) -> (usize, usize) {
        let start = self.offset_of(text, range.get("start").unwrap_or(&Value::Null));
        let end = self.offset_of(text, range.get("end").unwrap_or(&Value::Null));
        (start, end)
    }

    fn doc_text(&self, uri: &str) -> Option<String> {
        self.engine
            .document(uri)
            .map(|document| document.text.clone())
    }

    /// LSP 3.18 `textDocument/inlineCompletion`: completes the identifier
    /// prefix at the cursor from identifiers already present in the document.
    fn inline_completion(&self, params: &Value) -> Value {
        let uri = params
            .pointer("/textDocument/uri")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(document) = self.engine.document(uri) else {
            return json!({"items": []});
        };
        let text = document.text.clone();
        let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
        let identifiers: Vec<(String, String)> = document
            .stream
            .tokens
            .iter()
            .flat_map(|token| {
                document
                    .text
                    .get(token.offset..token.offset + token.length)
                    .map(|slice| {
                        identifier_runs(slice)
                            .into_iter()
                            .map(|word| (word, token.role.to_string()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .collect();
        let cursor = offset.min(text.len());
        let context_token =
            document
                .stream
                .tokens
                .iter()
                .rev()
                .find(|token| cursor > token.offset && cursor <= token.offset + token.length)
                .or_else(|| {
                    document.stream.tokens.iter().find(|token| {
                        cursor >= token.offset && cursor < token.offset + token.length
                    })
                });
        let context_role = context_token.map(|token| &*token.role);
        let word_start = word_start_offset(&text, cursor);
        let member_access = word_start > 0 && text[..word_start].ends_with('.');
        let candidates: Vec<(usize, usize, String)> =
            if let Some(info) = params.pointer("/context/selectedCompletionInfo") {
                let selected_text = info.get("text").and_then(Value::as_str).unwrap_or("");
                let (selected_start, selected_end) = match info.get("range") {
                    Some(range) => self.range_offsets(&text, range),
                    None => (word_start, cursor),
                };
                ranked_inline_candidates(&text, cursor, &identifiers, context_role, member_access)
                    .into_iter()
                    .filter(|(_, _, word)| {
                        word.len() > selected_text.len() && word.starts_with(selected_text)
                    })
                    .map(|(_, _, word)| (selected_start, selected_end, word))
                    .collect()
            } else {
                ranked_inline_candidates(&text, cursor, &identifiers, context_role, member_access)
            };
        let items: Vec<Value> = candidates
            .into_iter()
            .map(|(start, end, candidate)| {
                json!({
                    "insertText": candidate,
                    "filterText": candidate,
                    "range": self.range_value(&text, start, end),
                })
            })
            .collect();
        json!({"items": items})
    }

    fn diagnostics(&mut self, uri: &str) -> Vec<Value> {
        let Some(text) = self
            .engine
            .document(uri)
            .map(|document| document.text.clone())
        else {
            return Vec::new();
        };
        let diagnostics = self.engine.diagnostics(uri);
        let index = LineIndex::new(&text);
        let encoding = self.encoding;
        diagnostics
            .iter()
            .map(|diagnostic| {
                let start = diagnostic.offset.unwrap_or(0).min(text.len());
                let end = diagnostic
                    .end_offset
                    .unwrap_or(start)
                    .min(text.len())
                    .max(start);
                let start_pos = index.position_of(&text, start, encoding);
                let end_pos = index.position_of(&text, end, encoding);
                let severity = match diagnostic.severity.as_str() {
                    "error" => 1,
                    "info" => 3,
                    _ => 2,
                };
                let mut data = serde_json::Map::new();
                data.insert("offset".to_string(), json!(start));
                data.insert("end".to_string(), json!(end));
                if let Some(rule) = &diagnostic.rule {
                    data.insert("rule".to_string(), json!(rule));
                }
                json!({
                    "range": {
                        "start": {"line": start_pos.line, "character": start_pos.character},
                        "end": {"line": end_pos.line, "character": end_pos.character},
                    },
                    "severity": severity,
                    "code": diagnostic.code,
                    "rule": diagnostic.rule,
                    "source": "semalume",
                    "message": diagnostic.message,
                    "data": Value::Object(data),
                })
            })
            .collect()
    }

    fn semantic_index(&self) -> Option<crate::SemanticIndex<'_>> {
        let restored = self.index_snapshot.borrow_mut().take();
        let mut index = restored
            .and_then(|value| {
                crate::SemanticIndex::from_snapshot(self.engine.lexicon(), &value).ok()
            })
            .unwrap_or_else(|| crate::SemanticIndex::new(self.engine.lexicon()));
        for uri in self.engine.document_uris() {
            if let Some(document) = self.engine.document(&uri) {
                let _ = index.update_document(&uri, &document.language, &document.text);
            }
        }
        let snapshot = index.snapshot();
        *self.index_snapshot.borrow_mut() = Some(snapshot);
        Some(index)
    }

    fn persist_index_cache(&self) {
        let Some(path) = &self.index_cache else {
            return;
        };
        if let Some(index) = self.semantic_index() {
            let _ = index.save_snapshot(path);
        }
    }

    fn write_index_cache(&self) {
        let Some(path) = &self.index_cache else {
            return;
        };
        let Some(snapshot) = self.index_snapshot.borrow().clone() else {
            return;
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let text = serde_json::to_string_pretty(&snapshot).unwrap_or_else(|_| "{}".to_string());
        let _ = std::fs::write(path, format!("{text}\n"));
    }

    fn index_workspace_file(&self, uri: &str, text: &str) -> bool {
        let restored = self.index_snapshot.borrow_mut().take();
        let mut index = restored
            .and_then(|value| {
                crate::SemanticIndex::from_snapshot(self.engine.lexicon(), &value).ok()
            })
            .unwrap_or_else(|| crate::SemanticIndex::new(self.engine.lexicon()));
        let indexed = index.update_document(uri, &self.language, text).is_ok();
        *self.index_snapshot.borrow_mut() = Some(index.snapshot());
        if indexed {
            self.write_index_cache();
        }
        indexed
    }

    fn remove_workspace_file(&self, uri: &str) -> bool {
        let restored = self.index_snapshot.borrow_mut().take();
        let mut index = restored
            .and_then(|value| {
                crate::SemanticIndex::from_snapshot(self.engine.lexicon(), &value).ok()
            })
            .unwrap_or_else(|| crate::SemanticIndex::new(self.engine.lexicon()));
        let removed = index.remove_document(uri);
        *self.index_snapshot.borrow_mut() = Some(index.snapshot());
        if removed {
            self.write_index_cache();
        }
        removed
    }

    fn token_at(&self, uri: &str, offset: usize) -> Option<(crate::Token, String, usize, usize)> {
        let document = self.engine.document(uri)?;
        let token = document
            .stream
            .tokens
            .iter()
            .find(|token| offset >= token.offset && offset < token.offset + token.length)
            .cloned()?;
        let text = document
            .text
            .get(token.offset..token.offset + token.length)
            .unwrap_or("")
            .to_string();
        let start = token.offset;
        let end = token.offset + token.length;
        Some((token, text, start, end))
    }

    fn occurrences(&self, uri: &str, needle: &str) -> Vec<(usize, usize, String, Vec<String>)> {
        let Some(document) = self.engine.document(uri) else {
            return Vec::new();
        };
        document
            .stream
            .tokens
            .iter()
            .filter_map(|token| {
                let text = document
                    .text
                    .get(token.offset..token.offset + token.length)?;
                if text == needle {
                    Some((
                        token.offset,
                        token.offset + token.length,
                        token.role.to_string(),
                        token.modifiers.clone(),
                    ))
                } else {
                    None
                }
            })
            .collect()
    }

    fn lsp_symbol_kind(kind: &str) -> u32 {
        match kind {
            "function" | "method" | "macro" | "decorator" => 12,
            "class" | "struct" | "interface" | "trait" | "enum" => 5,
            "namespace" | "module" => 3,
            "constant" => 14,
            "type" => 23,
            "property" | "label" | "tag" | "attribute" => 7,
            _ => 13,
        }
    }

    fn symbol_kind(role: &str) -> u32 {
        let lower = role.to_ascii_lowercase();
        if lower.contains("function") || lower.contains("method") {
            12
        } else if lower.contains("class") || lower.contains("struct") {
            5
        } else if lower.contains("namespace") || lower.contains("module") {
            3
        } else if lower.contains("constant") {
            14
        } else if lower.contains("type") {
            23
        } else if lower.contains("property") || lower.contains("label") {
            7
        } else {
            13
        }
    }

    fn is_declaration(modifiers: &[String]) -> bool {
        modifiers
            .iter()
            .any(|modifier| modifier == "declaration" || modifier == "definition")
    }

    fn is_symbol_token(role: &str, modifiers: &[String]) -> bool {
        Self::is_declaration(modifiers) || role.starts_with("entity.name")
    }

    fn call_hierarchy_item_json(
        &self,
        symbol: &crate::semantic_index::CallHierarchySymbol,
    ) -> Value {
        json!({
            "name": symbol.name,
            "kind": Self::lsp_symbol_kind(&symbol.kind),
            "uri": symbol.uri,
            "range": lsp_range_json(&symbol.range),
            "selectionRange": lsp_range_json(&symbol.selection_range),
            "data": {"uri": symbol.uri, "offset": symbol.offset},
        })
    }

    fn call_hierarchy_target(&self, params: &Value) -> Option<(String, usize)> {
        let item = params.get("item")?;
        let uri = item
            .get("uri")
            .or_else(|| item.pointer("/data/uri"))
            .and_then(Value::as_str)?
            .to_string();
        let offset = item
            .pointer("/data/offset")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .or_else(|| {
                let text = self.doc_text(&uri)?;
                let position = item.pointer("/selectionRange/start")?;
                Some(self.offset_of(&text, position))
            })?;
        Some((uri, offset))
    }

    fn handle(&mut self, message: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        if !message.is_object() {
            out.push(invalid_request(
                Value::Null,
                "invalid request: expected a JSON object",
            ));
            return out;
        }
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        // Responses to server-initiated requests (e.g.
        // `workspace/foldingRange/refresh`) carry an id but no method; they
        // are not client requests and must not be answered.
        if method.is_empty() && (message.get("result").is_some() || message.get("error").is_some())
        {
            return out;
        }
        if method.is_empty() {
            out.push(invalid_request(
                id.unwrap_or(Value::Null),
                "invalid request: missing method",
            ));
            return out;
        }
        let respond = |out: &mut Vec<Value>, result: Value| {
            if let Some(id) = &id {
                out.push(json!({"jsonrpc": "2.0", "id": id, "result": result}));
            }
        };
        let respond_error = |out: &mut Vec<Value>, code: i64, message: &str| {
            if let Some(id) = &id {
                out.push(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": code, "message": message}
                }));
            }
        };

        if method != "$/cancelRequest" {
            if let Some(id) = &id {
                let key = id.to_string();
                if self.cancelled.remove(&key) {
                    respond_error(&mut out, -32800, "RequestCancelled");
                    return out;
                }
            }
        }

        match method {
            "initialize" => {
                if let Some(encodings) = params
                    .pointer("/capabilities/general/positionEncodings")
                    .and_then(Value::as_array)
                {
                    for value in encodings {
                        if let Some(name) = value.as_str() {
                            if let Some(encoding) = PositionEncoding::parse(name) {
                                self.encoding = encoding;
                                break;
                            }
                        }
                    }
                }
                self.lsp319 = params
                    .pointer("/capabilities/experimental/semalume/lsp319")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || params
                        .pointer("/initializationOptions/lspVersion")
                        .and_then(Value::as_str)
                        .map(|value| value.starts_with("3.19"))
                        .unwrap_or(false);
                self.folding_refresh = params
                    .pointer("/capabilities/workspace/foldingRange/refreshSupport")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.completion_item_defaults = params
                    .pointer("/capabilities/textDocument/completion/completionList/itemDefaults")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                self.completion_apply_kind = params
                    .pointer(
                        "/capabilities/textDocument/completion/completionList/applyKindSupport",
                    )
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.snippet_support = params
                    .pointer("/capabilities/textDocument/completion/completionItem/snippetSupport")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.workspace_snippet_edits = params
                    .pointer("/capabilities/workspace/workspaceEdit/snippetEditSupport")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.workspace_document_changes = params
                    .pointer("/capabilities/workspace/workspaceEdit/documentChanges")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.code_action_documentation = params
                    .pointer("/capabilities/textDocument/codeAction/documentationSupport")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut code_action_provider = json!({
                    "codeActionKinds": [
                        "quickfix",
                        "source.fixAll.semalume",
                        "refactor.rewrite.semalume"
                    ],
                    "resolveProvider": true,
                });
                if self.code_action_documentation {
                    code_action_provider["documentation"] = json!([
                        {
                            "kind": "source.fixAll.semalume",
                            "command": {
                                "title": "Format the document using the Semalume formatting model",
                                "command": "semalume.documentation",
                                "arguments": ["source.fixAll.semalume"],
                            },
                        },
                        {
                            "kind": "refactor.rewrite.semalume",
                            "command": {
                                "title": "Wrap the selection using the Semalume formatting model pairs",
                                "command": "semalume.documentation",
                                "arguments": ["refactor.rewrite.semalume"],
                            },
                        },
                    ]);
                }
                let mut capabilities = json!({
                    "positionEncoding": self.encoding.name(),
                    "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": false}},
                    "semanticTokensProvider": {
                        "legend": {"tokenTypes": semtokens::TOKEN_TYPES, "tokenModifiers": semtokens::TOKEN_MODIFIERS},
                        "full": {"delta": true},
                        "range": true,
                    },
                    "diagnosticProvider": {"identifier": "semalume", "interFileDependencies": false, "workspaceDiagnostics": true},
                    "inlineCompletionProvider": {"workDoneProgress": false},
                    "hoverProvider": true,
                    "completionProvider": {"resolveProvider": true, "triggerCharacters": [".", ":", "\"", "'", "("]},
                    "definitionProvider": true,
                    "declarationProvider": true,
                    "typeDefinitionProvider": true,
                    "implementationProvider": true,
                    "referencesProvider": true,
                    "renameProvider": {"prepareProvider": true},
                    "documentHighlightProvider": true,
                    "documentSymbolProvider": true,
                    "workspaceSymbolProvider": true,
                    "foldingRangeProvider": true,
                    "selectionRangeProvider": true,
                    "inlayHintProvider": {"resolveProvider": true},
                    "codeActionProvider": code_action_provider,
                    "documentLinkProvider": {"resolveProvider": true},
                    "codeLensProvider": {"resolveProvider": true},
                    "documentFormattingProvider": true,
                    "documentRangeFormattingProvider": true,
                    "documentOnTypeFormattingProvider": {"firstTriggerCharacter": "\n", "moreTriggerCharacter": ["}", "]", ")", ";"]},
                    "callHierarchyProvider": true,
                    "workspace": {
                        "workspaceFolders": {"supported": true, "changeNotifications": false},
                        "textDocumentContent": {"schemes": ["file", "semalume"]},
                    },
                });
                if self.lsp319 {
                    capabilities["experimental"] = json!({
                        "semalume": {
                            "streamingSemanticTokens": {
                                "chunks": true,
                                "replace": true,
                                "cancel": true,
                                "checkpoints": true,
                            },
                            "lsp319": {
                                "semanticTokensLanguageMetadata": true,
                                "augmentedSemanticTokens": true,
                                "multiRangeFormatting": true,
                                "inlineCompletion": true,
                                "foldingRangeRefresh": true,
                                "completionApplyKind": true,
                            }
                        }
                    });
                }
                respond(
                    &mut out,
                    json!({
                        "capabilities": capabilities,
                        "serverInfo": {"name": "semalume-rs", "version": crate::VERSION},
                    }),
                );
            }
            "initialized" => {}
            "shutdown" => {
                self.shutdown = true;
                respond(&mut out, Value::Null);
            }
            "exit" => {}
            "$/cancelRequest" => {
                if let Some(cancel_id) = params.get("id") {
                    self.cancelled.insert(cancel_id.to_string());
                }
            }
            "$/setTrace" => {}
            "textDocument/didOpen" => {
                if let Some(doc) = params.get("textDocument") {
                    let uri = doc
                        .get("uri")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let text = doc
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let version = doc.get("version").and_then(Value::as_i64).unwrap_or(1);
                    let _ = self.engine.open(&uri, version, &text);
                    self.semantic_cache.remove(&uri);
                    if !self.open_docs.contains(&uri) {
                        self.open_docs.push(uri.clone());
                    }
                    self.persist_index_cache();
                    out.push(json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {"uri": uri, "diagnostics": self.diagnostics(&uri)}
                    }));
                }
            }
            "textDocument/didChange" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let version = params
                    .pointer("/textDocument/version")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                // LSP document versions are strictly increasing. A change
                // carrying a stale (or missing) version must not roll the
                // document back or apply edits against newer text; ignore it
                // and republish the current diagnostics.
                let stale = self
                    .engine
                    .document(&uri)
                    .map(|document| version <= document.version)
                    .unwrap_or(false);
                if stale {
                    out.push(json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {"uri": uri, "diagnostics": self.diagnostics(&uri)}
                    }));
                    return out;
                }
                let mut text = self.doc_text(&uri).unwrap_or_default();
                let mut changes: Vec<TextChange> = Vec::new();
                if let Some(items) = params.get("contentChanges").and_then(Value::as_array) {
                    for item in items {
                        // A malformed change (not an object, or without a
                        // string `text`) is skipped rather than being read
                        // as a full-document replacement with empty text.
                        let Some(new_text) = item.get("text").and_then(Value::as_str) else {
                            continue;
                        };
                        if let Some(range) = item.get("range") {
                            let (start, end) = self.range_offsets(&text, range);
                            if start <= end && end <= text.len() {
                                text.replace_range(start..end, new_text);
                                changes.push(TextChange {
                                    start,
                                    end,
                                    text: new_text.to_string(),
                                });
                            }
                        } else {
                            let old_len = text.len();
                            text = new_text.to_string();
                            changes.push(TextChange {
                                start: 0,
                                end: old_len,
                                text: new_text.to_string(),
                            });
                        }
                    }
                }
                let _ = self.engine.change(&uri, version, &changes);
                let _ = text;
                self.persist_index_cache();
                out.push(json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": self.diagnostics(&uri)}
                }));
                if self.folding_refresh {
                    self.next_request_id += 1;
                    out.push(folding_refresh_request(self.next_request_id));
                }
            }
            "textDocument/didSave" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                out.push(json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": self.diagnostics(uri)}
                }));
            }
            "textDocument/didClose" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.engine.close(uri);
                self.semantic_cache.remove(uri);
                self.open_docs.retain(|open| open != uri);
                self.persist_index_cache();
                out.push(json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": []}
                }));
            }
            "textDocument/semanticTokens/full" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match self.engine.semantic_tokens_full(uri, self.encoding) {
                    Ok(data) => {
                        let document = self.engine.document(uri);
                        let hash = document
                            .map(|doc| doc.text_hash.clone())
                            .unwrap_or_default();
                        let result_id = semtokens::result_id(&hash, self.encoding);
                        self.semantic_cache
                            .insert(uri.to_string(), (result_id.clone(), data.clone()));
                        respond(&mut out, json!({"resultId": result_id, "data": data}));
                    }
                    Err(error) => respond_error(&mut out, -32602, &error.to_string()),
                }
            }
            "textDocument/semanticTokens/full/delta" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let previous_id = params
                    .get("previousResultId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match self.engine.semantic_tokens_full(uri, self.encoding) {
                    Ok(data) => {
                        let document = self.engine.document(uri);
                        let hash = document
                            .map(|doc| doc.text_hash.clone())
                            .unwrap_or_default();
                        let result_id = semtokens::result_id(&hash, self.encoding);
                        let cached = self.semantic_cache.get(uri).cloned();
                        let response = match cached {
                            Some((cached_id, cached_data)) if cached_id == previous_id => {
                                let edits = semtokens::delta(&cached_data, &data);
                                json!({"resultId": result_id, "edits": edits})
                            }
                            _ => json!({"resultId": result_id, "data": data}),
                        };
                        self.semantic_cache
                            .insert(uri.to_string(), (result_id, data));
                        respond(&mut out, response);
                    }
                    Err(error) => respond_error(&mut out, -32602, &error.to_string()),
                }
            }
            "textDocument/semanticTokens/range" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let (start, end) = match params.get("range") {
                    Some(range) => self.range_offsets(&text, range),
                    None => (0, text.len()),
                };
                match self
                    .engine
                    .semantic_tokens_range(uri, self.encoding, start, end)
                {
                    Ok(data) => respond(&mut out, json!({"data": data})),
                    Err(error) => respond_error(&mut out, -32602, &error.to_string()),
                }
            }
            "semalume/stream" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let chunks: Vec<String> =
                    if let Some(values) = params.get("chunks").and_then(Value::as_array) {
                        let mut parsed = Vec::new();
                        let mut valid = true;
                        for value in values {
                            if let Some(text) = value.as_str() {
                                parsed.push(text.to_string());
                            } else {
                                valid = false;
                                break;
                            }
                        }
                        if !valid {
                            respond_error(&mut out, -32602, "`chunks` entries must be strings");
                            return out;
                        }
                        parsed
                    } else if let Some(text) = params.get("text").and_then(Value::as_str) {
                        vec![text.to_string()]
                    } else {
                        respond_error(&mut out, -32602, "missing chunks");
                        return out;
                    };
                let entry = self.engine.entry().map(str::to_string);
                let placeholder = IncrementalEngine::new(
                    crate::Lexicon::new(),
                    &self.language,
                    entry.as_deref(),
                );
                let engine = std::mem::replace(&mut self.engine, placeholder);
                let mut session = crate::StreamingTokenizer::from_engine(engine, uri.clone());
                let outcome = (|| -> Result<Vec<Value>, (i64, String)> {
                    let mut updates = Vec::new();
                    for chunk in &chunks {
                        updates.push(
                            session
                                .append(chunk)
                                .map_err(|error| (-32602, error.to_string()))?
                                .to_value(),
                        );
                    }
                    Ok(updates)
                })();
                let state = session.state_value();
                let checkpoint = session.checkpoint();
                self.engine = session.into_engine();
                match outcome {
                    Ok(updates) => {
                        if let Some(document) = self.engine.document(&uri).cloned() {
                            if !self.open_docs.contains(&uri) {
                                self.open_docs.push(uri.clone());
                            }
                            self.persist_index_cache();
                            let data = self
                                .engine
                                .semantic_tokens_full(&uri, self.encoding)
                                .unwrap_or_default();
                            let result_id =
                                semtokens::result_id(&document.text_hash, self.encoding);
                            self.semantic_cache
                                .insert(uri.clone(), (result_id.clone(), data.clone()));
                            respond(
                                &mut out,
                                json!({
                                    "kind": "semalume.stream-result",
                                    "schema_version": "1.0.0",
                                    "uri": uri,
                                    "version": document.version,
                                    "updates": updates,
                                    "state": state,
                                    "checkpoint": checkpoint,
                                    "semanticTokens": {
                                        "encoding": self.encoding.name(),
                                        "resultId": result_id,
                                        "data": data,
                                    },
                                }),
                            );
                            out.push(json!({
                                "jsonrpc": "2.0",
                                "method": "textDocument/publishDiagnostics",
                                "params": {"uri": uri, "diagnostics": self.diagnostics(&uri)}
                            }));
                        } else {
                            respond_error(&mut out, -32602, "unknown document");
                        }
                    }
                    Err((code, message)) => respond_error(&mut out, code, &message),
                }
            }
            "semalume/experimental/augmentedSemanticTokens" if self.lsp319 => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(document) = self.engine.document(uri) else {
                    respond_error(&mut out, -32602, "unknown document");
                    return out;
                };
                let index = LineIndex::new(&document.text);
                let encoding = self.encoding;
                let text = &document.text;
                let mut cursor = PositionCursor::new();
                let tokens: Vec<Value> = document
                    .stream
                    .tokens
                    .iter()
                    .map(|token| {
                        let position =
                            cursor.position_at(&index, text, token.offset, encoding);
                        let end = cursor.position_at(
                            &index,
                            text,
                            token.offset + token.length,
                            encoding,
                        );
                        json!({
                            "line": position.line,
                            "start": position.character,
                            "length": if end.line == position.line {
                                end.character.saturating_sub(position.character)
                            } else { 1 },
                            "tokenType": semtokens::token_type_name(&token.role),
                            "modifiers": token.modifiers,
                            "language": token.language,
                        })
                    })
                    .collect();
                respond(&mut out, json!({"tokens": tokens}));
            }
            "textDocument/diagnostic" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let items = self.diagnostics(uri);
                let hash = self
                    .engine
                    .document(uri)
                    .map(|document| document.text_hash.clone())
                    .unwrap_or_default();
                respond(
                    &mut out,
                    json!({"kind": "full", "resultId": hash, "items": items}),
                );
            }
            "workspace/diagnostic" => {
                let mut items = Vec::new();
                for uri in self.document_uris() {
                    let version = self
                        .engine
                        .document(&uri)
                        .map(|document| document.version)
                        .unwrap_or(0);
                    let diagnostics = self.diagnostics(&uri);
                    if !diagnostics.is_empty() {
                        items.push(json!({
                            "uri": uri,
                            "version": version,
                            "kind": "full",
                            "items": diagnostics,
                        }));
                    }
                }
                respond(&mut out, json!({"items": items}));
            }
            "textDocument/hover" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
                match self.token_at(uri, offset) {
                    Some((token, value, start, end)) => {
                        respond(
                            &mut out,
                            json!({
                                "contents": {
                                    "kind": "markdown",
                                    "value": hover_markdown(&token, &value),
                                },
                                "range": self.range_value(&text, start, end),
                            }),
                        );
                    }
                    None => respond(&mut out, Value::Null),
                }
            }
            "textDocument/inlineCompletion" => {
                let result = self.inline_completion(&params);
                respond(&mut out, result);
            }
            "textDocument/completion" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut items: Vec<Value> = Vec::new();
                let mut seen: HashSet<String> = HashSet::new();
                if let Some(vocabulary) = &self.vocabulary {
                    for role in vocabulary.role_names() {
                        seen.insert(role.clone());
                        items.push(json!({
                            "label": role,
                            "kind": 14,
                            "detail": "semalume role",
                            "data": {"role": role, "kind": "role"},
                        }));
                    }
                }
                if let Some(document) = self.engine.document(uri) {
                    let mut words: Vec<(String, String)> = document
                        .stream
                        .tokens
                        .iter()
                        .filter_map(|token| {
                            let text = document
                                .text
                                .get(token.offset..token.offset + token.length)?;
                            if text
                                .chars()
                                .all(|character| character.is_alphanumeric() || character == '_')
                                && text
                                    .chars()
                                    .next()
                                    .map(|character| character.is_alphabetic())
                                    .unwrap_or(false)
                            {
                                Some((text.to_string(), token.role.to_string()))
                            } else {
                                None
                            }
                        })
                        .collect();
                    words.sort();
                    words.dedup();
                    for (word, role) in words {
                        if seen.insert(format!("word:{word}")) {
                            items.push(json!({
                                "label": word,
                                "kind": 1,
                                "detail": role,
                                "data": {"word": word, "role": role, "kind": "word"},
                            }));
                        }
                    }
                }
                if self.snippet_support {
                    let model = self.model_for();
                    for pair in &model.constructs.pairs {
                        let label = format!("{}{}", pair.open, pair.close);
                        if seen.insert(format!("snippet:{label}")) {
                            items.push(json!({
                                "label": label,
                                "kind": 15,
                                "detail": "semalume snippet",
                                "filterText": pair.open,
                                "insertText": format!("{}${{1}}{}", pair.open, pair.close),
                                "insertTextFormat": 2,
                                "data": {"kind": "snippet", "pair": label},
                            }));
                        }
                    }
                }
                let edit_range = self.engine.document(uri).and_then(|document| {
                    let position = params.get("position")?;
                    let offset = self.offset_of(&document.text, position);
                    let start = word_start_offset(&document.text, offset);
                    Some(self.range_value(&document.text, start, offset))
                });
                respond(
                    &mut out,
                    completion_list_payload(
                        items,
                        &self.completion_item_defaults,
                        self.completion_apply_kind,
                        edit_range,
                    ),
                );
            }
            "completionItem/resolve" => {
                let mut item = params.clone();
                if let Some(data) = params.get("data").cloned() {
                    if let Some(role) = data.get("role").and_then(Value::as_str) {
                        item["documentation"] = json!({
                            "kind": "markdown",
                            "value": format!("Semalume role `{role}` (resolved from the semantic model)."),
                        });
                    }
                }
                respond(&mut out, item);
            }
            "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/typeDefinition"
            | "textDocument/implementation" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
                let locations = self
                    .semantic_index()
                    .map(|index| index.definition(uri, offset))
                    .unwrap_or_default();
                if locations.is_empty() {
                    respond(&mut out, Value::Null);
                } else {
                    let values: Vec<Value> = locations
                        .into_iter()
                        .map(|location| {
                            json!({"uri": location.uri, "range": lsp_range_json(&location.range)})
                        })
                        .collect();
                    respond(&mut out, Value::Array(values));
                }
            }
            "textDocument/references" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
                let include_declaration = params
                    .pointer("/context/includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let locations = self
                    .semantic_index()
                    .map(|index| index.references(uri, offset, include_declaration))
                    .unwrap_or_default();
                let values: Vec<Value> = locations
                    .into_iter()
                    .map(|location| {
                        json!({"uri": location.uri, "range": lsp_range_json(&location.range)})
                    })
                    .collect();
                respond(&mut out, Value::Array(values));
            }
            "textDocument/prepareRename" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
                match self.token_at(uri, offset) {
                    Some((_, value, start, end)) => respond(
                        &mut out,
                        json!({"range": self.range_value(&text, start, end), "placeholder": value}),
                    ),
                    None => respond(&mut out, Value::Null),
                }
            }
            "textDocument/rename" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
                let new_name = params.get("newName").and_then(Value::as_str).unwrap_or("");
                let edits = self
                    .semantic_index()
                    .map(|index| index.rename_edits(uri, offset, new_name))
                    .unwrap_or_default();
                if edits.is_empty() {
                    respond(&mut out, Value::Null);
                } else {
                    let mut changes = serde_json::Map::new();
                    for (target_uri, edit) in edits {
                        let entry = changes
                            .entry(target_uri)
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if let Value::Array(list) = entry {
                            list.push(json!({
                                "range": lsp_range_json(&edit.range),
                                "newText": edit.new_text,
                            }));
                        }
                    }
                    respond(&mut out, json!({"changes": Value::Object(changes)}));
                }
            }
            "textDocument/prepareCallHierarchy" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
                match self
                    .semantic_index()
                    .and_then(|index| index.prepare_call_hierarchy(uri, offset))
                {
                    Some(symbol) => {
                        let item = self.call_hierarchy_item_json(&symbol);
                        respond(&mut out, Value::Array(vec![item]));
                    }
                    None => respond(&mut out, Value::Null),
                }
            }
            "callHierarchy/incomingCalls" => {
                let edges = match self.call_hierarchy_target(&params) {
                    Some((uri, offset)) => self
                        .semantic_index()
                        .map(|index| index.call_hierarchy_incoming(&uri, offset))
                        .unwrap_or_default(),
                    None => Vec::new(),
                };
                let values: Vec<Value> = edges
                    .into_iter()
                    .map(|edge| {
                        json!({
                            "from": self.call_hierarchy_item_json(&edge.symbol),
                            "fromRanges": [lsp_range_json(&edge.from_range)],
                        })
                    })
                    .collect();
                respond(&mut out, Value::Array(values));
            }
            "callHierarchy/outgoingCalls" => {
                let edges = match self.call_hierarchy_target(&params) {
                    Some((uri, offset)) => self
                        .semantic_index()
                        .map(|index| index.call_hierarchy_outgoing(&uri, offset))
                        .unwrap_or_default(),
                    None => Vec::new(),
                };
                let values: Vec<Value> = edges
                    .into_iter()
                    .map(|edge| {
                        json!({
                            "to": self.call_hierarchy_item_json(&edge.symbol),
                            "fromRanges": [lsp_range_json(&edge.from_range)],
                        })
                    })
                    .collect();
                respond(&mut out, Value::Array(values));
            }
            "textDocument/documentHighlight" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let text = self.doc_text(uri).unwrap_or_default();
                let offset = self.offset_of(&text, params.get("position").unwrap_or(&Value::Null));
                let mut highlights = Vec::new();
                if let Some((_, value, _, _)) = self.token_at(uri, offset) {
                    for (start, end, _, modifiers) in self.occurrences(uri, &value) {
                        highlights.push(json!({
                            "range": self.range_value(&text, start, end),
                            "kind": if Self::is_declaration(&modifiers) { 3 } else { 2 },
                        }));
                    }
                }
                respond(&mut out, Value::Array(highlights));
            }
            "textDocument/documentSymbol" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                respond(&mut out, Value::Array(self.document_symbols(uri)));
            }
            "workspace/symbol" => {
                let query = params.get("query").and_then(Value::as_str).unwrap_or("");
                let symbols: Vec<Value> = self
                    .semantic_index()
                    .map(|index| {
                        index
                            .workspace_symbols(query)
                            .into_iter()
                            .map(|(name, kind, uri, range)| {
                                json!({
                                    "name": name,
                                    "kind": Self::lsp_symbol_kind(&kind),
                                    "location": {"uri": uri, "range": lsp_range_json(&range)},
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                respond(&mut out, Value::Array(symbols));
            }
            "textDocument/foldingRange" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                respond(&mut out, Value::Array(self.folding_ranges(uri)));
            }
            "textDocument/selectionRange" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let positions = params
                    .get("positions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let ranges: Vec<Value> = positions
                    .iter()
                    .map(|position| self.selection_range(uri, position))
                    .collect();
                respond(&mut out, Value::Array(ranges));
            }
            "textDocument/inlayHint" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                respond(&mut out, Value::Array(self.inlay_hints(uri)));
            }
            "inlayHint/resolve" | "codeAction/resolve" | "documentLink/resolve" => {
                respond(&mut out, params);
            }
            "codeLens/resolve" => {
                let mut lens = params.clone();
                if let Some(data) = params.get("data") {
                    let role = data.get("role").and_then(Value::as_str).unwrap_or("");
                    lens["command"] = json!({
                        "title": format!("Semalume role: {role}"),
                        "command": "semalume.showRole",
                        "arguments": [data.get("uri").cloned().unwrap_or(Value::Null), data.get("offset").cloned().unwrap_or(Value::Null)],
                    });
                }
                respond(&mut out, lens);
            }
            "textDocument/codeAction" => {
                respond(&mut out, Value::Array(self.code_actions(&params)));
            }
            "textDocument/documentLink" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(document) = self.engine.document(uri) else {
                    respond(&mut out, Value::Array(Vec::new()));
                    return out;
                };
                let mut links = Vec::new();
                for token in &document.stream.tokens {
                    let Some(value) = document.text.get(token.offset..token.offset + token.length)
                    else {
                        continue;
                    };
                    let mut rest = value;
                    let mut base = 0usize;
                    for scheme in ["https://", "http://"] {
                        if let Some(start) = rest.find(scheme) {
                            let target_end = rest[start..]
                                .find(|character: char| {
                                    character.is_whitespace()
                                        || matches!(character, '"' | '\'' | ')' | '>' | '<')
                                })
                                .map(|index| start + index)
                                .unwrap_or(rest.len());
                            let target = &rest[start..target_end];
                            links.push(json!({
                                "range": self.range_value(&document.text, token.offset + base + start, token.offset + base + target_end),
                                "target": target,
                            }));
                            base += target_end;
                            rest = &rest[target_end..];
                        }
                    }
                }
                respond(&mut out, Value::Array(links));
            }
            "textDocument/codeLens" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(document) = self.engine.document(uri) else {
                    respond(&mut out, Value::Array(Vec::new()));
                    return out;
                };
                let mut lenses = Vec::new();
                for token in &document.stream.tokens {
                    if Self::is_symbol_token(&token.role, &token.modifiers) {
                        lenses.push(json!({
                            "range": self.range_value(&document.text, token.offset, token.offset + token.length),
                            "data": {"uri": uri, "offset": token.offset, "role": token.role},
                        }));
                    }
                }
                respond(&mut out, Value::Array(lenses));
            }
            "textDocument/formatting" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                respond(
                    &mut out,
                    Value::Array(self.format_document_edits(uri, &params)),
                );
            }
            "textDocument/rangeFormatting" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                respond(
                    &mut out,
                    Value::Array(self.format_range_edits(uri, &params)),
                );
            }
            "textDocument/rangesFormatting" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let ranges = params
                    .get("ranges")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut all: Vec<Value> = Vec::new();
                for range in ranges {
                    let mut sub = params.clone();
                    sub["range"] = range;
                    all.extend(self.format_range_edits(uri, &sub));
                }
                respond(&mut out, Value::Array(all));
            }
            "textDocument/onTypeFormatting" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                respond(&mut out, Value::Array(self.on_type_edits(uri, &params)));
            }
            "workspace/textDocumentContent" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                match self.engine.document(uri) {
                    Some(document) => respond(&mut out, json!({"text": document.text})),
                    None => {
                        respond_error(&mut out, -32602, &format!("unknown text document: {uri}"))
                    }
                }
            }
            "workspace/didChangeConfiguration"
            | "workspace/didChangeWatchedFiles"
            | "workspace/didChangeWorkspaceFolders"
            | "textDocument/willSave" => {}
            _ => {
                respond_error(&mut out, -32601, &format!("method not found: {method}"));
            }
        }
        out
    }

    fn document_uris(&self) -> Vec<String> {
        let mut uris = self.open_docs.clone();
        uris.sort();
        uris.dedup();
        uris
    }

    fn document_symbols(&self, uri: &str) -> Vec<Value> {
        let Some(document) = self.engine.document(uri) else {
            return Vec::new();
        };
        let mut symbols = Vec::new();
        for token in &document.stream.tokens {
            let Some(value) = document.text.get(token.offset..token.offset + token.length) else {
                continue;
            };
            let entity = token.role.starts_with("entity.name");
            if !Self::is_declaration(&token.modifiers) && !entity {
                continue;
            }
            let range = self.range_value(&document.text, token.offset, token.offset + token.length);
            symbols.push(json!({
                "name": value,
                "kind": Self::symbol_kind(&token.role),
                "range": range,
                "selectionRange": range,
                "detail": token.role,
                "children": [],
            }));
        }
        symbols
    }

    fn folding_ranges(&self, uri: &str) -> Vec<Value> {
        let Some(document) = self.engine.document(uri) else {
            return Vec::new();
        };
        let model = self.model_for();
        let (openers, closers) = parse_pairs(&model);
        let index = LineIndex::new(&document.text);
        let line_of = |offset: usize| -> usize {
            index
                .position_of(&document.text, offset, PositionEncoding::Utf32)
                .line as usize
        };
        let mut ranges = Vec::new();
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for token in &document.stream.tokens {
            let Some(value) = document.text.get(token.offset..token.offset + token.length) else {
                continue;
            };
            if openers.iter().any(|opener| opener == value) {
                stack.push((
                    openers
                        .iter()
                        .position(|opener| opener == value)
                        .unwrap_or(0),
                    line_of(token.offset),
                ));
            } else if let Some(close_index) = closers.iter().position(|closer| closer == value) {
                if let Some((open_index, start_line)) = stack.pop() {
                    let _ = open_index;
                    let _ = close_index;
                    let end_line = line_of(token.offset);
                    if end_line > start_line {
                        ranges.push(json!({
                            "startLine": start_line,
                            "endLine": end_line,
                            "kind": "region",
                        }));
                    }
                }
            }
        }
        for token in &document.stream.tokens {
            let start_line = line_of(token.offset);
            let end_line = line_of(token.offset + token.length);
            if end_line > start_line {
                let kind = if token.role.starts_with("comment") {
                    "comment"
                } else {
                    "region"
                };
                ranges.push(json!({
                    "startLine": start_line,
                    "endLine": end_line,
                    "kind": kind,
                }));
            }
        }
        ranges.sort_by_key(|range| {
            (
                range.get("startLine").and_then(Value::as_u64).unwrap_or(0),
                range.get("endLine").and_then(Value::as_u64).unwrap_or(0),
            )
        });
        ranges
    }

    fn selection_range(&self, uri: &str, position: &Value) -> Value {
        let text = self.doc_text(uri).unwrap_or_default();
        let offset = self.offset_of(&text, position);
        let model = self.model_for();
        let (openers, closers) = parse_pairs(&model);
        let mut chain: Vec<Value> = Vec::new();
        if let Some((_, _, start, end)) = self.token_at(uri, offset) {
            chain.push(self.range_value(&text, start, end));
        }
        let index = LineIndex::new(&text);
        let line = index.position_of(&text, offset, self.encoding).line as usize;
        if let (Some(line_start), Some(next_start)) =
            (index.line_start(line), index.line_start(line + 1))
        {
            let end = next_start.saturating_sub(1);
            chain.push(self.range_value(&text, line_start, end.max(line_start)));
        } else if let Some(line_start) = index.line_start(line) {
            chain.push(self.range_value(&text, line_start, text.len()));
        }
        // Enclosing balanced group, if any.
        if let Some(document) = self.engine.document(uri) {
            let mut stack: Vec<usize> = Vec::new();
            for token in &document.stream.tokens {
                if token.offset + token.length <= offset {
                    let Some(value) = document.text.get(token.offset..token.offset + token.length)
                    else {
                        continue;
                    };
                    if openers.iter().any(|opener| opener == value) {
                        stack.push(token.offset);
                    } else if closers.iter().any(|closer| closer == value) {
                        stack.pop();
                    }
                    continue;
                }
                if token.offset >= offset {
                    break;
                }
            }
            if let Some(open_offset) = stack.last().copied() {
                // Find the matching close token's end.
                let mut depth = 0usize;
                for token in &document.stream.tokens {
                    if token.offset < open_offset {
                        continue;
                    }
                    let Some(value) = document.text.get(token.offset..token.offset + token.length)
                    else {
                        continue;
                    };
                    if openers.iter().any(|opener| opener == value) {
                        depth += 1;
                    } else if closers.iter().any(|closer| closer == value) {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            chain.push(self.range_value(
                                &text,
                                open_offset,
                                token.offset + token.length,
                            ));
                            break;
                        }
                    }
                }
            }
        }
        if chain.is_empty() || chain.last() != Some(&self.range_value(&text, 0, text.len())) {
            chain.push(self.range_value(&text, 0, text.len()));
        }
        // Build nested SelectionRange from outermost to innermost.
        let mut current: Option<Value> = None;
        for range in chain.into_iter().rev() {
            current = Some(match current {
                Some(parent) => json!({"range": range, "parent": parent}),
                None => json!({"range": range}),
            });
        }
        current.unwrap_or(json!({"range": self.range_value(&text, 0, 0)}))
    }

    fn inlay_hints(&self, uri: &str) -> Vec<Value> {
        let Some(document) = self.engine.document(uri) else {
            return Vec::new();
        };
        let mut hints = Vec::new();
        for token in &document.stream.tokens {
            if Self::is_symbol_token(&token.role, &token.modifiers) {
                let end = token.offset + token.length;
                hints.push(json!({
                    "position": self.position_value(&document.text, end),
                    "label": format!(": {}", token.role),
                    "kind": 1,
                    "paddingLeft": true,
                    "data": {"uri": uri, "offset": token.offset},
                }));
            }
        }
        hints
    }

    fn code_actions(&mut self, params: &Value) -> Vec<Value> {
        let uri = params
            .pointer("/textDocument/uri")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut actions = Vec::new();
        let edits = self.format_document_edits(uri, params);
        if !edits.is_empty() {
            actions.push(json!({
                "title": "Format document with Semalume",
                "kind": "source.fixAll.semalume",
                "isPreferred": true,
                "edit": {"changes": {uri: edits}},
            }));
        }
        // Quickfix for recovery diagnostics: replace the diagnostic's span with
        // its recovered text unchanged is a no-op, so offer a model inspection
        // command instead.
        if let Some(range) = params.get("range") {
            let document_uri = self
                .engine
                .document(uri)
                .map(|document| document.uri.clone());
            if let Some(document_uri) = document_uri {
                let diagnostics = self.diagnostics(uri);
                for diagnostic in diagnostics {
                    if diagnostic.get("severity").and_then(Value::as_u64) == Some(1) {
                        actions.push(json!({
                            "title": format!("Inspect Semalume diagnostic {}", diagnostic.get("code").and_then(Value::as_str).unwrap_or("")),
                            "kind": "quickfix",
                            "diagnostic": diagnostic,
                            "command": {
                                "title": "Inspect diagnostic",
                                "command": "semalume.showDiagnostic",
                                "arguments": [document_uri, diagnostic.get("code")],
                            },
                        }));
                    }
                }
            }
            if let Some(document) = self.engine.document(uri).cloned() {
                let (start, end) = self.range_offsets(&document.text, range);
                if start < end && end <= document.text.len() {
                    let original = &document.text[start..end];
                    let range_value = self.range_value(&document.text, start, end);
                    let model = self.model_for();
                    for pair in &model.constructs.pairs {
                        let title = format!("Wrap selection in {}...{}", pair.open, pair.close);
                        if self.workspace_snippet_edits {
                            let snippet = format!(
                                "{}${{1:{}}}{}",
                                pair.open,
                                escape_snippet_placeholder(original),
                                pair.close
                            );
                            actions.push(json!({
                                "title": title,
                                "kind": "refactor.rewrite.semalume",
                                "edit": {
                                    "documentChanges": [{
                                        "textDocument": {"uri": uri, "version": document.version},
                                        "edits": [{
                                            "range": range_value,
                                            "snippet": {"kind": "snippet", "value": snippet},
                                        }],
                                    }],
                                },
                            }));
                        } else if self.workspace_document_changes {
                            actions.push(json!({
                                "title": title,
                                "kind": "refactor.rewrite.semalume",
                                "edit": {
                                    "documentChanges": [{
                                        "textDocument": {"uri": uri, "version": document.version},
                                        "edits": [{
                                            "range": range_value,
                                            "newText": format!("{}{}{}", pair.open, original, pair.close),
                                        }],
                                    }],
                                },
                            }));
                        } else {
                            actions.push(json!({
                                "title": title,
                                "kind": "refactor.rewrite.semalume",
                                "edit": {
                                    "changes": {uri: [{
                                        "range": range_value,
                                        "newText": format!("{}{}{}", pair.open, original, pair.close),
                                    }]},
                                },
                            }));
                        }
                    }
                }
            }
        }
        actions
    }

    fn format_document_edits(&self, uri: &str, params: &Value) -> Vec<Value> {
        let Some(document) = self.engine.document(uri) else {
            return Vec::new();
        };
        let mut model = self.model_for();
        if let Some(options) = params.get("options") {
            if options.get("insertSpaces").and_then(Value::as_bool) == Some(true) {
                if let Some(tab_size) = options.get("tabSize").and_then(Value::as_u64) {
                    model.options.indent_width = tab_size as usize;
                }
            }
        }
        let edits = format_document(&document.stream, &document.text, &model).unwrap_or_default();
        edits
            .into_iter()
            .map(|edit| {
                json!({
                    "range": self.range_value(&document.text, edit.start, edit.end),
                    "newText": edit.new_text,
                })
            })
            .collect()
    }

    fn format_range_edits(&self, uri: &str, params: &Value) -> Vec<Value> {
        let Some(document) = self.engine.document(uri) else {
            return Vec::new();
        };
        let model = self.model_for();
        let Some(range) = params.get("range") else {
            return Vec::new();
        };
        let (start, end) = self.range_offsets(&document.text, range);
        let edits =
            format_range(&document.stream, &document.text, &model, start, end).unwrap_or_default();
        edits
            .into_iter()
            .map(|edit| {
                json!({
                    "range": self.range_value(&document.text, edit.start, edit.end),
                    "newText": edit.new_text,
                })
            })
            .collect()
    }

    fn on_type_edits(&self, uri: &str, params: &Value) -> Vec<Value> {
        let Some(document) = self.engine.document(uri) else {
            return Vec::new();
        };
        let model = self.model_for();
        let position = params.get("position").unwrap_or(&Value::Null);
        let offset = self.offset_of(&document.text, position);
        let typed = params.get("ch").and_then(Value::as_str).unwrap_or("");
        let edits = format_on_type(&document.stream, &document.text, &model, offset, typed)
            .unwrap_or_default();
        edits
            .into_iter()
            .map(|edit| {
                json!({
                    "range": self.range_value(&document.text, edit.start, edit.end),
                    "newText": edit.new_text,
                })
            })
            .collect()
    }
}

/// Reads one framed JSON-RPC message from the LSP transport.
///
/// Returns `None` on a clean end of stream, `Some(Err(_))` for a framing or
/// JSON parse error the server must answer with `-32700` and then keep
/// serving, and `Some(Ok(_))` for a decoded message.
fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Result<Value, String>>> {
    let mut length: Option<usize> = None;
    loop {
        let mut raw = Vec::new();
        if reader.read_until(b'\n', &mut raw)? == 0 {
            return Ok(None);
        }
        let line = String::from_utf8_lossy(&raw);
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            length = rest.trim().parse().ok();
        }
    }
    let Some(length) = length else {
        return Ok(Some(Err(
            "missing or invalid Content-Length header".to_string()
        )));
    };
    let mut buffer = vec![0u8; length];
    match reader.read_exact(&mut buffer) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    match serde_json::from_slice::<Value>(&buffer) {
        Ok(value) => Ok(Some(Ok(value))),
        Err(error) => Ok(Some(Err(error.to_string()))),
    }
}

fn write_message(writer: &mut impl Write, value: &Value) -> io::Result<()> {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    write!(writer, "Content-Length: {}\r\n\r\n{}", text.len(), text)?;
    writer.flush()
}

fn serve_transport(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    mut handle: impl FnMut(&Value) -> Vec<Value>,
) -> io::Result<()> {
    while let Some(incoming) = read_message(reader)? {
        let message = match incoming {
            Ok(message) => message,
            Err(error) => {
                write_message(
                    writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": {"code": -32700, "message": format!("parse error: {error}")}
                    }),
                )?;
                continue;
            }
        };
        let is_exit = message.get("method").and_then(Value::as_str) == Some("exit");
        for response in handle(&message) {
            write_message(writer, &response)?;
        }
        if is_exit {
            break;
        }
    }
    Ok(())
}

pub fn serve(
    lexicon: crate::Lexicon,
    language: &str,
    entry: Option<&str>,
    format_model: Option<FormattingModel>,
    vocabulary: Option<Vocabulary>,
) -> io::Result<()> {
    serve_with_index_cache(lexicon, language, entry, format_model, vocabulary, None)
}

pub fn serve_with_index_cache(
    lexicon: crate::Lexicon,
    language: &str,
    entry: Option<&str>,
    format_model: Option<FormattingModel>,
    vocabulary: Option<Vocabulary>,
    index_cache: Option<PathBuf>,
) -> io::Result<()> {
    let mut state = LspState::new(
        lexicon,
        language,
        entry,
        format_model,
        vocabulary,
        index_cache,
    );
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(io::stdout());
    serve_transport(&mut reader, &mut writer, |message| state.handle(message))?;
    let _ = state.shutdown;
    Ok(())
}

const MAX_WORKSPACE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_WORKSPACE_FILES: usize = 5000;
const SKIPPED_WORKSPACE_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".cache",
    ".venv",
    "__pycache__",
];

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    uri.strip_prefix("file://")
        .map(percent_decode)
        .map(PathBuf::from)
}

fn path_to_uri(path: &std::path::Path) -> String {
    format!("file://{}", path.to_string_lossy())
}

fn workspace_roots(params: &Value) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(folders) = params
        .pointer("/workspaceFolders")
        .and_then(Value::as_array)
    {
        for folder in folders {
            if let Some(uri) = folder.get("uri").and_then(Value::as_str) {
                if let Some(path) = uri_to_path(uri) {
                    roots.push(path);
                }
            }
        }
    }
    if roots.is_empty() {
        if let Some(uri) = params.get("rootUri").and_then(Value::as_str) {
            if let Some(path) = uri_to_path(uri) {
                roots.push(path);
            }
        }
    }
    if roots.is_empty() {
        if let Some(path) = params.get("rootPath").and_then(Value::as_str) {
            roots.push(PathBuf::from(path));
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

fn collect_workspace_files(root: &std::path::Path, out: &mut Vec<PathBuf>, count: &mut usize) {
    if *count >= MAX_WORKSPACE_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut directories = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !SKIPPED_WORKSPACE_DIRS.contains(&name.as_ref()) {
                directories.push(path);
            }
        } else if metadata.is_file() && metadata.len() <= MAX_WORKSPACE_FILE_BYTES {
            out.push(path);
            *count += 1;
            if *count >= MAX_WORKSPACE_FILES {
                return;
            }
        }
    }
    for directory in directories {
        collect_workspace_files(&directory, out, count);
    }
}

struct WorkspaceState {
    manifest: WorkspaceManifest,
    states: Vec<LspState>,
    uri_languages: HashMap<String, String>,
    roots: Vec<PathBuf>,
}

impl WorkspaceState {
    fn new(
        manifest: WorkspaceManifest,
        format_model: Option<FormattingModel>,
        vocabulary: Option<Vocabulary>,
    ) -> io::Result<Self> {
        let mut states = Vec::with_capacity(manifest.languages.len());
        for language in &manifest.languages {
            let mut lexicon = crate::Lexicon::new();
            lexicon
                .load_language_with_embedded(
                    &language.id,
                    &language.grammar,
                    &language.classification,
                )
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
            if let Some(compiled) = &language.compiled {
                lexicon.load_compiled_plan(compiled).map_err(|error| {
                    io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
                })?;
            }
            if let Some(lint) = &language.lint {
                lexicon
                    .load_semantic_lint(&language.id, lint)
                    .map_err(|error| {
                        io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
                    })?;
            }
            if let Some(overlay) = &language.overlay {
                lexicon
                    .load_semantic_overlay(&language.id, overlay)
                    .map_err(|error| {
                        io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
                    })?;
            }
            let cache = manifest.index_cache_for(&language.id);
            states.push(LspState::new(
                lexicon,
                &language.id,
                language.entry.as_deref(),
                format_model.clone(),
                vocabulary.clone(),
                cache,
            ));
        }
        Ok(Self {
            manifest,
            states,
            uri_languages: HashMap::new(),
            roots: Vec::new(),
        })
    }

    fn scan_root(&mut self, root: &std::path::Path) {
        if !root.is_dir() {
            return;
        }
        if !self.roots.iter().any(|existing| existing == root) {
            self.roots.push(root.to_path_buf());
        }
        let mut files = Vec::new();
        let mut count = 0;
        collect_workspace_files(root, &mut files, &mut count);
        files.sort();
        for path in files {
            let uri = path_to_uri(&path);
            let Some(language) = self
                .manifest
                .language_for(None, &uri)
                .map(|entry| entry.id.clone())
            else {
                continue;
            };
            let Some(index) = self.state_index_for_language(&language) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let _ = self.states[index].index_workspace_file(&uri, &text);
        }
    }

    fn remove_root(&mut self, root: &std::path::Path) {
        self.roots.retain(|existing| existing != root);
        let mut files = Vec::new();
        let mut count = 0;
        collect_workspace_files(root, &mut files, &mut count);
        for path in files {
            let uri = path_to_uri(&path);
            if let Some(language) = self
                .manifest
                .language_for(None, &uri)
                .map(|entry| entry.id.clone())
            {
                if let Some(index) = self.state_index_for_language(&language) {
                    let _ = self.states[index].remove_workspace_file(&uri);
                }
            }
        }
    }

    fn watched_file_change(&mut self, uri: &str, change_type: u64) {
        match change_type {
            1 | 2 => {
                let Some(path) = uri_to_path(uri) else { return };
                let Ok(text) = std::fs::read_to_string(&path) else {
                    return;
                };
                let Some(language) = self
                    .manifest
                    .language_for(None, uri)
                    .map(|entry| entry.id.clone())
                else {
                    return;
                };
                if let Some(index) = self.state_index_for_language(&language) {
                    let _ = self.states[index].index_workspace_file(uri, &text);
                }
            }
            3 => {
                let language = self.uri_languages.get(uri).cloned().or_else(|| {
                    self.manifest
                        .language_for(None, uri)
                        .map(|entry| entry.id.clone())
                });
                if let Some(language) = language {
                    if let Some(index) = self.state_index_for_language(&language) {
                        let _ = self.states[index].remove_workspace_file(uri);
                    }
                } else {
                    for state in &self.states {
                        let _ = state.remove_workspace_file(uri);
                    }
                }
            }
            _ => {}
        }
    }

    fn state_index_for_language(&self, language: &str) -> Option<usize> {
        self.manifest
            .languages
            .iter()
            .position(|entry| entry.id == language)
    }

    fn state_index_for_uri(&self, uri: &str) -> Option<usize> {
        if let Some(language) = self.uri_languages.get(uri) {
            return self.state_index_for_language(language);
        }
        self.manifest
            .language_for(None, uri)
            .and_then(|language| self.state_index_for_language(&language.id))
    }

    fn handle(&mut self, message: &Value) -> Vec<Value> {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let error_response = |code: i64, text: &str| -> Vec<Value> {
            id.as_ref()
                .map(|id| {
                    vec![json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": code, "message": text},
                    })]
                })
                .unwrap_or_default()
        };

        match method {
            "initialize" => {
                let roots = workspace_roots(&params);
                let mut first = None;
                for state in &mut self.states {
                    for response in state.handle(message) {
                        if first.is_none() {
                            first = Some(response);
                        }
                    }
                }
                for root in roots {
                    self.scan_root(&root);
                }
                first.into_iter().collect()
            }
            "shutdown" => {
                let mut first = None;
                for state in &mut self.states {
                    for response in state.handle(message) {
                        if first.is_none() {
                            first = Some(response);
                        }
                    }
                }
                first.into_iter().collect()
            }
            "workspace/didChangeWorkspaceFolders" => {
                if let Some(added) = params.pointer("/event/added").and_then(Value::as_array) {
                    for folder in added {
                        if let Some(path) = folder
                            .get("uri")
                            .and_then(Value::as_str)
                            .and_then(uri_to_path)
                        {
                            self.scan_root(&path);
                        }
                    }
                }
                if let Some(removed) = params.pointer("/event/removed").and_then(Value::as_array) {
                    for folder in removed {
                        if let Some(path) = folder
                            .get("uri")
                            .and_then(Value::as_str)
                            .and_then(uri_to_path)
                        {
                            self.remove_root(&path);
                        }
                    }
                }
                Vec::new()
            }
            "workspace/didChangeWatchedFiles" => {
                if let Some(changes) = params.get("changes").and_then(Value::as_array) {
                    for change in changes {
                        let uri = change.get("uri").and_then(Value::as_str).unwrap_or("");
                        let change_type = change.get("type").and_then(Value::as_u64).unwrap_or(0);
                        self.watched_file_change(uri, change_type);
                    }
                }
                Vec::new()
            }
            "initialized"
            | "$/cancelRequest"
            | "$/setTrace"
            | "workspace/didChangeConfiguration" => {
                for state in &mut self.states {
                    let _ = state.handle(message);
                }
                Vec::new()
            }
            "workspace/symbol" => {
                let mut merged = Vec::new();
                for state in &mut self.states {
                    for response in state.handle(message) {
                        if let Some(items) = response.get("result").and_then(Value::as_array) {
                            merged.extend(items.clone());
                        }
                    }
                }
                id.map(|id| {
                    vec![json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": Value::Array(merged),
                    })]
                })
                .unwrap_or_default()
            }
            "textDocument/didOpen" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let language_id = params
                    .pointer("/textDocument/languageId")
                    .and_then(Value::as_str);
                let resolved = self
                    .manifest
                    .language_for(language_id, &uri)
                    .map(|language| language.id.clone());
                if let Some(language) = resolved {
                    if let Some(index) = self.state_index_for_language(&language) {
                        self.uri_languages.insert(uri, language);
                        return self.states[index].handle(message);
                    }
                }
                Vec::new()
            }
            "textDocument/didChange" | "textDocument/didClose" | "textDocument/didSave" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(index) = self.state_index_for_uri(uri) {
                    return self.states[index].handle(message);
                }
                Vec::new()
            }
            _ => {
                if let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) {
                    if let Some(index) = self.state_index_for_uri(uri) {
                        return self.states[index].handle(message);
                    }
                    return error_response(
                        -32602,
                        &format!("no workspace language for document: {uri}"),
                    );
                }
                self.states
                    .first_mut()
                    .map(|state| state.handle(message))
                    .unwrap_or_default()
            }
        }
    }
}

pub fn serve_workspace(
    manifest: WorkspaceManifest,
    format_model: Option<FormattingModel>,
    vocabulary: Option<Vocabulary>,
) -> io::Result<()> {
    let mut state = WorkspaceState::new(manifest, format_model, vocabulary)?;
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(io::stdout());
    serve_transport(&mut reader, &mut writer, |message| state.handle(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_state() -> LspState {
        LspState::new(crate::Lexicon::new(), "json", None, None, None, None)
    }

    #[test]
    fn initialize_advertises_inline_completion_and_tracks_client_capabilities() {
        let mut state = empty_state();
        let responses = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "capabilities": {
                    "workspace": {"foldingRange": {"refreshSupport": true}},
                    "textDocument": {
                        "completion": {
                            "completionList": {
                                "itemDefaults": ["commitCharacters", "data"],
                                "applyKindSupport": true,
                            }
                        }
                    },
                }
            }
        }));
        let capabilities = &responses[0]["result"]["capabilities"];
        assert_eq!(
            capabilities["inlineCompletionProvider"]["workDoneProgress"],
            json!(false)
        );
        assert!(capabilities.get("experimental").is_none());
        assert!(state.folding_refresh);
        assert!(state.completion_apply_kind);
        assert_eq!(
            state.completion_item_defaults,
            vec!["commitCharacters".to_string(), "data".to_string()]
        );
    }

    #[test]
    fn inline_completion_handler_returns_empty_list_for_unknown_document() {
        let mut state = empty_state();
        let responses = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/inlineCompletion",
            "params": {
                "textDocument": {"uri": "file:///missing.json"},
                "position": {"line": 0, "character": 0},
                "context": {"triggerKind": 1},
            }
        }));
        assert_eq!(responses[0]["result"], json!({"items": []}));
    }

    #[test]
    fn ranked_inline_candidates_complete_identifier_prefixes_and_respect_roles() {
        let text = "let alpha = al";
        let identifiers = vec![
            ("alpha".to_string(), "entity.name.variable".to_string()),
            ("beta".to_string(), "entity.name.variable".to_string()),
            ("alpha".to_string(), "entity.name.variable".to_string()),
        ];
        let candidates = ranked_inline_candidates(text, text.len(), &identifiers, None, false);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0, 12);
        assert_eq!(candidates[0].1, text.len());
        assert_eq!(candidates[0].2, "alpha");
        // No prefix (cursor after a space) yields no candidates.
        let spaced = "let alpha = ";
        assert!(
            ranked_inline_candidates(spaced, spaced.len(), &identifiers, None, false).is_empty()
        );
        // Prefix with no matching identifier yields none.
        assert!(ranked_inline_candidates("zz", 2, &identifiers, None, false).is_empty());

        // String/comment words are not suggested in code context, and the
        // cursor's role family wins ranking.
        let mixed = vec![
            ("alpha".to_string(), "string.quoted.double".to_string()),
            ("alpine".to_string(), "entity.name.function".to_string()),
        ];
        let code_candidates =
            ranked_inline_candidates("al", 2, &mixed, Some("keyword.control"), false);
        assert_eq!(
            code_candidates
                .iter()
                .map(|c| c.2.as_str())
                .collect::<Vec<_>>(),
            vec!["alpine"]
        );
        let string_candidates =
            ranked_inline_candidates("al", 2, &mixed, Some("string.quoted.double"), false);
        assert_eq!(
            string_candidates
                .iter()
                .map(|c| c.2.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha"]
        );
        let member_candidates = ranked_inline_candidates(
            "x.al",
            4,
            &[
                ("alpha".to_string(), "entity.name.function".to_string()),
                ("alps".to_string(), "entity.name.label".to_string()),
            ],
            Some("punct"),
            true,
        );
        assert_eq!(
            member_candidates
                .iter()
                .map(|c| c.2.as_str())
                .collect::<Vec<_>>(),
            vec!["alps", "alpha"]
        );
    }

    #[test]
    fn identifier_runs_extract_words_from_quoted_tokens() {
        assert_eq!(identifier_runs("\"alpha\""), vec!["alpha".to_string()]);
        assert_eq!(
            identifier_runs("foo_bar9 + 12"),
            vec!["foo_bar9".to_string()]
        );
    }

    #[test]
    fn word_start_handles_unicode_boundaries() {
        let text = "x café";
        assert_eq!(word_start_offset(text, text.len()), 2);
        // Offset inside the multi-byte character clamps to its start.
        assert_eq!(word_start_offset(text, 6), 2);
        let candidates = ranked_inline_candidates(
            "café",
            3,
            &[("café".to_string(), "entity.name.other".to_string())],
            None,
            false,
        );
        assert_eq!(candidates, vec![(0, 3, "café".to_string())]);
    }

    #[test]
    fn completion_list_defaults_and_apply_kind_are_client_gated() {
        let items = vec![json!({"label": "alpha", "data": {"role": "text"}})];
        let plain = completion_list_payload(items.clone(), &[], false, None);
        assert!(plain.get("itemDefaults").is_none());
        assert!(plain.get("applyKind").is_none());

        let defaults_only = completion_list_payload(
            items.clone(),
            &["commitCharacters".to_string()],
            false,
            None,
        );
        assert_eq!(
            defaults_only["itemDefaults"]["commitCharacters"],
            json!([".", ":", "("])
        );
        assert!(defaults_only.get("applyKind").is_none());

        let with_apply_kind = completion_list_payload(
            items.clone(),
            &[
                "commitCharacters".to_string(),
                "data".to_string(),
                "insertTextFormat".to_string(),
            ],
            true,
            None,
        );
        assert_eq!(
            with_apply_kind["itemDefaults"]["insertTextFormat"],
            json!(1)
        );
        // ApplyKind.Replace = 1 for commitCharacters, Merge = 2 for data.
        assert_eq!(with_apply_kind["applyKind"]["commitCharacters"], json!(1));
        assert_eq!(with_apply_kind["applyKind"]["data"], json!(2));
        assert_eq!(with_apply_kind["items"][0]["label"], json!("alpha"));
    }

    #[test]
    fn folding_refresh_request_shape_and_response_ignored() {
        let request = folding_refresh_request(2);
        assert_eq!(request["jsonrpc"], json!("2.0"));
        assert_eq!(request["method"], json!("workspace/foldingRange/refresh"));
        assert_eq!(request["id"], json!("semalume/foldingRange/refresh/2"));
        assert!(request.get("params").is_none());

        let mut state = empty_state();
        // The client's response to a server-initiated request has an id but no
        // method and must not produce an error response.
        let responses = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": "semalume/foldingRange/refresh/2",
            "result": null,
        }));
        assert!(responses.is_empty());
    }

    #[test]
    fn snippet_placeholders_escape_special_characters() {
        assert_eq!(escape_snippet_placeholder("a$b}c\\"), "a\\$b\\}c\\\\");
    }

    #[test]
    fn completion_defaults_support_edit_range() {
        let payload = completion_list_payload(
            vec![json!({"label": "alpha"})],
            &["editRange".to_string()],
            false,
            Some(json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}})),
        );
        assert_eq!(
            payload["itemDefaults"]["editRange"]["end"]["character"],
            json!(2)
        );
        assert!(payload.get("applyKind").is_none());
    }

    #[test]
    fn initialize_tracks_lsp318_client_capabilities() {
        let mut state = empty_state();
        let responses = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {
                "capabilities": {
                    "textDocument": {
                        "completion": {"completionItem": {"snippetSupport": true}},
                        "codeAction": {"documentationSupport": true},
                    },
                    "workspace": {
                        "workspaceEdit": {"documentChanges": true, "snippetEditSupport": true}
                    }
                }
            }
        }));
        let capabilities = &responses[0]["result"]["capabilities"];
        let documentation = capabilities["codeActionProvider"]["documentation"]
            .as_array()
            .expect("code action kind documentation");
        assert!(documentation
            .iter()
            .any(|entry| entry["kind"] == json!("refactor.rewrite.semalume")));
        assert_eq!(
            capabilities["workspace"]["textDocumentContent"]["schemes"],
            json!(["file", "semalume"])
        );
        assert!(state.snippet_support);
        assert!(state.workspace_snippet_edits);
        assert!(state.workspace_document_changes);
        assert!(state.code_action_documentation);
    }

    #[test]
    fn workspace_text_document_content_requires_an_open_document() {
        let mut state = empty_state();
        let responses = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "workspace/textDocumentContent",
            "params": {"uri": "file:///missing.json"}
        }));
        assert_eq!(responses[0]["error"]["code"], json!(-32602));
    }

    fn artifact_paths(id: &str) -> Option<(PathBuf, PathBuf)> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../build/artifacts/languages")
            .join(id);
        let grammar = dir.join(format!("{id}.parg.json"));
        let classification = dir.join(format!("{id}.smls.json"));
        if grammar.is_file() && classification.is_file() {
            Some((grammar, classification))
        } else {
            None
        }
    }

    fn real_lexicon(id: &str) -> Option<crate::Lexicon> {
        let (grammar, classification) = artifact_paths(id)?;
        let mut lexicon = crate::Lexicon::new();
        lexicon
            .load_language(id, &grammar, &classification)
            .expect("load language");
        Some(lexicon)
    }

    #[test]
    fn workspace_routes_two_languages_and_aggregates_symbols() {
        let (Some((json_grammar, json_classification)), Some((ruby_grammar, ruby_classification))) =
            (artifact_paths("json"), artifact_paths("ruby"))
        else {
            return;
        };
        let manifest = WorkspaceManifest {
            root: PathBuf::from("."),
            index_cache: None,
            languages: vec![
                crate::workspace::WorkspaceLanguage {
                    id: "json".to_string(),
                    grammar: json_grammar,
                    classification: json_classification,
                    compiled: None,
                    entry: None,
                    lint: None,
                    overlay: None,
                    extensions: vec![".json".to_string()],
                    filenames: Vec::new(),
                },
                crate::workspace::WorkspaceLanguage {
                    id: "ruby".to_string(),
                    grammar: ruby_grammar,
                    classification: ruby_classification,
                    compiled: None,
                    entry: None,
                    lint: None,
                    overlay: None,
                    extensions: vec![".rb".to_string()],
                    filenames: Vec::new(),
                },
            ],
        };
        let mut state = WorkspaceState::new(manifest, None, None).expect("workspace state");
        let initialized = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"capabilities": {}}
        }));
        assert_eq!(initialized.len(), 1);

        state.handle(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": "file:///a.json",
                    "languageId": "json",
                    "version": 1,
                    "text": "{\"alpha\": 1}\n"
                }
            }
        }));
        state.handle(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": "file:///b.rb",
                    "languageId": "ruby",
                    "version": 1,
                    "text": "class Alpha\nend\n"
                }
            }
        }));

        let json_symbols = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/documentSymbol",
            "params": {"textDocument": {"uri": "file:///a.json"}}
        }));
        assert!(json_symbols[0]["result"][0]["name"]
            .as_str()
            .unwrap()
            .contains("alpha"));
        let ruby_symbols = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "textDocument/documentSymbol",
            "params": {"textDocument": {"uri": "file:///b.rb"}}
        }));
        assert!(ruby_symbols[0]["result"].is_array());
        assert!(!ruby_symbols[0]["result"].as_array().unwrap().is_empty());

        let workspace_symbols = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "workspace/symbol",
            "params": {"query": "alpha"}
        }));
        let symbols = workspace_symbols[0]["result"].as_array().unwrap();
        assert!(symbols
            .iter()
            .any(|symbol| symbol["name"] == json!("alpha")));

        let unknown = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "textDocument/documentSymbol",
            "params": {"textDocument": {"uri": "file:///unknown.xyz"}}
        }));
        assert_eq!(unknown[0]["error"]["code"], json!(-32602));
    }

    #[test]
    fn semantic_index_cache_restores_symbols_after_restart() {
        let Some(lexicon) = real_lexicon("json") else {
            return;
        };
        let cache_path = std::env::temp_dir().join(format!(
            "semalume-lsp-index-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut state = LspState::new(lexicon, "json", None, None, None, Some(cache_path.clone()));
        state.handle(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": "file:///a.json",
                    "languageId": "json",
                    "version": 1,
                    "text": "{\"alpha\": 1}\n"
                }
            }
        }));
        drop(state);
        let Some(restored_lexicon) = real_lexicon("json") else {
            return;
        };
        let mut restored = LspState::new(
            restored_lexicon,
            "json",
            None,
            None,
            None,
            Some(cache_path.clone()),
        );
        let responses = restored.handle(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "workspace/symbol",
            "params": {"query": "alpha"}
        }));
        assert!(responses[0]["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == json!("alpha")));
        let _ = std::fs::remove_file(&cache_path);
    }

    #[test]
    fn multi_root_workspace_indexes_unopened_and_watched_files() {
        let Some((grammar, classification)) = artifact_paths("json") else {
            return;
        };
        let unique = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(format!("semalume-lsp-roots-{unique}"));
        let first_root = root.join("first");
        let second_root = root.join("second");
        std::fs::create_dir_all(&first_root).unwrap();
        std::fs::create_dir_all(&second_root).unwrap();
        let first_file = first_root.join("one.json");
        let second_file = second_root.join("two.json");
        std::fs::write(&first_file, "{\"scratch\": 1}\n").unwrap();
        std::fs::write(&second_file, "{\"second\": 2}\n").unwrap();
        let first_uri = path_to_uri(&first_file);
        let second_uri = path_to_uri(&second_file);

        let manifest = WorkspaceManifest {
            root: root.clone(),
            index_cache: None,
            languages: vec![crate::workspace::WorkspaceLanguage {
                id: "json".to_string(),
                grammar,
                classification,
                compiled: None,
                entry: None,
                lint: None,
                overlay: None,
                extensions: vec![".json".to_string()],
                filenames: Vec::new(),
            }],
        };
        let mut state = WorkspaceState::new(manifest, None, None).expect("workspace state");
        let initialized = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "capabilities": {},
                "workspaceFolders": [
                    {"uri": format!("file://{}", first_root.to_string_lossy()), "name": "first"},
                    {"uri": format!("file://{}", second_root.to_string_lossy()), "name": "second"}
                ]
            }
        }));
        assert_eq!(initialized.len(), 1);
        let symbols = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "workspace/symbol",
            "params": {"query": "scratch"}
        }));
        assert!(symbols[0]["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == json!("scratch")));
        let symbols = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "workspace/symbol",
            "params": {"query": "second"}
        }));
        assert!(symbols[0]["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == json!("second")));

        std::fs::write(&first_file, "{\"changed\": 3}\n").unwrap();
        state.handle(&json!({
            "jsonrpc": "2.0",
            "method": "workspace/didChangeWatchedFiles",
            "params": {"changes": [{"uri": first_uri, "type": 2}]}
        }));
        let symbols = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "workspace/symbol",
            "params": {"query": "changed"}
        }));
        assert!(symbols[0]["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == json!("changed")));

        std::fs::remove_file(&first_file).unwrap();
        state.handle(&json!({
            "jsonrpc": "2.0",
            "method": "workspace/didChangeWatchedFiles",
            "params": {"changes": [{"uri": first_uri, "type": 3}, {"uri": second_uri, "type": 3}]}
        }));
        let symbols = state.handle(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "workspace/symbol",
            "params": {"query": "changed"}
        }));
        assert!(symbols[0]["result"]
            .as_array()
            .unwrap()
            .iter()
            .all(|symbol| symbol["name"] != json!("changed")));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn test_lcg(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state >> 33
    }

    fn test_pick<'a>(state: &mut u64, items: &'a [&'a str]) -> &'a str {
        items[(test_lcg(state) as usize) % items.len()]
    }

    fn test_json_value(state: &mut u64, depth: usize) -> Value {
        let choice = test_lcg(state) % if depth == 0 { 5 } else { 7 };
        match choice {
            0 => Value::Null,
            1 => Value::Bool(test_lcg(state) % 2 == 0),
            2 => json!((test_lcg(state) % 400) as i64 - 100),
            3 => Value::String(
                test_pick(
                    state,
                    &[
                        "",
                        "a",
                        "é",
                        "😀",
                        "\n",
                        "file:///fuzz.json",
                        "}",
                        "/*",
                        "\\",
                    ],
                )
                .to_string(),
            ),
            4 => json!((test_lcg(state) % 1000) as u64),
            5 => {
                let count = (test_lcg(state) % 3) as usize;
                Value::Array(
                    (0..count)
                        .map(|_| test_json_value(state, depth - 1))
                        .collect(),
                )
            }
            _ => {
                let count = (test_lcg(state) % 3) as usize;
                let keys = [
                    "uri",
                    "text",
                    "version",
                    "position",
                    "line",
                    "character",
                    "range",
                    "start",
                    "end",
                    "contentChanges",
                    "context",
                    "textDocument",
                    "capabilities",
                    "query",
                    "changes",
                    "id",
                    "method",
                    "params",
                ];
                let mut map = serde_json::Map::new();
                for _ in 0..count {
                    let key = keys[(test_lcg(state) as usize) % keys.len()];
                    map.insert(key.to_string(), test_json_value(state, depth - 1));
                }
                Value::Object(map)
            }
        }
    }

    const PROPERTY_METHODS: &[&str] = &[
        "initialize",
        "initialized",
        "shutdown",
        "exit",
        "$/cancelRequest",
        "$/setTrace",
        "textDocument/didOpen",
        "textDocument/didChange",
        "textDocument/didSave",
        "textDocument/didClose",
        "textDocument/semanticTokens/full",
        "textDocument/semanticTokens/full/delta",
        "textDocument/semanticTokens/range",
        "semalume/experimental/augmentedSemanticTokens",
        "textDocument/diagnostic",
        "workspace/diagnostic",
        "textDocument/hover",
        "textDocument/inlineCompletion",
        "textDocument/completion",
        "completionItem/resolve",
        "textDocument/definition",
        "textDocument/references",
        "textDocument/prepareRename",
        "textDocument/rename",
        "textDocument/prepareCallHierarchy",
        "callHierarchy/incomingCalls",
        "callHierarchy/outgoingCalls",
        "textDocument/documentHighlight",
        "textDocument/documentSymbol",
        "workspace/symbol",
        "textDocument/foldingRange",
        "textDocument/selectionRange",
        "textDocument/inlayHint",
        "inlayHint/resolve",
        "textDocument/codeAction",
        "textDocument/documentLink",
        "textDocument/codeLens",
        "textDocument/formatting",
        "textDocument/rangeFormatting",
        "textDocument/rangesFormatting",
        "textDocument/onTypeFormatting",
        "workspace/textDocumentContent",
        "workspace/didChangeWatchedFiles",
        "textDocument/unknown",
    ];

    #[test]
    fn handle_is_total_for_generated_messages() {
        let mut state = LspState::new(
            crate::Lexicon::new(),
            "json",
            None,
            Some(FormattingModel::generic("json")),
            None,
            None,
        );
        let uris = [
            "file:///fuzz.json",
            "file:///other.json",
            "",
            "file:///é😀.json",
        ];
        let text_tokens = [
            "{", "}", "[", "]", ",", ":", "\"a\"", "1", "true", "null", " ", "\n", "\t", "\r\n",
            "é", "😀", "\\", "\"", "/*", "*/", "\u{2028}",
        ];
        let mut rng = 0x1a5b_0000_1234_abcd_u64;
        for iteration in 0..300u64 {
            let uri = uris[(test_lcg(&mut rng) as usize) % uris.len()];
            let method = test_pick(&mut rng, PROPERTY_METHODS);
            let mut text = String::new();
            let count = (test_lcg(&mut rng) as usize) % 20;
            for _ in 0..count {
                text.push_str(test_pick(&mut rng, &text_tokens));
            }
            let line = (test_lcg(&mut rng) % 12) as u64;
            let character = (test_lcg(&mut rng) % 20) as u64;
            let params = match method {
                "initialize" => json!({
                    "capabilities": test_json_value(&mut rng, 2),
                    "initializationOptions": test_json_value(&mut rng, 2),
                    "workspaceFolders": test_json_value(&mut rng, 2),
                    "rootUri": uri,
                    "rootPath": uri,
                }),
                "textDocument/didOpen" => json!({
                    "textDocument": {"uri": uri, "text": text, "version": iteration + 1}
                }),
                "textDocument/didChange" => json!({
                    "textDocument": {"uri": uri, "version": iteration + 2},
                    "contentChanges": [
                        {"text": text},
                        {
                            "range": {
                                "start": {"line": line, "character": character},
                                "end": {"line": line + 2, "character": character + 3},
                            },
                            "text": text,
                        },
                    ],
                }),
                _ if test_lcg(&mut rng) % 2 == 0 => json!({
                    "textDocument": {"uri": uri},
                    "uri": uri,
                    "position": {"line": line, "character": character},
                    "range": {
                        "start": {"line": line, "character": character},
                        "end": {"line": line + 1, "character": character + 2},
                    },
                    "query": text,
                    "newName": text,
                    "context": test_json_value(&mut rng, 2),
                    "contentChanges": test_json_value(&mut rng, 2),
                }),
                _ => test_json_value(&mut rng, 2),
            };
            let mut message = json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            });
            let request_id = if test_lcg(&mut rng) % 4 == 0 {
                None
            } else {
                let id = json!(iteration + 1);
                message["id"] = id.clone();
                Some(id)
            };
            let responses = state.handle(&message);
            for response in &responses {
                assert!(
                    response.is_object(),
                    "response must be an object: {response}"
                );
                assert_eq!(response.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
                let has_result = response.get("result").is_some();
                let has_error = response.get("error").is_some();
                if response.get("method").is_some() && !has_result && !has_error {
                    continue;
                }
                assert!(
                    has_result ^ has_error,
                    "response must carry exactly one of result/error: {response}"
                );
                assert_eq!(
                    response.get("id"),
                    request_id.as_ref(),
                    "response id must match request id: {response}"
                );
                if let Some(error) = response.get("error") {
                    assert!(error.get("code").and_then(Value::as_i64).is_some());
                    assert!(error.get("message").and_then(Value::as_str).is_some());
                }
            }
        }
    }

    fn fuzz_lcg(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state >> 33
    }

    fn fuzz_position(rng: &mut u64) -> Value {
        match fuzz_lcg(rng) % 7 {
            0 => json!({"line": -1, "character": -1}),
            1 => json!({"line": 0, "character": 0}),
            2 => json!({"line": 10_000, "character": 10_000}),
            3 => json!({"line": 0.5, "character": "x"}),
            4 => json!({"line": 0}),
            5 => json!({"character": 3}),
            _ => Value::Null,
        }
    }

    fn fuzz_range(rng: &mut u64) -> Value {
        match fuzz_lcg(rng) % 6 {
            0 => json!({"start": fuzz_position(rng), "end": fuzz_position(rng)}),
            1 => json!({"start": {"line": 1, "character": 4}, "end": {"line": 0, "character": 0}}),
            2 => {
                json!({"start": {"line": 0, "character": 0}, "end": {"line": 99_999, "character": 99_999}})
            }
            3 => json!({"start": {"line": 0, "character": 0}}),
            4 => Value::Null,
            _ => json!({"start": "x", "end": []}),
        }
    }

    const FUZZ_REQUEST_METHODS: &[&str] = &[
        "initialize",
        "shutdown",
        "textDocument/hover",
        "textDocument/completion",
        "completionItem/resolve",
        "textDocument/semanticTokens/full",
        "textDocument/semanticTokens/range",
        "textDocument/semanticTokens/full/delta",
        "textDocument/documentSymbol",
        "textDocument/foldingRange",
        "textDocument/selectionRange",
        "textDocument/inlayHint",
        "textDocument/codeLens",
        "textDocument/codeAction",
        "textDocument/documentLink",
        "textDocument/formatting",
        "textDocument/rangeFormatting",
        "textDocument/rangesFormatting",
        "textDocument/onTypeFormatting",
        "textDocument/definition",
        "textDocument/references",
        "textDocument/prepareRename",
        "textDocument/rename",
        "textDocument/prepareCallHierarchy",
        "callHierarchy/incomingCalls",
        "callHierarchy/outgoingCalls",
        "textDocument/documentHighlight",
        "textDocument/diagnostic",
        "workspace/diagnostic",
        "textDocument/inlineCompletion",
        "workspace/symbol",
        "workspace/textDocumentContent",
        "semalume/experimental/augmentedSemanticTokens",
        "workspace/doesNotExist",
        "textDocument/doesNotExist",
    ];

    const FUZZ_NOTIFICATION_METHODS: &[&str] = &[
        "initialized",
        "textDocument/didOpen",
        "textDocument/didChange",
        "textDocument/didClose",
        "textDocument/didSave",
        "$/cancelRequest",
        "$/setTrace",
        "unknown/notification",
    ];

    fn fuzz_params(rng: &mut u64) -> Value {
        let uris = [
            "file:///fuzz-a.json",
            "file:///fuzz-b.json",
            "file:///missing.json",
            "",
        ];
        let uri = uris[(fuzz_lcg(rng) as usize) % uris.len()];
        match fuzz_lcg(rng) % 14 {
            0 => Value::Null,
            1 => json!(42),
            2 => json!("garbage"),
            3 => json!({"textDocument": {"uri": uri}, "position": fuzz_position(rng)}),
            4 => json!({"textDocument": {"uri": uri}, "range": fuzz_range(rng)}),
            5 => {
                json!({"textDocument": {"uri": uri}, "positions": [fuzz_position(rng), fuzz_position(rng)]})
            }
            6 => json!({"textDocument": {"uri": uri}, "previousResultId": "stale-id"}),
            7 => {
                json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"range": fuzz_range(rng), "text": "x"}, {"text": "ü😀\r\n"}]})
            }
            8 => json!({"uri": uri}),
            9 => json!({"query": "a", "item": {"uri": uri, "data": {"offset": 999}}}),
            10 => {
                json!({"textDocument": {"uri": uri}, "newName": "z", "ch": "}", "options": {"tabSize": 2, "insertSpaces": true}})
            }
            11 => {
                json!({"textDocument": {"uri": uri, "languageId": "json", "version": 1, "text": "{\"😀\": [1, }"}, "context": {"triggerKind": 2}})
            }
            12 => json!({"textDocument": {"uri": 42}, "position": "x", "range": [1, 2]}),
            _ => json!({"junk": [1, null, "😀", {"nested": true}]}),
        }
    }

    fn fuzz_message(rng: &mut u64, index: u64) -> Value {
        match fuzz_lcg(rng) % 10 {
            0 => Value::Null,
            1 => json!([{"jsonrpc": "2.0", "id": index, "method": "textDocument/hover"}]),
            2 => json!("not an object"),
            3 => json!({"jsonrpc": "2.0"}),
            4 => json!({"jsonrpc": "2.0", "id": 9, "method": ""}),
            5 => json!({"jsonrpc": "2.0", "id": "server-reply", "result": null}),
            6 => {
                let method = FUZZ_NOTIFICATION_METHODS
                    [(fuzz_lcg(rng) as usize) % FUZZ_NOTIFICATION_METHODS.len()];
                json!({"jsonrpc": "2.0", "method": method, "params": fuzz_params(rng)})
            }
            _ => {
                let method =
                    FUZZ_REQUEST_METHODS[(fuzz_lcg(rng) as usize) % FUZZ_REQUEST_METHODS.len()];
                json!({"jsonrpc": "2.0", "id": index, "method": method, "params": fuzz_params(rng)})
            }
        }
    }

    fn assert_lsp_invariants(message: &Value, responses: &[Value]) {
        if !message.is_object() {
            assert_eq!(responses.len(), 1, "non-object message: {message}");
            assert_eq!(responses[0]["jsonrpc"], json!("2.0"));
            assert_eq!(responses[0]["id"], Value::Null);
            assert_eq!(responses[0]["error"]["code"], json!(-32600));
            return;
        }
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let has_id = message.get("id").is_some();
        let is_client_response = method.is_empty()
            && (message.get("result").is_some() || message.get("error").is_some());
        for response in responses {
            assert_eq!(
                response["jsonrpc"],
                json!("2.0"),
                "response envelope: {response}"
            );
            let has_reply_id = response.get("id").is_some();
            let has_method = response.get("method").is_some();
            assert!(
                has_reply_id ^ has_method,
                "response must be either a reply or a server notification: {response}"
            );
            if has_reply_id {
                assert!(
                    response.get("result").is_some() ^ response.get("error").is_some(),
                    "reply must carry exactly one of result/error: {response}"
                );
                if let Some(error) = response.get("error") {
                    let code = error["code"].as_i64().expect("integer error code");
                    assert!(
                        matches!(code, -32600 | -32601 | -32602 | -32800),
                        "unexpected LSP error code: {response}"
                    );
                }
            }
        }
        let replies: Vec<&Value> = responses
            .iter()
            .filter(|response| response.get("id").is_some())
            .collect();
        if is_client_response {
            assert!(
                responses.is_empty(),
                "client responses must not be answered: {message} => {responses:?}"
            );
        } else if method.is_empty() {
            assert_eq!(
                replies.len(),
                1,
                "empty method must produce one reply: {message}"
            );
            assert_eq!(
                replies[0]["id"],
                message.get("id").cloned().unwrap_or(Value::Null)
            );
            assert_eq!(replies[0]["error"]["code"], json!(-32600));
        } else if has_id {
            assert_eq!(
                replies.len(),
                1,
                "request must produce exactly one reply: {message} => {responses:?}"
            );
            assert_eq!(replies[0]["id"], message["id"]);
        } else {
            assert!(
                replies.is_empty(),
                "notification must not produce a reply: {message} => {responses:?}"
            );
        }
    }

    #[test]
    fn protocol_fuzz_invariants_hold_for_malformed_messages() {
        let mut state = empty_state();
        let mut rng = 0x5eed_cafe_1234_5678u64;
        for index in 0..500u64 {
            let message = fuzz_message(&mut rng, index + 1);
            let responses = state.handle(&message);
            assert_lsp_invariants(&message, &responses);
        }
    }

    #[test]
    fn malformed_requests_use_jsonrpc_error_codes() {
        let mut state = empty_state();
        for message in [json!([1, 2]), json!(42), json!(null), json!("text")] {
            let responses = state.handle(&message);
            assert_eq!(responses.len(), 1);
            assert_eq!(responses[0]["id"], Value::Null);
            assert_eq!(responses[0]["error"]["code"], json!(-32600));
        }
        let missing_method = state.handle(&json!({"jsonrpc": "2.0", "id": 7}));
        assert_eq!(missing_method.len(), 1);
        assert_eq!(missing_method[0]["id"], json!(7));
        assert_eq!(missing_method[0]["error"]["code"], json!(-32600));
        let missing_method_without_id = state.handle(&json!({"jsonrpc": "2.0"}));
        assert_eq!(missing_method_without_id.len(), 1);
        assert_eq!(missing_method_without_id[0]["id"], Value::Null);
        assert_eq!(missing_method_without_id[0]["error"]["code"], json!(-32600));
        let unknown =
            state.handle(&json!({"jsonrpc": "2.0", "id": 8, "method": "workspace/unknown"}));
        assert_eq!(unknown[0]["error"]["code"], json!(-32601));
        let unknown_document = state.handle(&json!({
            "jsonrpc": "2.0", "id": 9,
            "method": "textDocument/semanticTokens/full",
            "params": {"textDocument": {"uri": "file:///missing.json"}}
        }));
        assert_eq!(unknown_document[0]["error"]["code"], json!(-32602));
    }

    #[test]
    fn invalid_ranges_and_positions_are_clamped_without_panics() {
        let mut state = empty_state();
        let requests = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "textDocument/semanticTokens/range", "params": {"textDocument": {"uri": "file:///missing.json"}, "range": {"start": {"line": 9, "character": 9}, "end": {"line": 0, "character": 0}}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/selectionRange", "params": {"textDocument": {"uri": "file:///missing.json"}, "positions": [{"line": -1, "character": -1}, {"line": 999, "character": 999}]}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "textDocument/rangeFormatting", "params": {"textDocument": {"uri": "file:///missing.json"}, "range": {"start": {"line": 5, "character": 5}, "end": {"line": 0, "character": 0}}, "options": {"tabSize": 2, "insertSpaces": true}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "textDocument/hover", "params": {"textDocument": {"uri": "file:///missing.json"}, "position": {"line": 999, "character": 999}}}),
        ];
        for request in requests {
            let responses = state.handle(&request);
            assert_lsp_invariants(&request, &responses);
            assert_eq!(responses.len(), 1);
        }
        // The server remains responsive after invalid ranges and positions.
        let alive = state.handle(&json!({"jsonrpc": "2.0", "id": 5, "method": "workspace/symbol", "params": {"query": ""}}));
        assert_eq!(alive[0]["id"], json!(5));
        assert!(alive[0]["result"].is_array());
    }
}
