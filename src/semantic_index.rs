//! Workspace semantic index and SCIP-style export over the shared token model.
//!
//! The index tokenizes every document with the existing [`Lexicon`], derives
//! identifier occurrences and definition symbols from token roles/modifiers
//! (plus `keyword.declaration` pairing), and resolves names scope-insensitively
//! with document-local definitions preferred over workspace-wide ones.
//!
//! Positions are line/character pairs under UTF-16 (`position_encoding` in the
//! SCIP-like export metadata). Quoted labels (for example JSON object keys)
//! are normalized by stripping the quotes; occurrence ranges cover the
//! identifier itself so renames preserve the surrounding quotes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::Result;
use crate::position::{LineIndex, PositionEncoding, Range};
use crate::tokenize::{Lexicon, Token};

pub const SCIP_SCHEMA_VERSION: &str = "1.0.0";
pub const INDEX_POSITION_ENCODING: PositionEncoding = PositionEncoding::Utf16;

/// LSP-style source location returned by definition/reference queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub uri: String,
    pub range: Range,
}

/// LSP-style text edit returned by [`SemanticIndex::rename`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub range: Range,
    #[serde(rename = "newText")]
    pub new_text: String,
}

#[derive(Debug, Clone)]
struct IdentifierSpan {
    relative_start: usize,
    relative_end: usize,
    name: String,
}

#[derive(Debug, Clone)]
struct Occurrence {
    uri: String,
    language: String,
    name: String,
    kind: String,
    syntax_kind: String,
    range: Range,
    enclosing_range: Range,
    is_definition: bool,
    token_start: usize,
    token_end: usize,
    start: usize,
    end: usize,
}

struct IndexedDocument {
    language: String,
    indices: Vec<usize>,
}

/// Workspace semantic index built from `uri -> (language, text)` documents.
pub struct SemanticIndex<'a> {
    lexicon: &'a Lexicon,
    documents: BTreeMap<String, IndexedDocument>,
    occurrences: Vec<Occurrence>,
    by_name: BTreeMap<String, Vec<usize>>,
}

impl<'a> SemanticIndex<'a> {
    pub fn new(lexicon: &'a Lexicon) -> Self {
        Self {
            lexicon,
            documents: BTreeMap::new(),
            occurrences: Vec::new(),
            by_name: BTreeMap::new(),
        }
    }

    /// Builds an index over `docs` in one call.
    pub fn from_documents(
        lexicon: &'a Lexicon,
        docs: &BTreeMap<String, (String, String)>,
    ) -> Result<Self> {
        let mut index = Self::new(lexicon);
        index.rebuild(docs)?;
        Ok(index)
    }

