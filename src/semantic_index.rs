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
pub const LSIF_SCHEMA_VERSION: &str = "0.4.0";
pub const INDEX_POSITION_ENCODING: PositionEncoding = PositionEncoding::Utf16;

/// A lexical scope delimiter pair (for example `{`/`}`) declared by a
/// language overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopePair {
    pub open: String,
    pub close: String,
}

/// Optional declarative per-language symbol/scope overlay: which delimiter
/// pairs introduce lexical scopes, and extra role prefixes that count as
/// symbol definitions or identifier references.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SemanticOverlay {
    #[serde(default)]
    pub scopes: Vec<ScopePair>,
    #[serde(default)]
    pub definition_roles: Vec<String>,
    #[serde(default)]
    pub reference_roles: Vec<String>,
}

impl SemanticOverlay {
    /// Default overlay: brace-delimited scopes, no extra role rules.
    pub fn generic() -> Self {
        Self {
            scopes: vec![ScopePair {
                open: "{".to_string(),
                close: "}".to_string(),
            }],
            definition_roles: Vec::new(),
            reference_roles: Vec::new(),
        }
    }

    pub fn from_json(value: &Value) -> Result<Self> {
        serde_json::from_value(value.clone())
            .map_err(|error| crate::error::SemalumeError::Json(error.to_string()))
    }
}

fn compute_token_scopes(tokens: &[Token], text: &str, pairs: &[ScopePair]) -> Vec<Vec<usize>> {
    let mut scopes = Vec::with_capacity(tokens.len());
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for token in tokens {
        let slice = text
            .get(token.offset..token.offset + token.length)
            .unwrap_or("");
        if let Some((_, pair_index)) = stack.last().copied() {
            if let Some(text_close) = pairs.get(pair_index).map(|pair| pair.close.as_str()) {
                if text_close == slice {
                    stack.pop();
                }
            }
        }
        scopes.push(stack.iter().map(|&(offset, _)| offset).collect());
        for (pair_index, pair) in pairs.iter().enumerate() {
            if pair.open == slice && pair.close != slice {
                stack.push((token.offset, pair_index));
                break;
            }
        }
    }
    scopes
}

fn uf_find(parent: &mut [usize], value: usize) -> usize {
    if parent[value] != value {
        let root = uf_find(parent, parent[value]);
        parent[value] = root;
    }
    parent[value]
}

fn uf_union(parent: &mut [usize], left: usize, right: usize) {
    let left_root = uf_find(parent, left);
    let right_root = uf_find(parent, right);
    if left_root != right_root {
        if left_root < right_root {
            parent[right_root] = left_root;
        } else {
            parent[left_root] = right_root;
        }
    }
}

fn lsif_alloc(next_id: &mut u64) -> u64 {
    let id = *next_id;
    *next_id += 1;
    id
}

fn lsif_push_edge(
    next_id: &mut u64,
    edges: &mut Vec<Value>,
    kind: &str,
    out_v: u64,
    in_v: Value,
) {
    let id = lsif_alloc(next_id);
    edges.push(json!({"id": id, "type": kind, "outV": out_v, "inVs": in_v}));
}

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
    /// A function/method-like role not paired with a declaration keyword and
    /// followed by `(` (call-like); downgraded to a reference when a strong
    /// definition of the same name exists.
    weak_definition: bool,
    token_start: usize,
    token_end: usize,
    start: usize,
    end: usize,
    /// Open-delimiter offsets of the lexically enclosing scopes (outermost
    /// first), within the occurrence's document.
    scope: Vec<usize>,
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
    overlays: BTreeMap<String, SemanticOverlay>,
    /// Resolved definition occurrence index for each occurrence (definitions
    /// resolve to themselves; unresolved references are `None`).
    resolved: Vec<Option<usize>>,
    /// Canonical symbol identity per occurrence: the union-find root of its
    /// resolved definition. Cross-document definitions with the same name and
    /// scope depth are unified into one symbol.
    symbol_roots: Vec<usize>,
}

impl<'a> SemanticIndex<'a> {
    pub fn new(lexicon: &'a Lexicon) -> Self {
        Self {
            lexicon,
            documents: BTreeMap::new(),
            occurrences: Vec::new(),
            by_name: BTreeMap::new(),
            overlays: BTreeMap::new(),
            resolved: Vec::new(),
            symbol_roots: Vec::new(),
        }
    }

