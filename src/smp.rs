//! Semalume Model Protocol (SMP): the native, model-first surface for
//! CLI/wasm/agents (LSP is a lossy projection of the same model queries).
//!
//! Transport: newline-delimited JSON-RPC 2.0 on stdio. Beyond-LSP methods:
//! `smp/batch` transactions, `smp/subscribe` push streams, `smp/diff`,
//! `smp/model` graph queries, `smp/invalidate`, `smp/cancel`, and structured
//! incremental document state (`smp/open`/`smp/change`/`smp/close`).

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

use crate::artifact::AppearanceProfile;
use crate::cst::text_hash;
use crate::format::{apply_edits, format_document, format_on_type, format_range, FormattingModel};
use crate::incremental::{diff_span, IncrementalEngine, TextChange};
use crate::position::{LineIndex, PositionEncoding};
use crate::present::StyleContext;
use crate::semtokens;
use crate::vocabulary::Vocabulary;
use crate::ThemeArtifact;

const PROTOCOL_VERSION: &str = "1.0.0";

#[derive(Debug, Clone)]
struct HistoryEntry {
    version: i64,
    text: String,
}

#[derive(Debug, Clone)]
struct Subscription {
    id: String,
    events: Vec<String>,
}

pub struct SmpServer {
    engine: IncrementalEngine,
    language: String,
    vocabulary: Option<Vocabulary>,
    theme: Option<ThemeArtifact>,
    profile: Option<AppearanceProfile>,
    format_model: Option<FormattingModel>,
    subscriptions: Vec<Subscription>,
    history: HashMap<String, Vec<HistoryEntry>>,
    cancelled: HashSet<String>,
    seq: u64,
    next_subscription: u64,
    pending_events: Vec<Value>,
}

fn params_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn params_u64(params: &Value, key: &str) -> Option<u64> {
    params.get(key).and_then(Value::as_u64)
}

impl SmpServer {
    pub fn new(
        engine: IncrementalEngine,
        language: &str,
        vocabulary: Option<Vocabulary>,
        theme: Option<ThemeArtifact>,
        profile: Option<AppearanceProfile>,
        format_model: Option<FormattingModel>,
    ) -> Self {
        Self {
            engine,
            language: language.to_string(),
            vocabulary,
            theme,
            profile,
            format_model,
            subscriptions: Vec::new(),
            history: HashMap::new(),
            cancelled: HashSet::new(),
            seq: 0,
            next_subscription: 1,
            pending_events: Vec::new(),
        }
    }

    fn encoding(params: &Value) -> Result<PositionEncoding, (i32, String)> {
        let name = params_str(params, "encoding").unwrap_or("utf-16");
        PositionEncoding::parse(name)
            .ok_or_else(|| (-32602, format!("unsupported encoding: {name}")))
    }

    fn document(&self, params: &Value) -> Result<crate::DocumentSnapshot, (i32, String)> {
        let uri = params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
        self.engine
            .document(uri)
            .cloned()
            .ok_or_else(|| (-32001, format!("unknown document: {uri}")))
    }