    /// Re-tokenizes and re-indexes every document, replacing prior state.
    pub fn rebuild(&mut self, docs: &BTreeMap<String, (String, String)>) -> Result<()> {
        self.documents.clear();
        self.occurrences.clear();
        self.by_name.clear();

        for (uri, (language, text)) in docs {
            let stream = self.lexicon.tokenize(language, None, text)?;
            let line_index = LineIndex::new(text);
            let full_range = line_index.range_of(text, 0, text.len(), INDEX_POSITION_ENCODING);
            let spans: Vec<Option<IdentifierSpan>> = stream
                .tokens
                .iter()
                .map(|token| identifier_span(token, text))
                .collect();

            // `keyword.declaration` (and declaration keywords emitted as plain
            // `keyword`) declare the following identifier token.
            let mut paired_definitions = vec![false; stream.tokens.len()];
            for (index, token) in stream.tokens.iter().enumerate() {
                let token_text = text
                    .get(token.offset..token.offset + token.length)
                    .unwrap_or("");
                if is_keyword_declaration(&token.role, token_text) {
                    if let Some(target) =
                        next_identifier_token(&stream.tokens, &spans, index, text)
                    {
                        paired_definitions[target] = true;
                    }
                }
            }

            let mut local: Vec<Occurrence> = Vec::new();
            for (index, token) in stream.tokens.iter().enumerate() {
                let Some(span) = &spans[index] else {
                    continue;
                };
                let declaration_modifier = token
                    .modifiers
                    .iter()
                    .any(|modifier| modifier == "declaration" || modifier == "definition");
                let paired = paired_definitions[index];
                let role_identifier = is_identifier_role(&token.role);
                if !role_identifier && !paired && !declaration_modifier {
                    continue;
                }
                let start = token.offset + span.relative_start;
                let end = token.offset + span.relative_end;
                let range = line_index.range_of(text, start, end, INDEX_POSITION_ENCODING);
                let is_definition =
                    declaration_modifier || paired || is_definition_role(&token.role);
                local.push(Occurrence {
                    uri: uri.clone(),
                    language: language.clone(),
                    name: span.name.clone(),
                    kind: symbol_kind(&token.role).to_string(),
                    syntax_kind: token.role.clone(),
                    range,
                    enclosing_range: full_range,
                    is_definition,
                    token_start: token.offset,
                    token_end: token.offset + token.length,
                    start,
                    end,
                });
            }

            // Smallest enclosing definition range wins; definitions default to
            // their own range and free references default to the document.
            let definitions: Vec<(usize, usize, Range)> = local
                .iter()
                .filter(|occurrence| occurrence.is_definition)
                .map(|occurrence| (occurrence.start, occurrence.end, occurrence.range))
                .collect();
            for occurrence in &mut local {
                let mut best: Option<(usize, Range)> = None;
                for (def_start, def_end, def_range) in &definitions {
                    if *def_start <= occurrence.start && *def_end >= occurrence.end {
                        let strictly_contains =
                            *def_start < occurrence.start || *def_end > occurrence.end;
                        if !strictly_contains {
                            continue;
                        }
                        let length = def_end - def_start;
                        if best.map(|(best_len, _)| length < best_len).unwrap_or(true) {
                            best = Some((length, *def_range));
                        }
                    }
                }
                occurrence.enclosing_range = match best {
                    Some((_, range)) => range,
                    None if occurrence.is_definition => occurrence.range,
                    None => full_range,
                };
            }

            let mut indices = Vec::with_capacity(local.len());
            for occurrence in local {
                let index = self.occurrences.len();
                self.by_name
                    .entry(occurrence.name.clone())
                    .or_default()
                    .push(index);
                self.occurrences.push(occurrence);
                indices.push(index);
            }
            self.documents.insert(
                uri.clone(),
                IndexedDocument {
                    language: language.clone(),
                    indices,
                },
            );
        }
        Ok(())
    }

    /// Indexed document URIs in sorted order.
    pub fn document_uris(&self) -> Vec<String> {
        self.documents.keys().cloned().collect()
    }

    /// Definitions in `uri` as `(name, kind, range)` in source order.
    pub fn document_symbols(&self, uri: &str) -> Vec<(String, String, Range)> {
        let Some(document) = self.documents.get(uri) else {
            return Vec::new();
        };
        document
            .indices
            .iter()
            .filter_map(|&index| {
                let occurrence = &self.occurrences[index];
                occurrence.is_definition.then(|| {
                    (
                        occurrence.name.clone(),
                        occurrence.kind.clone(),
                        occurrence.range,
                    )
                })
            })
            .collect()
    }

    /// Definitions across the workspace matching `query` (case-insensitive
    /// substring; empty matches everything) as `(name, kind, uri, range)`.
    pub fn workspace_symbols(&self, query: &str) -> Vec<(String, String, String, Range)> {
        let needle = query.to_ascii_lowercase();
        let mut symbols = Vec::new();
        for (name, indices) in &self.by_name {
            if !needle.is_empty() && !name.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            for &index in indices {
                let occurrence = &self.occurrences[index];
                if occurrence.is_definition {
                    symbols.push((
                        occurrence.name.clone(),
                        occurrence.kind.clone(),
                        occurrence.uri.clone(),
                        occurrence.range,
                    ));
                }
            }
        }
        symbols
    }

    /// Definition locations for the occurrence at `(uri, offset)`; definitions
    /// in the same document are preferred over workspace definitions.
    pub fn definition(&self, uri: &str, offset: usize) -> Vec<Location> {
        let Some(occurrence) = self.occurrence_at(uri, offset) else {
            return Vec::new();
        };
        let Some(indices) = self.by_name.get(&occurrence.name) else {
            return Vec::new();
        };
        let mut local = Vec::new();
        let mut workspace = Vec::new();
        for &index in indices {
            let candidate = &self.occurrences[index];
            if !candidate.is_definition {
                continue;
            }
            let location = Location {
                uri: candidate.uri.clone(),
                range: candidate.range,
            };
            if candidate.uri == occurrence.uri {
                local.push(location);
            } else {
                workspace.push(location);
            }
        }
        if local.is_empty() {
            workspace
        } else {
            local
        }
    }

