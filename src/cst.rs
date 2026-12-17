//! Lossless concrete syntax tree (CST) over the canonical token stream and
//! the PARG parse shape: node kinds/fields from the grammar tree, token leaves
//! with semantic roles, lossless trivia, recovery nodes, and stable node ids.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::artifact::ClassificationArtifact;
use crate::tokenize::{bind_role, Token, TokenStream};

#[derive(Debug, Clone, Serialize)]
pub struct CstNode {
    pub id: u64,
    /// `document`, `token`, `trivia`, `recovery`, `unparsed`, `embedded`, or a
    /// grammar capture/node key.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub start: usize,
    pub end: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub recovery: bool,
    pub trivia: bool,
    pub children: Vec<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Cst {
    pub kind: &'static str,
    pub schema_version: &'static str,
    pub text_hash: String,
    pub complete: bool,
    pub root: usize,
    pub nodes: Vec<CstNode>,
}

pub fn text_hash(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("sha256:{hex}")
}

struct LeafRef {
    node: usize,
    start: usize,
    end: usize,
    path: String,
    capture: String,
}

fn slice_of(map: &serde_json::Map<String, Value>) -> Option<(usize, usize)> {
    let value = map.get("value")?.as_str()?;
    let offset = map.get("offset")?.as_u64()? as usize;
    Some((offset, value.len()))
}

fn push_node(nodes: &mut Vec<CstNode>, kind: &str, start: usize, end: usize) -> usize {
    nodes.push(CstNode {
        id: 0,
        kind: kind.to_string(),
        field: None,
        path: None,
        start,
        end,
        role: None,
        modifiers: Vec::new(),
        language: None,
        recovery: false,
        trivia: false,
        children: Vec::new(),
    });
    nodes.len() - 1
}

fn leaf_node(
    nodes: &mut Vec<CstNode>,
    leaves: &mut Vec<LeafRef>,
    kind: &str,
    start: usize,
    end: usize,
    path: &str,
) -> usize {
    let index = push_node(nodes, kind, start, end);
    nodes[index].field = Some(kind.to_string());
    nodes[index].path = Some(path.to_string());
    leaves.push(LeafRef {
        node: index,
        start,
        end,
        path: path.to_string(),
        capture: kind.to_string(),
    });
    index
}

fn build_shape(
    value: &Value,
    path: &mut Vec<String>,
    nodes: &mut Vec<CstNode>,
    leaves: &mut Vec<LeafRef>,
) -> Vec<usize> {
    match value {
        Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                out.extend(build_shape(item, path, nodes, leaves));
            }
            out
        }
        Value::Object(map) => {
            if let Some((start, length)) = slice_of(map) {
                let kind = path.last().cloned().unwrap_or_else(|| "token".to_string());
                let joined = path.join(".");
                let index = leaf_node(nodes, leaves, &kind, start, start + length, &joined);
                return vec![index];
            }
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Vec::new();
            for key in keys {
                path.push(key.clone());
                let child_value = &map[key];
                if let Some(child_map) = child_value.as_object() {
                    if let Some((start, length)) = slice_of(child_map) {
                        let joined = path.join(".");
                        let index = leaf_node(nodes, leaves, key, start, start + length, &joined);
                        out.push(index);
                        path.pop();
                        continue;
                    }
                }
                match child_value {
                    Value::Object(_) | Value::Array(_) => {
                        let children = build_shape(child_value, path, nodes, leaves);
                        if !children.is_empty() {
                            let start = children
                                .iter()
                                .map(|index| nodes[*index].start)
                                .min()
                                .unwrap_or(0);
                            let end = children
                                .iter()
                                .map(|index| nodes[*index].end)
                                .max()
                                .unwrap_or(0);
                            let index = push_node(nodes, key, start, end);
                            nodes[index].field = Some(key.clone());
                            nodes[index].path = Some(path.join("."));
                            nodes[index].children = children;
                            out.push(index);
                        }
                    }
                    _ => {}
                }
                path.pop();
            }
            out
        }
        _ => Vec::new(),
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Builds the CST for a token stream. `shape` is the raw PARG parse shape
/// (from `parse_shape` / `parse_shape_recovering`); when absent (parse
/// failure) the tree is a flat document of token leaves with recovery nodes.
pub fn build(
    stream: &TokenStream,
    input: &str,
    shape: Option<&Value>,
    complete: bool,
    classification: Option<&ClassificationArtifact>,
) -> Cst {
    let mut nodes: Vec<CstNode> = Vec::new();
    let root = push_node(&mut nodes, "document", 0, input.len());
    nodes[root].recovery = !complete;

    let mut leaves: Vec<LeafRef> = Vec::new();
    if let Some(shape) = shape {
        let mut path = Vec::new();
        let children = build_shape(shape, &mut path, &mut nodes, &mut leaves);
        nodes[root].children = children;
    }

    // Index tokens by exact span.
    let mut exact: HashMap<(usize, usize), Vec<usize>> = HashMap::new();
    for (index, token) in stream.tokens.iter().enumerate() {
        exact
            .entry((token.offset, token.offset + token.length))
            .or_default()
            .push(index);
    }
    let mut used = vec![false; stream.tokens.len()];

    // Leaves sorted like resolve_overlaps: (start, end, path, capture) picks
    // the winning binding for an exact span.
    leaves.sort_by(|a, b| {
        (a.start, a.end, a.path.as_str(), a.capture.as_str())
            .cmp(&(b.start, b.end, b.path.as_str(), b.capture.as_str()))
    });
    for leaf in &leaves {
        let Some(candidates) = exact.get(&(leaf.start, leaf.end)) else {
            continue;
        };
        let Some(token_index) = candidates.iter().find(|index| !used[**index]).copied() else {
            continue;
        };
        used[token_index] = true;
        apply_token(&mut nodes[leaf.node], &stream.tokens[token_index], classification, &leaf.path, &leaf.capture);
    }

    // Remaining tokens (gaps, delegated/embedded spans, unmatched) attach to
    // the deepest containing node, or become their own children of root.
    for (token_index, token) in stream.tokens.iter().enumerate() {
        if used[token_index] {
            continue;
        }
        let start = token.offset;
        let end = token.offset + token.length;
        let mut container: Option<usize> = None;
        for (index, node) in nodes.iter().enumerate() {
            if index == root {
                continue;
            }
            if node.start <= start && end <= node.end && node.children.is_empty() {
                // Prefer the tightest non-leaf container (a leaf that cannot
                // match a token exactly is a delegated/embedded region).
                match container {
                    Some(current) => {
                        let span = node.end - node.start;
                        let current_span = nodes[current].end - nodes[current].start;
                        if span < current_span {
                            container = Some(index);
                        }
                    }
                    None => container = Some(index),
                }
            } else if node.start <= start && end <= node.end && !node.children.is_empty() {
                match container {
                    Some(current) => {
                        let span = node.end - node.start;
                        let current_span = nodes[current].end - nodes[current].start;
                        if span < current_span {
                            container = Some(index);
                        }
                    }
                    None => container = Some(index),
                }
            }
        }
        let parent = container.unwrap_or(root);
        let leaf = create_token_node(&mut nodes, token, input);
        if nodes[parent].children.is_empty() && nodes[parent].role.is_some() && nodes[parent].kind != "document" {
            // A delegated leaf (role assigned from the outer binding) holds
            // inner tokens: keep them as children and mark the container.
            nodes[parent].kind = "embedded".to_string();
        }
        nodes[parent].children.push(leaf);
        if nodes[parent].children.len() == 1 && nodes[parent].path.is_some() {
            // Ensure group spans include the token leaf range.
            nodes[parent].start = nodes[parent].start.min(start);
            nodes[parent].end = nodes[parent].end.max(end);
        }
    }

    // Children in source order.
    for index in 0..nodes.len() {
        let mut children = nodes[index].children.clone();
        children.sort_by_key(|child| (nodes[*child].start, nodes[*child].end));
        children.dedup();
        nodes[index].children = children;
    }

    // Stable-content ids: hash of kind/field/path/role/text (position independent).
    let mut used_ids: HashMap<u64, u32> = HashMap::new();
    for node in &mut nodes {
        let text = input.get(node.start..node.end).unwrap_or("");
        let material = format!(
            "{}|{}|{}|{}|{}",
            node.kind,
            node.field.as_deref().unwrap_or(""),
            node.path.as_deref().unwrap_or(""),
            node.role.as_deref().unwrap_or(""),
            text
        );
        let mut id = fnv1a(material.as_bytes());
        let count = used_ids.entry(id).or_insert(0);
        if *count > 0 {
            id = id.wrapping_add(fnv1a(&count.to_le_bytes()));
        }
        *count += 1;
        node.id = id;
    }

    Cst {
        kind: "semalume.cst",
        schema_version: "1.0.0",
        text_hash: text_hash(input),
        complete,
        root,
        nodes,
    }
}

fn apply_token(
    node: &mut CstNode,
    token: &Token,
    classification: Option<&ClassificationArtifact>,
    path: &str,
    capture: &str,
) {
    node.role = Some(token.role.clone());
    node.modifiers = token.modifiers.clone();
    node.language = token.language.clone();
    node.recovery = token.modifiers.iter().any(|value| value == "recovered")
        || matches!(token.role.as_str(), "invalid" | "unparsed");
    let whitespace_role = classification
        .map(|artifact| artifact.defaults.whitespace_role.as_str())
        .unwrap_or("whitespace");
    node.trivia = token.role == whitespace_role;
    if node.role.is_none() {
        if let Some(artifact) = classification {
            let (role, modifiers) = bind_role(artifact, path, capture);
            node.role = Some(role);
            node.modifiers = modifiers;
        }
    }
}

fn create_token_node(nodes: &mut Vec<CstNode>, token: &Token, _input: &str) -> usize {
    let kind = if token.modifiers.iter().any(|value| value == "recovered")
        || token.role == "invalid"
    {
        "recovery"
    } else if token.role == "whitespace" {
        "trivia"
    } else if token.role == "unparsed" {
        "unparsed"
    } else {
        "token"
    };
    let index = push_node(nodes, kind, token.offset, token.offset + token.length);
    nodes[index].role = Some(token.role.clone());
    nodes[index].modifiers = token.modifiers.clone();
    nodes[index].language = token.language.clone();
    nodes[index].trivia = token.role == "whitespace";
    nodes[index].recovery = kind == "recovery";
    index
}

impl Cst {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn node(&self, index: usize) -> Option<&CstNode> {
        self.nodes.get(index)
    }