    /// Installs a declarative symbol/scope overlay for `language` documents.
    pub fn set_overlay(&mut self, language: &str, overlay: SemanticOverlay) {
        self.overlays.insert(language.to_string(), overlay);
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
        self.resolved.clear();
        self.symbol_roots.clear();

        for (uri, (language, text)) in docs {
            let stream = self.lexicon.tokenize(language, None, text)?;
            let line_index = LineIndex::new(text);
            let full_range = line_index.range_of(text, 0, text.len(), INDEX_POSITION_ENCODING);
            let spans: Vec<Option<IdentifierSpan>> = stream
                .tokens
                .iter()
                .map(|token| identifier_span(token, text))
                .collect();
            let overlay = self.overlays.get(language);
            let default_scopes = [ScopePair {
                open: "{".to_string(),
                close: "}".to_string(),
            }];
            let scope_pairs: &[ScopePair] = match overlay {
                Some(overlay) if !overlay.scopes.is_empty() => &overlay.scopes,
                _ => &default_scopes,
            };
            let token_scopes = compute_token_scopes(&stream.tokens, text, scope_pairs);

            // `keyword.declaration` (and declaration keywords emitted as plain
            // `keyword`) declare the following identifier token.
            let mut paired_definitions = vec![false; stream.tokens.len()];
            let mut paired_declaration_kinds: Vec<Option<&'static str>> =
                vec![None; stream.tokens.len()];
            for (index, token) in stream.tokens.iter().enumerate() {
                let token_text = text
                    .get(token.offset..token.offset + token.length)
                    .unwrap_or("");
                if is_keyword_declaration(&token.role, token_text) {
                    if let Some(target) =
                        next_identifier_token(&stream.tokens, &spans, index, text)
                    {
                        paired_definitions[target] = true;
                        if paired_declaration_kinds[target].is_none() {
                            paired_declaration_kinds[target] =
                                keyword_declaration_kind(token_text);
                        }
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
                let overlay_reference = overlay
                    .map(|overlay| {
                        overlay
                            .reference_roles
                            .iter()
                            .any(|prefix| token.role.starts_with(prefix.as_str()))
                    })
                    .unwrap_or(false);
                let role_identifier = is_identifier_role(&token.role) || overlay_reference;
                if !role_identifier && !paired && !declaration_modifier {
                    continue;
                }
                let start = token.offset + span.relative_start;
                let end = token.offset + span.relative_end;
                let range = line_index.range_of(text, start, end, INDEX_POSITION_ENCODING);
                let overlay_definition = overlay
                    .map(|overlay| {
                        overlay
                            .definition_roles
                            .iter()
                            .any(|prefix| token.role.starts_with(prefix.as_str()))
                    })
                    .unwrap_or(false);
                let is_definition = declaration_modifier
                    || paired
                    || is_definition_role(&token.role)
                    || overlay_definition;
                let weak_definition = is_definition
                    && !declaration_modifier
                    && !paired
                    && matches!(symbol_kind(&token.role), "function" | "method")
                    && next_significant_is_open_paren(&stream.tokens, index, text);
                let role_kind = symbol_kind(&token.role);
                let kind = if paired && role_kind == "variable" {
                    paired_declaration_kinds[index].unwrap_or(role_kind)
                } else {
                    role_kind
                };
                local.push(Occurrence {
                    uri: uri.clone(),
                    language: language.clone(),
                    name: span.name.clone(),
                    kind: kind.to_string(),
                    syntax_kind: token.role.clone(),
                    range,
                    enclosing_range: full_range,
                    is_definition,
                    weak_definition,
                    token_start: token.offset,
                    token_end: token.offset + token.length,
                    start,
                    end,
                    scope: token_scopes[index].clone(),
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
        self.resolve();
        Ok(())
    }

    /// Resolves every occurrence to its definition using lexical scope
    /// visibility (a definition is visible inside its own scope and nested
    /// scopes; the innermost visible definition shadows outer ones), with a
    /// cross-document fallback when no local definition is visible.
    /// Definitions with the same name and scope depth in different documents
    /// are unified into one symbol identity.
    fn resolve(&mut self) {
        let mut strong_definitions: BTreeMap<String, usize> = BTreeMap::new();
        for occurrence in &self.occurrences {
            if occurrence.is_definition && !occurrence.weak_definition {
                *strong_definitions.entry(occurrence.name.clone()).or_default() += 1;
            }
        }
        for occurrence in &mut self.occurrences {
            if occurrence.is_definition
                && occurrence.weak_definition
                && strong_definitions
                    .get(&occurrence.name)
                    .copied()
                    .unwrap_or(0)
                    > 0
            {
                occurrence.is_definition = false;
            }
        }
        let mut defs_by_name: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, occurrence) in self.occurrences.iter().enumerate() {
            if occurrence.is_definition {
                defs_by_name
                    .entry(occurrence.name.clone())
                    .or_default()
                    .push(index);
            }
        }

        let mut parent: Vec<usize> = (0..self.occurrences.len()).collect();
        for defs in defs_by_name.values() {
            let mut by_depth: BTreeMap<usize, BTreeMap<String, Vec<usize>>> = BTreeMap::new();
            for &index in defs {
                let occurrence = &self.occurrences[index];
                by_depth
                    .entry(occurrence.scope.len())
                    .or_default()
                    .entry(occurrence.uri.clone())
                    .or_default()
                    .push(index);
            }
            for docs in by_depth.values() {
                if docs.len() > 1 && docs.values().all(|entries| entries.len() == 1) {
                    let roots: Vec<usize> = docs.values().map(|entries| entries[0]).collect();
                    for window in roots.windows(2) {
                        uf_union(&mut parent, window[0], window[1]);
                    }
                }
            }
        }

        let mut resolved: Vec<Option<usize>> = vec![None; self.occurrences.len()];
        for index in 0..self.occurrences.len() {
            let occurrence = &self.occurrences[index];
            if occurrence.is_definition {
                resolved[index] = Some(index);
                continue;
            }
            if let Some(defs) = defs_by_name.get(&occurrence.name) {
                let mut best: Option<((usize, usize, usize), usize)> = None;
                for &def_index in defs {
                    let definition = &self.occurrences[def_index];
                    if definition.uri != occurrence.uri {
                        continue;
                    }
                    let visible = definition.scope.len() <= occurrence.scope.len()
                        && definition
                            .scope
                            .iter()
                            .zip(occurrence.scope.iter())
                            .all(|(outer, inner)| outer == inner);
                    if !visible {
                        continue;
                    }
                    let depth = definition.scope.len();
                    let precedes = definition.start <= occurrence.start;
                    let score = (
                        depth,
                        if precedes { 1usize } else { 0usize },
                        if precedes {
                            definition.start
                        } else {
                            usize::MAX - definition.start
                        },
                    );
                    if best.map(|(best_score, _)| score > best_score).unwrap_or(true) {
                        best = Some((score, def_index));
                    }
                }
                if let Some((_, def_index)) = best {
                    resolved[index] = Some(def_index);
                    continue;
                }
                let mut candidates: Vec<usize> = defs
                    .iter()
                    .copied()
                    .filter(|&def_index| self.occurrences[def_index].uri != occurrence.uri)
                    .collect();
                candidates.sort_by_key(|&def_index| {
                    let definition = &self.occurrences[def_index];
                    (
                        definition.scope.len(),
                        definition.uri.clone(),
                        definition.start,
                    )
                });
                if let Some(def_index) = candidates.first() {
                    resolved[index] = Some(*def_index);
                }
            }
        }

        let mut roots = vec![0usize; self.occurrences.len()];
        for index in 0..self.occurrences.len() {
            let base = resolved[index].unwrap_or(index);
            roots[index] = uf_find(&mut parent, base);
        }
        self.resolved = resolved;
        self.symbol_roots = roots;
    }

    fn resolved_target(&self, occurrence_index: usize) -> Option<usize> {
        if self.occurrences[occurrence_index].is_definition {
            Some(occurrence_index)
        } else {
            self.resolved.get(occurrence_index).copied().flatten()
        }
    }

    fn occurrence_index_at(&self, uri: &str, offset: usize) -> Option<usize> {
        let document = self.documents.get(uri)?;
        document.indices.iter().copied().find(|&index| {
            let occurrence = &self.occurrences[index];
            offset >= occurrence.token_start && offset < occurrence.token_end
        })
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

    /// Definition location for the occurrence at `(uri, offset)`. Scope-aware:
    /// references resolve to the innermost visible definition in their lexical
    /// scope chain (same document), else to a cross-document definition.
    pub fn definition(&self, uri: &str, offset: usize) -> Vec<Location> {
        let Some(occurrence_index) = self.occurrence_index_at(uri, offset) else {
            return Vec::new();
        };
        let Some(target) = self.resolved_target(occurrence_index) else {
            return Vec::new();
        };
        let definition = &self.occurrences[target];
        vec![Location {
            uri: definition.uri.clone(),
            range: definition.range,
        }]
    }

    /// Occurrences bound to the same symbol as the occurrence at `(uri,
    /// offset)` across the workspace (scope-aware symbol identity), document-
    /// local first, optionally excluding definitions.
    pub fn references(&self, uri: &str, offset: usize, include_declaration: bool) -> Vec<Location> {
        let Some(occurrence_index) = self.occurrence_index_at(uri, offset) else {
            return Vec::new();
        };
        let root = self.symbol_roots.get(occurrence_index).copied().unwrap_or(occurrence_index);
        let mut local = Vec::new();
        let mut others = Vec::new();
        for (index, occurrence) in self.occurrences.iter().enumerate() {
            if self.symbol_roots.get(index).copied() != Some(root) {
                continue;
            }
            if !include_declaration && occurrence.is_definition {
                continue;
            }
            let location = Location {
                uri: occurrence.uri.clone(),
                range: occurrence.range,
            };
            if occurrence.uri == uri {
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
        self.rename_edits(uri, offset, new_name)
            .into_iter()
            .map(|(_, edit)| edit)
            .collect()
    }

    /// Workspace-wide rename edits paired with their document URIs, document-
    /// local first (scope-aware symbol identity).
    pub fn rename_edits(&self, uri: &str, offset: usize, new_name: &str) -> Vec<(String, TextEdit)> {
        let Some(occurrence_index) = self.occurrence_index_at(uri, offset) else {
            return Vec::new();
        };
        let root = self.symbol_roots.get(occurrence_index).copied().unwrap_or(occurrence_index);
        let mut local = Vec::new();
        let mut others = Vec::new();
        for (index, occurrence) in self.occurrences.iter().enumerate() {
            if self.symbol_roots.get(index).copied() != Some(root) {
                continue;
            }
            let pair = (
                occurrence.uri.clone(),
                TextEdit {
                    range: occurrence.range,
                    new_text: new_name.to_string(),
                },
            );
            if occurrence.uri == uri {
                local.push(pair);
            } else {
                others.push(pair);
            }
        }
        local.extend(others);
        local
    }

    /// Symbol identity (canonical root occurrence index) for the occurrence at
    /// `(uri, offset)`.
    pub fn symbol_root_at(&self, uri: &str, offset: usize) -> Option<usize> {
        let index = self.occurrence_index_at(uri, offset)?;
        self.symbol_roots.get(index).copied()
    }

    /// Stable SCIP-style symbol identifier for a symbol root.
    pub fn symbol_id_for_root(&self, root: usize) -> String {
        let occurrence = &self.occurrences[root];
        let root_ids: Vec<usize> = self
            .symbol_roots
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .filter(|&candidate| {
                let candidate_occurrence = &self.occurrences[candidate];
                candidate_occurrence.name == occurrence.name
            })
            .collect();
        let base = symbol_id(&occurrence.name);
        if root_ids.first().copied() == Some(root) {
            base
        } else {
            let position = root_ids.iter().position(|&id| id == root).unwrap_or(0) + 1;
            format!("{base}#{}", root.max(1).min(usize::MAX) + position)
        }
    }

    /// Exports a SCIP-inspired JSON document: metadata, documents with
    /// occurrences `{symbol, range, role, enclosing_range, syntax_kind}`, and
    /// a top-level symbol table grouped by scope-aware symbol identity.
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
                let root = self.symbol_roots.get(index).copied().unwrap_or(index);
                let id = self.symbol_id_for_root(root);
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
                    "scope_depth": occurrence.scope.len(),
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

    /// Exports an LSIF 0.4 producer graph: project/document/range/resultSet/
    /// definitionResult/referenceResult vertices with contains/next/definition/
    /// references/item edges over the same scope-aware symbol identities.
    pub fn export_lsif(&self) -> Value {
        let mut vertices: Vec<Value> = Vec::new();
        let mut edges: Vec<Value> = Vec::new();
        let mut next_id: u64 = 1;
        let project_id = lsif_alloc(&mut next_id);
        vertices.push(json!({"id": project_id, "type": "project", "kind": "semalume"}));

        let mut range_ids_by_root: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
        let mut definition_ids_by_root: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
        let mut reference_ids_by_root: BTreeMap<usize, Vec<u64>> = BTreeMap::new();

        for (uri, document) in &self.documents {
            let document_id = lsif_alloc(&mut next_id);
            vertices.push(json!({
                "id": document_id,
                "type": "document",
                "uri": uri,
                "languageId": document.language,
            }));
            let mut contained = Vec::new();
            for &index in &document.indices {
                let occurrence = &self.occurrences[index];
                let root = self.symbol_roots.get(index).copied().unwrap_or(index);
                let range_id = lsif_alloc(&mut next_id);
                vertices.push(json!({
                    "id": range_id,
                    "type": "range",
                    "start": {"line": occurrence.range.start.line, "character": occurrence.range.start.character},
                    "end": {"line": occurrence.range.end.line, "character": occurrence.range.end.character},
                }));
                contained.push(range_id);
                if occurrence.is_definition {
                    definition_ids_by_root.entry(root).or_default().push(range_id);
                } else {
                    reference_ids_by_root.entry(root).or_default().push(range_id);
                }
                range_ids_by_root.entry(root).or_default().push(range_id);
            }
            lsif_push_edge(
                &mut next_id,
                &mut edges,
                "contains",
                document_id,
                json!(contained),
            );
        }

        let mut symbol_count = 0usize;
        for (root, range_ids) in &range_ids_by_root {
            let result_set_id = lsif_alloc(&mut next_id);
            vertices.push(json!({"id": result_set_id, "type": "resultSet"}));
            for range_id in range_ids {
                lsif_push_edge(&mut next_id, &mut edges, "next", *range_id, json!(result_set_id));
            }
            let definition_result_id = lsif_alloc(&mut next_id);
            vertices.push(json!({"id": definition_result_id, "type": "definitionResult"}));
            lsif_push_edge(
                &mut next_id,
                &mut edges,
                "definition",
                result_set_id,
                json!(definition_result_id),
            );
            let definition_ranges = definition_ids_by_root
                .get(root)
                .cloned()
                .unwrap_or_default();
            lsif_push_edge(
                &mut next_id,
                &mut edges,
                "item",
                definition_result_id,
                json!(definition_ranges),
            );
            let reference_result_id = lsif_alloc(&mut next_id);
            vertices.push(json!({"id": reference_result_id, "type": "referenceResult"}));
            lsif_push_edge(
                &mut next_id,
                &mut edges,
                "references",
                result_set_id,
                json!(reference_result_id),
            );
            let reference_ranges = reference_ids_by_root
                .get(root)
                .cloned()
                .unwrap_or_default();
            lsif_push_edge(
                &mut next_id,
                &mut edges,
                "item",
                reference_result_id,
                json!(reference_ranges),
            );
            symbol_count += 1;
        }

        let mut languages: Vec<String> = self
            .documents
            .values()
            .map(|document| document.language.clone())
            .collect();
        languages.sort();
        languages.dedup();

        json!({
            "kind": "semalume.lsif",
            "schema_version": "1.0.0",
            "lsif_version": LSIF_SCHEMA_VERSION,
            "metadata": {
                "tool": "semalume-rs",
                "version": env!("CARGO_PKG_VERSION"),
                "lsif_version": LSIF_SCHEMA_VERSION,
                "position_encoding": INDEX_POSITION_ENCODING.name(),
                "languages": languages,
                "documents": self.documents.len(),
                "symbols": symbol_count,
            },
            "vertices": vertices,
            "edges": edges,
        })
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

fn next_significant_is_open_paren(tokens: &[Token], index: usize, text: &str) -> bool {
    let mut cursor = index + 1;
    while cursor < tokens.len() {
        let token = &tokens[cursor];
        let role = token.role.to_ascii_lowercase();
        let slice = text
            .get(token.offset..token.offset + token.length)
            .unwrap_or("");
        let trivia = role.starts_with("whitespace")
            || role.starts_with("comment")
            || role == "text";
        if trivia {
            cursor += 1;
            continue;
        }
        return slice == "(";
    }
    false
}

fn keyword_declaration_kind(text: &str) -> Option<&'static str> {
    match text.trim().to_ascii_lowercase().as_str() {
        "def" | "fn" | "func" | "function" => Some("function"),
        "macro_rules" => Some("macro"),
        "class" => Some("class"),
        "struct" => Some("struct"),
        "enum" => Some("enum"),
        "trait" => Some("trait"),
        "interface" => Some("interface"),
        "type" => Some("type"),
        "namespace" | "module" | "mod" => Some("namespace"),
        _ => None,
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

    #[test]
    fn declaration_keywords_supply_generic_symbol_kinds() {
        assert_eq!(keyword_declaration_kind("function"), Some("function"));
        assert_eq!(keyword_declaration_kind("def"), Some("function"));
        assert_eq!(keyword_declaration_kind("class"), Some("class"));
        assert_eq!(keyword_declaration_kind("const"), None);
        assert_eq!(keyword_declaration_kind("let"), None);
    }
}