    /// Occurrences of the name at `(uri, offset)` across the workspace,
    /// document-local first, optionally excluding definitions.
    pub fn references(&self, uri: &str, offset: usize, include_declaration: bool) -> Vec<Location> {
        let Some(occurrence) = self.occurrence_at(uri, offset) else {
            return Vec::new();
        };
        let Some(indices) = self.by_name.get(&occurrence.name) else {
            return Vec::new();
        };
        let mut local = Vec::new();
        let mut others = Vec::new();
        for &index in indices {
            let candidate = &self.occurrences[index];
            if !include_declaration && candidate.is_definition {
                continue;
            }
            let location = Location {
                uri: candidate.uri.clone(),
                range: candidate.range,
            };
            if candidate.uri == uri {
                local.push(location);
            } else {
                others.push(location);
            }
        }
        local.extend(others);
        local
    }

    /// Workspace-wide rename edits for the occurrence at `(uri, offset)`.
    pub fn rename(&self, uri: &str, offset: usize, new_name: &str) -> Vec<TextEdit> {
        let Some(occurrence) = self.occurrence_at(uri, offset) else {
            return Vec::new();
        };
        let Some(indices) = self.by_name.get(&occurrence.name) else {
            return Vec::new();
        };
        let mut local = Vec::new();
        let mut others = Vec::new();
        for &index in indices {
            let candidate = &self.occurrences[index];
            let edit = TextEdit {
                range: candidate.range,
                new_text: new_name.to_string(),
            };
            if candidate.uri == uri {
                local.push(edit);
            } else {
                others.push(edit);
            }
        }
        local.extend(others);
        local
    }

    /// Exports a SCIP-inspired JSON document: metadata, documents with
    /// occurrences `{symbol, range, role, enclosing_range, syntax_kind}`, and
    /// a top-level symbol table.
    pub fn export_scip(&self) -> Value {
        struct SymbolSummary {
            name: String,
            kind: String,
            language: String,
            definitions: Vec<Value>,
            references: usize,
        }

        let mut documents = Vec::new();
        let mut summaries: BTreeMap<String, SymbolSummary> = BTreeMap::new();

        for (uri, document) in &self.documents {
            let mut occurrences = Vec::new();
            for &index in &document.indices {
                let occurrence = &self.occurrences[index];
                let id = symbol_id(&occurrence.name);
                let summary = summaries.entry(id.clone()).or_insert_with(|| SymbolSummary {
                    name: occurrence.name.clone(),
                    kind: occurrence.kind.clone(),
                    language: occurrence.language.clone(),
                    definitions: Vec::new(),
                    references: 0,
                });
                if occurrence.is_definition {
                    summary.kind = occurrence.kind.clone();
                    summary.language = occurrence.language.clone();
                    summary.definitions.push(json!({
                        "uri": occurrence.uri,
                        "range": occurrence.range,
                    }));
                } else {
                    summary.references += 1;
                }
                occurrences.push(json!({
                    "symbol": id,
                    "range": occurrence.range,
                    "role": if occurrence.is_definition { "definition" } else { "reference" },
                    "enclosing_range": occurrence.enclosing_range,
                    "syntax_kind": occurrence.syntax_kind,
                }));
            }
            documents.push(json!({
                "uri": uri,
                "language": document.language,
                "occurrences": occurrences,
            }));
        }

        let symbols: Vec<Value> = summaries
            .into_iter()
            .map(|(id, summary)| {
                json!({
                    "symbol": id,
                    "name": summary.name,
                    "kind": summary.kind,
                    "language": summary.language,
                    "definitions": summary.definitions,
                    "references": summary.references,
                })
            })
            .collect();

        let mut languages: Vec<String> = self
            .documents
            .values()
            .map(|document| document.language.clone())
            .collect();
        languages.sort();
        languages.dedup();

        json!({
            "kind": "semalume.scip",
            "schema_version": SCIP_SCHEMA_VERSION,
            "metadata": {
                "tool": "semalume-rs",
                "version": env!("CARGO_PKG_VERSION"),
                "schema_version": SCIP_SCHEMA_VERSION,
                "position_encoding": INDEX_POSITION_ENCODING.name(),
                "languages": languages,
                "documents": self.documents.len(),
                "symbols": symbols.len(),
            },
            "documents": documents,
            "symbols": symbols,
        })
    }

