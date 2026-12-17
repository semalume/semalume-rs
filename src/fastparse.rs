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
    let shaped = to_parslet_compatible(&raw, &mut arena, input);
    let mut leaves = Vec::new();
    let mut path = Vec::new();
    collect(&shaped, &arena, input, &mut path, &mut leaves);
    Some(Ok(leaves))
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
