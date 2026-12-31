//! Lossless concrete syntax tree (CST) over the canonical token stream and
//! the PARG parse shape: node kinds/fields from the grammar tree, token leaves
//! with semantic roles, lossless trivia, recovery nodes, and stable node ids.

use std::collections::HashMap;
use std::sync::Arc;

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
    pub kind: Arc<str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<Arc<str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<Arc<str>>,
    pub start: usize,
    pub end: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<Arc<str>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<Arc<str>>,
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
    #[serde(skip)]
    sorted_ids: Vec<u64>,
}

pub(crate) const HASH_CHECKPOINT_STRIDE: usize = 4096;
pub(crate) type HashCheckpoints = Vec<(usize, Sha256)>;

fn digest_hex(digest: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = digest.as_ref();
    let mut hex = String::with_capacity(7 + bytes.len() * 2);
    hex.push_str("sha256:");
    for &byte in bytes {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    hex
}

pub fn text_hash(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    digest_hex(digest)
}

/// Computes the SHA-256 text hash while retaining hasher states at fixed byte
/// checkpoints so an edited document can reuse the unchanged prefix state.
pub(crate) fn text_hash_with_checkpoints(input: &str) -> (String, HashCheckpoints) {
    let bytes = input.as_bytes();
    let mut hasher = Sha256::new();
    let mut checkpoints = Vec::with_capacity(bytes.len() / HASH_CHECKPOINT_STRIDE + 2);
    checkpoints.push((0usize, hasher.clone()));
    let mut offset = 0usize;
    while offset < bytes.len() {
        let end = (offset + HASH_CHECKPOINT_STRIDE).min(bytes.len());
        hasher.update(&bytes[offset..end]);
        offset = end;
        if offset % HASH_CHECKPOINT_STRIDE == 0 || offset == bytes.len() {
            checkpoints.push((offset, hasher.clone()));
        }
    }
    let digest = hasher.finalize();
    (digest_hex(digest), checkpoints)
}

/// Recomputes the SHA-256 text hash reusing the checkpoint state preceding
/// `reuse_until` (the common prefix length of the edited and new text).
pub(crate) fn text_hash_reusing_checkpoints(
    input: &str,
    checkpoints: &[(usize, Sha256)],
    reuse_until: usize,
) -> (String, HashCheckpoints) {
    let bytes = input.as_bytes();
    let limit = reuse_until.min(bytes.len());
    let chosen = if checkpoints.is_empty() {
        0
    } else {
        checkpoints
            .partition_point(|(offset, _)| *offset <= limit)
            .saturating_sub(1)
    };
    let (mut offset, mut hasher) = match checkpoints.get(chosen) {
        Some((offset, hasher)) => (*offset, hasher.clone()),
        None => (0, Sha256::new()),
    };
    let mut next = Vec::with_capacity(bytes.len() / HASH_CHECKPOINT_STRIDE + 2);
    if !checkpoints.is_empty() {
        for (checkpoint_offset, state) in &checkpoints[..=chosen] {
            next.push((*checkpoint_offset, state.clone()));
        }
    } else {
        next.push((0, hasher.clone()));
    }
    while offset < bytes.len() {
        let end = (((offset / HASH_CHECKPOINT_STRIDE) + 1) * HASH_CHECKPOINT_STRIDE)
            .min(bytes.len());
        hasher.update(&bytes[offset..end]);
        offset = end;
        if offset % HASH_CHECKPOINT_STRIDE == 0 || offset == bytes.len() {
            next.push((offset, hasher.clone()));
        }
    }
    let digest = hasher.finalize();
    (digest_hex(digest), next)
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
        kind: Arc::from(kind),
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
    nodes[index].field = Some(Arc::from(kind));
    nodes[index].path = Some(Arc::from(path));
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
                            nodes[index].field = Some(Arc::from(key.as_str()));
                            nodes[index].path = Some(Arc::from(path.join(".")));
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
        let container = tightest_container(&nodes, root, start, end);
        let parent = container.unwrap_or(root);
        let leaf = create_token_node(&mut nodes, token, input);
        if nodes[parent].children.is_empty() && nodes[parent].role.is_some() && nodes[parent].kind.as_ref() != "document" {
            // A delegated leaf (role assigned from the outer binding) holds
            // inner tokens: keep them as children and mark the container.
            nodes[parent].kind = Arc::from("embedded");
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
        if nodes[index].children.len() < 2 {
            continue;
        }
        let mut children = std::mem::take(&mut nodes[index].children);
        {
            let nodes_ref = &nodes;
            children.sort_by_key(|child| (nodes_ref[*child].start, nodes_ref[*child].end));
        }
        children.dedup();
        nodes[index].children = children;
    }

    // Stable-content ids: hash of kind/field/path/role/text (position independent).
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    let mut used_ids: HashMap<u64, u32> = HashMap::with_capacity(nodes.len());
    for node in &mut nodes {
        let text = input.get(node.start..node.end).unwrap_or("");
        let mut hash = FNV_OFFSET;
        hash = fnv1a_bytes(hash, node.kind.as_bytes());
        hash = fnv1a_bytes(hash, b"|");
        hash = fnv1a_bytes(hash, node.field.as_deref().unwrap_or("").as_bytes());
        hash = fnv1a_bytes(hash, b"|");
        hash = fnv1a_bytes(hash, node.path.as_deref().unwrap_or("").as_bytes());
        hash = fnv1a_bytes(hash, b"|");
        hash = fnv1a_bytes(hash, node.role.as_deref().unwrap_or("").as_bytes());
        hash = fnv1a_bytes(hash, b"|");
        hash = fnv1a_bytes(hash, text.as_bytes());
        let mut id = hash;
        let count = used_ids.entry(id).or_insert(0);
        if *count > 0 {
            id = id.wrapping_add(fnv1a(&count.to_le_bytes()));
        }
        *count += 1;
        node.id = id;
    }

    let mut sorted_ids: Vec<u64> = nodes.iter().map(|node| node.id).collect();
    sorted_ids.sort_unstable();
    nodes.reserve(64);
    Cst {
        kind: "semalume.cst",
        schema_version: "1.0.0",
        text_hash: text_hash(input),
        complete,
        root,
        nodes,
        sorted_ids,
    }
}

/// Tightest non-root node containing `[start, end)`; ties prefer the smaller
/// node index. Walks the CST containment hierarchy instead of scanning every
/// node for every unmatched token.
fn tightest_container(nodes: &[CstNode], root: usize, start: usize, end: usize) -> Option<usize> {
    let mut stack: Vec<usize> = nodes[root].children.clone();
    let mut best: Option<(usize, usize)> = None;
    while let Some(index) = stack.pop() {
        let node = &nodes[index];
        if node.start <= start && end <= node.end {
            let span = node.end - node.start;
            match best {
                Some((best_span, best_index))
                    if span > best_span || (span == best_span && index > best_index) => {}
                _ => best = Some((span, index)),
            }
            stack.extend(node.children.iter().copied());
        }
    }
    best.map(|(_, index)| index)
}

fn apply_token(
    node: &mut CstNode,
    token: &Token,
    classification: Option<&ClassificationArtifact>,
    path: &str,
    capture: &str,
) {
    node.role = Some(Arc::clone(&token.role));
    node.modifiers = token.modifiers.clone();
    node.language = token.language.as_deref().map(Arc::from);
    node.recovery = token.modifiers.iter().any(|value| value == "recovered")
        || matches!(&*token.role, "invalid" | "unparsed");
    let whitespace_role = classification
        .map(|artifact| artifact.defaults.whitespace_role.as_str())
        .unwrap_or("whitespace");
    node.trivia = &*token.role == whitespace_role;
    if node.role.is_none() {
        if let Some(artifact) = classification {
            let (role, modifiers) = bind_role(artifact, path, capture);
            node.role = Some(Arc::from(role));
            node.modifiers = modifiers;
        }
    }
}

fn create_token_node(nodes: &mut Vec<CstNode>, token: &Token, _input: &str) -> usize {
    let kind = if token.modifiers.iter().any(|value| value == "recovered")
        || &*token.role == "invalid"
    {
        "recovery"
    } else if &*token.role == "whitespace" {
        "trivia"
    } else if &*token.role == "unparsed" {
        "unparsed"
    } else {
        "token"
    };
    let index = push_node(nodes, kind, token.offset, token.offset + token.length);
    nodes[index].role = Some(Arc::clone(&token.role));
    nodes[index].modifiers = token.modifiers.clone();
    nodes[index].language = token.language.as_deref().map(Arc::from);
    nodes[index].trivia = &*token.role == "whitespace";
    nodes[index].recovery = kind == "recovery";
    index
}


fn fnv1a_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Incrementally splices a previous CST across an edit window: nodes wholly
/// before `window_start` or at/after `window_old_end` are retained with their
/// stable ids and (for suffix nodes) shifted spans; nodes overlapping the
/// window are replaced by fresh token leaves built from `stream` for the new
/// window; structural ancestors spanning the window are dropped and their
/// retained descendants are promoted under a rebuilt document root.
pub fn splice(
    previous: &Cst,
    stream: &TokenStream,
    input: &str,
    window_start: usize,
    window_old_end: usize,
    delta: isize,
    classification: Option<&ClassificationArtifact>,
    text_hash: String,
) -> Option<Cst> {
    if previous.nodes.is_empty() || previous.root >= previous.nodes.len() {
        return None;
    }
    let window_new_end = (window_old_end as isize + delta).clamp(0, input.len() as isize) as usize;
    let prev_root = previous.root;
    let mut parent_of = vec![u32::MAX; previous.nodes.len()];
    for (index, node) in previous.nodes.iter().enumerate() {
        for &child in &node.children {
            if child < parent_of.len() {
                parent_of[child] = index as u32;
            }
        }
    }
    let is_kept = |index: usize| {
        let node = &previous.nodes[index];
        index != prev_root && (node.end <= window_start || node.start >= window_old_end)
    };

    let mut nodes: Vec<CstNode> = Vec::with_capacity(previous.nodes.len() + 32);
    let root_index = 0usize;
    nodes.push(CstNode {
        id: 0,
        kind: Arc::from("document"),
        field: None,
        path: None,
        start: 0,
        end: input.len(),
        role: None,
        modifiers: Vec::new(),
        language: None,
        recovery: false,
        trivia: false,
        children: Vec::new(),
    });
    let mut old_to_new = vec![u32::MAX; previous.nodes.len()];
    for (index, node) in previous.nodes.iter().enumerate() {
        if !is_kept(index) {
            continue;
        }
        let (start, end) = if node.start >= window_old_end {
            (
                (node.start as isize + delta) as usize,
                (node.end as isize + delta) as usize,
            )
        } else {
            (node.start, node.end)
        };
        old_to_new[index] = nodes.len() as u32;
        nodes.push(CstNode {
            id: node.id,
            kind: Arc::clone(&node.kind),
            field: node.field.as_ref().map(Arc::clone),
            path: node.path.as_ref().map(Arc::clone),
            start,
            end,
            role: node.role.as_ref().map(Arc::clone),
            modifiers: node.modifiers.clone(),
            language: node.language.as_ref().map(Arc::clone),
            recovery: node.recovery,
            trivia: node.trivia,
            children: Vec::new(),
        });
    }
    for (old_index, node) in previous.nodes.iter().enumerate() {
        let mapped = old_to_new[old_index];
        if mapped == u32::MAX || node.children.is_empty() {
            continue;
        }
        let mut children: Vec<usize> = node
            .children
            .iter()
            .filter_map(|&child| {
                let mapped_child = old_to_new.get(child).copied().unwrap_or(u32::MAX);
                (mapped_child != u32::MAX).then_some(mapped_child as usize)
            })
            .collect();
        if !children.windows(2).all(|pair| {
            let left = &nodes[pair[0]];
            let right = &nodes[pair[1]];
            (left.start, left.end) <= (right.start, right.end)
        }) {
            children.sort_by_key(|&child| (nodes[child].start, nodes[child].end));
        }
        children.dedup();
        nodes[mapped as usize].children = children;
    }

    let mut window_leaves: Vec<usize> = Vec::new();
    let mut new_ids: Vec<u64> = Vec::new();
    let first_token = stream
        .tokens
        .partition_point(|token| token.offset + token.length <= window_start);
    for token in &stream.tokens[first_token..] {
        let start = token.offset;
        let end = token.offset + token.length;
        if start >= window_new_end {
            break;
        }
        if start < window_start || end > window_new_end {
            continue;
        }
        let leaf_index = create_token_node(&mut nodes, token, input);
        if let Some(artifact) = classification {
            let (role, modifiers) = bind_role(artifact, "", &nodes[leaf_index].kind);
            if nodes[leaf_index].role.is_none() {
                nodes[leaf_index].role = Some(Arc::from(role));
                nodes[leaf_index].modifiers = modifiers;
            }
        }
        let text = input.get(start..end).unwrap_or("");
        let material = format!(
            "{}|||{}|{}",
            nodes[leaf_index].kind.as_ref(),
            nodes[leaf_index].role.as_deref().unwrap_or(""),
            text
        );
        let base_id = fnv1a(material.as_bytes());
        let mut id = base_id;
        let mut salt = 0u32;
        while previous.sorted_ids.binary_search(&id).is_ok() || new_ids.contains(&id) {
            salt += 1;
            id = base_id.wrapping_add(fnv1a(&salt.to_le_bytes()));
        }
        new_ids.push(id);
        nodes[leaf_index].id = id;
        window_leaves.push(leaf_index);
    }

    let mut root_children: Vec<usize> = Vec::new();
    for (old_index, mapped) in old_to_new.iter().enumerate() {
        if *mapped == u32::MAX {
            continue;
        }
        let new_index = *mapped as usize;
        let parent = parent_of[old_index];
        let parent_kept = parent != u32::MAX && is_kept(parent as usize);
        if !parent_kept {
            root_children.push(new_index);
        }
    }
    root_children.extend(window_leaves.iter().copied());
    let root_children_sorted = root_children.windows(2).all(|pair| {
        let left = &nodes[pair[0]];
        let right = &nodes[pair[1]];
        (left.start, left.end) <= (right.start, right.end)
    });
    if !root_children_sorted {
        root_children.sort_by_key(|&child| (nodes[child].start, nodes[child].end));
    }

    let root_base = fnv1a_bytes(0xcbf2_9ce4_8422_2325, b"document||||");
    let root_base = fnv1a_bytes(root_base, input.as_bytes());
    let mut root_id = root_base;
    let mut root_salt = 0u32;
    while previous.sorted_ids.binary_search(&root_id).is_ok() || new_ids.contains(&root_id) {
        root_salt += 1;
        root_id = root_base.wrapping_add(fnv1a(&root_salt.to_le_bytes()));
    }
    new_ids.push(root_id);
    nodes[root_index] = CstNode {
        id: root_id,
        kind: Arc::from("document"),
        field: None,
        path: None,
        start: 0,
        end: input.len(),
        role: None,
        modifiers: Vec::new(),
        language: None,
        recovery: false,
        trivia: false,
        children: root_children,
    };

    let mut dropped_ids: Vec<u64> = Vec::new();
    for (index, node) in previous.nodes.iter().enumerate() {
        if old_to_new[index] == u32::MAX {
            dropped_ids.push(node.id);
        }
    }
    dropped_ids.sort_unstable();
    let mut kept_sorted: Vec<u64> =
        Vec::with_capacity(previous.sorted_ids.len().saturating_sub(dropped_ids.len()));
    let mut dropped_cursor = 0usize;
    for &id in &previous.sorted_ids {
        while dropped_cursor < dropped_ids.len() && dropped_ids[dropped_cursor] < id {
            dropped_cursor += 1;
        }
        if dropped_cursor < dropped_ids.len() && dropped_ids[dropped_cursor] == id {
            dropped_cursor += 1;
            continue;
        }
        kept_sorted.push(id);
    }
    new_ids.sort_unstable();
    let mut sorted_ids: Vec<u64> = Vec::with_capacity(kept_sorted.len() + new_ids.len());
    let (mut left, mut right) = (0usize, 0usize);
    while left < kept_sorted.len() && right < new_ids.len() {
        if kept_sorted[left] < new_ids[right] {
            sorted_ids.push(kept_sorted[left]);
            left += 1;
        } else {
            sorted_ids.push(new_ids[right]);
            right += 1;
        }
    }
    sorted_ids.extend_from_slice(&kept_sorted[left..]);
    sorted_ids.extend_from_slice(&new_ids[right..]);

    Some(Cst {
        kind: "semalume.cst",
        schema_version: "1.0.0",
        text_hash,
        complete: false,
        root: root_index,
        nodes,
        sorted_ids,
    })
}

/// Owned variant of [`splice`]: reuses the previous node buffer and node
/// allocations in place when the caller holds the sole reference to the CST.
pub fn splice_owned(
    previous: Cst,
    stream: &TokenStream,
    input: &str,
    window_start: usize,
    window_old_end: usize,
    delta: isize,
    classification: Option<&ClassificationArtifact>,
    text_hash: String,
) -> Option<Cst> {
    if previous.nodes.is_empty() || previous.root != 0 || previous.root >= previous.nodes.len() {
        return None;
    }
    let window_new_end = (window_old_end as isize + delta).clamp(0, input.len() as isize) as usize;
    let prev_root = previous.root;
    let Cst {
        mut nodes,
        sorted_ids: previous_sorted,
        ..
    } = previous;
    let node_count = nodes.len();
    let mut old_to_new: Vec<u32> = vec![u32::MAX; node_count];
    old_to_new[0] = 0;
    let mut dropped_indices: Vec<usize> = Vec::new();
    let mut dropped_ids: Vec<u64> = Vec::new();
    dropped_ids.push(nodes[0].id);
    let mut next_index = 1u32;
    for index in 1..node_count {
        let node = &nodes[index];
        let kept = node.end <= window_start || node.start >= window_old_end;
        if kept {
            old_to_new[index] = next_index;
            next_index += 1;
        } else {
            dropped_indices.push(index);
            dropped_ids.push(node.id);
        }
    }
    // Nodes promoted to root children are the kept children of the previous
    // root and of dropped nodes; keep their original index order.
    let mut promoted_old: Vec<usize> = Vec::new();
    for &child in &nodes[prev_root].children {
        if old_to_new.get(child).copied().unwrap_or(u32::MAX) != u32::MAX {
            promoted_old.push(child);
        }
    }
    for &dropped in &dropped_indices {
        for &child in &nodes[dropped].children {
            if old_to_new.get(child).copied().unwrap_or(u32::MAX) != u32::MAX {
                promoted_old.push(child);
            }
        }
    }
    promoted_old.sort_unstable();
    promoted_old.dedup();
    let mut root_children: Vec<usize> = promoted_old
        .into_iter()
        .filter_map(|old| {
            let mapped = old_to_new.get(old).copied().unwrap_or(u32::MAX);
            (mapped != u32::MAX).then_some(mapped as usize)
        })
        .collect();

    let mut old_index = 0usize;
    nodes.retain_mut(|node| {
        let index = old_index;
        old_index += 1;
        if index == prev_root {
            return true;
        }
        if old_to_new[index] == u32::MAX {
            return false;
        }
        if node.start >= window_old_end {
            node.start = (node.start as isize + delta) as usize;
            node.end = (node.end as isize + delta) as usize;
        }
        if !node.children.is_empty() {
            let child_count = node.children.len();
            let mut write = 0usize;
            for read in 0..child_count {
                let child = node.children[read];
                let mapped_child = old_to_new.get(child).copied().unwrap_or(u32::MAX);
                if mapped_child != u32::MAX {
                    node.children[write] = mapped_child as usize;
                    write += 1;
                }
            }
            node.children.truncate(write);
        }
        true
    });

    let mut window_leaves: Vec<usize> = Vec::new();
    let mut new_ids: Vec<u64> = Vec::new();
    let first_token = stream
        .tokens
        .partition_point(|token| token.offset + token.length <= window_start);
    for token in &stream.tokens[first_token..] {
        let start = token.offset;
        let end = token.offset + token.length;
        if start >= window_new_end {
            break;
        }
        if start < window_start || end > window_new_end {
            continue;
        }
        let leaf_index = create_token_node(&mut nodes, token, input);
        if let Some(artifact) = classification {
            let (role, modifiers) = bind_role(artifact, "", &nodes[leaf_index].kind);
            if nodes[leaf_index].role.is_none() {
                nodes[leaf_index].role = Some(Arc::from(role));
                nodes[leaf_index].modifiers = modifiers;
            }
        }
        let text = input.get(start..end).unwrap_or("");
        let material = format!(
            "{}|||{}|{}",
            nodes[leaf_index].kind.as_ref(),
            nodes[leaf_index].role.as_deref().unwrap_or(""),
            text
        );
        let base_id = fnv1a(material.as_bytes());
        let mut id = base_id;
        let mut salt = 0u32;
        while previous_sorted.binary_search(&id).is_ok() || new_ids.contains(&id) {
            salt += 1;
            id = base_id.wrapping_add(fnv1a(&salt.to_le_bytes()));
        }
        new_ids.push(id);
        nodes[leaf_index].id = id;
        window_leaves.push(leaf_index);
    }
    nodes.reserve(64);

    root_children.extend(window_leaves.iter().copied());
    let root_children_sorted = root_children.windows(2).all(|pair| {
        let left = &nodes[pair[0]];
        let right = &nodes[pair[1]];
        (left.start, left.end) <= (right.start, right.end)
    });
    if !root_children_sorted {
        root_children.sort_by_key(|&child| (nodes[child].start, nodes[child].end));
    }

    let root_base = fnv1a_bytes(0xcbf2_9ce4_8422_2325, b"document||||");
    let root_base = fnv1a_bytes(root_base, input.as_bytes());
    let mut root_id = root_base;
    let mut root_salt = 0u32;
    while previous_sorted.binary_search(&root_id).is_ok() || new_ids.contains(&root_id) {
        root_salt += 1;
        root_id = root_base.wrapping_add(fnv1a(&root_salt.to_le_bytes()));
    }
    new_ids.push(root_id);
    nodes[prev_root] = CstNode {
        id: root_id,
        kind: Arc::from("document"),
        field: None,
        path: None,
        start: 0,
        end: input.len(),
        role: None,
        modifiers: Vec::new(),
        language: None,
        recovery: false,
        trivia: false,
        children: root_children,
    };

    dropped_ids.sort_unstable();
    new_ids.sort_unstable();
    let mut sorted_ids: Vec<u64> = Vec::with_capacity(
        previous_sorted
            .len()
            .saturating_sub(dropped_ids.len())
            + new_ids.len(),
    );
    let mut dropped_cursor = 0usize;
    let mut new_cursor = 0usize;
    for &id in &previous_sorted {
        while dropped_cursor < dropped_ids.len() && dropped_ids[dropped_cursor] < id {
            dropped_cursor += 1;
        }
        if dropped_cursor < dropped_ids.len() && dropped_ids[dropped_cursor] == id {
            dropped_cursor += 1;
            continue;
        }
        while new_cursor < new_ids.len() && new_ids[new_cursor] < id {
            sorted_ids.push(new_ids[new_cursor]);
            new_cursor += 1;
        }
        sorted_ids.push(id);
    }
    sorted_ids.extend_from_slice(&new_ids[new_cursor..]);

    Some(Cst {
        kind: "semalume.cst",
        schema_version: "1.0.0",
        text_hash,
        complete: false,
        root: prev_root,
        nodes,
        sorted_ids,
    })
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