    fn occurrence_at(&self, uri: &str, offset: usize) -> Option<&Occurrence> {
        let document = self.documents.get(uri)?;
        document.indices.iter().map(|&index| &self.occurrences[index]).find(
            |occurrence| offset >= occurrence.token_start && offset < occurrence.token_end,
        )
    }
}

/// SCIP-style symbol identifier for a normalized name.
pub fn symbol_id(name: &str) -> String {
    let mut sanitized = String::with_capacity(name.len());
    for character in name.chars() {
        if character.is_alphanumeric()
            || matches!(character, '_' | '$' | '.' | '-' | ':' | '@' | '#' | '\\')
        {
            sanitized.push(character);
        } else {
            sanitized.push('_');
        }
    }
    format!("semalume:{sanitized}")
}

/// Normalizes a token/label text into a symbol name (trims whitespace and
/// strips matching surrounding quotes).
pub fn normalize_name(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let open = bytes[0] as char;
        let close = bytes[bytes.len() - 1] as char;
        if open == close && matches!(open, '"' | '\'' | '`') {
            return trimmed[1..trimmed.len() - 1].trim().to_string();
        }
    }
    trimmed.to_string()
}

/// Whether `name` looks like an identifier/label that can be indexed.
pub fn is_identifier_like(name: &str) -> bool {
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !(first.is_alphabetic() || matches!(first, '_' | '$' | '@' | '#')) {
        return false;
    }
    if !name.chars().any(|character| character.is_alphanumeric()) {
        return false;
    }
    name.chars().all(|character| {
        character.is_alphanumeric()
            || matches!(
                character,
                '_' | '$' | '.' | '-' | ':' | '@' | '#' | '\\'
            )
    })
}

/// Role classes whose token text is an identifier-like occurrence.
pub fn is_identifier_role(role: &str) -> bool {
    let lower = role.to_ascii_lowercase();
    if lower.starts_with("entity.name") {
        return true;
    }
    if lower.starts_with("keyword.declaration") {
        return true;
    }
    if lower.contains("variable") || lower.contains("constant") {
        return true;
    }
    matches!(
        lower.as_str(),
        "type"
            | "class"
            | "function"
            | "method"
            | "namespace"
            | "module"
            | "struct"
            | "property"
            | "label"
            | "tag"
            | "parameter"
            | "declaration"
    )
}

/// Role classes that denote a symbol definition/declaration by themselves.
pub fn is_definition_role(role: &str) -> bool {
    let lower = role.to_ascii_lowercase();
    if lower.starts_with("keyword.") || lower.starts_with("comment") {
        return false;
    }
    let candidate = lower
        .strip_prefix("entity.name.")
        .unwrap_or(lower.as_str());
    matches!(
        candidate,
        "function"
            | "method"
            | "class"
            | "struct"
            | "type"
            | "namespace"
            | "module"
            | "variable"
            | "constant"
            | "tag"
            | "label"
            | "enum"
            | "interface"
            | "trait"
            | "macro"
            | "property"
            | "attribute"
            | "decorator"
            | "exception"
            | "parameter"
            | "declaration"
    )
}

/// Coarse symbol kind derived from a token role.
pub fn symbol_kind(role: &str) -> &'static str {
    let lower = role.to_ascii_lowercase();
    if lower.contains("function") || lower.contains("method") {
        "function"
    } else if lower.contains("interface") {
        "interface"
    } else if lower.contains("class") {
        "class"
    } else if lower.contains("struct") {
        "struct"
    } else if lower.contains("enum") {
        "enum"
    } else if lower.contains("trait") {
        "trait"
    } else if lower.contains("namespace") || lower.contains("module") {
        "namespace"
    } else if lower.contains("constant") {
        "constant"
    } else if lower.contains("type") {
        "type"
    } else if lower.contains("tag") {
        "tag"
    } else if lower.contains("label") {
        "label"
    } else if lower.contains("property") || lower.contains("attribute") {
        "property"
    } else if lower.contains("macro") {
        "macro"
    } else if lower.contains("decorator") {
        "decorator"
    } else if lower.contains("exception") {
        "exception"
    } else if lower.contains("declaration") {
        "declaration"
    } else {
        "variable"
    }
}