    /// Builds a workspace semantic index over every currently open document.
    fn workspace_index(&self) -> Result<crate::SemanticIndex<'_>, (i32, String)> {
        let mut docs = std::collections::BTreeMap::new();
        for uri in self.engine.document_uris() {
            if let Some(document) = self.engine.document(&uri) {
                docs.insert(uri, (document.language.clone(), document.text.clone()));
            }
        }
        let mut index = crate::SemanticIndex::new(self.engine.lexicon());
        index
            .rebuild(&docs)
            .map_err(|error| (-32000, error.to_string()))?;
        Ok(index)
    }

    fn record_history(&mut self, uri: &str, version: i64, text: &str) {
        let entry = HistoryEntry {
            version,
            text: text.to_string(),
        };
        let history = self.history.entry(uri.to_string()).or_default();
        history.push(entry);
        if history.len() > 16 {
            history.remove(0);
        }
    }

    fn record_events(&mut self, params: &Value) {
        if self.subscriptions.is_empty() {
            return;
        }
        let uri = params_str(params, "uri").unwrap_or("");
        let wanted: Vec<String> = self
            .subscriptions
            .iter()
            .filter(|subscription| {
                subscription
                    .events
                    .iter()
                    .any(|event| event == "change" || event == "document")
            })
            .map(|subscription| subscription.id.clone())
            .collect();
        if wanted.is_empty() {
            return;
        }
        let Some(document) = self.engine.document(uri) else {
            return;
        };
        let version = document.version;
        let text_hash = document.text_hash.clone();
        let revision = document.revision;
        let tokens = document.stream.tokens.len();
        let mode = document.last_update.clone();
        let diagnostics = self.engine.diagnostics(uri).len();
        self.seq += 1;
        let data = json!({
            "uri": uri,
            "version": version,
            "textHash": text_hash,
            "revision": revision,
            "tokens": tokens,
            "diagnostics": diagnostics,
            "mode": mode,
        });
        for subscription in wanted {
            self.pending_events.push(json!({
                "jsonrpc": "2.0",
                "method": "smp/event",
                "params": {
                    "subscription": subscription,
                    "event": "change",
                    "seq": self.seq,
                    "data": data,
                }
            }));
        }
    }

    fn token_value(token: &crate::Token, text: &str) -> Value {
        json!({
            "offset": token.offset,
            "length": token.length,
            "text": text.get(token.offset..token.offset + token.length),
            "role": token.role,
            "modifiers": token.modifiers,
            "language": token.language,
        })
    }

    fn diagnostics_for(&mut self, uri: &str) -> Vec<Value> {
        self.engine
            .diagnostics(uri)
            .iter()
            .map(|diagnostic| diagnostic.to_value())
            .collect()
    }

    fn handle_request(&mut self, method: &str, params: &Value) -> Result<Value, (i32, String)> {
        match method {
            "smp/initialize" => Ok(json!({
                "protocol": "smp",
                "protocolVersion": PROTOCOL_VERSION,
                "transport": "stdio-ndjson",
                "language": self.language,
                "entry": self.engine.entry(),
                "capabilities": {
                    "documents": ["open", "change", "close"],
                    "incremental": true,
                    "cst": true,
                    "tokens": true,
                    "semanticTokens": ["full", "range", "delta"],
                    "diagnostics": true,
                    "semanticLint": self.engine.lexicon().semantic_lint(&self.language).is_some(),
                    "semanticOverlay": self.engine.lexicon().semantic_overlay(&self.language).is_some(),
                    "hover": true,
                    "symbols": true,
                    "semanticIndex": true,
                    "streaming": {
                        "chunks": true,
                        "replace": true,
                        "cancel": true,
                        "checkpoints": true,
                    },
                    "workspaceSymbols": true,
                    "definition": true,
                    "references": true,
                    "rename": true,
                    "formatting": ["full", "range", "on-type"],
                    "presentation": {
                        "media": ["neutral", "html", "css", "ansi", "latex", "pdf", "docx", "editor"],
                        "theme": self.theme.as_ref().map(|theme| theme.id.clone()),
                        "profile": self.profile.as_ref().and_then(|profile| profile.id.clone()),
                    },
                    "batch": true,
                    "transactions": true,
                    "subscribe": true,
                    "diff": true,
                    "modelGraph": true,
                    "invalidation": true,
                    "positionEncodings": ["utf-8", "utf-16", "utf-32"],
                },
                "limits": {
                    "maxEmbeddedDepth": 4,
                    "historyVersions": 16,
                },
            })),
            "smp/model" => {
                let artifact =
                    self.engine
                        .lexicon()
                        .classification(&self.language)
                        .map(|classification| {
                            json!({
                                "language": classification.language,
                                "vocabularyVersion": classification.vocabulary_version,
                                "grammar": {
                                    "file": classification.grammar.file,
                                    "entry": classification.grammar.entry,
                                    "checksum": classification.grammar.checksum,
                                    "sourceHash": classification.grammar.source_hash,
                                },
                                "bindings": classification.bindings.len(),
                                "embedded": classification.embedded.len(),
                                "defaults": classification.defaults,
                            })
                        });
                let semantic_lint =
                    self.engine
                        .lexicon()
                        .semantic_lint(&self.language)
                        .map(|lint| {
                            json!({
                                "language": lint.language,
                                "rules": lint.rules.len(),
                                "checksum": lint.checksum,
                            })
                        });
                Ok(json!({
                    "kind": "semalume.model-graph",
                    "schema_version": "1.0.0",
                    "language": self.language,
                    "artifact": artifact,
                    "semanticLint": semantic_lint,
                    "theme": self.theme.as_ref().map(|theme| json!({
                        "id": theme.id, "version": theme.version, "checksum": theme.checksum
                    })),
                    "profile": self.profile.as_ref().map(|profile| json!({
                        "id": profile.id, "checksum": profile.checksum
                    })),
                    "vocabularyVersion": self.vocabulary.as_ref().map(|vocabulary| vocabulary.version.clone()),
                    "formattingModel": self.format_model.as_ref().map(|model| model.language.clone()),
                    "revision": self.engine.revision(),
                    "documents": self.engine.memo_json(),
                    "dependencies": [
                        {"query": "tokens", "dependsOn": ["grammar.checksum", "classification.checksum", "entry", "textHash"]},
                        {"query": "cst", "dependsOn": ["tokens", "grammar.sourceHash"]},
                        {"query": "semanticTokens", "dependsOn": ["tokens", "vocabulary.version", "encoding"]},
                        {"query": "presentation", "dependsOn": ["tokens", "theme.checksum", "profile.checksum", "vocabulary.version"]},
                        {"query": "formatEdits", "dependsOn": ["tokens", "formattingModel", "options"]},
                    ],
                }))
            }
            "smp/queries" => Ok(self.engine.memo_json()),
            "smp/invalidate" => {
                self.engine.invalidate_artifacts();
                Ok(json!({"revision": self.engine.revision(), "invalidated": true}))
            }
            "smp/open" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let text = params_str(params, "text").unwrap_or("");
                let version = params_u64(params, "version")
                    .map(|value| value as i64)
                    .unwrap_or(1);
                let snapshot = self
                    .engine
                    .open(uri, version, text)
                    .map_err(|error| (-32000, error.to_string()))?;
                self.record_history(uri, version, text);
                self.record_events(params);
                let diagnostics = self.diagnostics_for(uri);
                Ok(json!({
                    "uri": uri,
                    "version": snapshot.version,
                    "textHash": snapshot.text_hash,
                    "revision": snapshot.revision,
                    "mode": snapshot.last_update,
                    "tokens": snapshot.stream.tokens.len(),
                    "diagnostics": diagnostics,
                }))
            }
            "smp/change" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let version = params_u64(params, "version")
                    .map(|value| value as i64)
                    .unwrap_or(2);
                let previous = self.document(params)?;
                // Document versions are strictly increasing; reject stale
                // updates instead of rolling the document state backwards.
                if version <= previous.version {
                    return Err((
                        -32002,
                        format!(
                            "stale version: {version} is not newer than current version {}",
                            previous.version
                        ),
                    ));
                }
                let encoding = Self::encoding(params)?;
                let before_semantic =
                    semtokens::encode_full(&previous.stream.tokens, &previous.text, encoding);
                let change_values = params
                    .get("changes")
                    .and_then(Value::as_array)
                    .ok_or_else(|| (-32602, "missing changes".to_string()))?;
                let changes: Vec<TextChange> = change_values
                    .iter()
                    .map(|value| serde_json::from_value(value.clone()))
                    .collect::<Result<_, _>>()
                    .map_err(|error| (-32602, error.to_string()))?;
                let snapshot = self
                    .engine
                    .change(uri, version, &changes)
                    .map_err(|error| (-32000, error.to_string()))?;
                self.record_history(uri, version, &snapshot.text);
                let after_semantic =
                    semtokens::encode_full(&snapshot.stream.tokens, &snapshot.text, encoding);
                let edits = semtokens::delta(&before_semantic, &after_semantic);
                self.record_events(params);
                let diagnostics = self.diagnostics_for(uri);
                Ok(json!({
                    "uri": uri,
                    "version": snapshot.version,
                    "textHash": snapshot.text_hash,
                    "revision": snapshot.revision,
                    "mode": snapshot.last_update,
                    "tokens": snapshot.stream.tokens.len(),
                    "diagnostics": diagnostics,
                    "semanticTokens": {
                        "encoding": encoding.name(),
                        "resultId": semtokens::result_id(&snapshot.text_hash, encoding),
                        "edits": edits,
                    },
                }))
            }
            "smp/close" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let closed = self.engine.close(uri);
                self.history.remove(uri);
                Ok(json!({"uri": uri, "closed": closed}))
            }
            "smp/tokens" => {
                let document = self.document(params)?;
                let encoding = Self::encoding(params)?;
                let diagnostics = self.diagnostics_for(&document.uri);
                let mut result = json!({
                    "uri": document.uri,
                    "textHash": document.text_hash,
                    "tokens": document.stream.tokens.iter()
                        .map(|token| Self::token_value(token, &document.text))
                        .collect::<Vec<_>>(),
                    "diagnostics": diagnostics,
                });
                if let Some(range) = params.get("range") {
                    let start = range.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let end = range
                        .get("end")
                        .and_then(Value::as_u64)
                        .unwrap_or(document.text.len() as u64)
                        as usize;
                    let data = self
                        .engine
                        .semantic_tokens_range(&document.uri, encoding, start, end)
                        .map_err(|error| (-32000, error.to_string()))?;
                    let filtered: Vec<Value> = document
                        .stream
                        .tokens
                        .iter()
                        .filter(|token| token.offset + token.length > start && token.offset < end)
                        .map(|token| Self::token_value(token, &document.text))
                        .collect();
                    result["tokens"] = json!(filtered);
                    result["semantic"] = json!({
                        "encoding": encoding.name(),
                        "data": data,
                        "resultId": semtokens::result_id(&document.text_hash, encoding),
                    });
                } else {
                    let data = self
                        .engine
                        .semantic_tokens_full(&document.uri, encoding)
                        .map_err(|error| (-32000, error.to_string()))?;
                    result["semantic"] = json!({
                        "encoding": encoding.name(),
                        "data": data,
                        "resultId": semtokens::result_id(&document.text_hash, encoding),
                    });
                }
                Ok(result)
            }
            "smp/semanticTokens" => {
                let document = self.document(params)?;
                let encoding = Self::encoding(params)?;
                let mode = params_str(params, "mode").unwrap_or("full");
                match mode {
                    "range" => {
                        let start = params
                            .pointer("/range/start")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as usize;
                        let end = params
                            .pointer("/range/end")
                            .and_then(Value::as_u64)
                            .unwrap_or(document.text.len() as u64)
                            as usize;
                        let data = self
                            .engine
                            .semantic_tokens_range(&document.uri, encoding, start, end)
                            .map_err(|error| (-32000, error.to_string()))?;
                        Ok(json!({"mode": "range", "encoding": encoding.name(), "data": data}))
                    }
                    "delta" => {
                        let previous: Vec<u32> = params
                            .get("previous")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(Value::as_u64)
                                    .map(|value| value as u32)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let edits = self
                            .engine
                            .semantic_tokens_delta(&document.uri, encoding, &previous)
                            .map_err(|error| (-32000, error.to_string()))?;
                        Ok(json!({
                            "mode": "delta",
                            "encoding": encoding.name(),
                            "resultId": semtokens::result_id(&document.text_hash, encoding),
                            "edits": edits,
                        }))
                    }
                    _ => {
                        let data = self
                            .engine
                            .semantic_tokens_full(&document.uri, encoding)
                            .map_err(|error| (-32000, error.to_string()))?;
                        Ok(json!({
                            "mode": "full",
                            "encoding": encoding.name(),
                            "resultId": semtokens::result_id(&document.text_hash, encoding),
                            "data": data,
                        }))
                    }
                }
            }
            "smp/stream" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let chunks: Vec<String> =
                    if let Some(values) = params.get("chunks").and_then(Value::as_array) {
                        values
                            .iter()
                            .map(|value| {
                                value.as_str().map(str::to_string).ok_or_else(|| {
                                    (-32602, "`chunks` entries must be strings".to_string())
                                })
                            })
                            .collect::<Result<_, _>>()?
                    } else if let Some(text) = params_str(params, "text") {
                        vec![text.to_string()]
                    } else {
                        return Err((-32602, "missing chunks".to_string()));
                    };
                let encoding = Self::encoding(params)?;
                let entry = self.engine.entry().map(str::to_string);
                let placeholder = IncrementalEngine::new(
                    crate::Lexicon::new(),
                    &self.language,
                    entry.as_deref(),
                );
                let engine = std::mem::replace(&mut self.engine, placeholder);
                let mut session = crate::StreamingTokenizer::from_engine(engine, uri);
                let outcome = (|| -> Result<(Vec<Value>, crate::streaming::StreamerCheckpoint), (i32, String)> {
                    let mut updates = Vec::new();
                    for chunk in &chunks {
                        updates.push(
                            session
                                .append(chunk)
                                .map_err(|error| (-32000, error.to_string()))?
                                .to_value(),
                        );
                    }
                    Ok((updates, session.checkpoint()))
                })();
                let state = session.state_value();
                self.engine = session.into_engine();
                let (updates, checkpoint) = outcome?;
                if let Some(document) = self.engine.document(uri) {
                    let version = document.version;
                    let text = document.text.clone();
                    self.record_history(uri, version, &text);
                }
                self.record_events(params);
                let document = self.document(params)?;
                let diagnostics = self.diagnostics_for(uri);
                let data = self
                    .engine
                    .semantic_tokens_full(uri, encoding)
                    .map_err(|error| (-32000, error.to_string()))?;
                Ok(json!({
                    "kind": "semalume.stream-result",
                    "schema_version": "1.0.0",
                    "uri": uri,
                    "language": self.language,
                    "version": document.version,
                    "mode": document.last_update,
                    "updates": updates,
                    "state": state,
                    "checkpoint": checkpoint,
                    "tokens": document.stream.tokens.len(),
                    "diagnostics": diagnostics,
                    "semanticTokens": {
                        "encoding": encoding.name(),
                        "resultId": semtokens::result_id(&document.text_hash, encoding),
                        "data": data,
                    },
                }))
            }
            "smp/cst" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let document = self.document(params)?;
                let cst = self
                    .engine
                    .ensure_cst(uri)
                    .map_err(|error| (-32000, error.to_string()))?;
                let query = params_str(params, "query").unwrap_or("info");
                match query {
                    "nodeAt" => {
                        let offset = params_u64(params, "offset").unwrap_or(0) as usize;
                        match cst.node_at(offset) {
                            Some(index) => {
                                let node = &cst.nodes[index];
                                Ok(json!({
                                    "node": node,
                                    "text": document.text.get(node.start..node.end),
                                    "ancestors": [],
                                }))
                            }
                            None => Ok(json!({"node": null})),
                        }
                    }
                    "leaves" => Ok(json!({
                        "textHash": cst.text_hash,
                        "leaves": cst.leaves().iter().map(|index| {
                            let node = &cst.nodes[*index];
                            json!({
                                "id": node.id, "kind": node.kind, "start": node.start, "end": node.end,
                                "role": node.role, "modifiers": node.modifiers,
                                "trivia": node.trivia, "recovery": node.recovery,
                                "language": node.language,
                            })
                        }).collect::<Vec<_>>(),
                    })),
                    "nodes" => Ok(json!({
                        "textHash": cst.text_hash,
                        "root": cst.root,
                        "nodes": cst.nodes,
                    })),
                    _ => {
                        let mut kinds: Vec<String> =
                            cst.nodes.iter().map(|node| node.kind.to_string()).collect();
                        kinds.sort();
                        kinds.dedup();
                        Ok(json!({
                            "kind": "semalume.cst-info",
                            "schema_version": "1.0.0",
                            "uri": uri,
                            "textHash": cst.text_hash,
                            "complete": cst.complete,
                            "root": cst.root,
                            "nodeCount": cst.nodes.len(),
                            "leafCount": cst.leaves().len(),
                            "reconstructs": cst.reconstructs(&document.text),
                            "nodeKinds": kinds,
                        }))
                    }
                }
            }
            "smp/diagnostics" => {
                let document = self.document(params)?;
                let diagnostics = self.diagnostics_for(&document.uri);
                Ok(json!({"uri": document.uri, "diagnostics": diagnostics}))
            }
            "smp/hover" => {
                let document = self.document(params)?;
                let offset = params_u64(params, "offset").unwrap_or(0) as usize;
                let hit =
                    document.stream.tokens.iter().find(|token| {
                        offset >= token.offset && offset < token.offset + token.length
                    });
                match hit {
                    Some(token) => {
                        let text = document
                            .text
                            .get(token.offset..token.offset + token.length)
                            .unwrap_or("");
                        Ok(json!({
                            "token": Self::token_value(token, &document.text),
                            "markdown": format!(
                                "**{}** (`{}`){} — {}",
                                text,
                                token.role,
                                if token.modifiers.is_empty() { String::new() } else { format!(" +{}", token.modifiers.join(" +")) },
                                token.language.clone().unwrap_or_else(|| document.language.clone()),
                            ),
                        }))
                    }
                    None => Ok(Value::Null),
                }
            }
            "smp/symbols" => {
                let document = self.document(params)?;
                let symbols: Vec<Value> = document
                    .stream
                    .tokens
                    .iter()
                    .filter(|token| {
                        token.role.starts_with("entity.name")
                            || token.modifiers.iter().any(|modifier| {
                                modifier == "declaration" || modifier == "definition"
                            })
                    })
                    .map(|token| {
                        let text = document
                            .text
                            .get(token.offset..token.offset + token.length)
                            .unwrap_or("");
                        json!({
                            "name": text,
                            "role": token.role,
                            "modifiers": token.modifiers,
                            "offset": token.offset,
                            "length": token.length,
                            "kind": semtokens::token_type_name(&token.role),
                        })
                    })
                    .collect();
                Ok(json!({"uri": document.uri, "symbols": symbols}))
            }
            "smp/workspaceSymbols" => {
                let query = params_str(params, "query").unwrap_or("");
                let index = self.workspace_index()?;
                let symbols: Vec<Value> = index
                    .workspace_symbols(query)
                    .into_iter()
                    .map(|(name, kind, uri, range)| {
                        json!({"name": name, "kind": kind, "uri": uri, "range": range})
                    })
                    .collect();
                Ok(json!({"query": query, "symbols": symbols}))
            }
            "smp/definition" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let offset = params_u64(params, "offset").unwrap_or(0) as usize;
                let index = self.workspace_index()?;
                let locations: Vec<Value> = index
                    .definition(uri, offset)
                    .into_iter()
                    .map(|location| json!({"uri": location.uri, "range": location.range}))
                    .collect();
                Ok(json!({"uri": uri, "offset": offset, "locations": locations}))
            }
            "smp/references" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let offset = params_u64(params, "offset").unwrap_or(0) as usize;
                let include_declaration = params
                    .get("includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let index = self.workspace_index()?;
                let locations: Vec<Value> = index
                    .references(uri, offset, include_declaration)
                    .into_iter()
                    .map(|location| json!({"uri": location.uri, "range": location.range}))
                    .collect();
                Ok(json!({
                    "uri": uri,
                    "offset": offset,
                    "includeDeclaration": include_declaration,
                    "locations": locations,
                }))
            }
            "smp/rename" => {
                let uri =
                    params_str(params, "uri").ok_or_else(|| (-32602, "missing uri".to_string()))?;
                let offset = params_u64(params, "offset").unwrap_or(0) as usize;
                let new_name = params_str(params, "newName")
                    .or_else(|| params_str(params, "new_name"))
                    .unwrap_or("");
                let index = self.workspace_index()?;
                let edits = index.rename_edits(uri, offset, new_name);
                let mut changes: serde_json::Map<String, Value> = serde_json::Map::new();
                for (target_uri, edit) in edits {
                    let entry = changes
                        .entry(target_uri)
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Value::Array(list) = entry {
                        list.push(json!({"range": edit.range, "newText": edit.new_text}));
                    }
                }
                Ok(json!({
                    "uri": uri,
                    "offset": offset,
                    "newName": new_name,
                    "changes": Value::Object(changes),
                }))
            }
            "smp/format" => {
                let document = self.document(params)?;
                let language = self.language.clone();
                let model = self
                    .format_model
                    .clone()
                    .unwrap_or_else(|| FormattingModel::generic(&language));
                let mode = params_str(params, "mode").unwrap_or("full");
                let edits = match mode {
                    "range" => {
                        let start = params_u64(params, "start").unwrap_or(0) as usize;
                        let end = params_u64(params, "end").unwrap_or(document.text.len() as u64)
                            as usize;
                        format_range(&document.stream, &document.text, &model, start, end)
                    }
                    "on-type" => {
                        let offset = params_u64(params, "offset").unwrap_or(0) as usize;
                        let typed = params_str(params, "typed").unwrap_or("");
                        format_on_type(&document.stream, &document.text, &model, offset, typed)
                    }
                    _ => format_document(&document.stream, &document.text, &model),
                }
                .map_err(|error| (-32000, error))?;
                let formatted = apply_edits(&document.text, &edits);
                Ok(json!({
                    "uri": document.uri,
                    "mode": mode,
                    "edits": edits,
                    "formatted": formatted,
                }))
            }
            "smp/diff" => {
                let document = self.document(params)?;
                let encoding = Self::encoding(params)?;
                let from_version = params_u64(params, "fromVersion").map(|value| value as i64);
                let to_version = params_u64(params, "toVersion").map(|value| value as i64);
                let history = self.history.get(&document.uri).cloned().unwrap_or_default();
                let from_text = if let Some(version) = from_version {
                    history
                        .iter()
                        .find(|entry| entry.version == version)
                        .map(|entry| entry.text.clone())
                        .ok_or_else(|| (-32002, format!("unknown version: {version}")))?
                } else if let Some(text) = params_str(params, "fromText") {
                    text.to_string()
                } else {
                    history
                        .first()
                        .map(|entry| entry.text.clone())
                        .unwrap_or_else(|| document.text.clone())
                };
                let to_text = if let Some(version) = to_version {
                    history
                        .iter()
                        .find(|entry| entry.version == version)
                        .map(|entry| entry.text.clone())
                        .ok_or_else(|| (-32002, format!("unknown version: {version}")))?
                } else {
                    document.text.clone()
                };
                let (start, old_end, new_end) = diff_span(&from_text, &to_text);
                let old_stream = self
                    .engine
                    .lexicon()
                    .tokenize(&self.language, self.engine.entry(), &from_text)
                    .map_err(|error| (-32000, error.to_string()))?;
                let new_stream = self
                    .engine
                    .lexicon()
                    .tokenize(&self.language, self.engine.entry(), &to_text)
                    .map_err(|error| (-32000, error.to_string()))?;
                let old_semantic = semtokens::encode_full(&old_stream.tokens, &from_text, encoding);
                let new_semantic = semtokens::encode_full(&new_stream.tokens, &to_text, encoding);
                let semantic_delta = semtokens::delta(&old_semantic, &new_semantic);
                Ok(json!({
                    "uri": document.uri,
                    "encoding": encoding.name(),
                    "fromHash": text_hash(&from_text),
                    "toHash": text_hash(&to_text),
                    "span": {"start": start, "oldEnd": old_end, "newEnd": new_end},
                    "textChanged": from_text != to_text,
                    "tokenStreamChanged": old_stream.canonical_json() != new_stream.canonical_json(),
                    "semanticTokenEdits": semantic_delta,
                }))
            }
            "smp/subscribe" => {
                let events: Vec<String> = params
                    .get("events")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_else(|| vec!["change".to_string()]);
                let id = format!("sub-{}", self.next_subscription);
                self.next_subscription += 1;
                self.subscriptions.push(Subscription {
                    id: id.clone(),
                    events: events.clone(),
                });
                Ok(json!({"subscription": id, "events": events}))
            }
            "smp/unsubscribe" => {
                let id = params_str(params, "subscription").unwrap_or("");
                let before = self.subscriptions.len();
                self.subscriptions
                    .retain(|subscription| subscription.id != id);
                Ok(json!({"subscription": id, "removed": before != self.subscriptions.len()}))
            }
            "smp/cancel" => {
                if let Some(id) = params.get("id") {
                    let key = id.to_string();
                    self.cancelled.insert(key);
                    Ok(json!({"id": id, "cancelled": true}))
                } else {
                    Ok(json!({"cancelled": false}))
                }
            }
            "smp/batch" => {
                let requests = params
                    .get("requests")
                    .and_then(Value::as_array)
                    .ok_or_else(|| (-32602, "missing requests".to_string()))?;
                let transactional = params
                    .get("transaction")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut snapshots: HashMap<String, Option<crate::DocumentSnapshot>> =
                    HashMap::new();
                if transactional {
                    for request in requests {
                        if let Some(uri) = request.pointer("/params/uri").and_then(Value::as_str) {
                            snapshots
                                .entry(uri.to_string())
                                .or_insert_with(|| self.engine.document(uri).cloned());
                        }
                    }
                }
                let mut results = Vec::new();
                let mut failed = false;
                for request in requests {
                    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
                    let request_params = request.get("params").cloned().unwrap_or(Value::Null);
                    match self.handle_request(method, &request_params) {
                        Ok(result) => results.push(json!({
                            "id": request.get("id").cloned().unwrap_or(Value::Null),
                            "ok": true,
                            "result": result,
                        })),
                        Err((code, message)) => {
                            failed = true;
                            results.push(json!({
                                "id": request.get("id").cloned().unwrap_or(Value::Null),
                                "ok": false,
                                "error": {"code": code, "message": message},
                            }));
                            if transactional {
                                break;
                            }
                        }
                    }
                }
                if transactional && failed {
                    for (uri, snapshot) in snapshots {
                        match snapshot {
                            Some(snapshot) => self.engine.restore_document(snapshot),
                            None => {
                                self.engine.drop_document(&uri);
                            }
                        }
                    }
                    return Ok(json!({
                        "transaction": true,
                        "committed": false,
                        "results": results,
                    }));
                }
                Ok(json!({
                    "transaction": transactional,
                    "committed": !failed,
                    "results": results,
                }))
            }
            "smp/shutdown" => Ok(json!({"shutdown": true})),
            other => Err((-32601, format!("method not found: {other}"))),
        }
    }

    /// Handles one incoming message; returns messages to write back.
    pub fn handle(&mut self, message: &Value) -> Vec<Value> {
        self.pending_events.clear();
        let mut out = Vec::new();
        if !message.is_object() {
            out.push(json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32600, "message": "invalid request: expected a JSON object"}
            }));
            return out;
        }
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        // Notifications have no id and produce no response.
        if method.is_empty() {
            out.push(json!({
                "jsonrpc": "2.0",
                "id": id.unwrap_or(Value::Null),
                "error": {"code": -32600, "message": "invalid request: missing method"}
            }));
            return out;
        }
        if id.is_none() && !method.starts_with("smp/") {
            return out;
        }
        if id.is_none() {
            // Let notifications mutate state (open/change/close) without a reply.
            let _ = self.handle_request(&method, &params);
            out.extend(self.pending_events.drain(..));
            return out;
        }
        let id = id.unwrap();
        match self.handle_request(&method, &params) {
            Ok(result) => {
                let shutdown = method == "smp/shutdown";
                out.push(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                out.extend(self.pending_events.drain(..));
                if shutdown {
                    out.push(json!({"jsonrpc": "2.0", "method": "smp/exit"}));
                }
            }
            Err((code, message)) => {
                out.push(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": code, "message": message}
                }));
            }
        }
        out
    }
}

