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
//!
//! Updates are incremental: [`SemanticIndex::update_document`] and
//! [`SemanticIndex::remove_document`] re-tokenize only the affected document,
//! splice its occurrences into reusable slots, and re-resolve only the names
//! that document touched (resolution is name-local, so every other occurrence
//! keeps its symbol identity). Incremental state is observably identical to a
//! full [`SemanticIndex::rebuild`] over the same documents: definition,
//! reference, rename, and SCIP/LSIF exports are ordered by document/range
//! rather than by internal slot allocation.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::Result;
use crate::position::{LineIndex, Position, PositionEncoding, Range};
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

/// A lossless-CST selector rule: leaf nodes matching the selector
/// (`capture`/`path`/`role`/`kind`) are classified as a definition, reference,
/// import, or export, and/or receive a symbol-kind override.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OverlaySelector {
    #[serde(default)]
    pub capture: Vec<String>,
    #[serde(default)]
    pub path: Vec<String>,
    #[serde(default)]
    pub role: Vec<String>,
    #[serde(default)]
    pub kind: Vec<String>,
    #[serde(default)]
    pub exclude_paths: Vec<String>,
    /// `definition`, `reference`, `import`, or `export`.
    #[serde(default)]
    pub classification: Option<String>,
    /// Symbol kind override (`function`, `class`, ...).
    #[serde(default)]
    pub symbol_kind: Option<String>,
}

impl OverlaySelector {
    /// Whether the selector constrains at least one CST attribute.
    pub fn constrained(&self) -> bool {
        !(self.capture.is_empty()
            && self.path.is_empty()
            && self.role.is_empty()
            && self.kind.is_empty())
    }

    /// Matches a lossless-CST node by capture kind, grammar kind, role, and
    /// dot-separated path (*, ** allowed in `path`/`exclude_paths`).
    pub fn matches_node(&self, node: &crate::cst::CstNode) -> bool {
        let path = node.path.as_deref().unwrap_or("");
        if !self.capture.is_empty()
            && !self.capture.iter().any(|value| value.as_str() == node.kind.as_ref())
        {
            return false;
        }
        if !self.kind.is_empty()
            && !self.kind.iter().any(|value| value.as_str() == node.kind.as_ref())
        {
            return false;
        }
        if !self.role.is_empty()
            && !self
                .role
                .iter()
                .any(|value| node.role.as_deref() == Some(value.as_str()))
        {
            return false;
        }
        if !self.path.is_empty()
            && !self
                .path
                .iter()
                .any(|pattern| crate::semantic_lint::path_matches(pattern, path))
        {
            return false;
        }
        if self
            .exclude_paths
            .iter()
            .any(|pattern| crate::semantic_lint::path_matches(pattern, path))
        {
            return false;
        }
        true
    }
}

/// Optional declarative per-language symbol/scope overlay: which delimiter
/// pairs introduce lexical scopes, role prefixes that count as definitions,
/// references, imports, or exports, role-prefix symbol-kind overrides, and
/// CST-selector rules.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SemanticOverlay {
    #[serde(default)]
    pub scopes: Vec<ScopePair>,
    #[serde(default)]
    pub definition_roles: Vec<String>,
    #[serde(default)]
    pub reference_roles: Vec<String>,
    #[serde(default)]
    pub import_roles: Vec<String>,
    #[serde(default)]
    pub export_roles: Vec<String>,
    #[serde(default)]
    pub symbol_kinds: BTreeMap<String, String>,
    #[serde(default)]
    pub selectors: Vec<OverlaySelector>,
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
            import_roles: Vec::new(),
            export_roles: Vec::new(),
            symbol_kinds: BTreeMap::new(),
            selectors: Vec::new(),
        }
    }

    /// Validates overlay rule shapes (role prefixes, symbol kinds, selector
    /// constraints and classifications).
    pub fn validate(&self) -> std::result::Result<(), String> {
        crate::semantic_overlay::validate_overlay(self)
    }

    fn matches_role(prefixes: &[String], role: &str) -> bool {
        prefixes
            .iter()
            .any(|prefix| role.starts_with(prefix.as_str()))
    }

    fn symbol_kind_for(&self, role: &str) -> Option<&str> {
        self.symbol_kinds
            .iter()
            .filter(|(prefix, _)| role.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, kind)| kind.as_str())
    }

    pub fn from_json(value: &Value) -> Result<Self> {
        let overlay: Self = serde_json::from_value(value.clone())
            .map_err(|error| crate::error::SemalumeError::Json(error.to_string()))?;
        overlay
            .validate()
            .map_err(|detail| crate::error::SemalumeError::InvalidManifest {
                kind: crate::semantic_overlay::SEMANTIC_OVERLAY_KIND.to_string(),
                detail,
            })?;
        Ok(overlay)
    }
}