fn is_keyword_declaration(role: &str, text: &str) -> bool {
    let lower_role = role.to_ascii_lowercase();
    if lower_role.starts_with("keyword.declaration") {
        return true;
    }
    if !lower_role.starts_with("keyword") {
        return false;
    }
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "def" | "fn"
            | "func"
            | "function"
            | "class"
            | "struct"
            | "enum"
            | "trait"
            | "interface"
            | "type"
            | "namespace"
            | "module"
            | "mod"
            | "impl"
            | "let"
            | "const"
            | "var"
            | "static"
            | "macro_rules"
    )
}

fn next_identifier_token(
    tokens: &[Token],
    spans: &[Option<IdentifierSpan>],
    index: usize,
    text: &str,
) -> Option<usize> {
    let mut cursor = index + 1;
    let mut skipped = 0usize;
    while cursor < tokens.len() && skipped < 12 {
        let token = &tokens[cursor];
        let role = token.role.to_ascii_lowercase();
        let slice = text
            .get(token.offset..token.offset + token.length)
            .unwrap_or("");
        let trivia = role.starts_with("whitespace")
            || role.starts_with("comment")
            || role == "text"
            || role == "punctuation"
            || role == "operator";
        if !trivia {
            if spans[cursor].is_some()
                && (is_identifier_role(&token.role)
                    || !(role.starts_with("string") || role.starts_with("number")))
            {
                return Some(cursor);
            }
            return None;
        }
        if slice.contains('\n') {
            return None;
        }
        cursor += 1;
        skipped += 1;
    }
    None
}

fn identifier_span(token: &Token, text: &str) -> Option<IdentifierSpan> {
    let slice = text.get(token.offset..token.offset + token.length)?;
    let mut start = 0usize;
    let mut end = slice.len();
    while start < end && slice.as_bytes()[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && slice.as_bytes()[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end <= start {
        return None;
    }
    let bytes = slice.as_bytes();
    if end - start >= 2 {
        let open = bytes[start] as char;
        let close = bytes[end - 1] as char;
        if open == close && matches!(open, '"' | '\'' | '`') {
            start += 1;
            end -= 1;
        }
    }
    let content = &slice[start..end];
    let inner_lead = content.len() - content.trim_start().len();
    let inner_tail = content.trim_end().len();
    if inner_tail <= inner_lead {
        return None;
    }
    start += inner_lead;
    end = start + (inner_tail - inner_lead);
    let name = slice[start..end].to_string();
    if !is_identifier_like(&name) {
        return None;
    }
    Some(IdentifierSpan {
        relative_start: start,
        relative_end: end,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_matching_quotes() {
        assert_eq!(normalize_name("\"alpha\""), "alpha");
        assert_eq!(normalize_name("'beta'"), "beta");
        assert_eq!(normalize_name(" gamma "), "gamma");
        assert_eq!(normalize_name("\"a'b\""), "a'b");
    }

    #[test]
    fn identifier_like_rejects_non_identifiers() {
        assert!(is_identifier_like("foo_bar1"));
        assert!(is_identifier_like("$x"));
        assert!(!is_identifier_like(""));
        assert!(!is_identifier_like("1abc"));
        assert!(!is_identifier_like("a b"));
    }

    #[test]
    fn role_classification_covers_definition_and_reference_roles() {
        assert!(is_definition_role("entity.name.function"));
        assert!(is_definition_role("entity.name.class"));
        assert!(is_definition_role("entity.name.label"));
        assert!(!is_definition_role("entity.name"));
        assert!(!is_definition_role("entity.name.builtin"));
        assert!(!is_definition_role("keyword.constant"));
        assert!(is_identifier_role("entity.name"));
        assert!(is_identifier_role("entity.name.function"));
        assert!(is_identifier_role("keyword.declaration"));
        assert!(!is_identifier_role("punctuation"));
    }

    #[test]
    fn keyword_declaration_words_are_recognized() {
        assert!(is_keyword_declaration("keyword.declaration", "function"));
        assert!(is_keyword_declaration("keyword", "def"));
        assert!(is_keyword_declaration("keyword", "fn"));
        assert!(!is_keyword_declaration("keyword", "return"));
        assert!(!is_keyword_declaration("text", "def"));
    }
}