pub fn serve(
    lexicon: crate::Lexicon,
    language: &str,
    entry: Option<&str>,
    vocabulary: Option<Vocabulary>,
    theme: Option<ThemeArtifact>,
    profile: Option<AppearanceProfile>,
    format_model: Option<FormattingModel>,
) -> io::Result<()> {
    let engine = IncrementalEngine::new(lexicon, language, entry);
    let mut server = SmpServer::new(engine, language, vocabulary, theme, profile, format_model);
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut writer = io::BufWriter::new(stdout.lock());
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let read = reader.read_until(b'\n', &mut raw)?;
        if read == 0 {
            break;
        }
        let message: Value = match std::str::from_utf8(&raw) {
            Err(error) => {
                let response = json!({
                    "jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": format!("parse error: invalid UTF-8: {error}")}
                });
                writeln!(
                    writer,
                    "{}",
                    serde_json::to_string(&response).unwrap_or_default()
                )?;
                writer.flush()?;
                continue;
            }
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str(trimmed) {
                    Ok(value) => value,
                    Err(error) => {
                        let response = json!({
                            "jsonrpc": "2.0", "id": null,
                            "error": {"code": -32700, "message": format!("parse error: {error}")}
                        });
                        writeln!(
                            writer,
                            "{}",
                            serde_json::to_string(&response).unwrap_or_default()
                        )?;
                        writer.flush()?;
                        continue;
                    }
                }
            }
        };
        let responses = server.handle(&message);
        let mut shutdown = false;
        for response in responses {
            if response.get("method").and_then(Value::as_str) == Some("smp/exit") {
                shutdown = true;
                continue;
            }
            writeln!(
                writer,
                "{}",
                serde_json::to_string(&response).unwrap_or_default()
            )?;
        }
        writer.flush()?;
        if shutdown {
            break;
        }
    }
    Ok(())
}