    pub fn text<'a>(&self, input: &'a str, index: usize) -> &'a str {
        match self.nodes.get(index) {
            Some(node) => input.get(node.start..node.end).unwrap_or(""),
            None => "",
        }
    }

    /// Deepest token/leaf node containing `offset` (start inclusive, end
    /// exclusive; EOF uses the last node ending at EOF).
    pub fn node_at(&self, offset: usize) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (index, node) in self.nodes.iter().enumerate() {
            if node.children.is_empty() && node.start <= offset && offset < node.end {
                match best {
                    Some(current) => {
                        let span = node.end - node.start;
                        let current_span = self.nodes[current].end - self.nodes[current].start;
                        if span < current_span {
                            best = Some(index);
                        }
                    }
                    None => best = Some(index),
                }
            }
        }
        if best.is_none() && offset > 0 {
            for (index, node) in self.nodes.iter().enumerate() {
                if node.children.is_empty() && node.end == offset {
                    best = Some(index);
                    break;
                }
            }
        }
        best
    }

    /// All leaf node indices in source order.
    pub fn leaves(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.children.is_empty())
            .map(|(index, _)| index)
            .collect();
        out.sort_by_key(|index| (self.nodes[*index].start, self.nodes[*index].end));
        out
    }

    /// Lossless check: leaf spans are contiguous and cover the whole input.
    pub fn reconstructs(&self, input: &str) -> bool {
        let mut cursor = 0usize;
        for index in self.leaves() {
            let node = &self.nodes[index];
            if node.start != cursor {
                return false;
            }
            cursor = node.end;
        }
        cursor == input.len()
    }
}
