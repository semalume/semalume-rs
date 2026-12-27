//! Fast PARG parse path for tokenization: runs parsanol's portable parser
//! directly and walks the parslet-compatible AST node graph in-arena, avoiding
//! the JSON `Value` shape materialization (which computes line/column per leaf
//! in O(n) time, making the shape conversion quadratic on large inputs).
//!
//! Semantics match `PargArtifact::parse_shape` + the shape walk: same parser
//! compatibility/reporter defaults, same parslet-compatible sequence merging,
//! same sorted capture-key traversal. Grammars the fast path cannot decode
//! (e.g. artifacts carrying `StateMatchAscii` policy atoms) return `None` so
//! callers fall back to `parse_shape`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use parsanol::portable::arena::AstArena;
use parsanol::portable::ast::AstNode;
use parsanol::portable::grammar::Grammar;
use parsanol::portable::parser::PortableParser;
use parsanol::portable::parser_analysis::ParserAnalysis;
use parsanol::portable::parslet_transform::to_parslet_compatible;
use parsanol::PargArtifact;

#[derive(Debug, Clone)]
pub struct ShapeLeaf {
    pub offset: usize,
    pub length: usize,
    pub path: String,
    pub capture: String,
}

struct FastGrammar {
    grammar: Grammar,
    analysis: Arc<ParserAnalysis>,
}

#[derive(Default)]
pub struct ParseCache {
    entries: Mutex<HashMap<String, Arc<FastGrammar>>>,
}

impl ParseCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Eagerly decodes and analyzes the requested grammar entries, returning
    /// the number of plans prepared. Repeated calls are cache hits.
    pub fn prepare(&self, artifact: &PargArtifact, entries: &[String]) -> usize {
        entries
            .iter()
            .filter(|entry| self.entry(artifact, entry).is_some())
            .count()
    }

    fn entry(&self, artifact: &PargArtifact, entry: &str) -> Option<Arc<FastGrammar>> {
        if let Some(hit) = self.entries.lock().ok()?.get(entry) {
            return Some(hit.clone());
        }
        let grammar = artifact.grammar(entry).ok()?;
        let analysis = Arc::new(ParserAnalysis::compute(&grammar));
        let fast = Arc::new(FastGrammar { grammar, analysis });
        self.entries
            .lock()
            .ok()?
            .insert(entry.to_string(), fast.clone());
        Some(fast)
    }
}

/// Outcome of a fast parse: `None` means the fast path is unsupported for
/// this grammar/entry and the caller must use `parse_shape`; `Some(Err(()))`
/// means the parse failed (caller explores recovery).
pub fn parse_shape_leaves(
    artifact: &PargArtifact,
    cache: &ParseCache,
    entry: &str,
    input: &str,
) -> Option<Result<Vec<ShapeLeaf>, ()>> {
    let fast = cache.entry(artifact, entry)?;
    let mut arena = AstArena::for_input(input.len().max(1 << 16));
    let raw = {
        let mut parser =
            PortableParser::with_analysis(&fast.grammar, input, &mut arena, &fast.analysis);
        match parser.parse() {
            Ok(raw) => raw,
            Err(_) => return Some(Err(())),
        }
    };
    let mut leaves = Vec::new();
    let mut path = Vec::new();
    collect_captures(&raw, &mut arena, input, &mut path, &mut leaves);
    Some(Ok(leaves))
}

/// Walk the raw derivation so captures sharing a name in one flattened
/// sequence all survive. Parslet flattening merges same-named capture keys
/// (last wins), which drops earlier tokens (e.g. `function foo(x)` losing
/// `foo` to the parameter `x`). Each capture value is shaped in isolation
/// and walked with the same leaf semantics as the transformed shape.
fn collect_captures(
    node: &AstNode,
    arena: &mut AstArena,
    input: &str,
    path: &mut Vec<String>,
    out: &mut Vec<ShapeLeaf>,
) {
    match node {
        AstNode::Hash { pool_index, length } => {
            let pairs = arena.get_hash_items(*pool_index as usize, *length as usize);
            for (key, value) in pairs {
                let shaped = to_parslet_compatible(&value, arena, input);
                path.push(key);
                collect(&shaped, arena, input, path, out);
                path.pop();
            }
        }
        AstNode::Array { pool_index, length } => {
            let items = arena.get_array(*pool_index as usize, *length as usize);
            for item in items {
                if is_tag_node(&item, arena) {
                    continue;
                }
                collect_captures(&item, arena, input, path, out);
            }
        }
        _ => {}
    }
}

fn is_tag_node(node: &AstNode, arena: &AstArena) -> bool {
    match node {
        AstNode::StringRef { pool_index } => {
            arena.get_string(*pool_index as usize).starts_with(':')
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parsanol::parg::frontend::envelope::compile_source;

    fn artifact(source: &str) -> PargArtifact {
        let envelope = compile_source(source).expect("compile grammar");
        let text = serde_json::to_string(&envelope).expect("serialize envelope");
        PargArtifact::from_json(&text).expect("compile artifact")
    }

    #[test]
    fn keeps_same_named_captures_in_one_sequence() {
        let source = r#"grammar G version "1.0.0" edition 2 {
  ws = *( " " )
  atomic WORD = 1*( %x61-7A )
  decl = ws "function" ws ( WORD ) as name ws "(" ws ( WORD ) as name ws ")" ws
  entry main: decl
}"#;
        let artifact = artifact(source);
        let cache = ParseCache::new();
        let input = "function foo(x)";
        let leaves = parse_shape_leaves(&artifact, &cache, "main", input)
            .expect("fast path")
            .expect("parse");
        let names: Vec<&str> = leaves
            .iter()
            .filter(|leaf| leaf.capture == "name")
            .map(|leaf| &input[leaf.offset..leaf.offset + leaf.length])
            .collect();
        assert_eq!(names, vec!["foo", "x"]);
    }
}

fn collect(
    node: &AstNode,
    arena: &AstArena,
    input: &str,
    path: &mut Vec<String>,
    out: &mut Vec<ShapeLeaf>,
) {
    match node {
        AstNode::InputRef { offset, length } => {
            let start = *offset as usize;
            let end = start + *length as usize;
            let value_len = input.get(start..end).map(str::len).unwrap_or(0);
            let capture = path.last().cloned().unwrap_or_default();
            out.push(ShapeLeaf {
                offset: start,
                length: value_len,
                path: path.join("."),
                capture,
            });
        }
        AstNode::Array { pool_index, length } => {
            for item in arena.get_array(*pool_index as usize, *length as usize) {
                collect(&item, arena, input, path, out);
            }
        }
        AstNode::Hash { pool_index, length } => {
            let pairs = arena.get_hash_items(*pool_index as usize, *length as usize);
            let mut map: BTreeMap<String, AstNode> = BTreeMap::new();
            for (key, value) in pairs {
                map.insert(key, value);
            }
            for (key, value) in map {
                path.push(key);
                collect(&value, arena, input, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}