fn compute_token_scopes(
    tokens: &[Token],
    text: &str,
    pairs: &[ScopePair],
) -> (Vec<Vec<usize>>, BTreeMap<usize, usize>) {
    let mut scopes = Vec::with_capacity(tokens.len());
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut closes = BTreeMap::new();
    for token in tokens {
        let slice = text
            .get(token.offset..token.offset + token.length)
            .unwrap_or("");
        if let Some((open, pair_index)) = stack.last().copied() {
            if let Some(text_close) = pairs.get(pair_index).map(|pair| pair.close.as_str()) {
                if text_close == slice {
                    stack.pop();
                    closes.insert(open, token.offset + token.length);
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
    for (open, _) in stack {
        closes.entry(open).or_insert(text.len());
    }
    (scopes, closes)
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

/// Deterministic document/range ordering key: query results and exports are
/// ordered by content position rather than by internal slot allocation.
fn range_key(uri: &str, range: &Range) -> (String, Position, Position) {
    (uri.to_string(), range.start, range.end)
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

/// LSP-style call-hierarchy item derived from one semantic symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallHierarchySymbol {
    pub name: String,
    pub kind: String,
    pub uri: String,
    pub range: Range,
    pub selection_range: Range,
    pub offset: usize,
}

/// One call-hierarchy edge: the related symbol and the call-site range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallHierarchyEdge {
    pub symbol: CallHierarchySymbol,
    pub from_range: Range,
}

/// Counters describing the index state and how much work has been done to
/// build it ([`SemanticIndex::stats`]). `documents`, `occurrences`, and
/// `vacant_slots` describe the current state; the remaining counters are
/// cumulative since the index was created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexStats {
    /// Documents currently indexed.
    pub documents: u64,
    /// Live (non-vacant) occurrence slots.
    pub occurrences: u64,
    /// Vacant occurrence slots retained for reuse.
    pub vacant_slots: u64,
    /// Documents tokenized (`rebuild` counts every document; incremental
    /// updates count only the updated document).
    pub tokenized_documents: u64,
    /// Full rebuilds performed.
    pub full_rebuilds: u64,
    /// Incremental document updates/removals applied.
    pub incremental_updates: u64,
    /// Resolution passes run (full or name-scoped).
    pub resolution_passes: u64,
}

#[derive(Debug, Clone)]
struct IdentifierSpan {
    relative_start: usize,
    relative_end: usize,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// Matching `(open, close_end)` byte spans for the scope stack, in the
    /// same order as `scope`.
    scope_ranges: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexedDocument {
    language: String,
    indices: Vec<usize>,
}

const SNAPSHOT_KIND: &str = "semalume.semantic-index-snapshot";
const SNAPSHOT_SCHEMA_VERSION: &str = "1.0.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SemanticIndexSnapshot {
    kind: String,
    schema_version: String,
    documents: BTreeMap<String, IndexedDocument>,
    occurrences: Vec<Option<Occurrence>>,
    vacant: Vec<usize>,
    by_name: BTreeMap<String, Vec<usize>>,
    overlays: BTreeMap<String, SemanticOverlay>,
    resolved: Vec<Option<usize>>,
    symbol_roots: Vec<usize>,
    parent: Vec<usize>,
    stats: IndexStats,
}

/// Workspace semantic index built from `uri -> (language, text)` documents.
pub struct SemanticIndex<'a> {
    lexicon: &'a Lexicon,
    documents: BTreeMap<String, IndexedDocument>,
    /// Occurrence slots; `None` marks a vacant slot released by a document
    /// update/removal and available for reuse.
    occurrences: Vec<Option<Occurrence>>,
    /// Vacant slot indices, in allocation order.
    vacant: Vec<usize>,
    by_name: BTreeMap<String, Vec<usize>>,
    overlays: BTreeMap<String, SemanticOverlay>,
    /// Resolved definition occurrence index for each occurrence (definitions
    /// resolve to themselves; unresolved references are `None`).
    resolved: Vec<Option<usize>>,
    /// Canonical symbol identity per occurrence: the union-find root of its
    /// resolved definition. Cross-document definitions with the same name and
    /// scope depth are unified into one symbol.
    symbol_roots: Vec<usize>,
    /// Union-find parents, partitioned by name; maintained incrementally so
    /// only the names touched by an update are re-resolved.
    parent: Vec<usize>,
    stats: IndexStats,
}

impl<'a> SemanticIndex<'a> {
    pub fn new(lexicon: &'a Lexicon) -> Self {
        let overlays = lexicon
            .semantic_overlays()
            .into_iter()
            .map(|(language, overlay)| (language.to_string(), overlay.clone()))
            .collect();
        Self {
            lexicon,
            documents: BTreeMap::new(),
            occurrences: Vec::new(),
            vacant: Vec::new(),
            by_name: BTreeMap::new(),
            overlays,
            resolved: Vec::new(),
            symbol_roots: Vec::new(),
            parent: Vec::new(),
            stats: IndexStats::default(),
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

    /// Index state and cumulative work counters.
    pub fn stats(&self) -> IndexStats {
        let mut stats = self.stats;
        stats.documents = self.documents.len() as u64;
        stats.occurrences = (self.occurrences.len() - self.vacant.len()) as u64;
        stats.vacant_slots = self.vacant.len() as u64;
        stats
    }

    /// Serializes the complete index state (documents, occurrence slots,
    /// resolution tables, overlays, and counters) to a JSON snapshot.
    pub fn snapshot(&self) -> Value {
        let snapshot = SemanticIndexSnapshot {
            kind: SNAPSHOT_KIND.to_string(),
            schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
            documents: self.documents.clone(),
            occurrences: self.occurrences.clone(),
            vacant: self.vacant.clone(),
            by_name: self.by_name.clone(),
            overlays: self.overlays.clone(),
            resolved: self.resolved.clone(),
            symbol_roots: self.symbol_roots.clone(),
            parent: self.parent.clone(),
            stats: self.stats,
        };
        serde_json::to_value(snapshot).unwrap_or(Value::Null)
    }

    /// Restores an index snapshot against `lexicon`. The snapshot tables are
    /// validated before use; malformed or incompatible snapshots are rejected.
    pub fn from_snapshot(lexicon: &'a Lexicon, value: &Value) -> Result<Self> {
        let snapshot: SemanticIndexSnapshot = serde_json::from_value(value.clone())
            .map_err(|error| crate::error::SemalumeError::InvalidManifest {
                kind: "semantic-index-snapshot".to_string(),
                detail: error.to_string(),
            })?;
        if snapshot.kind != SNAPSHOT_KIND {
            return Err(crate::error::SemalumeError::InvalidManifest {
                kind: "semantic-index-snapshot".to_string(),
                detail: format!("unexpected kind {}", snapshot.kind),
            });
        }
        if snapshot.schema_version != SNAPSHOT_SCHEMA_VERSION {
            return Err(crate::error::SemalumeError::UnsupportedManifestSchema {
                kind: "semantic-index-snapshot".to_string(),
                got: snapshot.schema_version,
                supported: SNAPSHOT_SCHEMA_VERSION.to_string(),
            });
        }
        let occurrence_count = snapshot.occurrences.len();
        if snapshot.resolved.len() != occurrence_count
            || snapshot.symbol_roots.len() != occurrence_count
            || snapshot.parent.len() != occurrence_count
        {
            return Err(crate::error::SemalumeError::InvalidManifest {
                kind: "semantic-index-snapshot".to_string(),
                detail: "occurrence tables have inconsistent lengths".to_string(),
            });
        }
        if snapshot
            .vacant
            .iter()
            .any(|&index| index >= occurrence_count || snapshot.occurrences[index].is_some())
        {
            return Err(crate::error::SemalumeError::InvalidManifest {
                kind: "semantic-index-snapshot".to_string(),
                detail: "vacant slots are inconsistent".to_string(),
            });
        }
        if snapshot
            .documents
            .values()
            .flat_map(|document| document.indices.iter())
            .any(|&index| index >= occurrence_count)
        {
            return Err(crate::error::SemalumeError::InvalidManifest {
                kind: "semantic-index-snapshot".to_string(),
                detail: "document indices are out of range".to_string(),
            });
        }
        let mut overlays = snapshot.overlays;
        for (language, overlay) in lexicon.semantic_overlays() {
            overlays.insert(language.to_string(), overlay.clone());
        }
        Ok(Self {
            lexicon,
            documents: snapshot.documents,
            occurrences: snapshot.occurrences,
            vacant: snapshot.vacant,
            by_name: snapshot.by_name,
            overlays,
            resolved: snapshot.resolved,
            symbol_roots: snapshot.symbol_roots,
            parent: snapshot.parent,
            stats: snapshot.stats,
        })
    }

    /// Writes the snapshot to `path`, creating parent directories as needed.
    pub fn save_snapshot(&self, path: &std::path::Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| crate::error::SemalumeError::Io(error.to_string()))?;
            }
        }
        let text = serde_json::to_string_pretty(&self.snapshot())
            .map_err(|error| crate::error::SemalumeError::Json(error.to_string()))?;
        std::fs::write(path, format!("{text}\n"))
            .map_err(|error| crate::error::SemalumeError::Io(error.to_string()))
    }

    /// Loads a snapshot from `path` against `lexicon`.
    pub fn load_snapshot(lexicon: &'a Lexicon, path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| crate::error::SemalumeError::Io(error.to_string()))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| crate::error::SemalumeError::Json(error.to_string()))?;
        Self::from_snapshot(lexicon, &value)
    }

    /// Whether `uri` is currently indexed.
    pub fn is_indexed(&self, uri: &str) -> bool {
        self.documents.contains_key(uri)
    }

    /// Re-tokenizes and re-indexes every document, replacing prior state.
    pub fn rebuild(&mut self, docs: &BTreeMap<String, (String, String)>) -> Result<()> {
        self.documents.clear();
        self.occurrences.clear();
        self.vacant.clear();
        self.by_name.clear();
        self.resolved.clear();
        self.symbol_roots.clear();
        self.parent.clear();

        for (uri, (language, text)) in docs {
            let local = self.index_document(uri, language, text)?;
            self.insert_document(uri, language, local);
            self.stats.tokenized_documents += 1;
        }
        self.stats.full_rebuilds += 1;
        self.resolve();
        Ok(())
    }

    /// Incrementally re-tokenizes `uri` and replaces its occurrences without
    /// touching any other document. On error (for example an unknown
    /// language) the index is left unchanged. Only the names present before or
    /// after the update are re-resolved.
    pub fn update_document(&mut self, uri: &str, language: &str, text: &str) -> Result<()> {
        // Tokenize first so a failing update leaves prior state intact.
        let local = self.index_document(uri, language, text)?;
        let mut names = BTreeSet::new();
        if let Some(previous) = self.documents.remove(uri) {
            for index in previous.indices {
                self.collect_name(index, &mut names);
                self.release_slot(index);
            }
        }
        for occurrence in &local {
            names.insert(occurrence.name.clone());
        }
        self.insert_document(uri, language, local);
        self.stats.tokenized_documents += 1;
        self.stats.incremental_updates += 1;
        self.resolve_names(&names);
        Ok(())
    }

    /// Removes `uri` and its occurrences without re-tokenizing any other
    /// document, re-resolving only the names that document contributed.
    /// Returns whether `uri` was indexed.
    pub fn remove_document(&mut self, uri: &str) -> bool {
        let Some(previous) = self.documents.remove(uri) else {
            return false;
        };
        let mut names = BTreeSet::new();
        for index in previous.indices {
            self.collect_name(index, &mut names);
            self.release_slot(index);
        }
        self.stats.incremental_updates += 1;
        self.resolve_names(&names);
        true
    }

    fn collect_name(&self, index: usize, names: &mut BTreeSet<String>) {
        if let Some(occurrence) = self.occurrence(index) {
            names.insert(occurrence.name.clone());
        }
    }

    fn occurrence(&self, index: usize) -> Option<&Occurrence> {
        self.occurrences.get(index).and_then(Option::as_ref)
    }

    /// Derives the occurrences of one document (`uri`, `language`, `text`)
    /// without mutating the index.
    fn index_document(
        &self,
        uri: &str,
        language: &str,
        text: &str,
    ) -> Result<Vec<Occurrence>> {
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
        let (token_scopes, scope_closes) = compute_token_scopes(&stream.tokens, text, scope_pairs);

        // Selector rules match lossless-CST leaves (capture/path/role/kind)
        // and classify the token occupying the same span.
        let token_count = stream.tokens.len();
        let mut selector_identifier = vec![false; token_count];
        let mut selector_definition = vec![false; token_count];
        let mut selector_reference = vec![false; token_count];
        let mut selector_kind: Vec<Option<String>> = vec![None; token_count];
        if let Some(overlay) = overlay.filter(|overlay| !overlay.selectors.is_empty()) {
            if let Some(cst) = document_cst(self.lexicon, language, &stream, text) {
                let leaves = cst.leaves();
                let mut cursor = 0usize;
                for rule in &overlay.selectors {
                    for &leaf in &leaves {
                        let node = &cst.nodes[leaf];
                        if !rule.matches_node(node) {
                            continue;
                        }
                        while cursor < token_count
                            && stream.tokens[cursor].offset + stream.tokens[cursor].length
                                <= node.start
                        {
                            cursor += 1;
                        }
                        let mut probe = cursor;
                        while probe < token_count && stream.tokens[probe].offset < node.end {
                            let token = &stream.tokens[probe];
                            if token.offset == node.start
                                && token.offset + token.length == node.end
                            {
                                selector_identifier[probe] = true;
                                match rule.classification.as_deref() {
                                    Some("definition" | "export") => {
                                        selector_definition[probe] = true;
                                    }
                                    Some("reference" | "import") => {
                                        selector_reference[probe] = true;
                                    }
                                    _ => {}
                                }
                                if let Some(kind) = &rule.symbol_kind {
                                    selector_kind[probe] = Some(kind.clone());
                                }
                            }
                            probe += 1;
                        }
                    }
                }
            }
        }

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
                if let Some(target) = next_identifier_token(&stream.tokens, &spans, index, text) {
                    paired_definitions[target] = true;
                    if paired_declaration_kinds[target].is_none() {
                        paired_declaration_kinds[target] = keyword_declaration_kind(token_text);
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
                    SemanticOverlay::matches_role(&overlay.reference_roles, &token.role)
                        || SemanticOverlay::matches_role(&overlay.import_roles, &token.role)
                })
                .unwrap_or(false);
            let overlay_definition = overlay
                .map(|overlay| {
                    SemanticOverlay::matches_role(&overlay.definition_roles, &token.role)
                        || SemanticOverlay::matches_role(&overlay.export_roles, &token.role)
                })
                .unwrap_or(false);
            let role_identifier = is_identifier_role(&token.role)
                || overlay_reference
                || overlay_definition
                || selector_identifier[index];
            if !role_identifier && !paired && !declaration_modifier {
                continue;
            }
            let start = token.offset + span.relative_start;
            let end = token.offset + span.relative_end;
            let range = line_index.range_of(text, start, end, INDEX_POSITION_ENCODING);
            let is_definition = declaration_modifier
                || paired
                || is_definition_role(&token.role)
                || overlay_definition
                || selector_definition[index];
            let role_kind = selector_kind[index]
                .as_deref()
                .or_else(|| overlay.and_then(|overlay| overlay.symbol_kind_for(&token.role)))
                .unwrap_or_else(|| symbol_kind(&token.role));
            let weak_definition = is_definition
                && !declaration_modifier
                && !paired
                && matches!(role_kind, "function" | "method")
                && next_significant_is_open_paren(&stream.tokens, index, text);
            let kind = if paired && role_kind == "variable" {
                paired_declaration_kinds[index].unwrap_or(role_kind)
            } else {
                role_kind
            };
            local.push(Occurrence {
                uri: uri.to_string(),
                language: language.to_string(),
                name: span.name.clone(),
                kind: kind.to_string(),
                syntax_kind: token.role.to_string(),
                range,
                enclosing_range: full_range,
                is_definition,
                weak_definition,
                token_start: token.offset,
                token_end: token.offset + token.length,
                start,
                end,
                scope: token_scopes[index].clone(),
                scope_ranges: token_scopes[index]
                    .iter()
                    .map(|open| (*open, scope_closes.get(open).copied().unwrap_or(text.len())))
                    .collect(),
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
        Ok(local)
    }

    /// Installs a document's occurrences into free/append slots in source
    /// order and records the document.
    fn insert_document(&mut self, uri: &str, language: &str, local: Vec<Occurrence>) {
        let slots = self.allocate_slots(local.len());
        let mut indices = Vec::with_capacity(slots.len());
        for (slot, occurrence) in slots.into_iter().zip(local) {
            let name = occurrence.name.clone();
            self.occurrences[slot] = Some(occurrence);
            let entry = self.by_name.entry(name).or_default();
            if let Err(position) = entry.binary_search(&slot) {
                entry.insert(position, slot);
            }
            indices.push(slot);
        }
        self.documents.insert(
            uri.to_string(),
            IndexedDocument {
                language: language.to_string(),
                indices,
            },
        );
    }

    /// Returns `count` vacant slots (ascending) plus appended slots as needed.
    fn allocate_slots(&mut self, count: usize) -> Vec<usize> {
        let reused = count.min(self.vacant.len());
        let mut slots = self.vacant.split_off(self.vacant.len() - reused);
        slots.sort_unstable();
        while slots.len() < count {
            let slot = self.occurrences.len();
            self.occurrences.push(None);
            self.resolved.push(None);
            self.symbol_roots.push(slot);
            self.parent.push(slot);
            slots.push(slot);
        }
        slots
    }

    /// Frees one occurrence slot, keeping `by_name` and the parallel vectors
    /// consistent.
    fn release_slot(&mut self, index: usize) {
        let Some(occurrence) = self.occurrences[index].take() else {
            return;
        };
        let mut empty = false;
        if let Some(slots) = self.by_name.get_mut(&occurrence.name) {
            if let Ok(position) = slots.binary_search(&index) {
                slots.remove(position);
            }
            empty = slots.is_empty();
        }
        if empty {
            self.by_name.remove(&occurrence.name);
        }
        self.resolved[index] = None;
        self.symbol_roots[index] = index;
        self.parent[index] = index;
        self.vacant.push(index);
    }

    /// Resolves every occurrence to its definition using lexical scope
    /// visibility (a definition is visible inside its own scope and nested
    /// scopes; the innermost visible definition shadows outer ones), with a
    /// cross-document fallback when no local definition is visible.
    /// Definitions with the same name and scope depth in different documents
    /// are unified into one symbol identity.
    fn resolve(&mut self) {
        let names: BTreeSet<String> = self.by_name.keys().cloned().collect();
        self.resolve_names(&names);
    }

    /// Re-resolves only the occurrences named in `names`. Resolution is
    /// name-local (definitions, shadowing, and cross-document unification all
    /// operate within one normalized name), so untouched names keep their
    /// resolved targets and symbol identities.
    fn resolve_names(&mut self, names: &BTreeSet<String>) {
        for name in names {
            let slots: Vec<usize> = self.by_name.get(name).cloned().unwrap_or_default();
            if slots.is_empty() {
                continue;
            }
            // A weak definition (call-like function/method role) is downgraded
            // to a reference when a strong definition of the same name exists.
            let strong_definitions = slots
                .iter()
                .filter(|&&slot| {
                    self.occurrence(slot)
                        .map(|occurrence| occurrence.is_definition && !occurrence.weak_definition)
                        .unwrap_or(false)
                })
                .count();
            if strong_definitions > 0 {
                for &slot in &slots {
                    if let Some(occurrence) = self.occurrences[slot].as_mut() {
                        if occurrence.is_definition && occurrence.weak_definition {
                            occurrence.is_definition = false;
                        }
                    }
                }
            }
            let definitions: Vec<usize> = slots
                .iter()
                .copied()
                .filter(|&slot| {
                    self.occurrence(slot)
                        .map(|occurrence| occurrence.is_definition)
                        .unwrap_or(false)
                })
                .collect();

            // Union-find groups are partitioned by name, so reset this name's
            // slots and rebuild its cross-document unification only.
            for &slot in &slots {
                self.parent[slot] = slot;
            }
            self.unify_definitions(&definitions);

            for &slot in &slots {
                let is_definition = self
                    .occurrence(slot)
                    .map(|occurrence| occurrence.is_definition)
                    .unwrap_or(false);
                let target = if is_definition {
                    Some(slot)
                } else {
                    self.resolve_reference(slot, &definitions)
                };
                self.resolved[slot] = target;
            }
            for &slot in &slots {
                let base = self.resolved[slot].unwrap_or(slot);
                let root = uf_find(&mut self.parent, base);
                self.symbol_roots[slot] = root;
            }
        }
        self.stats.resolution_passes += 1;
    }

    /// Unifies definitions of one name with equal scope depth that appear
    /// in different documents and are unique within their document.
    fn unify_definitions(&mut self, definitions: &[usize]) {
        let mut by_depth: BTreeMap<usize, BTreeMap<String, Vec<usize>>> = BTreeMap::new();
        for &index in definitions {
            let Some(occurrence) = self.occurrence(index) else {
                continue;
            };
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
                    uf_union(&mut self.parent, window[0], window[1]);
                }
            }
        }
    }

    /// Resolves one reference of `index` against the definitions of its name:
    /// the innermost visible definition in the same document (preferring a
    /// preceding definition), else the cross-document fallback.
    fn resolve_reference(&self, index: usize, definitions: &[usize]) -> Option<usize> {
        let occurrence = self.occurrence(index)?;
        let mut best: Option<((usize, usize, usize), usize)> = None;
        for &def_index in definitions {
            let Some(definition) = self.occurrence(def_index) else {
                continue;
            };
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
            return Some(def_index);
        }
        let mut candidates: Vec<usize> = definitions
            .iter()
            .copied()
            .filter(|&def_index| {
                self.occurrence(def_index)
                    .map(|definition| definition.uri != occurrence.uri)
                    .unwrap_or(false)
            })
            .collect();
        candidates.sort_by_key(|&def_index| {
            self.occurrence(def_index)
                .map(|definition| {
                    (
                        definition.scope.len(),
                        definition.uri.clone(),
                        definition.start,
                    )
                })
                .unwrap_or((usize::MAX, String::new(), usize::MAX))
        });
        candidates.first().copied()
    }

    fn resolved_target(&self, occurrence_index: usize) -> Option<usize> {
        if self
            .occurrence(occurrence_index)
            .map(|occurrence| occurrence.is_definition)
            .unwrap_or(false)
        {
            Some(occurrence_index)
        } else {
            self.resolved.get(occurrence_index).copied().flatten()
        }
    }

    fn occurrence_index_at(&self, uri: &str, offset: usize) -> Option<usize> {
        let document = self.documents.get(uri)?;
        document.indices.iter().copied().find(|&index| {
            self.occurrence(index)
                .map(|occurrence| {
                    offset >= occurrence.token_start && offset < occurrence.token_end
                })
                .unwrap_or(false)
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
                let occurrence = self.occurrence(index)?;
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
    /// substring; empty matches everything) as `(name, kind, uri, range)`,
    /// ordered by name then document/range.
    pub fn workspace_symbols(&self, query: &str) -> Vec<(String, String, String, Range)> {
        let needle = query.to_ascii_lowercase();
        let mut symbols = Vec::new();
        for (name, indices) in &self.by_name {
            if !needle.is_empty() && !name.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            for &index in indices {
                let Some(occurrence) = self.occurrence(index) else {
                    continue;
                };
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
        symbols.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| range_key(&left.2, &left.3).cmp(&range_key(&right.2, &right.3)))
        });
        symbols
    }

    /// Active occurrence slots sharing `occurrence_index`'s symbol identity,
    /// document-local first and ordered by document/range.
    fn symbol_slots(&self, occurrence_index: usize) -> Vec<usize> {
        let Some(occurrence) = self.occurrence(occurrence_index) else {
            return Vec::new();
        };
        let root = self.symbol_roots.get(occurrence_index).copied();
        let Some(slots) = self.by_name.get(&occurrence.name) else {
            return Vec::new();
        };
        let mut local = Vec::new();
        let mut others = Vec::new();
        for &index in slots {
            if self.symbol_roots.get(index).copied() != root {
                continue;
            }
            let Some(candidate) = self.occurrence(index) else {
                continue;
            };
            if candidate.uri == occurrence.uri {
                local.push(index);
            } else {
                others.push(index);
            }
        }
        let order = |left: &usize, right: &usize| {
            let key = |index: usize| {
                self.occurrence(index)
                    .map(|candidate| range_key(&candidate.uri, &candidate.range))
            };
            key(*left).cmp(&key(*right))
        };
        local.sort_by(order);
        others.sort_by(order);
        local.extend(others);
        local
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
        let Some(definition) = self.occurrence(target) else {
            return Vec::new();
        };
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
        let mut locations = Vec::new();
        for index in self.symbol_slots(occurrence_index) {
            let Some(occurrence) = self.occurrence(index) else {
                continue;
            };
            if !include_declaration && occurrence.is_definition {
                continue;
            }
            locations.push(Location {
                uri: occurrence.uri.clone(),
                range: occurrence.range,
            });
        }
        locations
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
        let mut edits = Vec::new();
        for index in self.symbol_slots(occurrence_index) {
            let Some(occurrence) = self.occurrence(index) else {
                continue;
            };
            edits.push((
                occurrence.uri.clone(),
                TextEdit {
                    range: occurrence.range,
                    new_text: new_name.to_string(),
                },
            ));
        }
        edits
    }

    /// Symbol identity (canonical root occurrence index) for the occurrence at
    /// `(uri, offset)`.
    pub fn symbol_root_at(&self, uri: &str, offset: usize) -> Option<usize> {
        let index = self.occurrence_index_at(uri, offset)?;
        self.symbol_roots.get(index).copied()
    }

    /// Nearest lexically enclosing definition occurrence for an occurrence,
    /// using the scope stack and matched delimiter ranges.
    fn enclosing_definition_index(&self, index: usize) -> Option<usize> {
        let occurrence = self.occurrence(index)?;
        let document = self.documents.get(&occurrence.uri)?;
        for depth in (1..=occurrence.scope.len()).rev() {
            let enclosing_scope = &occurrence.scope[..depth - 1];
            let Some(&(scope_open, _)) = occurrence.scope_ranges.get(depth - 1) else {
                continue;
            };
            let mut best: Option<(usize, usize)> = None;
            for &slot in &document.indices {
                let Some(candidate) = self.occurrence(slot) else {
                    continue;
                };
                if !candidate.is_definition
                    || candidate.scope != enclosing_scope
                    || candidate.end > scope_open
                    || candidate.start >= occurrence.start
                {
                    continue;
                }
                if best.map(|(best_start, _)| candidate.start > best_start).unwrap_or(true) {
                    best = Some((candidate.start, slot));
                }
            }
            if let Some((_, slot)) = best {
                return Some(slot);
            }
        }
        None
    }

    /// Call-hierarchy item for the symbol at `(uri, offset)` (the nearest
    /// enclosing definition for references), or `None` when no symbol is hit.
    pub fn prepare_call_hierarchy(&self, uri: &str, offset: usize) -> Option<CallHierarchySymbol> {
        let index = self.occurrence_index_at(uri, offset)?;
        let target = self.resolved_target(index).unwrap_or(index);
        let occurrence = self.occurrence(target)?;
        Some(CallHierarchySymbol {
            name: occurrence.name.clone(),
            kind: occurrence.kind.clone(),
            uri: occurrence.uri.clone(),
            range: occurrence.range,
            selection_range: occurrence.range,
            offset: occurrence.start,
        })
    }

    /// Incoming call sites: other occurrences bound to the same symbol,
    /// labelled with the nearest enclosing definition when one exists.
    pub fn call_hierarchy_incoming(&self, uri: &str, offset: usize) -> Vec<CallHierarchyEdge> {
        let Some(index) = self.occurrence_index_at(uri, offset) else {
            return Vec::new();
        };
        let target = self.resolved_target(index).unwrap_or(index);
        let Some(current) = self.occurrence(target) else {
            return Vec::new();
        };
        let mut edges = Vec::new();
        for slot in self.symbol_slots(index) {
            if slot == target {
                continue;
            }
            let Some(candidate) = self.occurrence(slot) else {
                continue;
            };
            if candidate.uri == current.uri
                && candidate.range.start == current.range.start
                && candidate.range.end == current.range.end
            {
                continue;
            }
            let caller_index = self.enclosing_definition_index(slot);
            let (name, kind, caller_uri, range, caller_offset) = match caller_index
                .and_then(|caller| self.occurrence(caller))
            {
                Some(caller) => (
                    caller.name.clone(),
                    caller.kind.clone(),
                    caller.uri.clone(),
                    caller.range,
                    caller.start,
                ),
                None => (
                    candidate.name.clone(),
                    candidate.kind.clone(),
                    candidate.uri.clone(),
                    candidate.range,
                    candidate.start,
                ),
            };
            edges.push(CallHierarchyEdge {
                symbol: CallHierarchySymbol {
                    name,
                    kind,
                    uri: caller_uri,
                    range,
                    selection_range: range,
                    offset: caller_offset,
                },
                from_range: candidate.range,
            });
        }
        edges
    }

    /// Outgoing calls: symbols referenced inside the definition's lexical
    /// body scope, paired with the reference range that invokes them.
    pub fn call_hierarchy_outgoing(&self, uri: &str, offset: usize) -> Vec<CallHierarchyEdge> {
        let Some(index) = self.occurrence_index_at(uri, offset) else {
            return Vec::new();
        };
        let root = self.symbol_roots.get(index).copied();
        let Some(definition) = self.occurrence(index) else {
            return Vec::new();
        };
        let Some(document) = self.documents.get(uri) else {
            return Vec::new();
        };
        let mut body: Option<(usize, usize)> = None;
        if !definition.scope.is_empty() || definition.is_definition {
            for &slot in &document.indices {
                let Some(candidate) = self.occurrence(slot) else {
                    continue;
                };
                if candidate.scope.len() <= definition.scope.len()
                    || !candidate.scope.starts_with(&definition.scope)
                    || candidate.start <= definition.end
                {
                    continue;
                }
                let Some(&(open, close)) = candidate.scope_ranges.get(definition.scope.len()) else {
                    continue;
                };
                if open < definition.end || candidate.start < open || candidate.start >= close {
                    continue;
                }
                if body.map(|(best_open, _)| open < best_open).unwrap_or(true) {
                    body = Some((open, close));
                }
            }
        }
        let (body_start, body_end) = body.unwrap_or((definition.start, definition.end));
        let mut seen = BTreeSet::new();
        let mut edges = Vec::new();
        for &slot in &document.indices {
            let Some(candidate) = self.occurrence(slot) else {
                continue;
            };
            if candidate.is_definition
                || candidate.start < body_start
                || candidate.start >= body_end
            {
                continue;
            }
            let Some(target) = self.resolved_target(slot) else {
                continue;
            };
            if self.symbol_roots.get(target).copied() == root {
                continue;
            }
            let Some(callee) = self.occurrence(target) else {
                continue;
            };
            let key = (
                callee.uri.clone(),
                callee.range.start.line,
                callee.range.start.character,
                callee.range.end.line,
                callee.range.end.character,
            );
            if !seen.insert(key) {
                continue;
            }
            edges.push(CallHierarchyEdge {
                symbol: CallHierarchySymbol {
                    name: callee.name.clone(),
                    kind: callee.kind.clone(),
                    uri: callee.uri.clone(),
                    range: callee.range,
                    selection_range: callee.range,
                    offset: callee.start,
                },
                from_range: candidate.range,
            });
        }
        edges
    }

    /// Content-derived ordering key for a symbol root: the smallest
    /// document/range of any occurrence bound to it. Symbol groups are
    /// content-determined, so this key never depends on which member the
    /// union-find happens to root or on internal slot allocation.
    fn root_key(&self, root: usize) -> Option<(String, Position, Position)> {
        let name = &self.occurrence(root)?.name;
        let mut key: Option<(String, Position, Position)> = None;
        for &slot in self.by_name.get(name)? {
            if self.symbol_roots.get(slot).copied() != Some(root) {
                continue;
            }
            let Some(occurrence) = self.occurrence(slot) else {
                continue;
            };
            let candidate = range_key(&occurrence.uri, &occurrence.range);
            if key
                .as_ref()
                .map(|current| candidate < *current)
                .unwrap_or(true)
            {
                key = Some(candidate);
            }
        }
        key
    }

    /// Distinct symbol roots carrying `name`, ordered by [`Self::root_key`] so
    /// symbol identity disambiguation does not depend on slot allocation.
    fn same_name_roots(&self, name: &str) -> Vec<usize> {
        let Some(slots) = self.by_name.get(name) else {
            return Vec::new();
        };
        let mut roots: Vec<usize> = slots
            .iter()
            .filter_map(|&slot| self.symbol_roots.get(slot).copied())
            .collect();
        roots.sort_unstable();
        roots.dedup();
        roots.sort_by_cached_key(|&root| self.root_key(root));
        roots
    }

    /// Stable SCIP-style symbol identifier for a symbol root: the name-based
    /// id for the first root of that name (document/range order), else the
    /// name-based id suffixed with the root's 1-based rank.
    pub fn symbol_id_for_root(&self, root: usize) -> String {
        let Some(occurrence) = self.occurrence(root) else {
            return String::new();
        };
        let roots = self.same_name_roots(&occurrence.name);
        let base = symbol_id(&occurrence.name);
        match roots.iter().position(|&candidate| candidate == root) {
            Some(0) | None => base,
            Some(position) => format!("{base}#{}", position + 1),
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
                let Some(occurrence) = self.occurrence(index) else {
                    continue;
                };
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
                "version": crate::VERSION,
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
                let Some(occurrence) = self.occurrence(index) else {
                    continue;
                };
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

        // Emit symbol blocks in content order (root_key) so LSIF output does
        // not depend on internal occurrence slot allocation.
        let mut symbol_roots: Vec<usize> = range_ids_by_root.keys().copied().collect();
        symbol_roots.sort_by_cached_key(|&root| self.root_key(root));

        let mut symbol_count = 0usize;
        for root in symbol_roots {
            let range_ids = &range_ids_by_root[&root];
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
                .get(&root)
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
                .get(&root)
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
                "version": crate::VERSION,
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
fn document_cst(
    lexicon: &Lexicon,
    language_id: &str,
    stream: &crate::tokenize::TokenStream,
    text: &str,
) -> Option<crate::cst::Cst> {
    let language = lexicon.language(language_id)?;
    let entry = stream.entry.clone();
    let (shape, complete) = if language.classification.delegate.is_some() {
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
    Some(crate::cst::build(
        stream,
        text,
        shape.as_ref(),
        complete,
        Some(&language.classification),
    ))
}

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