pub fn style_context<'a>(
    theme: &'a ThemeArtifact,
    vocabulary: &'a Vocabulary,
    profile: Option<&'a AppearanceProfile>,
) -> StyleContext<'a> {
    StyleContext {
        theme,
        vocabulary,
        profile,
    }
}

/// Helper: line/character range of a byte span (exported for protocol
/// adapters and tests).
pub fn span_range(
    text: &str,
    start: usize,
    end: usize,
    encoding: PositionEncoding,
) -> (u32, u32, u32, u32) {
    let index = LineIndex::new(text);
    let start_pos = index.position_of(text, start, encoding);
    let end_pos = index.position_of(text, end, encoding);
    (
        start_pos.line,
        start_pos.character,
        end_pos.line,
        end_pos.character,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_server() -> SmpServer {
        SmpServer::new(
            IncrementalEngine::new(crate::Lexicon::new(), "json", None),
            "json",
            None,
            None,
            None,
            None,
        )
    }

    fn fuzz_lcg(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state >> 33
    }

    fn fuzz_params(rng: &mut u64) -> Value {
        let uris = [
            "file:///fuzz-a.json",
            "file:///fuzz-b.json",
            "file:///missing.json",
            "",
        ];
        let uri = uris[(fuzz_lcg(rng) as usize) % uris.len()];
        match fuzz_lcg(rng) % 13 {
            0 => Value::Null,
            1 => json!(42),
            2 => json!("garbage"),
            3 => json!({"uri": uri, "text": "{\"😀\": [1, }", "version": 1}),
            4 => {
                json!({"uri": uri, "version": 2, "changes": [{"start": 0, "end": 1, "text": "x"}, {"start": 99, "end": 0, "text": "y"}]})
            }
            5 => json!({"uri": uri, "offset": 9_999}),
            6 => json!({"uri": uri, "mode": "delta", "previous": [1, "x", null]}),
            7 => json!({"uri": uri, "encoding": "utf-7"}),
            8 => json!({"uri": uri, "query": "a", "fromVersion": 99}),
            9 => {
                json!({"transaction": true, "requests": [{"id": "a", "method": "smp/nonexistent", "params": {}}]})
            }
            10 => {
                json!({"transaction": false, "requests": [{"id": 1, "method": "smp/queries", "params": {}}, {"id": 2, "method": "smp/tokens", "params": {"uri": uri}}]})
            }
            11 => json!({"events": ["change", 7, null], "subscription": "sub-1", "id": 42}),
            _ => json!({"junk": [1, null, "😀", {"nested": true}]}),
        }
    }

    const FUZZ_REQUEST_METHODS: &[&str] = &[
        "smp/initialize",
        "smp/model",
        "smp/queries",
        "smp/invalidate",
        "smp/open",
        "smp/change",
        "smp/close",
        "smp/tokens",
        "smp/semanticTokens",
        "smp/cst",
        "smp/diagnostics",
        "smp/hover",
        "smp/symbols",
        "smp/workspaceSymbols",
        "smp/definition",
        "smp/references",
        "smp/rename",
        "smp/format",
        "smp/diff",
        "smp/subscribe",
        "smp/unsubscribe",
        "smp/cancel",
        "smp/batch",
        "smp/nonexistent",
    ];

    fn fuzz_message(rng: &mut u64, index: u64) -> Value {
        match fuzz_lcg(rng) % 10 {
            0 => Value::Null,
            1 => json!([{"jsonrpc": "2.0", "id": index, "method": "smp/initialize"}]),
            2 => json!("not an object"),
            3 => json!({"jsonrpc": "2.0"}),
            4 => json!({"jsonrpc": "2.0", "id": 9, "method": ""}),
            5 => {
                let method =
                    FUZZ_REQUEST_METHODS[(fuzz_lcg(rng) as usize) % FUZZ_REQUEST_METHODS.len()];
                json!({"jsonrpc": "2.0", "method": method, "params": fuzz_params(rng)})
            }
            _ => {
                let method =
                    FUZZ_REQUEST_METHODS[(fuzz_lcg(rng) as usize) % FUZZ_REQUEST_METHODS.len()];
                json!({"jsonrpc": "2.0", "id": index, "method": method, "params": fuzz_params(rng)})
            }
        }
    }

    fn assert_smp_invariants(message: &Value, responses: &[Value]) {
        if !message.is_object() {
            assert_eq!(responses.len(), 1, "non-object message: {message}");
            assert_eq!(responses[0]["jsonrpc"], json!("2.0"));
            assert_eq!(responses[0]["id"], Value::Null);
            assert_eq!(responses[0]["error"]["code"], json!(-32600));
            return;
        }
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let has_id = message.get("id").is_some();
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
                "response must be either a reply or an event notification: {response}"
            );
            if has_reply_id {
                assert!(
                    response.get("result").is_some() ^ response.get("error").is_some(),
                    "reply must carry exactly one of result/error: {response}"
                );
                if let Some(error) = response.get("error") {
                    let code = error["code"].as_i64().expect("integer error code");
                    assert!(
                        matches!(code, -32600 | -32601 | -32602 | -32000 | -32001 | -32002),
                        "unexpected SMP error code: {response}"
                    );
                }
            }
        }
        let replies: Vec<&Value> = responses
            .iter()
            .filter(|response| response.get("id").is_some())
            .collect();
        if method.is_empty() {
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
        let mut server = empty_server();
        let mut rng = 0xf00d_beef_0bad_c0deu64;
        for index in 0..500u64 {
            let message = fuzz_message(&mut rng, index + 1);
            let responses = server.handle(&message);
            assert_smp_invariants(&message, &responses);
        }
    }

    #[test]
    fn malformed_requests_use_jsonrpc_error_codes() {
        let mut server = empty_server();
        for message in [json!([1, 2]), json!(42), json!(null), json!("text")] {
            let responses = server.handle(&message);
            assert_eq!(responses.len(), 1);
            assert_eq!(responses[0]["id"], Value::Null);
            assert_eq!(responses[0]["error"]["code"], json!(-32600));
        }
        let missing_method = server.handle(&json!({"jsonrpc": "2.0", "id": 7}));
        assert_eq!(missing_method.len(), 1);
        assert_eq!(missing_method[0]["id"], json!(7));
        assert_eq!(missing_method[0]["error"]["code"], json!(-32600));
        let missing_method_without_id = server.handle(&json!({"jsonrpc": "2.0"}));
        assert_eq!(missing_method_without_id.len(), 1);
        assert_eq!(missing_method_without_id[0]["id"], Value::Null);
        assert_eq!(missing_method_without_id[0]["error"]["code"], json!(-32600));
        let call = |server: &mut SmpServer, method: &str, params: Value| -> Value {
            let responses = server.handle(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params
            }));
            responses
                .into_iter()
                .find(|message| message.get("id") == Some(&json!(1)))
                .expect("reply for id 1")
        };
        assert_eq!(
            call(&mut server, "smp/nonexistent", json!({}))["error"]["code"],
            json!(-32601)
        );
        assert_eq!(
            call(&mut server, "smp/open", json!({}))["error"]["code"],
            json!(-32602)
        );
        assert_eq!(
            call(&mut server, "smp/change", json!({}))["error"]["code"],
            json!(-32602)
        );
        assert_eq!(
            call(&mut server, "smp/tokens", json!({}))["error"]["code"],
            json!(-32602)
        );
        assert_eq!(
            call(
                &mut server,
                "smp/tokens",
                json!({"uri": "file:///missing.json"})
            )["error"]["code"],
            json!(-32001)
        );
        assert_eq!(
            call(
                &mut server,
                "smp/semanticTokens",
                json!({"uri": "file:///missing.json", "encoding": "utf-7"})
            )["error"]["code"],
            json!(-32001)
        );
        assert_eq!(
            call(&mut server, "smp/batch", json!({}))["error"]["code"],
            json!(-32602)
        );
        assert_eq!(
            call(&mut server, "smp/cancel", json!({}))["result"]["cancelled"],
            json!(false)
        );
        assert_eq!(
            call(
                &mut server,
                "smp/unsubscribe",
                json!({"subscription": "sub-404"})
            )["result"]["removed"],
            json!(false)
        );
    }

    #[test]
    fn invalid_ranges_and_encodings_report_errors_without_panics() {
        let mut server = empty_server();
        let call = |server: &mut SmpServer, method: &str, params: Value| -> Value {
            let responses = server.handle(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": method,
                "params": params
            }));
            responses
                .into_iter()
                .find(|message| message.get("id") == Some(&json!(2)))
                .expect("reply for id 2")
        };
        // Unknown document: every query rejects with -32001, never panics.
        for (method, params) in [
            (
                "smp/semanticTokens",
                json!({"uri": "file:///missing.json", "mode": "range", "range": {"start": 10, "end": 0}}),
            ),
            (
                "smp/cst",
                json!({"uri": "file:///missing.json", "query": "nodeAt", "offset": 999}),
            ),
            (
                "smp/format",
                json!({"uri": "file:///missing.json", "mode": "range", "start": 10, "end": 0}),
            ),
            (
                "smp/diff",
                json!({"uri": "file:///missing.json", "fromVersion": 999}),
            ),
            ("smp/diagnostics", json!({"uri": "file:///missing.json"})),
            (
                "smp/hover",
                json!({"uri": "file:///missing.json", "offset": 999}),
            ),
            ("smp/symbols", json!({"uri": "file:///missing.json"})),
        ] {
            let response = call(&mut server, method, params);
            assert_eq!(
                response["error"]["code"],
                json!(-32001),
                "{method}: {response}"
            );
        }
        // Index queries against an unknown document return empty results.
        for (method, params) in [
            (
                "smp/references",
                json!({"uri": "file:///missing.json", "offset": 999}),
            ),
            (
                "smp/rename",
                json!({"uri": "file:///missing.json", "offset": 999, "newName": "x"}),
            ),
            (
                "smp/definition",
                json!({"uri": "file:///missing.json", "offset": 999}),
            ),
        ] {
            let response = call(&mut server, method, params);
            assert!(response.get("result").is_some(), "{method}: {response}");
        }
        // The server stays responsive.
        let alive = call(&mut server, "smp/queries", json!({}));
        assert!(alive["result"].is_object());
    }
}
