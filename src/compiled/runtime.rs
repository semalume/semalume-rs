#![allow(dead_code)]
//! Shared compiled-plan tokenization runtime.
//!
//! Executes the accepted PARG subset from canonical `semalume.compiled-plan`
//! data produced by `semalume-codegen`. One runtime implementation serves all
//! compiled plans (embedded or loaded from verified cache/bundle data).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

#[cfg(unix)]
mod thread_clock {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    #[cfg(target_os = "macos")]
    const CLOCK_THREAD_CPUTIME_ID: i32 = 16;
    #[cfg(not(target_os = "macos"))]
    const CLOCK_THREAD_CPUTIME_ID: i32 = 3;

    extern "C" {
        fn clock_gettime(clock_id: i32, tp: *mut Timespec) -> i32;
    }

    pub fn now_seconds() -> Option<f64> {
        let mut value = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let status = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut value) };
        (status == 0).then(|| value.tv_sec as f64 + value.tv_nsec as f64 / 1_000_000_000.0)
    }
}

#[cfg(not(unix))]
mod thread_clock {
    pub fn now_seconds() -> Option<f64> {
        None
    }
}

struct PhaseTimer {
    cpu_start: Option<f64>,
    wall_start: Instant,
}

impl PhaseTimer {
    fn start() -> Self {
        Self {
            cpu_start: thread_clock::now_seconds(),
            wall_start: Instant::now(),
        }
    }

    fn elapsed_ns(&self) -> u128 {
        if let (Some(start), Some(end)) = (self.cpu_start, thread_clock::now_seconds()) {
            return ((end - start).max(0.0) * 1_000_000_000.0) as u128;
        }
        self.wall_start.elapsed().as_nanos()
    }
}

use serde::Deserialize;
use serde_json::Value;

use crate::tokenize::{Diagnostic, Token, TokenStream};

fn new_diagnostic(
    code: &str,
    severity: &str,
    message: String,
    offset: Option<usize>,
) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        severity: severity.to_string(),
        message,
        offset,
        ..Diagnostic::default()
    }
}

/// Phase timing breakdown collected by [`CompiledPlan::profile_tokenize`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TokenizeProfile {
    pub parse_ms: f64,
    pub binding_ms: f64,
}

#[derive(Default)]
struct ProfileAccum {
    parse_ns: u128,
    binding_ns: u128,
}

/// Errors returned by generated code. Constructs outside the accepted subset
/// (and runtime recovery) are reported explicitly rather than approximated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unsupported { construct: String, detail: String },
}

impl Error {
    fn unsupported(construct: &str, detail: impl Into<String>) -> Self {
        Self::Unsupported {
            construct: construct.to_string(),
            detail: detail.into(),
        }
    }

    fn is_parse_recovery(&self) -> bool {
        matches!(self, Self::Unsupported { construct, .. } if construct == "parse-recovery")
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported { construct, detail } => {
                write!(f, "unsupported construct {construct:?}: {detail}")
            }
        }
    }
}

impl std::error::Error for Error {}

// ---------------------------------------------------------------------------
// PARG parser (strict PEG semantics of parsanol's portable parser)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RepetitionTag {
    Repetition,
    Maybe,
}

#[derive(Debug, Clone, Deserialize)]
pub enum Atom {
    Str(String),
    CharClass(usize),
    CharSeq(Vec<usize>),
    Sequence(Vec<usize>),
    Alternative(Vec<usize>),
    Repetition {
        atom: usize,
        min: usize,
        max: Option<usize>,
        maybe: bool,
    },
    LazyRepetition {
        atom: usize,
        min: usize,
        max: Option<usize>,
        maybe: bool,
    },
    Named {
        name: String,
        atom: usize,
    },
    Entity {
        atom: usize,
    },
    Lookahead {
        atom: usize,
        positive: bool,
    },
    LookbehindLiteral {
        count: usize,
        pattern: String,
        positive: bool,
    },
    LookbehindRegex {
        classes: Vec<usize>,
        positive: bool,
    },
    WordBoundary {
        class: usize,
        positive: bool,
    },
    Capture {
        name: String,
        atom: usize,
    },
    Scope {
        atom: usize,
    },
    Ignore {
        atom: usize,
    },
    Trivia {
        atom: usize,
    },
    Cut,
    StateSet {
        slot: String,
        value: Option<String>,
        expr: Option<usize>,
    },
    StatePush {
        slot: String,
        value: Option<String>,
        expr: Option<usize>,
    },
    StatePop {
        slot: String,
    },
    StatePeek {
        slot: String,
    },
    StateShift {
        slot: String,
    },
    StateInc {
        slot: String,
    },
    StateDec {
        slot: String,
    },
    StateCount {
        slot: String,
        value: i64,
    },
    StateCopy {
        src: String,
        dst: String,
    },
    StateEq {
        slot: String,
        value: String,
    },
    StateMatch {
        slot: String,
        ascii: bool,
    },
    StateSwitch {
        slot: String,
        arms: Vec<(String, usize)>,
        default: Option<usize>,
    },
}

/// Non-cryptographic hasher for the parser's internal memo/interner maps.
#[derive(Default)]
struct FastHasher(u64);

impl std::hash::Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut hash = self.0;
        for &byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3);
        }
        self.0 = hash;
    }

    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x517C_C1B7_2722_0A95);
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

#[derive(Default, Clone, Copy)]
struct FastBuild;

impl std::hash::BuildHasher for FastBuild {
    type Hasher = FastHasher;

    fn build_hasher(&self) -> FastHasher {
        FastHasher(0xCBF2_9CE4_8422_2325)
    }
}

type FastMap<K, V> = std::collections::HashMap<K, V, FastBuild>;

const TEXT_BLOOM_WORDS: usize = 16;

/// Texts whose interner identity state can affect shape transformation: the
/// grammar's named-capture keys plus the parser's structural tags. Other
/// matched token text never becomes a hash key, so the interner can skip
/// recording it (the Parslet string pool's Rc payload is not observed).
#[derive(Clone, Debug)]
struct TrackedTexts {
    bloom: [u64; TEXT_BLOOM_WORDS],
    members: FastMap<String, ()>,
    /// Subset of `members` that are named-capture keys; interning one of
    /// these strings can make later hash keys share ids.
    key_texts: FastMap<String, ()>,
}

impl TrackedTexts {
    fn empty() -> Self {
        Self {
            bloom: [0; TEXT_BLOOM_WORDS],
            members: FastMap::with_capacity_and_hasher(8, FastBuild),
            key_texts: FastMap::with_capacity_and_hasher(8, FastBuild),
        }
    }

    fn insert(&mut self, text: &str) {
        self.members.insert(text.to_string(), ());
        let (first, second) = bloom_bits(text);
        self.bloom[first >> 6] |= 1u64 << (first & 63);
        self.bloom[second >> 6] |= 1u64 << (second & 63);
    }

    fn insert_key(&mut self, text: &str) {
        self.insert(text);
        self.key_texts.insert(text.to_string(), ());
    }

    #[inline]
    fn is_key_text(&self, text: &str) -> bool {
        self.key_texts.contains_key(text)
    }

    #[inline]
    fn contains(&self, text: &str) -> bool {
        let (first, second) = bloom_bits(text);
        if self.bloom[first >> 6] & (1u64 << (first & 63)) == 0 {
            return false;
        }
        if self.bloom[second >> 6] & (1u64 << (second & 63)) == 0 {
            return false;
        }
        self.members.contains_key(text)
    }
}

#[inline]
fn bloom_bits(text: &str) -> (usize, usize) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in text.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    let second = hash.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (hash >> 29);
    (
        (hash as usize) & ((TEXT_BLOOM_WORDS * 64) - 1),
        (second as usize) & ((TEXT_BLOOM_WORDS * 64) - 1),
    )
}

/// Compiled matcher for "text-pure" atoms (entities, literals, character
/// classes and their sequences/alternatives/repetitions). Such atoms always
/// consume a contiguous span and the Parslet shape transform collapses them
/// into a single input-reference node, so they can be matched directly without
/// building per-character AST nodes or touching the PEG memo table.
#[derive(Clone, Debug)]
enum TextNode {
    Str(String),
    Class(u32),
    Classes(Vec<u32>),
    CharSet {
        ascii: [u64; 2],
        ranges: Vec<(u32, u32)>,
    },
    Entity(u32),
    Seq(Vec<u32>),
    Alt(Vec<u32>),
    Rep {
        body: u32,
        min: usize,
        max: Option<usize>,
        maybe: bool,
    },
}

#[derive(Clone, Debug)]
struct TextProgram {
    nodes: Vec<TextNode>,
    roots: Vec<Option<u32>>,
    done: Vec<bool>,
    /// Atoms whose memoized result must be preserved: only atoms that can match
    /// an empty span while carrying named/state side effects can have a memo hit
    /// reuse a node (and its Parslet key identities) in two surviving positions.
    need_memo: Vec<bool>,
    named_slots: Vec<u32>,
    named_count: usize,
    tracked: Arc<TrackedTexts>,
    enabled: bool,
}

impl Default for TextProgram {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            roots: Vec::new(),
            done: Vec::new(),
            need_memo: Vec::new(),
            named_slots: Vec::new(),
            named_count: 0,
            tracked: Arc::new(TrackedTexts::empty()),
            enabled: false,
        }
    }
}

fn compute_need_memo(atoms: &[Atom]) -> Vec<bool> {
    let count = atoms.len();
    let mut can_empty = vec![false; count];
    let mut has_effect = vec![false; count];
    let mut changed = true;
    while changed {
        changed = false;
        for (id, atom) in atoms.iter().enumerate() {
            let (empty, effect) = match atom {
                Atom::Str(pattern) => (pattern.is_empty(), false),
                Atom::CharClass(_) | Atom::CharSeq(_) => (false, false),
                Atom::Entity { atom } | Atom::Scope { atom } => {
                    (can_empty[*atom], has_effect[*atom])
                }
                Atom::Named { atom, .. } => (can_empty[*atom], true),
                Atom::Capture { atom, .. } => (can_empty[*atom], true),
                Atom::Sequence(children) => (
                    children.is_empty() || children.iter().all(|&child| can_empty[child]),
                    children.iter().any(|&child| has_effect[child]),
                ),
                Atom::Alternative(children) => (
                    children.iter().any(|&child| can_empty[child]),
                    children.iter().any(|&child| has_effect[child]),
                ),
                Atom::Repetition { atom, min, .. }
                | Atom::LazyRepetition { atom, min, .. } => {
                    (*min == 0, has_effect[*atom])
                }
                Atom::Lookahead { atom, .. } => (true, has_effect[*atom]),
                Atom::Ignore { atom } | Atom::Trivia { atom } => (true, has_effect[*atom]),
                Atom::LookbehindLiteral { .. }
                | Atom::LookbehindRegex { .. }
                | Atom::WordBoundary { .. }
                | Atom::Cut
                | Atom::StatePop { .. }
                | Atom::StatePeek { .. }
                | Atom::StateShift { .. }
                | Atom::StateInc { .. }
                | Atom::StateDec { .. }
                | Atom::StateCount { .. }
                | Atom::StateCopy { .. }
                | Atom::StateEq { .. }
                | Atom::StateMatch { .. } => (true, true),
                Atom::StateSet { expr, .. } | Atom::StatePush { expr, .. } => (
                    expr.is_none_or(|expr| can_empty[expr]),
                    true,
                ),
                Atom::StateSwitch { arms, default, .. } => (
                    arms.iter().any(|(_, arm)| can_empty[*arm])
                        || default.is_some_and(|arm| can_empty[arm]),
                    true,
                ),
            };
            if empty && !can_empty[id] {
                can_empty[id] = true;
                changed = true;
            }
            if effect && !has_effect[id] {
                has_effect[id] = true;
                changed = true;
            }
        }
    }
    (0..count)
        .map(|id| can_empty[id] && has_effect[id])
        .collect()
}

impl TextProgram {
    fn compile(atoms: &[Atom], char_classes: &[Vec<(u32, u32)>]) -> Self {
        let mut tracked = TrackedTexts::empty();
        tracked.insert("");
        for tag in [":sequence", ":repetition", ":maybe"] {
            tracked.insert(tag);
        }
        let mut collision = false;
        for atom in atoms {
            if let Atom::Named { name, .. } = atom {
                if name.is_empty() || matches!(name.as_str(), ":sequence" | ":repetition" | ":maybe") {
                    collision = true;
                }
                tracked.insert_key(name);
            }
        }
        let mut named_slots = vec![u32::MAX; atoms.len()];
        let mut named_count = 0usize;
        for (id, atom) in atoms.iter().enumerate() {
            if let Atom::Named { .. } = atom {
                named_slots[id] = named_count as u32;
                named_count += 1;
            }
        }
        let mut program = Self {
            nodes: Vec::new(),
            roots: vec![None; atoms.len()],
            done: vec![false; atoms.len()],
            need_memo: compute_need_memo(atoms),
            named_slots,
            named_count,
            tracked: Arc::new(tracked),
            enabled: !collision,
        };
        if collision {
            return program;
        }
        let mut visiting = vec![false; atoms.len()];
        for id in 0..atoms.len() {
            program.compile_atom(id, atoms, char_classes, &mut visiting);
        }
        program
    }

    fn compile_atom(
        &mut self,
        id: usize,
        atoms: &[Atom],
        char_classes: &[Vec<(u32, u32)>],
        visiting: &mut [bool],
    ) -> Option<u32> {
        if self.done[id] {
            return self.roots[id];
        }
        if let Some(existing) = self.roots[id] {
            return Some(existing);
        }
        if visiting[id] {
            return None;
        }
        let Some(atom) = atoms.get(id) else {
            self.done[id] = true;
            return None;
        };
        if let Atom::Entity { atom: target } = atom {
            let placeholder = self.nodes.len() as u32;
            self.nodes.push(TextNode::Entity(u32::MAX));
            self.roots[id] = Some(placeholder);
            let compiled = self.compile_atom(*target, atoms, char_classes, visiting);
            match compiled {
                Some(child) => {
                    self.nodes[placeholder as usize] = TextNode::Entity(child);
                    self.done[id] = true;
                    Some(placeholder)
                }
                None => {
                    self.roots[id] = None;
                    self.done[id] = true;
                    None
                }
            }
        } else {
            visiting[id] = true;
            let compiled = match atom {
                Atom::Str(pattern) => {
                    let node = self.nodes.len() as u32;
                    self.nodes.push(TextNode::Str(pattern.clone()));
                    Some(node)
                }
                Atom::CharClass(class) => {
                    let node = self.nodes.len() as u32;
                    self.nodes.push(TextNode::Class(*class as u32));
                    Some(node)
                }
                Atom::CharSeq(classes) => {
                    let node = self.nodes.len() as u32;
                    self.nodes
                        .push(TextNode::Classes(classes.iter().map(|&c| c as u32).collect()));
                    Some(node)
                }
                Atom::Sequence(children) => {
                    if children.is_empty() {
                        None
                    } else {
                        let mut compiled = Vec::with_capacity(children.len());
                        let mut ok = true;
                        for &child in children {
                            match self.compile_atom(child, atoms, char_classes, visiting) {
                                Some(node) => compiled.push(node),
                                None => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if ok {
                            let node = self.nodes.len() as u32;
                            self.nodes.push(TextNode::Seq(compiled));
                            Some(node)
                        } else {
                            None
                        }
                    }
                }
                Atom::Alternative(children) => {
                    if children.is_empty() {
                        None
                    } else {
                        let mut compiled = Vec::with_capacity(children.len());
                        let mut ok = true;
                        for &child in children {
                            match self.compile_atom(child, atoms, char_classes, visiting) {
                                Some(node) => compiled.push(node),
                                None => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if ok {
                            let mut visiting_chars = Vec::new();
                            let mut merged: Vec<(u32, u32)> = Vec::new();
                            let mut all_single = true;
                            for &child in &compiled {
                                match single_char_ranges(
                                    &self.nodes,
                                    child,
                                    char_classes,
                                    &mut visiting_chars,
                                ) {
                                    Some(mut ranges) => merged.append(&mut ranges),
                                    None => {
                                        all_single = false;
                                        break;
                                    }
                                }
                            }
                            let node = self.nodes.len() as u32;
                            if all_single {
                                let ranges = merge_char_ranges(merged);
                                let ascii = ascii_from_ranges(&ranges);
                                self.nodes.push(TextNode::CharSet { ascii, ranges });
                            } else {
                                self.nodes.push(TextNode::Alt(compiled));
                            }
                            Some(node)
                        } else {
                            None
                        }
                    }
                }
                Atom::Repetition {
                    atom: body,
                    min,
                    max,
                    maybe,
                } => {
                    if *maybe && (*max != Some(1) || *min > 1) {
                        None
                    } else {
                        match self.compile_atom(*body, atoms, char_classes, visiting) {
                            Some(body_node) => {
                                let node = self.nodes.len() as u32;
                                self.nodes.push(TextNode::Rep {
                                    body: body_node,
                                    min: *min,
                                    max: *max,
                                    maybe: *maybe,
                                });
                                Some(node)
                            }
                            None => None,
                        }
                    }
                }
                _ => None,
            };
            visiting[id] = false;
            self.done[id] = true;
            self.roots[id] = compiled;
            compiled
        }
    }
}

fn merge_char_ranges(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable_by_key(|&(start, end)| (start, end));
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1.saturating_add(1) {
                if end > last.1 {
                    last.1 = end;
                }
                continue;
            }
        }
        merged.push((start, end));
    }
    merged
}

fn ascii_from_ranges(ranges: &[(u32, u32)]) -> [u64; 2] {
    let mut bits = [0u64; 2];
    for byte in 0u8..128 {
        let code = byte as u32;
        let index = ranges.partition_point(|&(_, end)| end < code);
        if index < ranges.len() && ranges[index].0 <= code {
            bits[(byte >> 6) as usize] |= 1u64 << (byte & 63);
        }
    }
    bits
}

fn single_char_ranges(
    nodes: &[TextNode],
    node: u32,
    char_classes: &[Vec<(u32, u32)>],
    visiting: &mut Vec<u32>,
) -> Option<Vec<(u32, u32)>> {
    if visiting.contains(&node) {
        return None;
    }
    match nodes.get(node as usize)? {
        TextNode::Class(class) => char_classes.get(*class as usize).cloned(),
        TextNode::Classes(classes) => {
            if classes.len() != 1 {
                return None;
            }
            char_classes.get(classes[0] as usize).cloned()
        }
        TextNode::Str(pattern) => {
            let mut chars = pattern.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Some(vec![(ch as u32, ch as u32)])
        }
        TextNode::CharSet { ranges, .. } => Some(ranges.clone()),
        TextNode::Entity(child) => {
            visiting.push(node);
            let result = single_char_ranges(nodes, *child, char_classes, visiting);
            visiting.pop();
            result
        }
        TextNode::Seq(children) if children.len() == 1 => {
            visiting.push(node);
            let result = single_char_ranges(nodes, children[0], char_classes, visiting);
            visiting.pop();
            result
        }
        TextNode::Alt(children) => {
            visiting.push(node);
            let mut ranges = Vec::new();
            let mut ok = true;
            for &child in children {
                match single_char_ranges(nodes, child, char_classes, visiting) {
                    Some(mut child_ranges) => ranges.append(&mut child_ranges),
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            visiting.pop();
            if ok {
                Some(merge_char_ranges(ranges))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[inline]
fn charset_end_in(
    input: &str,
    ascii: &[u64; 2],
    ranges: &[(u32, u32)],
    pos: usize,
) -> Option<usize> {
    let bytes = input.as_bytes();
    if let Some(&byte) = bytes.get(pos) {
        if byte < 128 {
            return if (ascii[(byte >> 6) as usize] >> (byte & 63)) & 1 != 0 {
                Some(pos + 1)
            } else {
                None
            };
        }
    }
    let rest = input.get(pos..)?;
    let character = rest.chars().next()?;
    let code = character as u32;
    let index = ranges.partition_point(|&(_, end)| end < code);
    if index < ranges.len() && ranges[index].0 <= code {
        Some(pos + character.len_utf8())
    } else {
        None
    }
}

/// Precomputed per-atom dispatch for `Parser::match_atom`: avoids repeated
/// slice lookups and variant checks on the parser's hottest function. `hops`
/// folds mode-0 entity chains into the owning atom (preserving the original
/// recursion-depth accounting) so entity references cost no extra dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DispatchKind {
    Text(u32),
    Entity,
    UncachedApplied,
    Named,
    Sequence,
    Alternative,
    Repetition,
    Uncached,
    DynMemo,
    Memo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AtomDispatch {
    kind: DispatchKind,
    target: u32,
    hops: u16,
}

fn compute_dispatch(
    atoms: &[Atom],
    memo_modes: &[u8],
    text_roots: &[Option<u32>],
    need_memo: &[bool],
) -> Vec<AtomDispatch> {
    let skip_memo = memo_modes.is_empty();
    let base: Vec<AtomDispatch> = atoms
        .iter()
        .enumerate()
        .map(|(id, atom)| {
            let kind = if let Some(root) = text_roots.get(id).copied().flatten() {
                DispatchKind::Text(root)
            } else {
                let mode = memo_modes.get(id).copied().unwrap_or(0);
                let trivial = mode == 0
                    && matches!(
                        atom,
                        Atom::Str(_) | Atom::CharClass(_) | Atom::CharSeq(_) | Atom::Cut
                    );
                if trivial {
                    DispatchKind::UncachedApplied
                } else if mode == 0 {
                    if let Atom::Entity { .. } = atom {
                        DispatchKind::Entity
                    } else if skip_memo && !need_memo.get(id).copied().unwrap_or(true) {
                        match atom {
                            Atom::Named { .. } => DispatchKind::Named,
                            Atom::Sequence(_) => DispatchKind::Sequence,
                            Atom::Alternative(_) => DispatchKind::Alternative,
                            Atom::Repetition { .. } => DispatchKind::Repetition,
                            _ => DispatchKind::UncachedApplied,
                        }
                    } else {
                        DispatchKind::Memo
                    }
                } else {
                    match mode {
                        1 => DispatchKind::DynMemo,
                        2 => DispatchKind::Uncached,
                        _ => DispatchKind::Memo,
                    }
                }
            };
            AtomDispatch {
                kind,
                target: id as u32,
                hops: 0,
            }
        })
        .collect();
    let mut resolved = base.clone();
    for (id, atom) in atoms.iter().enumerate() {
        if base[id].kind != DispatchKind::Entity {
            continue;
        }
        let Atom::Entity {
            atom: first_target,
        } = atom
        else {
            continue;
        };
        let mut target = *first_target;
        let mut hops = 1u16;
        let mut seen = 0usize;
        let mut settled = false;
        while seen < 256 {
            seen += 1;
            let Some(next) = base.get(target) else {
                break;
            };
            match next.kind {
                DispatchKind::Entity => {
                    let Some(Atom::Entity {
                        atom: next_target,
                    }) = atoms.get(target)
                    else {
                        break;
                    };
                    target = *next_target;
                    hops = hops.saturating_add(1);
                }
                _ => {
                    resolved[id] = AtomDispatch {
                        kind: next.kind,
                        target: target as u32,
                        hops,
                    };
                    settled = true;
                    break;
                }
            }
        }
        if !settled {
            resolved[id] = AtomDispatch {
                kind: DispatchKind::Entity,
                target: *first_target as u32,
                hops: 1,
            };
        }
    }
    resolved
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FirstSet {
    ascii: [u64; 2],
    non_ascii: bool,
    empty: bool,
}

impl FirstSet {
    #[inline]
    fn excludes(&self, byte: Option<u8>) -> bool {
        if self.empty {
            return false;
        }
        match byte {
            Some(byte) if byte < 128 => {
                self.ascii[(byte >> 6) as usize] & (1u64 << (byte & 63)) == 0
            }
            Some(_) => !self.non_ascii,
            None => false,
        }
    }

    fn add_class(&mut self, ranges: &[(u32, u32)], ascii_class: [u64; 2]) {
        self.ascii[0] |= ascii_class[0];
        self.ascii[1] |= ascii_class[1];
        if ranges.iter().any(|&(_, end)| end >= 128) {
            self.non_ascii = true;
        }
    }
}

fn compute_first_sets(
    atoms: &[Atom],
    char_classes: &[Vec<(u32, u32)>],
    ascii_classes: &[[u64; 2]],
) -> Vec<FirstSet> {
    let count = atoms.len();
    let mut sets = vec![FirstSet::default(); count];
    let mut changed = true;
    while changed {
        changed = false;
        for (id, atom) in atoms.iter().enumerate() {
            let mut next = FirstSet::default();
            match atom {
                Atom::Str(pattern) => {
                    if pattern.is_empty() {
                        next.empty = true;
                    } else {
                        let byte = pattern.as_bytes()[0];
                        if byte < 128 {
                            next.ascii[(byte >> 6) as usize] |= 1u64 << (byte & 63);
                        } else {
                            next.non_ascii = true;
                        }
                    }
                }
                Atom::CharClass(class) => {
                    if let (Some(ranges), Some(ascii)) = (
                        char_classes.get(*class),
                        ascii_classes.get(*class),
                    ) {
                        next.add_class(ranges, *ascii);
                    } else {
                        next.empty = true;
                    }
                }
                Atom::CharSeq(classes) => {
                    if let Some(&first) = classes.first() {
                        if let (Some(ranges), Some(ascii)) = (
                            char_classes.get(first),
                            ascii_classes.get(first),
                        ) {
                            next.add_class(ranges, *ascii);
                        } else {
                            next.empty = true;
                        }
                    } else {
                        next.empty = true;
                    }
                }
                Atom::Sequence(children) => {
                    let mut all_empty = true;
                    for &child in children {
                        if let Some(set) = sets.get(child) {
                            next.ascii[0] |= set.ascii[0];
                            next.ascii[1] |= set.ascii[1];
                            next.non_ascii |= set.non_ascii;
                            if set.empty {
                                continue;
                            }
                        }
                        all_empty = false;
                        break;
                    }
                    if children.is_empty() {
                        all_empty = true;
                    }
                    next.empty = all_empty;
                }
                Atom::Alternative(children) => {
                    for &child in children {
                        if let Some(set) = sets.get(child) {
                            next.ascii[0] |= set.ascii[0];
                            next.ascii[1] |= set.ascii[1];
                            next.non_ascii |= set.non_ascii;
                            next.empty |= set.empty;
                        }
                    }
                }
                Atom::Repetition { atom, min, .. } | Atom::LazyRepetition { atom, min, .. } => {
                    if let Some(set) = sets.get(*atom) {
                        next.ascii = set.ascii;
                        next.non_ascii = set.non_ascii;
                        next.empty = *min == 0 || set.empty;
                    }
                }
                Atom::Named { atom, .. }
                | Atom::Entity { atom }
                | Atom::Capture { atom, .. }
                | Atom::Scope { atom }
                | Atom::Ignore { atom }
                | Atom::Trivia { atom } => {
                    if let Some(set) = sets.get(*atom) {
                        next = *set;
                    }
                }
                Atom::Lookahead { .. }
                | Atom::LookbehindLiteral { .. }
                | Atom::LookbehindRegex { .. }
                | Atom::WordBoundary { .. }
                | Atom::Cut
                | Atom::StatePop { .. }
                | Atom::StatePeek { .. }
                | Atom::StateShift { .. }
                | Atom::StateInc { .. }
                | Atom::StateDec { .. }
                | Atom::StateCount { .. }
                | Atom::StateCopy { .. }
                | Atom::StateEq { .. }
                | Atom::StateMatch { .. } => {
                    next.empty = true;
                }
                Atom::StateSet { expr, .. } | Atom::StatePush { expr, .. } => match expr {
                    Some(expr) => {
                        if let Some(set) = sets.get(*expr) {
                            next = *set;
                        }
                    }
                    None => next.empty = true,
                },
                Atom::StateSwitch { arms, default, .. } => {
                    for (_, arm) in arms {
                        if let Some(set) = sets.get(*arm) {
                            next.ascii[0] |= set.ascii[0];
                            next.ascii[1] |= set.ascii[1];
                            next.non_ascii |= set.non_ascii;
                            next.empty |= set.empty;
                        }
                    }
                    if let Some(arm) = default {
                        if let Some(set) = sets.get(*arm) {
                            next.ascii[0] |= set.ascii[0];
                            next.ascii[1] |= set.ascii[1];
                            next.non_ascii |= set.non_ascii;
                            next.empty |= set.empty;
                        }
                    }
                }
            }
            if next != sets[id] {
                sets[id] = next;
                changed = true;
            }
        }
    }
    sets
}

// Compact open-addressed memo table for `(atom_id, pos, consume_all)` keys.
// Replaces a general-purpose HashMap in the parser's hottest lookup path.
thread_local! {
    static MEMO_POOL: RefCell<Vec<(Vec<u64>, Vec<u64>)>> = const { RefCell::new(Vec::new()) };
}

struct MemoTable {
    keys: Vec<u64>,
    values: Vec<u64>,
    mask: usize,
    len: usize,
}

impl Drop for MemoTable {
    fn drop(&mut self) {
        let keys = std::mem::take(&mut self.keys);
        let values = std::mem::take(&mut self.values);
        MEMO_POOL.with(|pool| {
            let mut pool = pool.borrow_mut();
            if pool.len() < 4 {
                pool.push((keys, values));
            }
        });
    }
}

impl MemoTable {
    fn with_capacity(capacity_hint: usize) -> Self {
        let capacity = capacity_hint
            .saturating_mul(2)
            .next_power_of_two()
            .clamp(64, 1 << 22);
        if let Some((mut keys, mut values)) = MEMO_POOL.with(|pool| pool.borrow_mut().pop()) {
            if keys.len() < capacity {
                keys.resize(capacity, 0);
                values.resize(capacity, 0);
            } else {
                keys.truncate(capacity);
                values.truncate(capacity);
                keys.fill(0);
                values.fill(0);
            }
            return Self {
                keys,
                values,
                mask: capacity - 1,
                len: 0,
            };
        }
        Self {
            keys: vec![0; capacity],
            values: vec![0; capacity],
            mask: capacity - 1,
            len: 0,
        }
    }

    fn hash(mut value: u64) -> u64 {
        value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn get(&self, key: u64) -> Option<Option<(usize, NodeId)>> {
        let mut index = (Self::hash(key) as usize) & self.mask;
        loop {
            let stored = self.keys[index];
            if stored == 0 {
                return None;
            }
            if stored == key {
                let packed = self.values[index];
                if packed == u64::MAX {
                    return Some(None);
                }
                let end = (packed & 0xffff_ffff) as usize;
                let node = (packed >> 32) as usize;
                return Some(Some((end, node)));
            }
            index = (index + 1) & self.mask;
        }
    }

    fn insert(&mut self, key: u64, value: Option<(usize, NodeId)>) {
        if (self.len + 1) * 10 >= self.keys.len() * 7 {
            self.grow();
        }
        let packed = match value {
            Some((end, node)) => {
                debug_assert!(end <= u32::MAX as usize && node <= u32::MAX as usize);
                ((node as u64) << 32) | end as u64
            }
            None => u64::MAX,
        };
        let mut index = (Self::hash(key) as usize) & self.mask;
        loop {
            let stored = self.keys[index];
            if stored == key {
                self.values[index] = packed;
                return;
            }
            if stored == 0 {
                self.keys[index] = key;
                self.values[index] = packed;
                self.len += 1;
                return;
            }
            index = (index + 1) & self.mask;
        }
    }

    fn grow(&mut self) {
        let new_capacity = (self.keys.len() * 2).min(1 << 23);
        let mut keys = vec![0u64; new_capacity];
        let mut values = vec![0u64; new_capacity];
        let mask = new_capacity - 1;
        for (index, &stored) in self.keys.iter().enumerate() {
            if stored == 0 {
                continue;
            }
            let mut slot = (Self::hash(stored) as usize) & mask;
            while keys[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            keys[slot] = stored;
            values[slot] = self.values[index];
        }
        self.keys = keys;
        self.values = values;
        self.mask = mask;
    }
}

fn memo_key(atom_id: usize, pos: usize, consume_all: bool) -> u64 {
    debug_assert!(atom_id < (1 << 31) && pos < (1 << 31));
    let packed = ((atom_id as u64) << 33) | ((pos as u64) << 1) | consume_all as u64;
    packed.wrapping_add(1)
}

/// Interned hash key: parsanol compares hash keys by string-pool index while
/// rendering them by text. Equal text may legitimately have distinct ids (its
/// `store_hash` does not populate the intern lookup), and the shape transform
/// observes that distinction.
#[derive(Clone, Debug)]
struct Key {
    id: usize,
    text: Rc<str>,
}

type NodeId = usize;

#[derive(Clone, Debug)]
enum NodeData {
    Nil,
    InputRef {
        offset: usize,
        length: usize,
        ops_start: u32,
        ops_len: u32,
    },
    Str(String),
    Array { start: u32, len: u32 },
    Hash { start: u32, len: u32 },
}

struct ArenaBuffers {
    nodes: Vec<NodeData>,
    array_items: Vec<NodeId>,
    hash_pairs: Vec<(Key, NodeId)>,
    intern_ops: Vec<(u32, u32)>,
}

thread_local! {
    static ARENA_POOL: RefCell<Vec<ArenaBuffers>> = const { RefCell::new(Vec::new()) };
}

/// Flat arena of parse-tree nodes: memo entries and transform results are
/// `NodeId` handles, so cache hits and tree rewrites never deep-clone nodes.
/// Array items and hash pairs live in contiguous side arenas, avoiding a heap
/// allocation for every sequence and named capture node. Buffers are recycled
/// per thread to avoid repeated large mmap/munmap churn.
#[derive(Default)]
struct AstArena {
    nodes: Vec<NodeData>,
    array_items: Vec<NodeId>,
    hash_pairs: Vec<(Key, NodeId)>,
    /// Pending parslet-transform intern operations attached to collapsed
    /// text-match nodes; replayed when the transform visits that node.
    intern_ops: Vec<(u32, u32)>,
}

impl Drop for AstArena {
    fn drop(&mut self) {
        self.nodes.clear();
        self.array_items.clear();
        self.hash_pairs.clear();
        self.intern_ops.clear();
        let buffers = ArenaBuffers {
            nodes: std::mem::take(&mut self.nodes),
            array_items: std::mem::take(&mut self.array_items),
            hash_pairs: std::mem::take(&mut self.hash_pairs),
            intern_ops: std::mem::take(&mut self.intern_ops),
        };
        ARENA_POOL.with(|pool| {
            let mut pool = pool.borrow_mut();
            if pool.len() < 4 {
                pool.push(buffers);
            }
        });
    }
}

impl AstArena {
    fn new() -> Self {
        Self::with_capacity(1024)
    }

    fn with_capacity(capacity: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(capacity),
            array_items: Vec::with_capacity(capacity),
            hash_pairs: Vec::with_capacity(capacity / 4),
            intern_ops: Vec::with_capacity(capacity / 4),
        }
    }

    fn for_input(input_len: usize) -> Self {
        let nodes = input_len
            .saturating_mul(5)
            .saturating_div(2)
            .clamp(256, 4_000_000);
        let items = input_len.saturating_mul(2).clamp(256, 4_000_000);
        let pairs = input_len
            .saturating_mul(3)
            .saturating_div(4)
            .clamp(64, 2_000_000);
        let ops = input_len
            .saturating_mul(2)
            .saturating_div(5)
            .clamp(32, 1_000_000);
        if let Some(buffers) = ARENA_POOL.with(|pool| pool.borrow_mut().pop()) {
            let mut arena = Self {
                nodes: buffers.nodes,
                array_items: buffers.array_items,
                hash_pairs: buffers.hash_pairs,
                intern_ops: buffers.intern_ops,
            };
            arena.ensure_capacity(nodes, items, pairs, ops);
            return arena;
        }
        Self {
            nodes: Vec::with_capacity(nodes),
            array_items: Vec::with_capacity(items),
            hash_pairs: Vec::with_capacity(pairs),
            intern_ops: Vec::with_capacity(ops),
        }
    }

    fn ensure_capacity(&mut self, nodes: usize, items: usize, pairs: usize, ops: usize) {
        if self.nodes.capacity() < nodes {
            self.nodes.reserve(nodes - self.nodes.len());
        }
        if self.array_items.capacity() < items {
            self.array_items.reserve(items - self.array_items.len());
        }
        if self.hash_pairs.capacity() < pairs {
            self.hash_pairs.reserve(pairs - self.hash_pairs.len());
        }
        if self.intern_ops.capacity() < ops {
            self.intern_ops.reserve(ops - self.intern_ops.len());
        }
    }

    fn alloc(&mut self, data: NodeData) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(data);
        id
    }

    fn alloc_array(&mut self, items: &[NodeId]) -> NodeId {
        let start = self.array_items.len() as u32;
        self.array_items.extend_from_slice(items);
        let len = items.len() as u32;
        self.alloc(NodeData::Array { start, len })
    }

    fn alloc_array_with_prefix(&mut self, first: NodeId, rest: &[NodeId]) -> NodeId {
        let start = self.array_items.len() as u32;
        self.array_items.push(first);
        self.array_items.extend_from_slice(rest);
        let len = rest.len() as u32 + 1;
        self.alloc(NodeData::Array { start, len })
    }

    fn alloc_hash(&mut self, pairs: &[(Key, NodeId)]) -> NodeId {
        let start = self.hash_pairs.len() as u32;
        self.hash_pairs.extend_from_slice(pairs);
        let len = pairs.len() as u32;
        self.alloc(NodeData::Hash { start, len })
    }

    fn alloc_single_hash(&mut self, key: Key, value: NodeId) -> NodeId {
        let start = self.hash_pairs.len() as u32;
        self.hash_pairs.push((key, value));
        self.alloc(NodeData::Hash { start, len: 1 })
    }

    fn get(&self, id: NodeId) -> &NodeData {
        &self.nodes[id]
    }

    #[inline]
    fn mark(&self) -> (usize, usize, usize, usize) {
        (
            self.nodes.len(),
            self.array_items.len(),
            self.hash_pairs.len(),
            self.intern_ops.len(),
        )
    }

    /// Discards transform-only nodes created while shaping one capture value.
    /// Raw parse-tree nodes precede every mark; interner state is retained.
    #[inline]
    fn rollback(&mut self, mark: (usize, usize, usize, usize)) {
        self.nodes.truncate(mark.0);
        self.array_items.truncate(mark.1);
        self.hash_pairs.truncate(mark.2);
        self.intern_ops.truncate(mark.3);
    }

    fn array(&self, start: u32, len: u32) -> &[NodeId] {
        let start = start as usize;
        &self.array_items[start..start + len as usize]
    }

    fn pairs(&self, start: u32, len: u32) -> &[(Key, NodeId)] {
        let start = start as usize;
        &self.hash_pairs[start..start + len as usize]
    }

    fn array_items(&self, node: NodeId) -> Option<&[NodeId]> {
        match self.get(node) {
            NodeData::Array { start, len } => Some(self.array(*start, *len)),
            _ => None,
        }
    }

    fn hash_pairs(&self, node: NodeId) -> Option<&[(Key, NodeId)]> {
        match self.get(node) {
            NodeData::Hash { start, len } => Some(self.pairs(*start, *len)),
            _ => None,
        }
    }
}

/// Minimal model of parsanol's `AstArena` string pool for key identity.
/// Only [`TrackedTexts`] need their pool state recorded; other matched text
/// never becomes a hash key, so recording it would only cost memory and time.
struct InternEntry {
    text: Rc<str>,
    /// `Some((id, offset))` once the text is interned with a shared identity;
    /// `None` for text only ever stored as a hash key.
    id_state: Option<(usize, usize)>,
}

struct Interner {
    next_id: usize,
    entries: Vec<InternEntry>,
    by_text: FastMap<String, u32>,
    by_ptr: FastMap<usize, u32>,
    tracked: Arc<TrackedTexts>,
    key_text_interned: bool,
}

impl Interner {
    fn new(tracked: Arc<TrackedTexts>, cache_enabled: bool) -> Self {
        Self {
            next_id: 0,
            entries: Vec::with_capacity(16),
            by_text: FastMap::with_capacity_and_hasher(16, FastBuild),
            by_ptr: FastMap::with_capacity_and_hasher(16, FastBuild),
            tracked,
            key_text_interned: !cache_enabled,
        }
    }

    #[inline]
    fn allocate(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    #[inline]
    pub(crate) fn allocate_fresh(&mut self) -> usize {
        self.allocate()
    }

    fn lookup_index(&mut self, text: &str, ptr_hint: bool) -> u32 {
        let ptr = text.as_ptr() as usize;
        if ptr_hint {
            if let Some(&index) = self.by_ptr.get(&ptr) {
                if self.entries[index as usize].text.as_ref() == text {
                    return index;
                }
            }
        }
        if let Some(&index) = self.by_text.get(text) {
            if ptr_hint {
                self.by_ptr.insert(ptr, index);
            }
            return index;
        }
        let index = self.entries.len() as u32;
        self.entries.push(InternEntry {
            text: Rc::from(text),
            id_state: None,
        });
        self.by_text.insert(text.to_string(), index);
        if ptr_hint {
            self.by_ptr.insert(ptr, index);
        }
        index
    }

    /// `string_pool` entry inserted by `store_hash`: not added to the intern
    /// lookup map.
    fn store_hash_key(&mut self, text: &str) -> Key {
        let index = self.lookup_index(text, true);
        let cached = self.entries[index as usize].text.clone();
        if let Some((id, _)) = self.entries[index as usize].id_state {
            return Key { id, text: cached };
        }
        let id = self.allocate();
        Key { id, text: cached }
    }

    fn key_state(&self, text: &str) -> Option<(Option<usize>, Rc<str>)> {
        let index = *self.by_text.get(text)?;
        let entry = &self.entries[index as usize];
        Some((entry.id_state.map(|(id, _)| id), entry.text.clone()))
    }

    fn intern_string_index(&mut self, text: &str) -> usize {
        if !self.tracked.contains(text) {
            return usize::MAX;
        }
        self.intern_string_index_tracked(text)
    }

    fn intern_string_index_tracked(&mut self, text: &str) -> usize {
        let index = self.lookup_index(text, false);
        if let Some((id, _)) = self.entries[index as usize].id_state {
            return id;
        }
        let id = self.allocate();
        self.entries[index as usize].id_state = Some((id, 0));
        if self.tracked.is_key_text(text) {
            self.key_text_interned = true;
        }
        id
    }

    fn intern_string(&mut self, arena: &mut AstArena, text: &str) -> NodeId {
        if self.tracked.contains(text) {
            self.intern_string_index_tracked(text);
        }
        arena.alloc(NodeData::Str(text.to_string()))
    }

    /// Applies exactly the interner-state update of `intern_string_with_offset`
    /// without allocating the (unused) transformed input-reference node.
    fn intern_with_offset(&mut self, text: &str, offset: usize) {
        if !self.tracked.contains(text) {
            return;
        }
        let index = self.lookup_index(text, false);
        if let Some((id, existing_offset)) = self.entries[index as usize].id_state {
            if existing_offset == offset {
                let _ = id;
                return;
            }
        }
        let id = self.allocate();
        self.entries[index as usize].id_state = Some((id, offset));
        if self.tracked.is_key_text(text) {
            self.key_text_interned = true;
        }
    }

    fn intern_string_with_offset(
        &mut self,
        arena: &mut AstArena,
        text: &str,
        offset: usize,
    ) -> NodeId {
        self.intern_with_offset(text, offset);
        arena.alloc(NodeData::InputRef {
            offset,
            length: text.len(),
            ops_start: 0,
            ops_len: 0,
        })
    }

    #[inline]
    fn keys_unique(&self) -> bool {
        !self.key_text_interned
    }
}

const MAX_RECURSION_DEPTH: usize = 1000;
const MAX_SCOPE_DEPTH: usize = 1000;

/// A PARG runtime-state slot value (the capture store's state subset).
#[derive(Clone, Debug)]
enum StateValue {
    Span { offset: usize, length: usize },
    Text(String),
    Stack(Vec<String>),
    Counter(i64),
}

/// Generational scoped state store mirroring parsanol's `CaptureState` undo
/// discipline: every write logs the previous value; scopes restore or commit
/// the log prefix.
#[derive(Default)]
struct StateStore {
    slots: std::collections::BTreeMap<String, StateValue>,
    log: Vec<(String, Option<StateValue>)>,
    scopes: Vec<usize>,
}

impl StateStore {
    fn push_scope(&mut self) -> Result<(), Error> {
        if self.scopes.len() >= MAX_SCOPE_DEPTH {
            return Err(Error::unsupported(
                "recursion-limit",
                format!("parser scope depth limit {MAX_SCOPE_DEPTH} exceeded"),
            ));
        }
        self.scopes.push(self.log.len());
        Ok(())
    }

    fn commit_scope(&mut self) {
        self.scopes.pop();
    }

    fn pop_scope(&mut self) {
        if let Some(start) = self.scopes.pop() {
            while self.log.len() > start {
                let (slot, previous) = self.log.pop().expect("logged write");
                match previous {
                    Some(value) => {
                        self.slots.insert(slot, value);
                    }
                    None => {
                        self.slots.remove(&slot);
                    }
                }
            }
        }
    }

    fn store(&mut self, slot: &str, value: StateValue) {
        let previous = self.slots.get(slot).cloned();
        self.log.push((slot.to_string(), previous));
        self.slots.insert(slot.to_string(), value);
    }

    fn get(&self, slot: &str) -> Option<&StateValue> {
        self.slots.get(slot)
    }

    fn state_text(&self, slot: &str, input: &str) -> Option<String> {
        match self.slots.get(slot)? {
            StateValue::Span { offset, length } => input
                .get(*offset..offset.saturating_add(*length))
                .map(str::to_string),
            StateValue::Text(text) => Some(text.clone()),
            StateValue::Stack(_) | StateValue::Counter(_) => None,
        }
    }

    /// Content signature of the visible state; used as the memo key for
    /// state-dependent atoms so backtracking converges to the same key.
    fn signature(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |value: u64| {
            hash ^= value;
            hash = hash.wrapping_mul(0x1000_0000_01B3);
        };
        for (slot, value) in &self.slots {
            for byte in slot.as_bytes() {
                mix(*byte as u64);
            }
            match value {
                StateValue::Span { offset, length } => {
                    mix(1);
                    mix(*offset as u64);
                    mix(*length as u64);
                }
                StateValue::Text(text) => {
                    mix(2);
                    mix(text.len() as u64);
                    for byte in text.as_bytes() {
                        mix(*byte as u64);
                    }
                }
                StateValue::Stack(items) => {
                    mix(3);
                    mix(items.len() as u64);
                    for item in items {
                        mix(item.len() as u64);
                        for byte in item.as_bytes() {
                            mix(*byte as u64);
                        }
                    }
                }
                StateValue::Counter(counter) => {
                    mix(4);
                    mix(*counter as u64);
                }
            }
            mix(0xff);
        }
        hash
    }
}

type MemoResult = Option<(usize, NodeId)>;
type MemoKey = (usize, usize, bool);
type DynMemoKey = (usize, usize, bool, u64);

#[derive(Clone, Debug)]
struct LazySpine {
    body: usize,
    min: usize,
    max: Option<usize>,
    tag: RepetitionTag,
    names: Vec<String>,
}

fn lazy_spine_for(atoms: &[Atom], atom_id: usize) -> Option<LazySpine> {
    let mut id = atom_id;
    let mut names: Vec<String> = Vec::new();
    for _ in 0..64 {
        match atoms.get(id)? {
            Atom::Entity { atom } => id = *atom,
            Atom::Named { name, atom } => {
                names.push(name.clone());
                id = *atom;
            }
            Atom::LazyRepetition {
                atom,
                min,
                max,
                maybe,
            } => {
                return Some(LazySpine {
                    body: *atom,
                    min: *min,
                    max: *max,
                    tag: if *maybe {
                        RepetitionTag::Maybe
                    } else {
                        RepetitionTag::Repetition
                    },
                    names,
                });
            }
            _ => return None,
        }
    }
    None
}

struct Parser<'a> {
    input: &'a str,
    atoms: &'a [Atom],
    memo_modes: &'a [u8],
    char_classes: &'a [Vec<(u32, u32)>],
    ascii_classes: &'a [[u64; 2]],
    lazy_spines: &'a [Option<LazySpine>],
    text_nodes: &'a [TextNode],
    dispatch: &'a [AtomDispatch],
    first_sets: &'a [FirstSet],
    named_slots: &'a [u32],
    named_cache: Vec<Option<(Option<usize>, Rc<str>)>>,
    named_cache_enabled: bool,
    text_enabled: bool,
    memo: MemoTable,
    dyn_memo: FastMap<DynMemoKey, MemoResult>,
    depth: usize,
    interner: Interner,
    arena: AstArena,
    sequence_tag: Option<NodeId>,
    repetition_tag: Option<NodeId>,
    maybe_tag: Option<NodeId>,
    state: StateStore,
    stateful: bool,
    item_stack: Vec<NodeId>,
    pending_ops: Vec<(u32, u32)>,
}

impl<'a> Parser<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        input: &'a str,
        atoms: &'a [Atom],
        memo_modes: &'a [u8],
        char_classes: &'a [Vec<(u32, u32)>],
        ascii_classes: &'a [[u64; 2]],
        lazy_spines: &'a [Option<LazySpine>],
        text: &'a TextProgram,
        dispatch: &'a [AtomDispatch],
        first_sets: &'a [FirstSet],
    ) -> Self {
        let memo_capacity = (input.len() / 8).clamp(64, 16_384);
        Self {
            input,
            atoms,
            memo_modes,
            char_classes,
            ascii_classes,
            lazy_spines,
            text_nodes: &text.nodes,
            dispatch,
            first_sets,
            named_slots: &text.named_slots,
            named_cache: vec![None; text.named_count],
            named_cache_enabled: text.enabled,
            text_enabled: text.enabled && input.len() <= u32::MAX as usize,
            memo: MemoTable::with_capacity(memo_capacity),
            dyn_memo: FastMap::with_capacity_and_hasher(16, FastBuild),
            depth: 0,
            interner: Interner::new(text.tracked.clone(), text.enabled),
            arena: AstArena::for_input(input.len()),
            sequence_tag: None,
            repetition_tag: None,
            maybe_tag: None,
            state: StateStore::default(),
            stateful: !memo_modes.is_empty(),
            item_stack: Vec::with_capacity(32),
            pending_ops: Vec::new(),
        }
    }

    fn memo_mode(&self, atom_id: usize) -> u8 {
        self.memo_modes.get(atom_id).copied().unwrap_or(0)
    }

    fn apply_consume_all(
        &self,
        result: Option<(usize, NodeId)>,
        consume_all: bool,
    ) -> Option<(usize, NodeId)> {
        match result {
            Some((end, _)) if consume_all && end != self.input.len() => None,
            other => other,
        }
    }

    fn tag_node(&mut self, tag: &'static str) -> NodeId {
        let cached = match tag {
            ":sequence" => self.sequence_tag,
            ":repetition" => self.repetition_tag,
            _ => self.maybe_tag,
        };
        if let Some(id) = cached {
            return id;
        }
        self.interner.intern_string_index(tag);
        let id = self.arena.alloc(NodeData::Str(tag.to_string()));
        match tag {
            ":sequence" => self.sequence_tag = Some(id),
            ":repetition" => self.repetition_tag = Some(id),
            _ => self.maybe_tag = Some(id),
        }
        id
    }

    fn nil_node(&mut self) -> NodeId {
        self.arena.alloc(NodeData::Nil)
    }

    fn parse(&mut self, root: usize) -> Result<Option<NodeId>, Error> {
        match self.match_atom(root, 0, true)? {
            Some((end, node)) if end == self.input.len() => Ok(Some(node)),
            _ => Ok(None),
        }
    }

    #[inline]
    fn match_atom(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        let Some(&dispatch) = self.dispatch.get(atom_id) else {
            return Err(Error::unsupported(
                "atom-index",
                format!("atom index {atom_id} is out of range"),
            ));
        };
        if dispatch.hops > 0 {
            let hops = dispatch.hops as usize;
            if self.depth + hops > MAX_RECURSION_DEPTH {
                return Err(Error::unsupported(
                    "recursion-limit",
                    format!("parser recursion limit {MAX_RECURSION_DEPTH} exceeded"),
                ));
            }
            self.depth += hops;
            let result = self.dispatch_match(dispatch, pos, consume_all);
            self.depth -= hops;
            return result;
        }
        self.dispatch_match(dispatch, pos, consume_all)
    }

    #[inline]
    fn dispatch_match(
        &mut self,
        dispatch: AtomDispatch,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        let atom_id = dispatch.target as usize;
        match dispatch.kind {
            DispatchKind::Text(root) => {
                if self.text_enabled {
                    let nodes = self.text_nodes;
                    if let Some(node) = nodes.get(root as usize) {
                        let simple: Option<usize> = match node {
                            TextNode::Class(class) => {
                                match self.class_end(*class as usize, pos) {
                                    Some(end)
                                        if !(consume_all && end != self.input.len()) =>
                                    {
                                        Some(end)
                                    }
                                    _ => None,
                                }
                            }
                            TextNode::Str(pattern) => {
                                match self.match_text_str(pattern, pos) {
                                    Some(end)
                                        if !(consume_all && end != self.input.len()) =>
                                    {
                                        Some(end)
                                    }
                                    _ => None,
                                }
                            }
                            TextNode::CharSet { ascii, ranges } => {
                                match charset_end_in(self.input, ascii, ranges, pos) {
                                    Some(end)
                                        if !(consume_all && end != self.input.len()) =>
                                    {
                                        Some(end)
                                    }
                                    _ => None,
                                }
                            }
                            TextNode::Classes(classes) => {
                                let mut current = pos;
                                let mut matched = true;
                                for &class in classes {
                                    match self.class_end(class as usize, current) {
                                        Some(end) => current = end,
                                        None => {
                                            matched = false;
                                            break;
                                        }
                                    }
                                }
                                if matched && !(consume_all && current != self.input.len()) {
                                    Some(current)
                                } else {
                                    None
                                }
                            }
                            _ => {
                                return self.match_text_root(root, pos, consume_all);
                            }
                        };
                        if let Some(end) = simple {
                            let node = self.arena.alloc(NodeData::InputRef {
                                offset: pos,
                                length: end - pos,
                                ops_start: 0,
                                ops_len: 0,
                            });
                            return Ok(Some((end, node)));
                        }
                        return Ok(None);
                    }
                    return self.match_text_root(root, pos, consume_all);
                }
                let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                Ok(self.apply_consume_all(raw, consume_all))
            }
            DispatchKind::Entity => {
                let target = dispatch.target as usize;
                self.match_atom(target, pos, consume_all)
            }
            DispatchKind::Named => {
                let atoms = self.atoms;
                let Some(Atom::Named { name, atom }) = atoms.get(atom_id) else {
                    let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                    return Ok(self.apply_consume_all(raw, consume_all));
                };
                let child = *atom;
                match self.match_atom(child, pos, consume_all)? {
                    Some((end, value)) => {
                        let key = self.named_hash_key(atom_id, name);
                        let node = self.arena.alloc_single_hash(key, value);
                        Ok(self.apply_consume_all(Some((end, node)), consume_all))
                    }
                    None => Ok(None),
                }
            }
            DispatchKind::Sequence => {
                let atoms = self.atoms;
                let Some(Atom::Sequence(children)) = atoms.get(atom_id) else {
                    let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                    return Ok(self.apply_consume_all(raw, consume_all));
                };
                if children.iter().any(|&child| self.lazy_spine(child).is_some()) {
                    let raw = self.match_sequence_lazy(children, pos, consume_all)?;
                    return Ok(self.apply_consume_all(raw, consume_all));
                }
                let stack_base = self.item_stack.len();
                let mut current = pos;
                let mut failed = false;
                for (index, &child) in children.iter().enumerate() {
                    let last = index + 1 == children.len();
                    match self.match_atom(child, current, consume_all && last) {
                        Ok(Some((end, node))) => {
                            self.item_stack.push(node);
                            current = end;
                        }
                        Ok(None) => {
                            failed = true;
                            break;
                        }
                        Err(error) => {
                            self.item_stack.truncate(stack_base);
                            return Err(error);
                        }
                    }
                }
                let result = if failed {
                    None
                } else {
                    let tag = self.tag_node(":sequence");
                    let items = &self.item_stack[stack_base..];
                    let node = self.arena.alloc_array_with_prefix(tag, items);
                    Some((current, node))
                };
                self.item_stack.truncate(stack_base);
                Ok(self.apply_consume_all(result, consume_all))
            }
            DispatchKind::Alternative => {
                let atoms = self.atoms;
                let Some(Atom::Alternative(children)) = atoms.get(atom_id) else {
                    let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                    return Ok(self.apply_consume_all(raw, consume_all));
                };
                let next_byte = self.input.as_bytes().get(pos).copied();
                for &child in children {
                    if let Some(first) = self.first_sets.get(child).copied() {
                        if first.excludes(next_byte) {
                            continue;
                        }
                    }
                    if let Some(value) = self.match_atom(child, pos, consume_all)? {
                        return Ok(self.apply_consume_all(Some(value), consume_all));
                    }
                }
                Ok(None)
            }
            DispatchKind::Repetition => {
                let atoms = self.atoms;
                let Some(Atom::Repetition {
                    atom,
                    min,
                    max,
                    maybe,
                }) = atoms.get(atom_id)
                else {
                    let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                    return Ok(self.apply_consume_all(raw, consume_all));
                };
                let tag = if *maybe {
                    RepetitionTag::Maybe
                } else {
                    RepetitionTag::Repetition
                };
                let raw = self.match_repetition(*atom, *min, *max, tag, pos, consume_all)?;
                Ok(self.apply_consume_all(raw, consume_all))
            }
            DispatchKind::UncachedApplied => {
                let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                Ok(self.apply_consume_all(raw, consume_all))
            }
            DispatchKind::Uncached => {
                self.match_atom_uncached(atom_id, pos, consume_all)
            }
            DispatchKind::DynMemo => {
                let signature = self.state.signature();
                let key = (atom_id, pos, consume_all, signature);
                if let Some(cached) = self.dyn_memo.get(&key).copied() {
                    return Ok(self.apply_consume_all(cached, consume_all));
                }
                let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                self.dyn_memo.insert(key, raw);
                Ok(self.apply_consume_all(raw, consume_all))
            }
            DispatchKind::Memo => {
                let key = memo_key(atom_id, pos, consume_all);
                if let Some(cached) = self.memo.get(key) {
                    return Ok(cached);
                }
                let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                let result = self.apply_consume_all(raw, consume_all);
                self.memo.insert(key, result);
                Ok(result)
            }
        }
    }

    fn match_text_root(
        &mut self,
        root: u32,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        let base = self.pending_ops.len();
        match self.match_text_node(root, pos, consume_all) {
            Ok(Some(end)) => {
                let ops_start = self.arena.intern_ops.len() as u32;
                let ops_len = (self.pending_ops.len() - base) as u32;
                let pending = &self.pending_ops[base..];
                self.arena.intern_ops.extend_from_slice(pending);
                self.pending_ops.truncate(base);
                let node = self.arena.alloc(NodeData::InputRef {
                    offset: pos,
                    length: end - pos,
                    ops_start,
                    ops_len,
                });
                Ok(Some((end, node)))
            }
            Ok(None) => {
                self.pending_ops.truncate(base);
                Ok(None)
            }
            Err(error) => {
                self.pending_ops.truncate(base);
                Err(error)
            }
        }
    }

    fn match_text_node(
        &mut self,
        node_id: u32,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<usize>, Error> {
        let nodes = self.text_nodes;
        let Some(node) = nodes.get(node_id as usize) else {
            return Ok(None);
        };
        let input_len = self.input.len();
        match node {
            TextNode::Str(pattern) => {
                let Some(end) = self.match_text_str(pattern, pos) else {
                    return Ok(None);
                };
                if consume_all && end != input_len {
                    return Ok(None);
                }
                Ok(Some(end))
            }
            TextNode::Class(class) => {
                let Some(end) = self.class_end(*class as usize, pos) else {
                    return Ok(None);
                };
                if consume_all && end != input_len {
                    return Ok(None);
                }
                Ok(Some(end))
            }
            TextNode::Classes(classes) => {
                let mut current = pos;
                for &class in classes {
                    let Some(end) = self.class_end(class as usize, current) else {
                        return Ok(None);
                    };
                    current = end;
                }
                if consume_all && current != input_len {
                    return Ok(None);
                }
                Ok(Some(current))
            }
            TextNode::CharSet { ascii, ranges } => {
                let Some(end) = charset_end_in(self.input, ascii, ranges, pos) else {
                    return Ok(None);
                };
                if consume_all && end != input_len {
                    return Ok(None);
                }
                Ok(Some(end))
            }
            TextNode::Entity(child) => {
                self.depth += 1;
                if self.depth > MAX_RECURSION_DEPTH {
                    self.depth -= 1;
                    return Err(Error::unsupported(
                        "recursion-limit",
                        format!("parser recursion limit {MAX_RECURSION_DEPTH} exceeded"),
                    ));
                }
                let result = self.match_text_node(*child, pos, consume_all);
                self.depth -= 1;
                result
            }
            TextNode::Seq(children) => {
                let base = self.pending_ops.len();
                let mut current = pos;
                for (index, &child) in children.iter().enumerate() {
                    let last = index + 1 == children.len();
                    let child_consume_all = consume_all && last;
                    let matched: Result<Option<usize>, Error> = match nodes.get(child as usize) {
                        Some(TextNode::Class(class)) => {
                            match self.class_end(*class as usize, current) {
                                Some(end) if !(child_consume_all && end != input_len) => {
                                    Ok(Some(end))
                                }
                                _ => Ok(None),
                            }
                        }
                        Some(TextNode::Str(pattern)) => {
                            match self.match_text_str(pattern, current) {
                                Some(end) if !(child_consume_all && end != input_len) => {
                                    Ok(Some(end))
                                }
                                _ => Ok(None),
                            }
                        }
                        Some(TextNode::CharSet { ascii, ranges }) => {
                            match charset_end_in(self.input, ascii, ranges, current) {
                                Some(end) if !(child_consume_all && end != input_len) => {
                                    Ok(Some(end))
                                }
                                _ => Ok(None),
                            }
                        }
                        Some(TextNode::Classes(classes)) => {
                            let mut local = current;
                            let mut matched = true;
                            for &class in classes {
                                match self.class_end(class as usize, local) {
                                    Some(end) => local = end,
                                    None => {
                                        matched = false;
                                        break;
                                    }
                                }
                            }
                            if matched && !(child_consume_all && local != input_len) {
                                Ok(Some(local))
                            } else {
                                Ok(None)
                            }
                        }
                        _ => self.match_text_node(child, current, child_consume_all),
                    };
                    match matched {
                        Ok(Some(end)) => current = end,
                        Ok(None) => {
                            self.pending_ops.truncate(base);
                            return Ok(None);
                        }
                        Err(error) => {
                            self.pending_ops.truncate(base);
                            return Err(error);
                        }
                    }
                }
                if children.len() > 1 {
                    self.pending_ops.push((pos as u32, current as u32));
                }
                Ok(Some(current))
            }
            TextNode::Alt(branches) => {
                for &branch in branches {
                    let base = self.pending_ops.len();
                    match self.match_text_node(branch, pos, consume_all) {
                        Ok(Some(end)) => return Ok(Some(end)),
                        Ok(None) => self.pending_ops.truncate(base),
                        Err(error) => {
                            self.pending_ops.truncate(base);
                            return Err(error);
                        }
                    }
                }
                Ok(None)
            }
            TextNode::Rep {
                body,
                min,
                max,
                maybe,
            } => {
                let base = self.pending_ops.len();
                let mut current = pos;
                let mut count = 0usize;
                let fast_body = match nodes.get(*body as usize) {
                    Some(TextNode::Class(class)) => Some((Some(*class), None)),
                    Some(TextNode::CharSet { ascii, ranges }) => {
                        Some((None, Some((*ascii, ranges.as_slice()))))
                    }
                    _ => None,
                };
                if let Some((class, charset)) = fast_body {
                    while max.is_none_or(|max_count| count < max_count) {
                        let next = if let Some(class) = class {
                            self.class_end(class as usize, current)
                        } else if let Some((ascii, ranges)) = charset {
                            charset_end_in(self.input, &ascii, ranges, current)
                        } else {
                            None
                        };
                        match next {
                            Some(end) => {
                                let progressed = end != current;
                                current = end;
                                count += 1;
                                if !progressed {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                } else {
                    while max.is_none_or(|max_count| count < max_count) {
                        match self.match_text_node(*body, current, false) {
                            Ok(Some(end)) => {
                                let progressed = end != current;
                                current = end;
                                count += 1;
                                if !progressed {
                                    break;
                                }
                            }
                            Ok(None) => break,
                            Err(error) => {
                                self.pending_ops.truncate(base);
                                return Err(error);
                            }
                        }
                    }
                }
                if count < *min {
                    self.pending_ops.truncate(base);
                    return Ok(None);
                }
                if consume_all && current != input_len {
                    self.pending_ops.truncate(base);
                    return Ok(None);
                }
                if !*maybe && count > 0 && current > pos {
                    self.pending_ops.push((pos as u32, current as u32));
                }
                Ok(Some(current))
            }
        }
    }

    fn match_text_str(&self, pattern: &str, pos: usize) -> Option<usize> {
        let bytes = self.input.as_bytes();
        let end = pos.checked_add(pattern.len())?;
        if end > bytes.len() || &bytes[pos..end] != pattern.as_bytes() {
            return None;
        }
        Some(end)
    }

    #[inline]
    fn class_end(&self, class_id: usize, pos: usize) -> Option<usize> {
        let ascii = self.ascii_classes.get(class_id)?;
        let bytes = self.input.as_bytes();
        if let Some(&byte) = bytes.get(pos) {
            if byte < 128 {
                return if (ascii[(byte >> 6) as usize] >> (byte & 63)) & 1 != 0 {
                    Some(pos + 1)
                } else {
                    None
                };
            }
        }
        let rest = self.input.get(pos..)?;
        let character = rest.chars().next()?;
        let code = character as u32;
        let ranges = self.char_classes.get(class_id)?;
        if ranges
            .iter()
            .any(|&(start, end)| start <= code && code <= end)
        {
            Some(pos + character.len_utf8())
        } else {
            None
        }
    }

    fn named_hash_key(&mut self, atom_id: usize, name: &str) -> Key {
        if !self.named_cache_enabled {
            return self.interner.store_hash_key(name);
        }
        let slot = self.named_slots.get(atom_id).copied().unwrap_or(u32::MAX);
        if slot == u32::MAX {
            return self.interner.store_hash_key(name);
        }
        let slot = slot as usize;
        if let Some((existing_id, cached)) = self.named_cache.get(slot).and_then(|value| value.clone())
        {
            let id = match existing_id {
                Some(id) => id,
                None => self.interner.allocate_fresh(),
            };
            return Key { id, text: cached };
        }
        let key = self.interner.store_hash_key(name);
        if let Some(state) = self.interner.key_state(name) {
            self.named_cache[slot] = Some(state);
        }
        key
    }

    fn match_atom_uncached(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        let atoms_slice = self.atoms;
        let atom = atoms_slice.get(atom_id).ok_or_else(|| {
            Error::unsupported(
                "atom-index",
                format!("atom index {atom_id} is out of range"),
            )
        })?;
        match atom {
            Atom::Str(pattern) => Ok(self.match_str(pattern, pos)),
            Atom::CharClass(class) => Ok(self.match_class(*class, pos)),
            Atom::CharSeq(classes) => Ok(self.match_class_seq(classes, pos)),
            Atom::Sequence(atoms) => {
                if atoms.iter().any(|&child| self.lazy_spine(child).is_some()) {
                    return self.match_sequence_lazy(atoms, pos, consume_all);
                }
                if self.stateful {
                    self.state.push_scope()?;
                }
                let stack_base = self.item_stack.len();
                let outcome = (|| -> Result<Option<(usize, NodeId)>, Error> {
                    let mut current = pos;
                    for (index, &child) in atoms.iter().enumerate() {
                        let last = index + 1 == atoms.len();
                        match self.match_atom(child, current, consume_all && last)? {
                            Some((end, node)) => {
                                self.item_stack.push(node);
                                current = end;
                            }
                            None => return Ok(None),
                        }
                    }
                    let tag = self.tag_node(":sequence");
                    let items = &self.item_stack[stack_base..];
                    let node = self.arena.alloc_array_with_prefix(tag, items);
                    Ok(Some((current, node)))
                })();
                self.item_stack.truncate(stack_base);
                if self.stateful {
                    match &outcome {
                        Ok(Some(_)) => self.state.commit_scope(),
                        _ => self.state.pop_scope(),
                    }
                }
                outcome
            }
            Atom::Alternative(atoms) => {
                let next_byte = self.input.as_bytes().get(pos).copied();
                for &child in atoms {
                    if let Some(first) = self.first_sets.get(child).copied() {
                        if first.excludes(next_byte) {
                            continue;
                        }
                    }
                    if self.stateful {
                        self.state.push_scope()?;
                    }
                    match self.match_atom(child, pos, consume_all) {
                        Ok(Some(result)) => {
                            if self.stateful {
                                self.state.commit_scope();
                            }
                            return Ok(Some(result));
                        }
                        Err(error) => {
                            if self.stateful {
                                self.state.pop_scope();
                            }
                            return Err(error);
                        }
                        Ok(None) => {
                            if self.stateful {
                                self.state.pop_scope();
                            }
                        }
                    }
                }
                Ok(None)
            }
            Atom::Repetition {
                atom,
                min,
                max,
                maybe,
            } => {
                let tag = if *maybe {
                    RepetitionTag::Maybe
                } else {
                    RepetitionTag::Repetition
                };
                self.match_repetition(*atom, *min, *max, tag, pos, consume_all)
            }
            Atom::LazyRepetition {
                atom, min, maybe, ..
            } => {
                let tag = if *maybe {
                    RepetitionTag::Maybe
                } else {
                    RepetitionTag::Repetition
                };
                self.match_repetition(*atom, *min, Some(*min), tag, pos, consume_all)
            }
            Atom::Named { name, atom } => match self.match_atom(*atom, pos, consume_all)? {
                Some((end, value)) => {
                    let key = self.named_hash_key(atom_id, name);
                    let node = self.arena.alloc_single_hash(key, value);
                    Ok(Some((end, node)))
                }
                None => Ok(None),
            },
            Atom::Entity { atom } => {
                self.depth += 1;
                if self.depth > MAX_RECURSION_DEPTH {
                    self.depth -= 1;
                    return Err(Error::unsupported(
                        "recursion-limit",
                        format!("parser recursion limit {MAX_RECURSION_DEPTH} exceeded"),
                    ));
                }
                let result = self.match_atom(*atom, pos, consume_all);
                self.depth -= 1;
                result
            }
            Atom::Lookahead { atom, positive } => {
                if self.stateful {
                    self.state.push_scope()?;
                }
                let inner = self.match_atom(*atom, pos, consume_all);
                if self.stateful {
                    self.state.pop_scope();
                }
                let inner = inner?;
                if inner.is_some() == *positive {
                    Ok(Some((pos, self.nil_node())))
                } else {
                    Ok(None)
                }
            }
            Atom::LookbehindLiteral {
                count,
                pattern,
                positive,
            } => {
                let matched = pos >= *count
                    && self
                        .input
                        .as_bytes()
                        .get(pos - *count..pos)
                        .is_some_and(|bytes| bytes == pattern.as_bytes());
                if matched == *positive {
                    Ok(Some((pos, self.nil_node())))
                } else {
                    Ok(None)
                }
            }
            Atom::LookbehindRegex { classes, positive } => {
                let matched = self.match_classes_ending_at(pos, classes);
                if matched == *positive {
                    Ok(Some((pos, self.nil_node())))
                } else {
                    Ok(None)
                }
            }
            Atom::WordBoundary { class, positive } => {
                let before = self
                    .input
                    .get(..pos)
                    .and_then(|prefix| prefix.chars().next_back())
                    .is_some_and(|character| self.class_matches_char(*class, character));
                let after = self
                    .input
                    .get(pos..)
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(|character| self.class_matches_char(*class, character));
                if (before != after) == *positive {
                    Ok(Some((pos, self.nil_node())))
                } else {
                    Ok(None)
                }
            }
            Atom::Capture { name, atom } => match self.match_atom(*atom, pos, consume_all)? {
                Some((end, node)) => {
                    self.state.store(
                        name,
                        StateValue::Span {
                            offset: pos,
                            length: end - pos,
                        },
                    );
                    Ok(Some((end, node)))
                }
                None => Ok(None),
            },
            Atom::Scope { atom } => {
                if self.stateful {
                    self.state.push_scope()?;
                }
                let result = self.match_atom(*atom, pos, consume_all);
                if self.stateful {
                    self.state.pop_scope();
                }
                result
            }
            Atom::Ignore { atom } => match self.match_atom(*atom, pos, consume_all)? {
                Some((end, _)) => Ok(Some((end, self.nil_node()))),
                None => Ok(None),
            },
            Atom::Trivia { atom } => match self.match_atom(*atom, pos, consume_all)? {
                Some((end, _)) => Ok(Some((end, self.nil_node()))),
                None => Ok(None),
            },
            Atom::Cut => Ok(Some((pos, self.nil_node()))),
            Atom::StateSet { slot, value, expr } => {
                if let Some(literal) = value {
                    self.state
                        .store(slot, StateValue::Text(literal.to_string()));
                    Ok(Some((pos, self.nil_node())))
                } else {
                    let expr = expr.ok_or_else(|| {
                        Error::unsupported(
                            "StateSet",
                            "StateSet carries neither a literal value nor an expression",
                        )
                    })?;
                    match self.match_atom(expr, pos, consume_all)? {
                        Some((end, node)) => {
                            let span = self
                                .input
                                .get(pos..end)
                                .ok_or_else(|| {
                                    Error::unsupported(
                                        "state-span",
                                        "StateSet expression ended outside the input",
                                    )
                                })?
                                .to_string();
                            self.state.store(slot, StateValue::Text(span));
                            Ok(Some((end, node)))
                        }
                        None => Ok(None),
                    }
                }
            }
            Atom::StatePush { slot, value, expr } => {
                let base = match self.state.get(slot).cloned() {
                    None => Vec::new(),
                    Some(StateValue::Stack(items)) => items,
                    Some(_) => return Ok(None),
                };
                if let Some(literal) = value {
                    let mut items = base;
                    items.push(literal.to_string());
                    self.state.store(slot, StateValue::Stack(items));
                    Ok(Some((pos, self.nil_node())))
                } else {
                    let expr = expr.ok_or_else(|| {
                        Error::unsupported(
                            "StatePush",
                            "StatePush carries neither a literal value nor an expression",
                        )
                    })?;
                    match self.match_atom(expr, pos, consume_all)? {
                        Some((end, node)) => {
                            let span = self
                                .input
                                .get(pos..end)
                                .ok_or_else(|| {
                                    Error::unsupported(
                                        "state-span",
                                        "StatePush expression ended outside the input",
                                    )
                                })?
                                .to_string();
                            let mut items = base;
                            items.push(span);
                            self.state.store(slot, StateValue::Stack(items));
                            Ok(Some((end, node)))
                        }
                        None => Ok(None),
                    }
                }
            }
            Atom::StatePop { slot } => Ok(self.state_stack_op(slot, pos, false, true)),
            Atom::StatePeek { slot } => Ok(self.state_stack_op(slot, pos, false, false)),
            Atom::StateShift { slot } => Ok(self.state_stack_op(slot, pos, true, true)),
            Atom::StateInc { slot } => self.state_counter(slot, 1, pos),
            Atom::StateDec { slot } => self.state_counter(slot, -1, pos),
            Atom::StateCount { slot, value } => {
                let current = match self.state.get(slot) {
                    None => 0i64,
                    Some(StateValue::Counter(current)) => *current,
                    Some(_) => return Ok(None),
                };
                if current == *value {
                    Ok(Some((pos, self.nil_node())))
                } else {
                    Ok(None)
                }
            }
            Atom::StateCopy { src, dst } => {
                let Some(value) = self.state.get(src).cloned() else {
                    return Ok(None);
                };
                self.state.store(dst, value);
                Ok(Some((pos, self.nil_node())))
            }
            Atom::StateEq { slot, value } => {
                let matched = self
                    .state
                    .state_text(slot, self.input)
                    .as_deref()
                    .is_some_and(|actual| actual == value.as_str());
                if matched {
                    Ok(Some((pos, self.nil_node())))
                } else {
                    Ok(None)
                }
            }
            Atom::StateMatch { slot, ascii } => {
                let Some(expected) = self.state.state_text(slot, self.input) else {
                    return Ok(None);
                };
                let bytes = self.input.as_bytes();
                let length = expected.len();
                let matched = if *ascii {
                    pos.checked_add(length)
                        .and_then(|end| bytes.get(pos..end))
                        .is_some_and(|actual| actual.eq_ignore_ascii_case(expected.as_bytes()))
                } else {
                    bytes
                        .get(pos..)
                        .is_some_and(|rest| rest.starts_with(expected.as_bytes()))
                };
                if matched {
                    let node = self.arena.alloc(NodeData::InputRef {
                        offset: pos,
                        length,
                        ops_start: 0,
                        ops_len: 0,
                    });
                    Ok(Some((pos + length, node)))
                } else {
                    Ok(None)
                }
            }
            Atom::StateSwitch {
                slot,
                arms,
                default,
            } => {
                let current = self.state.state_text(slot, self.input);
                let mut target = None;
                if let Some(current) = current.as_deref() {
                    for (value, atom) in arms {
                        if value == current {
                            target = Some(*atom);
                            break;
                        }
                    }
                }
                let target = target.or(*default);
                match target {
                    Some(atom) => self.match_atom(atom, pos, consume_all),
                    None => Ok(None),
                }
            }
        }
    }

    fn match_str(&mut self, pattern: &str, pos: usize) -> Option<(usize, NodeId)> {
        let bytes = self.input.as_bytes();
        let end = pos.checked_add(pattern.len())?;
        if end > bytes.len() || &bytes[pos..end] != pattern.as_bytes() {
            return None;
        }
        let node = self.arena.alloc(NodeData::InputRef {
            offset: pos,
            length: pattern.len(),
            ops_start: 0,
            ops_len: 0,
        });
        Some((end, node))
    }

    fn match_class(&mut self, class_id: usize, pos: usize) -> Option<(usize, NodeId)> {
        let end = self.class_end(class_id, pos)?;
        let node = self.arena.alloc(NodeData::InputRef {
            offset: pos,
            length: end - pos,
            ops_start: 0,
            ops_len: 0,
        });
        Some((end, node))
    }

    fn match_ranges(&mut self, ranges: &[(u32, u32)], pos: usize) -> Option<(usize, NodeId)> {
        let rest = self.input.get(pos..)?;
        let character = rest.chars().next()?;
        let code = character as u32;
        if !ranges
            .iter()
            .any(|&(start, end)| start <= code && code <= end)
        {
            return None;
        }
        let length = character.len_utf8();
        let node = self.arena.alloc(NodeData::InputRef {
            offset: pos,
            length,
            ops_start: 0,
            ops_len: 0,
        });
        Some((pos + length, node))
    }

    fn match_class_seq(&mut self, classes: &[usize], pos: usize) -> Option<(usize, NodeId)> {
        let mut current = pos;
        for &class_id in classes {
            current = self.class_end(class_id, current)?;
        }
        let node = self.arena.alloc(NodeData::InputRef {
            offset: pos,
            length: current - pos,
            ops_start: 0,
            ops_len: 0,
        });
        Some((current, node))
    }

    fn class_matches_char(&self, class_id: usize, character: char) -> bool {
        let code = character as u32;
        self.char_classes.get(class_id).is_some_and(|ranges| {
            ranges
                .iter()
                .any(|&(start, end)| start <= code && code <= end)
        })
    }

    fn match_classes_ending_at(&self, pos: usize, classes: &[usize]) -> bool {
        let Some(prefix) = self.input.get(..pos) else {
            return false;
        };
        let mut characters = prefix.chars().rev();
        for &class_id in classes.iter().rev() {
            let Some(character) = characters.next() else {
                return false;
            };
            if !self.class_matches_char(class_id, character) {
                return false;
            }
        }
        true
    }

    fn state_stack_op(
        &mut self,
        slot: &str,
        pos: usize,
        shift: bool,
        remove: bool,
    ) -> Option<(usize, NodeId)> {
        let items = match self.state.get(slot) {
            Some(StateValue::Stack(items)) if !items.is_empty() => items.clone(),
            _ => return None,
        };
        let expected = if shift {
            items.first()?.clone()
        } else {
            items.last()?.clone()
        };
        let rest = self.input.as_bytes().get(pos..)?;
        if !rest.starts_with(expected.as_bytes()) {
            return None;
        }
        let length = expected.len();
        if remove {
            let mut remaining = items;
            if shift {
                remaining.remove(0);
            } else {
                remaining.pop();
            }
            self.state.store(slot, StateValue::Stack(remaining));
        }
        let node = self.arena.alloc(NodeData::InputRef {
            offset: pos,
            length,
            ops_start: 0,
            ops_len: 0,
        });
        Some((pos + length, node))
    }

    fn state_counter(
        &mut self,
        slot: &str,
        delta: i64,
        pos: usize,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        let current = match self.state.get(slot) {
            None => 0i64,
            Some(StateValue::Counter(current)) => *current,
            Some(_) => return Ok(None),
        };
        let Some(next) = current.checked_add(delta) else {
            return Err(Error::unsupported(
                "state-counter-overflow",
                format!("state counter {slot:?} overflowed"),
            ));
        };
        self.state.store(slot, StateValue::Counter(next));
        Ok(Some((pos, self.nil_node())))
    }

    fn match_repetition(
        &mut self,
        atom: usize,
        min: usize,
        max: Option<usize>,
        tag: RepetitionTag,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        if self.stateful {
            self.state.push_scope()?;
        }
        let mut current = pos;
        let mut count = 0usize;
        let stack_base = self.item_stack.len();
        while max.is_none_or(|max_count| count < max_count) {
            if self.stateful {
                if let Err(error) = self.state.push_scope() {
                    self.state.pop_scope();
                    return Err(error);
                }
            }
            match self.match_atom(atom, current, false) {
                Ok(Some((end, node))) => {
                    if self.stateful {
                        self.state.commit_scope();
                    }
                    let progressed = end != current;
                    self.item_stack.push(node);
                    current = end;
                    count += 1;
                    if !progressed {
                        break;
                    }
                }
                Ok(None) => {
                    if self.stateful {
                        self.state.pop_scope();
                    }
                    break;
                }
                Err(error) => {
                    self.item_stack.truncate(stack_base);
                    if self.stateful {
                        self.state.pop_scope();
                        self.state.pop_scope();
                    }
                    return Err(error);
                }
            }
        }
        if count < min {
            self.item_stack.truncate(stack_base);
            if self.stateful {
                self.state.pop_scope();
            }
            return Ok(None);
        }
        if self.stateful {
            self.state.commit_scope();
        }
        if consume_all && current != self.input.len() {
            self.item_stack.truncate(stack_base);
            return Ok(None);
        }
        if tag == RepetitionTag::Maybe && count == 1 {
            let value = self.item_stack.pop().expect("one item");
            return Ok(Some((current, value)));
        }
        let tag_name = match tag {
            RepetitionTag::Repetition => ":repetition",
            RepetitionTag::Maybe => ":maybe",
        };
        let tag_node = self.tag_node(tag_name);
        let items = &self.item_stack[stack_base..];
        let node = self.arena.alloc_array_with_prefix(tag_node, items);
        self.item_stack.truncate(stack_base);
        Ok(Some((current, node)))
    }

    fn lazy_spine(&self, atom_id: usize) -> Option<&LazySpine> {
        self.lazy_spines.get(atom_id).and_then(Option::as_ref)
    }

    fn build_lazy_rep_value(&mut self, tag: RepetitionTag, items: &[NodeId]) -> NodeId {
        if tag == RepetitionTag::Maybe && items.len() == 1 {
            return items[0];
        }
        let tag_name = match tag {
            RepetitionTag::Repetition => ":repetition",
            RepetitionTag::Maybe => ":maybe",
        };
        let tag_node = self.tag_node(tag_name);
        self.arena.alloc_array_with_prefix(tag_node, items)
    }

    fn wrap_lazy_named(&mut self, names: &[String], mut value: NodeId) -> NodeId {
        for name in names.iter().rev() {
            let key = self.interner.store_hash_key(name);
            value = self.arena.alloc_single_hash(key, value);
        }
        value
    }

    fn match_sequence_lazy(
        &mut self,
        atoms: &[usize],
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        if self.stateful {
            self.state.push_scope()?;
        }
        let outcome = (|| -> Result<Option<(usize, NodeId)>, Error> {
            let Some((values, end_pos)) = self.match_lazy_range(atoms, 0, pos, consume_all)? else {
                return Ok(None);
            };
            let tag = self.tag_node(":sequence");
            let node = self.arena.alloc_array_with_prefix(tag, &values);
            Ok(Some((end_pos, node)))
        })();
        if self.stateful {
            match &outcome {
                Ok(Some(_)) => self.state.commit_scope(),
                _ => self.state.pop_scope(),
            }
        }
        outcome
    }

    fn match_lazy_range(
        &mut self,
        atoms: &[usize],
        idx: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(Vec<NodeId>, usize)>, Error> {
        if idx >= atoms.len() {
            if consume_all && pos != self.input.len() {
                return Ok(None);
            }
            return Ok(Some((Vec::new(), pos)));
        }
        if let Some(spine) = self.lazy_spine(atoms[idx]).cloned() {
            return self.match_lazy_element(atoms, idx, &spine, pos, consume_all);
        }
        let last = idx + 1 == atoms.len();
        let Some((end, node)) = self.match_atom(atoms[idx], pos, consume_all && last)? else {
            return Ok(None);
        };
        let Some((mut rest, end_pos)) = self.match_lazy_range(atoms, idx + 1, end, consume_all)?
        else {
            return Ok(None);
        };
        let mut values = Vec::with_capacity(rest.len() + 1);
        values.push(node);
        values.append(&mut rest);
        Ok(Some((values, end_pos)))
    }

    fn match_lazy_element(
        &mut self,
        atoms: &[usize],
        idx: usize,
        spine: &LazySpine,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(Vec<NodeId>, usize)>, Error> {
        let mut values: Vec<NodeId> = Vec::new();
        let mut positions: Vec<usize> = vec![pos];
        let mut zero_width_stopped = false;

        while values.len() < spine.min {
            let iteration_start = *positions.last().unwrap_or(&pos);
            if self.stateful {
                self.state.push_scope()?;
            }
            match self.match_atom(spine.body, iteration_start, false) {
                Ok(Some((end, node))) => {
                    if self.stateful {
                        self.state.commit_scope();
                    }
                    let progressed = end != iteration_start;
                    values.push(node);
                    positions.push(end);
                    if !progressed {
                        zero_width_stopped = true;
                        break;
                    }
                }
                Ok(None) => {
                    if self.stateful {
                        self.state.pop_scope();
                    }
                    return Ok(None);
                }
                Err(error) => {
                    if self.stateful {
                        self.state.pop_scope();
                    }
                    return Err(error);
                }
            }
        }
        if values.len() < spine.min {
            return Ok(None);
        }

        let mut k = values.len();
        loop {
            let rep_value = self.build_lazy_rep_value(spine.tag, &values);
            let wrapped = self.wrap_lazy_named(&spine.names, rep_value);
            let attempt_pos = positions[k];
            if self.stateful {
                self.state.push_scope()?;
            }
            match self.match_lazy_range(atoms, idx + 1, attempt_pos, consume_all) {
                Ok(Some((mut rest_values, end_pos))) => {
                    if self.stateful {
                        self.state.commit_scope();
                    }
                    let mut out = Vec::with_capacity(rest_values.len() + 1);
                    out.push(wrapped);
                    out.append(&mut rest_values);
                    return Ok(Some((out, end_pos)));
                }
                Ok(None) => {
                    if self.stateful {
                        self.state.pop_scope();
                    }
                }
                Err(error) => {
                    if self.stateful {
                        self.state.pop_scope();
                    }
                    return Err(error);
                }
            }

            if spine.max.is_some_and(|max| k >= max) {
                break;
            }
            if zero_width_stopped {
                break;
            }

            let prev = positions[k];
            if self.stateful {
                self.state.push_scope()?;
            }
            match self.match_atom(spine.body, prev, false) {
                Ok(Some((end, node))) => {
                    if self.stateful {
                        self.state.commit_scope();
                    }
                    let progressed = end != prev;
                    values.push(node);
                    positions.push(end);
                    k += 1;
                    if !progressed {
                        zero_width_stopped = true;
                    }
                }
                Ok(None) => {
                    if self.stateful {
                        self.state.pop_scope();
                    }
                    break;
                }
                Err(error) => {
                    if self.stateful {
                        self.state.pop_scope();
                    }
                    return Err(error);
                }
            }
        }
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// Parslet-compatible tree transformation (ported from parsanol's
// portable::parslet_transform; byte-compatible shape leaf extraction)
// ---------------------------------------------------------------------------

fn is_tag_node(arena: &AstArena, node: NodeId, input: &str) -> bool {
    match arena.get(node) {
        NodeData::Str(text) => text.starts_with(':'),
        NodeData::InputRef { offset, length, .. } => input
            .get(*offset..*offset + *length)
            .is_some_and(|text| text.starts_with(':')),
        _ => false,
    }
}

fn tag_equals(arena: &AstArena, node: NodeId, input: &str, expected: &str) -> bool {
    match arena.get(node) {
        NodeData::Str(text) => text == expected,
        NodeData::InputRef { offset, length, .. } => input
            .get(*offset..*offset + *length)
            .is_some_and(|text| text == expected),
        _ => false,
    }
}

fn is_tagged_with(arena: &AstArena, node: NodeId, tag: &str, input: &str) -> bool {
    if let Some(items) = arena.array_items(node) {
        if let Some(&first) = items.first() {
            return is_tag_node(arena, first, input) && tag_equals(arena, first, input, tag);
        }
    }
    false
}

fn is_empty_string_node(arena: &AstArena, node: NodeId) -> bool {
    match arena.get(node) {
        NodeData::InputRef { length, .. } => *length == 0,
        NodeData::Str(text) => text.is_empty(),
        _ => false,
    }
}

fn array_items_of(arena: &AstArena, node: NodeId) -> Option<&[NodeId]> {
    arena.array_items(node)
}

fn is_hash_with_key(arena: &AstArena, node: NodeId, key: &str) -> bool {
    arena
        .hash_pairs(node)
        .is_some_and(|pairs| pairs.len() == 1 && pairs[0].0.text.as_ref() == key)
}

fn all_items_hash_with_key(arena: &AstArena, items: &[NodeId], key: &str) -> bool {
    !items.is_empty() && items.iter().all(|&item| is_hash_with_key(arena, item, key))
}

fn get_single_key(arena: &AstArena, node: NodeId) -> Option<usize> {
    arena
        .hash_pairs(node)
        .and_then(|pairs| (pairs.len() == 1).then_some(pairs[0].0.id))
}

fn raw_value_is_absent_maybe(arena: &AstArena, value: NodeId, input: &str) -> bool {
    is_tagged_with(arena, value, ":maybe", input)
        && array_items_of(arena, value)
            .is_some_and(|items| items.iter().all(|&item| is_tag_node(arena, item, input)))
}

fn wrap_with_key(
    arena: &mut AstArena,
    interner: &mut Interner,
    key: &str,
    value: NodeId,
) -> NodeId {
    let key = interner.store_hash_key(key);
    arena.alloc_single_hash(key, value)
}

fn store_array_node(arena: &mut AstArena, items: &[NodeId]) -> NodeId {
    arena.alloc_array(items)
}

fn to_parslet_compatible(
    node: NodeId,
    input: &str,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    to_parslet_compatible_in(node, input, false, arena, interner)
}

fn execute_input_ops(
    arena: &AstArena,
    interner: &mut Interner,
    input: &str,
    ops_start: u32,
    ops_len: u32,
) {
    let start = ops_start as usize;
    let end = start + ops_len as usize;
    for index in start..end {
        let (span_start, span_end) = arena.intern_ops[index];
        let (span_start, span_end) = (span_start as usize, span_end as usize);
        if let Some(text) = input.get(span_start..span_end) {
            interner.intern_with_offset(text, span_start);
        }
    }
}

fn to_parslet_compatible_in(
    node: NodeId,
    input: &str,
    named: bool,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    enum Shape {
        Array(u32, u32),
        Hash(u32, u32),
    }
    let (shape, ops_start, ops_len) = match arena.get(node) {
        NodeData::Array { start, len } => (Some(Shape::Array(*start, *len)), 0, 0),
        NodeData::Hash { start, len } => (Some(Shape::Hash(*start, *len)), 0, 0),
        NodeData::InputRef {
            ops_start,
            ops_len,
            ..
        } => (None, *ops_start, *ops_len),
        _ => return node,
    };
    if ops_len > 0 {
        execute_input_ops(arena, interner, input, ops_start, ops_len);
        return node;
    }
    let Some(shape) = shape else {
        return node;
    };
    match shape {
        Shape::Array(start, len) => {
            let start = start as usize;
            let len = len as usize;
            let first = (len > 0).then(|| arena.array_items[start]);
            let first_is_tag = first.is_some_and(|first| is_tag_node(arena, first, input));
            let tag_is_maybe =
                first_is_tag && tag_equals(arena, first.expect("tag"), input, ":maybe");
            let tag_is_repetition =
                first_is_tag && tag_equals(arena, first.expect("tag"), input, ":repetition");
            let content_start = start + usize::from(first_is_tag);
            let content_len = len - usize::from(first_is_tag);
            if tag_is_maybe {
                if content_len == 0 {
                    return interner.intern_string(arena, "");
                }
                let item = arena.array_items[content_start];
                return to_parslet_compatible_in(item, input, false, arena, interner);
            }
            if tag_is_repetition {
                if content_len == 0 {
                    if named {
                        return store_array_node(arena, &[]);
                    }
                    return interner.intern_string(arena, "");
                }
                if content_len <= 8 {
                    let mut transformed = [0usize; 8];
                    for (slot, index) in (0..content_len).enumerate() {
                        let item = arena.array_items[content_start + index];
                        transformed[slot] =
                            to_parslet_compatible_in(item, input, false, arena, interner);
                    }
                    return flatten_repetition(
                        &transformed[..content_len],
                        input,
                        arena,
                        interner,
                    );
                }
                let mut transformed_items = Vec::with_capacity(content_len);
                for index in 0..content_len {
                    let item = arena.array_items[content_start + index];
                    transformed_items.push(to_parslet_compatible_in(
                        item, input, false, arena, interner,
                    ));
                }
                return flatten_repetition(&transformed_items, input, arena, interner);
            }
            if first_is_tag && content_len == 0 {
                return interner.intern_string(arena, "");
            }
            if content_len <= 8 {
                let mut transformed = [0usize; 8];
                for (slot, index) in (0..content_len).enumerate() {
                    let item = arena.array_items[content_start + index];
                    transformed[slot] =
                        to_parslet_compatible_in(item, input, false, arena, interner);
                }
                return flatten_sequence(&transformed[..content_len], input, arena, interner);
            }
            let mut transformed_items = Vec::with_capacity(content_len);
            for index in 0..content_len {
                let item = arena.array_items[content_start + index];
                transformed_items.push(to_parslet_compatible_in(
                    item, input, false, arena, interner,
                ));
            }
            flatten_sequence(&transformed_items, input, arena, interner)
        }
        Shape::Hash(start, len) => {
            let start = start as usize;
            let len = len as usize;
            // With unique key ids (no key text was interned), wrapping a
            // hash of input-reference values creates an observably identical
            // hash with fresh ids; reuse the original node after replaying
            // the collapsed-text interner operations.
            if interner.keys_unique() && len > 0 {
                let mut all_refs = true;
                for index in 0..len {
                    if !matches!(
                        arena.get(arena.hash_pairs[start + index].1),
                        NodeData::InputRef { .. }
                    ) {
                        all_refs = false;
                        break;
                    }
                }
                if all_refs {
                    for index in 0..len {
                        if let NodeData::InputRef {
                            ops_start, ops_len, ..
                        } = arena.get(arena.hash_pairs[start + index].1)
                        {
                            let (ops_start, ops_len) = (*ops_start, *ops_len);
                            if ops_len > 0 {
                                execute_input_ops(arena, interner, input, ops_start, ops_len);
                            }
                        }
                    }
                    return node;
                }
            }
            if len == 1 {
                let key_text = arena.hash_pairs[start].0.text.clone();
                let value = arena.hash_pairs[start].1;
                transform_single_key_hash(&key_text, value, input, arena, interner)
            } else {
                let pairs = arena.pairs(start as u32, len as u32).to_vec();
                transform_multi_key_hash(&pairs, input, arena, interner)
            }
        }
    }
}

fn flatten_repetition(
    items: &[NodeId],
    input: &str,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    if !items.is_empty() {
        let mut all_refs = true;
        let mut first_offset: Option<usize> = None;
        let mut next_expected = 0usize;
        let mut total_len = 0usize;
        for &item in items {
            match arena.get(item) {
                NodeData::InputRef { offset, length, .. } => {
                    let (offset, length) = (*offset, *length);
                    if first_offset.is_none() {
                        first_offset = Some(offset);
                        next_expected = offset;
                    }
                    if offset != next_expected {
                        all_refs = false;
                        break;
                    }
                    next_expected = offset + length;
                    total_len += length;
                }
                _ => {
                    all_refs = false;
                    break;
                }
            }
        }
        if all_refs {
            if let Some(offset) = first_offset {
                if let Some(text) = input.get(offset..offset + total_len) {
                    return interner.intern_string_with_offset(arena, text, offset);
                }
            }
        }
    }
    let mut flat: Vec<NodeId> = Vec::with_capacity(items.len());
    for &item in items {
        if let Some(nested) = arena.array_items(item) {
            flat.extend_from_slice(nested);
        } else {
            flat.push(item);
        }
    }
    if flat.is_empty() {
        return store_array_node(arena, &[]);
    }
    if flat
        .iter()
        .any(|&item| matches!(arena.get(item), NodeData::Hash { .. }))
    {
        let hashes: Vec<NodeId> = flat
            .into_iter()
            .filter(|&item| matches!(arena.get(item), NodeData::Hash { .. }))
            .collect();
        return store_array_node(arena, &hashes);
    }
    let mut string_parts: Vec<String> = Vec::with_capacity(flat.len());
    let mut first_input_offset: Option<usize> = None;
    let mut next_expected: Option<usize> = None;
    let mut contiguous = true;
    for &item in &flat {
        match arena.get(item) {
            NodeData::InputRef { offset, length, .. } => {
                let (offset, length) = (*offset, *length);
                if first_input_offset.is_none() {
                    first_input_offset = Some(offset);
                }
                if next_expected.is_some_and(|expected| expected != offset) {
                    contiguous = false;
                }
                next_expected = Some(offset + length);
                if let Some(text) = input.get(offset..offset + length) {
                    string_parts.push(text.to_string());
                }
            }
            NodeData::Str(text) => {
                if !text.starts_with(':') {
                    if !text.is_empty() {
                        contiguous = false;
                    }
                    string_parts.push(text.clone());
                }
            }
            _ => return store_array_node(arena, &flat),
        }
    }
    join_string_parts(
        arena,
        interner,
        &string_parts,
        first_input_offset,
        contiguous,
    )
}

fn join_string_parts(
    arena: &mut AstArena,
    interner: &mut Interner,
    string_parts: &[String],
    first_input_offset: Option<usize>,
    contiguous: bool,
) -> NodeId {
    if string_parts.len() == 1 {
        if let Some(offset) = first_input_offset {
            return interner.intern_string_with_offset(arena, &string_parts[0], offset);
        }
        return interner.intern_string(arena, &string_parts[0]);
    }
    let joined: String = string_parts.concat();
    match (contiguous, first_input_offset) {
        (true, Some(offset)) => interner.intern_string_with_offset(arena, &joined, offset),
        _ => interner.intern_string(arena, &joined),
    }
}

fn transform_single_key_hash(
    key: &str,
    value: NodeId,
    input: &str,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    if let NodeData::InputRef {
        ops_start, ops_len, ..
    } = arena.get(value)
    {
        let (ops_start, ops_len) = (*ops_start, *ops_len);
        if ops_len > 0 {
            execute_input_ops(arena, interner, input, ops_start, ops_len);
        }
        let stored = interner.store_hash_key(key);
        return arena.alloc_single_hash(stored, value);
    }
    if raw_value_is_absent_maybe(arena, value, input) {
        let nil = arena.alloc(NodeData::Nil);
        return wrap_with_key(arena, interner, key, nil);
    }
    let transformed = to_parslet_compatible_in(value, input, true, arena, interner);
    let is_tagged_repetition = is_tagged_with(arena, value, ":repetition", input);
    let is_raw_array_repetition = array_items_of(arena, value)
        .map(|items| {
            let content: Vec<NodeId> = items
                .iter()
                .filter(|&&item| !is_tag_node(arena, item, input))
                .copied()
                .collect();
            all_items_hash_with_key(arena, &content, key)
        })
        .unwrap_or(false);
    let is_empty_repetition = arena
        .array_items(value)
        .is_some_and(|items| items.is_empty());
    let is_transformed_repetition = array_items_of(arena, transformed)
        .map(|items| all_items_hash_with_key(arena, items, key))
        .unwrap_or(false);
    let is_repetition = is_tagged_repetition
        || is_raw_array_repetition
        || is_transformed_repetition
        || is_empty_repetition;
    if is_repetition {
        transform_repetition_value(arena, interner, key, transformed)
    } else if arena.array_items(transformed).is_some() {
        transform_array_value(arena, interner, key, transformed)
    } else {
        wrap_with_key(arena, interner, key, transformed)
    }
}

fn transform_repetition_value(
    arena: &mut AstArena,
    interner: &mut Interner,
    key: &str,
    transformed: NodeId,
) -> NodeId {
    let array_bounds = match arena.get(transformed) {
        NodeData::Array { start, len } => Some((*start as usize, *len as usize)),
        _ => None,
    };
    let replacement = if let Some((start, len)) = array_bounds {
        if len == 0 {
            Some(store_array_node(arena, &[]))
        } else {
            let mut all_hashes = true;
            for index in 0..len {
                let item = arena.array_items[start + index];
                if !matches!(arena.get(item), NodeData::Hash { .. }) {
                    all_hashes = false;
                    break;
                }
            }
            if all_hashes {
                None
            } else {
                let mut rewrapped = Vec::with_capacity(len);
                for index in 0..len {
                    let item = arena.array_items[start + index];
                    rewrapped.push(wrap_with_key(arena, interner, key, item));
                }
                Some(store_array_node(arena, &rewrapped))
            }
        }
    } else if is_empty_string_node(arena, transformed) {
        Some(store_array_node(arena, &[]))
    } else {
        None
    };
    let result = replacement.unwrap_or(transformed);
    wrap_with_key(arena, interner, key, result)
}

fn transform_array_value(
    arena: &mut AstArena,
    interner: &mut Interner,
    key: &str,
    transformed: NodeId,
) -> NodeId {
    let is_empty_array = arena
        .array_items(transformed)
        .is_some_and(|items| items.is_empty());
    let value = if is_empty_array {
        interner.intern_string(arena, "")
    } else {
        transformed
    };
    wrap_with_key(arena, interner, key, value)
}

fn transform_multi_key_hash(
    pairs: &[(Key, NodeId)],
    input: &str,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    let mut transformed_values: Vec<NodeId> = Vec::with_capacity(pairs.len());
    for (_, value) in pairs {
        let value = *value;
        let transformed_value = if raw_value_is_absent_maybe(arena, value, input) {
            arena.alloc(NodeData::Nil)
        } else {
            to_parslet_compatible_in(value, input, true, arena, interner)
        };
        transformed_values.push(transformed_value);
    }
    let out_pairs: Vec<(Key, NodeId)> = pairs
        .iter()
        .zip(transformed_values)
        .map(|((key, _), value)| (interner.store_hash_key(&key.text), value))
        .collect();
    arena.alloc_hash(&out_pairs)
}

fn count_keys_in_item(arena: &AstArena, item: NodeId, counts: &mut Vec<(usize, usize)>) {
    if let Some(pairs) = arena.hash_pairs(item) {
        for (key, _) in pairs {
            if let Some(entry) = counts.iter_mut().find(|(id, _)| *id == key.id) {
                entry.1 += 1;
            } else {
                counts.push((key.id, 1));
            }
        }
    } else if let Some(items) = arena.array_items(item) {
        for &nested in items {
            count_keys_in_item(arena, nested, counts);
        }
    }
}

thread_local! {
    static MERGE_SCRATCH: RefCell<Vec<(Key, NodeId)>> = const { RefCell::new(Vec::new()) };
}

fn flatten_sequence(
    items: &[NodeId],
    input: &str,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    if items.is_empty() {
        return store_array_node(arena, &[]);
    }
    if items
        .iter()
        .any(|&item| matches!(arena.get(item), NodeData::Array { .. } | NodeData::Nil))
    {
        return fold_sequence_ruby(items, input, arena, interner);
    }
    if items.len() == 1 {
        if matches!(arena.get(items[0]), NodeData::Hash { .. }) {
            return store_array_node(arena, items);
        }
        return items[0];
    }

    {
        let mut all_refs = true;
        let mut first_offset: Option<usize> = None;
        let mut next_expected = 0usize;
        let mut total_len = 0usize;
        for &item in items {
            match arena.get(item) {
                NodeData::InputRef { offset, length, .. } => {
                    let (offset, length) = (*offset, *length);
                    if first_offset.is_none() {
                        first_offset = Some(offset);
                        next_expected = offset;
                    }
                    if offset != next_expected {
                        all_refs = false;
                        break;
                    }
                    next_expected = offset + length;
                    total_len += length;
                }
                _ => {
                    all_refs = false;
                    break;
                }
            }
        }
        if all_refs {
            if let Some(offset) = first_offset {
                if let Some(text) = input.get(offset..offset + total_len) {
                    return interner.intern_string_with_offset(arena, text, offset);
                }
            }
        }
    }

    let unique_keys = interner.keys_unique();
    let mut hash_pairs_total = 0usize;
    let mut text_parts_total = 0usize;
    for &item in items {
        match arena.get(item) {
            NodeData::Hash { len, .. } => hash_pairs_total += *len as usize,
            NodeData::InputRef { .. } | NodeData::Str(_) => text_parts_total += 1,
            _ => {}
        }
    }
    if unique_keys && hash_pairs_total > 0 {
        // Hashes win over text parts below, so text is neither allocated nor
        // converted when any hash pair is present.
        let result = MERGE_SCRATCH.with(|scratch| {
            let mut merged = scratch.borrow_mut();
            merged.clear();
            if merged.capacity() < hash_pairs_total {
                merged.reserve(hash_pairs_total);
            }
            for &item in items {
                if let NodeData::Hash { start, len } = arena.get(item) {
                    let start = *start as usize;
                    let len = *len as usize;
                    for index in 0..len {
                        let (key, value) = &arena.hash_pairs[start + index];
                        merged.push((key.clone(), *value));
                    }
                }
            }
            arena.alloc_hash(&merged)
        });
        return result;
    }
    let has_repetition = if unique_keys {
        false
    } else {
        let mut key_counts: Vec<(usize, usize)> = Vec::new();
        for &item in items {
            count_keys_in_item(arena, item, &mut key_counts);
        }
        key_counts.iter().any(|&(_, count)| count > 1)
    };
    if has_repetition {
        let mut flat_items: Vec<NodeId> = Vec::new();
        for &item in items {
            if let Some(nested) = arena.array_items(item) {
                flat_items.extend_from_slice(nested);
            } else {
                flat_items.push(item);
            }
        }
        return store_array_node(arena, &flat_items);
    }

    let mut string_parts: Vec<String> = Vec::with_capacity(text_parts_total);
    let mut first_input_offset: Option<usize> = None;
    let mut next_expected: Option<usize> = None;
    let mut contiguous = true;
    let mut hash_count = 0usize;
    let mut total_items = 0usize;
    let mut merged_hash: Vec<(Key, NodeId)> = Vec::new();

    for &item in items {
        match arena.get(item) {
            NodeData::Hash { start, len } => {
                let start = *start as usize;
                let len = *len as usize;
                for index in 0..len {
                    let (key, value) = &arena.hash_pairs[start + index];
                    if unique_keys {
                        merged_hash.push((key.clone(), *value));
                    } else if let Some(position) = merged_hash
                        .iter()
                        .position(|(existing, _)| existing.id == key.id)
                    {
                        merged_hash[position] = (key.clone(), *value);
                    } else {
                        merged_hash.push((key.clone(), *value));
                    }
                }
                hash_count += 1;
                total_items += 1;
            }
            NodeData::InputRef { offset, length, .. } => {
                let (offset, length) = (*offset, *length);
                if first_input_offset.is_none() {
                    first_input_offset = Some(offset);
                }
                if next_expected.is_some_and(|expected| expected != offset) {
                    contiguous = false;
                }
                next_expected = Some(offset + length);
                if hash_pairs_total == 0 {
                    if let Some(text) = input.get(offset..offset + length) {
                        string_parts.push(text.to_string());
                    }
                }
                total_items += 1;
            }
            NodeData::Str(text) => {
                if hash_pairs_total == 0 && !text.starts_with(':') {
                    string_parts.push(text.clone());
                }
                total_items += 1;
            }
            NodeData::Array { .. } => {}
            NodeData::Nil => {}
        }
    }

    if !unique_keys && hash_count == total_items && hash_count > 1 {
        if let Some(first_key) = get_single_key(arena, items[0]) {
            let all_same_key = items
                .iter()
                .all(|&item| get_single_key(arena, item) == Some(first_key));
            if all_same_key {
                return store_array_node(arena, items);
            }
        }
    }

    if !merged_hash.is_empty() {
        return arena.alloc_hash(&merged_hash);
    }

    if !string_parts.is_empty() {
        return join_string_parts(
            arena,
            interner,
            &string_parts,
            first_input_offset,
            contiguous,
        );
    }

    if total_items == 0 {
        return store_array_node(arena, &[]);
    }

    if items.len() == 1 {
        items[0]
    } else {
        store_array_node(arena, items)
    }
}

fn fold_sequence_ruby(
    items: &[NodeId],
    input: &str,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    let mut acc: Option<NodeId> = None;
    for &item in items {
        if matches!(arena.get(item), NodeData::Nil) {
            continue;
        }
        if arena
            .array_items(item)
            .is_some_and(|items| items.is_empty())
        {
            continue;
        }
        acc = Some(match acc {
            None => item,
            Some(left) => merge_fold_ruby(left, item, input, arena, interner),
        });
    }
    match acc {
        Some(node) => node,
        None => interner.intern_string(arena, ""),
    }
}

fn is_stringlike_data(data: &NodeData) -> bool {
    match data {
        NodeData::InputRef { .. } => true,
        NodeData::Str(text) => !text.starts_with(':'),
        _ => false,
    }
}

fn stringlike_data_text(data: &NodeData, input: &str) -> (String, Option<usize>) {
    match data {
        NodeData::InputRef { offset, length, .. } => {
            let text = input
                .get(*offset..*offset + *length)
                .unwrap_or("")
                .to_string();
            (text, Some(*offset))
        }
        NodeData::Str(text) => (text.clone(), None),
        _ => (String::new(), None),
    }
}

fn merge_hash_pairs(
    left: &[(Key, NodeId)],
    right: &[(Key, NodeId)],
    unique_keys: bool,
) -> Vec<(Key, NodeId)> {
    let mut merged: Vec<(Key, NodeId)> = Vec::with_capacity(left.len() + right.len());
    merged.extend_from_slice(left);
    if unique_keys {
        merged.extend_from_slice(right);
        return merged;
    }
    for (key, value) in right {
        if let Some(position) = merged
            .iter()
            .position(|(existing, _)| existing.id == key.id)
        {
            merged[position] = (key.clone(), *value);
        } else {
            merged.push((key.clone(), *value));
        }
    }
    merged
}

fn merge_fold_ruby(
    left: NodeId,
    right: NodeId,
    input: &str,
    arena: &mut AstArena,
    interner: &mut Interner,
) -> NodeId {
    let left_data = arena.get(left).clone();
    let right_data = arena.get(right).clone();
    match (left_data, right_data) {
        (
            NodeData::Hash {
                start: left_start,
                len: left_len,
            },
            NodeData::Hash {
                start: right_start,
                len: right_len,
            },
        ) => {
            let left_pairs = arena.pairs(left_start, left_len).to_vec();
            let right_pairs = arena.pairs(right_start, right_len).to_vec();
            let unique_keys = interner.keys_unique();
            let merged = merge_hash_pairs(&left_pairs, &right_pairs, unique_keys);
            arena.alloc_hash(&merged)
        }
        (
            NodeData::Array {
                start: left_start,
                len: left_len,
            },
            NodeData::Array {
                start: right_start,
                len: right_len,
            },
        ) => {
            let mut items =
                Vec::with_capacity(left_len as usize + right_len as usize);
            items.extend_from_slice(arena.array(left_start, left_len));
            items.extend_from_slice(arena.array(right_start, right_len));
            arena.alloc_array(&items)
        }
        (
            NodeData::Hash {
                start: left_start,
                len: left_len,
            },
            NodeData::Array {
                start: right_start,
                len: right_len,
            },
        ) => {
            let left_pairs = arena.pairs(left_start, left_len).to_vec();
            let mut out = Vec::with_capacity(right_len as usize + 1);
            out.push(arena.alloc_hash(&left_pairs));
            out.extend_from_slice(arena.array(right_start, right_len));
            arena.alloc_array(&out)
        }
        (
            NodeData::Array {
                start: left_start,
                len: left_len,
            },
            NodeData::Hash {
                start: right_start,
                len: right_len,
            },
        ) => {
            let mut out = Vec::with_capacity(left_len as usize + 1);
            out.extend_from_slice(arena.array(left_start, left_len));
            let right_pairs = arena.pairs(right_start, right_len).to_vec();
            out.push(arena.alloc_hash(&right_pairs));
            arena.alloc_array(&out)
        }
        (left_data, right_data) => {
            let left_is_container =
                matches!(&left_data, NodeData::Hash { .. } | NodeData::Array { .. });
            let right_is_container =
                matches!(&right_data, NodeData::Hash { .. } | NodeData::Array { .. });
            let left_stringlike = is_stringlike_data(&left_data);
            let right_stringlike = is_stringlike_data(&right_data);
            if left_is_container && right_stringlike {
                return left;
            }
            if left_stringlike && right_is_container {
                return right;
            }
            if left_stringlike && right_stringlike {
                let (left_text, _) = stringlike_data_text(&left_data, input);
                let (right_text, _) = stringlike_data_text(&right_data, input);
                let left_ref = match &left_data {
                    NodeData::InputRef { offset, length, .. } => Some((*offset, *length)),
                    _ => None,
                };
                let right_ref = match &right_data {
                    NodeData::InputRef { offset, length, .. } => Some((*offset, *length)),
                    _ => None,
                };
                return match (left_ref, right_ref) {
                    (Some((left_offset, left_length)), Some((right_offset, _))) => {
                        let joined = format!("{left_text}{right_text}");
                        if left_offset + left_length == right_offset {
                            interner.intern_string_with_offset(arena, &joined, left_offset)
                        } else {
                            interner.intern_string(arena, &joined)
                        }
                    }
                    (Some(_), None) => left,
                    (None, Some(_)) => right,
                    (None, None) => {
                        let joined = format!("{left_text}{right_text}");
                        interner.intern_string(arena, &joined)
                    }
                };
            }
            if left_is_container {
                return left;
            }
            if right_is_container {
                return right;
            }
            right
        }
    }
}

// ---------------------------------------------------------------------------
// Leaf extraction and tokenization
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Leaf {
    offset: usize,
    length: usize,
    path: u32,
    capture: u32,
}

thread_local! {
    static LEAF_POOL: RefCell<Vec<Vec<Leaf>>> = const { RefCell::new(Vec::new()) };
}

struct LeafVec(Vec<Leaf>);

impl LeafVec {
    fn with_capacity(capacity: usize) -> Self {
        if let Some(mut vec) = LEAF_POOL.with(|pool| pool.borrow_mut().pop()) {
            if vec.capacity() < capacity {
                vec.reserve(capacity - vec.len());
            }
            return Self(vec);
        }
        Self(Vec::with_capacity(capacity))
    }

    fn from_vec(vec: Vec<Leaf>) -> Self {
        Self(vec)
    }
}

impl std::ops::Deref for LeafVec {
    type Target = Vec<Leaf>;
    fn deref(&self) -> &Vec<Leaf> {
        &self.0
    }
}

impl std::ops::DerefMut for LeafVec {
    fn deref_mut(&mut self) -> &mut Vec<Leaf> {
        &mut self.0
    }
}

impl Drop for LeafVec {
    fn drop(&mut self) {
        self.0.clear();
        let vec = std::mem::take(&mut self.0);
        LEAF_POOL.with(|pool| {
            let mut pool = pool.borrow_mut();
            if pool.len() < 4 {
                pool.push(vec);
            }
        });
    }
}

/// Interns capture paths once per unique (parent path, capture segment) pair
/// instead of rebuilding and hashing the dotted path string for every leaf.
/// Binding/embed lookup tables are resolved alongside path creation so leaf
/// classification is a pair of array reads precomputed per grammar path.
#[derive(Clone, Copy)]
struct PathDirectEntry {
    parent: u32,
    ptr: usize,
    segment: u32,
    path: u32,
}

const PATH_DIRECT_SLOTS: usize = 64;

struct PathState<'a> {
    spec: &'a LanguageSpec,
    direct: [PathDirectEntry; PATH_DIRECT_SLOTS],
    path_texts: Vec<Rc<str>>,
    path_ids: FastMap<String, u32>,
    path_transitions: FastMap<(u32, u32), u32>,
    path_binding: Vec<Option<usize>>,
    path_embed: Vec<Option<usize>>,
    segment_texts: Vec<Rc<str>>,
    segment_ids: FastMap<String, u32>,
    segment_ptr_ids: FastMap<usize, u32>,
    segment_binding: Vec<Option<usize>>,
    segment_embed: Vec<Option<usize>>,
    stack: Vec<(u32, u32)>,
}

impl<'a> PathState<'a> {
    fn new(spec: &'a LanguageSpec) -> Self {
        let mut state = Self {
            spec,
            direct: [PathDirectEntry {
                parent: u32::MAX,
                ptr: 0,
                segment: 0,
                path: 0,
            }; PATH_DIRECT_SLOTS],
            path_texts: Vec::with_capacity(16),
            path_ids: FastMap::with_capacity_and_hasher(16, FastBuild),
            path_transitions: FastMap::with_capacity_and_hasher(32, FastBuild),
            path_binding: Vec::with_capacity(16),
            path_embed: Vec::with_capacity(16),
            segment_texts: Vec::with_capacity(16),
            segment_ids: FastMap::with_capacity_and_hasher(16, FastBuild),
            segment_ptr_ids: FastMap::with_capacity_and_hasher(16, FastBuild),
            segment_binding: Vec::with_capacity(16),
            segment_embed: Vec::with_capacity(16),
            stack: Vec::with_capacity(8),
        };
        // Root path/segment id 0 represents the empty path and empty capture.
        state.path_texts.push(Rc::from(""));
        state.path_ids.insert(String::new(), 0);
        state.path_binding.push(spec.path_bindings.get("").copied());
        state.path_embed.push(spec.path_embeds.get("").copied());
        state.segment_texts.push(Rc::from(""));
        state.segment_ids.insert(String::new(), 0);
        state.segment_binding.push(spec.rule_bindings.get("").copied());
        state.segment_embed.push(spec.rule_embeds.get("").copied());
        state
    }

    fn intern_segment(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.segment_ids.get(text) {
            return id;
        }
        let id = self.segment_texts.len() as u32;
        self.segment_ids.insert(text.to_string(), id);
        self.segment_binding
            .push(self.spec.rule_bindings.get(text).copied());
        self.segment_embed
            .push(self.spec.rule_embeds.get(text).copied());
        self.segment_texts.push(Rc::from(text));
        id
    }

    fn push_inner(&mut self, text: &str, ptr: Option<usize>) {
        let ptr = ptr.unwrap_or(text.as_ptr() as usize);
        let parent_hint = self.stack.last().map(|&(_, path)| path).unwrap_or(0);
        let slot = ((parent_hint as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (ptr as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F))
            .wrapping_shr(58) as usize
            & (PATH_DIRECT_SLOTS - 1);
        let entry = self.direct[slot];
        if entry.parent == parent_hint && entry.ptr == ptr {
            self.stack.push((entry.segment, entry.path));
            return;
        }
        let cached = self.segment_ptr_ids.get(&ptr).copied();
        let seg_id = match cached {
            Some(id) => id,
            None => {
                let id = self.intern_segment(text);
                self.segment_ptr_ids.insert(ptr, id);
                id
            }
        };
        let parent = parent_hint;
        let transition = (parent, seg_id);
        let path_id = match self.path_transitions.get(&transition).copied() {
            Some(id) => id,
            None => {
                let joined: Rc<str> = if self.path_texts[parent as usize].is_empty() {
                    self.segment_texts[seg_id as usize].clone()
                } else {
                    let parent_text = &self.path_texts[parent as usize];
                    let segment_text = &self.segment_texts[seg_id as usize];
                    let mut joined =
                        String::with_capacity(parent_text.len() + 1 + segment_text.len());
                    joined.push_str(parent_text);
                    joined.push('.');
                    joined.push_str(segment_text);
                    Rc::from(joined)
                };
                let id = match self.path_ids.get(joined.as_ref()).copied() {
                    Some(id) => id,
                    None => {
                        let id = self.path_texts.len() as u32;
                        self.path_ids.insert(joined.to_string(), id);
                        self.path_binding
                            .push(self.spec.path_bindings.get(joined.as_ref()).copied());
                        self.path_embed
                            .push(self.spec.path_embeds.get(joined.as_ref()).copied());
                        self.path_texts.push(joined);
                        id
                    }
                };
                self.path_transitions.insert(transition, id);
                id
            }
        };
        self.direct[slot] = PathDirectEntry {
            parent,
            ptr,
            segment: seg_id,
            path: path_id,
        };
        self.stack.push((seg_id, path_id));
    }

    fn push_rc(&mut self, segment: &Rc<str>) {
        let ptr = Rc::as_ptr(segment) as *const u8 as usize;
        self.push_inner(segment.as_ref(), Some(ptr));
    }

    fn push_str(&mut self, segment: &str) {
        self.push_inner(segment, None);
    }

    fn pop(&mut self) {
        self.stack.pop();
    }

    fn current_path(&self) -> u32 {
        self.stack.last().map(|&(_, path)| path).unwrap_or(0)
    }

    fn current_capture(&self) -> u32 {
        self.stack.last().map(|&(segment, _)| segment).unwrap_or(0)
    }

    /// Lexicographic rank per interned path/capture, equivalent to comparing
    /// the string contents directly while sorting leaves.
    fn ranks(&self) -> (Vec<u32>, Vec<u32>) {
        fn rank_texts(texts: &[Rc<str>]) -> Vec<u32> {
            let mut order: Vec<u32> = (0..texts.len() as u32).collect();
            order.sort_by(|&left, &right| {
                texts[left as usize].cmp(&texts[right as usize])
            });
            let mut rank = vec![0u32; texts.len()];
            for (position, &id) in order.iter().enumerate() {
                rank[id as usize] = position as u32;
            }
            rank
        }
        (rank_texts(&self.path_texts), rank_texts(&self.segment_texts))
    }

    fn binding_for(&self, path: u32, capture: u32) -> (Arc<str>, &[String]) {
        let spec = self.spec;
        if let Some(index) = self.path_binding[path as usize] {
            let binding = &spec.bindings[index];
            return (Arc::clone(&spec.binding_roles[index]), &binding.modifiers);
        }
        if let Some(index) = self.segment_binding[capture as usize] {
            let binding = &spec.bindings[index];
            return (Arc::clone(&spec.binding_roles[index]), &binding.modifiers);
        }
        (
            Arc::clone(&spec.role_pool.default),
            &spec.default_binding_modifiers,
        )
    }

    fn embed_for(&self, path: u32, capture: u32) -> Option<&EmbedSpec> {
        let path_index = self.path_embed[path as usize];
        let rule_index = self.segment_embed[capture as usize];
        match (path_index, rule_index) {
            (None, None) => None,
            (Some(index), None) | (None, Some(index)) => self.spec.embeds.get(index),
            (Some(path_index), Some(rule_index)) => self.spec.embeds.get(path_index.min(rule_index)),
        }
    }
}

/// Walks the raw derivation the same way the interpreter's fast path does:
/// captures sharing a name in one flattened sequence all survive, while each
/// capture value is shaped in isolation before the parslet-compatible walk.
fn collect_captures(
    arena: &mut AstArena,
    interner: &mut Interner,
    node: NodeId,
    input: &str,
    path: &mut PathState<'_>,
    out: &mut Vec<Leaf>,
) {
    match arena.get(node) {
        NodeData::Hash { start, len } => {
            let start = *start as usize;
            let len = *len as usize;
            for index in 0..len {
                let value = arena.hash_pairs[start + index].1;
                if let NodeData::InputRef {
                    offset,
                    length,
                    ops_len: 0,
                    ..
                } = arena.get(value)
                {
                    let offset = *offset;
                    let length = *length;
                    path.push_rc(&arena.hash_pairs[start + index].0.text);
                    push_leaf(out, path, offset, length, input);
                    path.pop();
                    continue;
                }
                let mark = arena.mark();
                let key = arena.hash_pairs[start + index].0.clone();
                let shaped = to_parslet_compatible(value, input, arena, interner);
                path.push_rc(&key.text);
                match arena.get(shaped) {
                    NodeData::InputRef { offset, length, .. } => {
                        push_leaf(out, path, *offset, *length, input);
                    }
                    _ => collect_leaves(arena, shaped, input, path, out),
                }
                path.pop();
                arena.rollback(mark);
            }
        }
        NodeData::Array { start, len } => {
            let start = *start as usize;
            let len = *len as usize;
            for index in 0..len {
                let item = arena.array_items[start + index];
                if is_tag_node(arena, item, input) {
                    continue;
                }
                collect_captures(arena, interner, item, input, path, out);
            }
        }
        _ => {}
    }
}

fn push_leaf(
    out: &mut Vec<Leaf>,
    path: &PathState<'_>,
    offset: usize,
    length: usize,
    input: &str,
) {
    let value_len = input.get(offset..offset + length).map_or(0, str::len);
    out.push(Leaf {
        offset,
        length: value_len,
        path: path.current_path(),
        capture: path.current_capture(),
    });
}

fn collect_leaves(
    arena: &AstArena,
    node: NodeId,
    input: &str,
    path: &mut PathState<'_>,
    out: &mut Vec<Leaf>,
) {
    match arena.get(node) {
        NodeData::InputRef { offset, length, .. } => {
            push_leaf(out, path, *offset, *length, input);
        }
        NodeData::Array { start, len } => {
            let start = *start as usize;
            let len = *len as usize;
            for index in 0..len {
                let item = arena.array_items[start + index];
                if let NodeData::InputRef { offset, length, .. } = arena.get(item) {
                    push_leaf(out, path, *offset, *length, input);
                } else {
                    collect_leaves(arena, item, input, path, out);
                }
            }
        }
        NodeData::Hash { start, len } => {
            let start = *start as usize;
            let len = *len as usize;
            if len == 1 {
                let value = arena.hash_pairs[start].1;
                path.push_rc(&arena.hash_pairs[start].0.text);
                if let NodeData::InputRef { offset, length, .. } = arena.get(value) {
                    push_leaf(out, path, *offset, *length, input);
                } else {
                    collect_leaves(arena, value, input, path, out);
                }
                path.pop();
                return;
            }
            if len <= 16 {
                let mut entries: [Option<(&str, NodeId)>; 16] = [None; 16];
                let mut count = 0usize;
                for (key, value) in arena.pairs(start as u32, len as u32) {
                    let text: &str = &key.text;
                    if let Some(existing) = entries[..count]
                        .iter_mut()
                        .find(|slot| slot.is_some_and(|(name, _)| name == text))
                    {
                        *existing = Some((text, *value));
                    } else {
                        entries[count] = Some((text, *value));
                        count += 1;
                    }
                }
                for index in 1..count {
                    let mut cursor = index;
                    while cursor > 0 {
                        let left = entries[cursor - 1].expect("filled").0;
                        let right = entries[cursor].expect("filled").0;
                        if left <= right {
                            break;
                        }
                        entries.swap(cursor - 1, cursor);
                        cursor -= 1;
                    }
                }
                for slot in &entries[..count] {
                    let (key, value) = slot.expect("filled");
                    path.push_str(key);
                    match arena.get(value) {
                        NodeData::InputRef { offset, length, .. } => {
                            push_leaf(out, path, *offset, *length, input);
                        }
                        _ => collect_leaves(arena, value, input, path, out),
                    }
                    path.pop();
                }
                return;
            }
            let mut map: std::collections::BTreeMap<&str, NodeId> =
                std::collections::BTreeMap::new();
            for (key, value) in arena.pairs(start as u32, len as u32) {
                let text: &str = &key.text;
                map.insert(text, *value);
            }
            for (key, value) in map {
                path.push_str(key);
                match arena.get(value) {
                    NodeData::InputRef { offset, length, .. } => {
                        push_leaf(out, path, *offset, *length, input);
                    }
                    _ => collect_leaves(arena, value, input, path, out),
                }
                path.pop();
            }
        }
        NodeData::Nil | NodeData::Str(_) => {}
    }
}

struct LineIndex {
    starts: Vec<usize>,
    len: usize,
    ascii: bool,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut starts = vec![0usize];
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(index + 1);
            }
        }
        Self {
            starts,
            len: text.len(),
            ascii: text.is_ascii(),
        }
    }

    fn position_of(&self, text: &str, offset: usize) -> (usize, usize) {
        let mut clamped = offset.min(self.len);
        while clamped > 0 && !text.is_char_boundary(clamped) {
            clamped -= 1;
        }
        let line = match self.starts.binary_search(&clamped) {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        };
        let start = self.starts[line];
        let character = if self.ascii {
            clamped - start
        } else {
            text.get(start..clamped).unwrap_or("").chars().count()
        };
        (line, character)
    }
}

/// Hierarchical bit coverage over input offsets: level 0 holds one bit per
/// byte, each higher level marks non-zero words of the level below. Range
/// overlap checks and updates run in O(log_64(input)) with no per-interval
/// allocation or shifting.
struct CoverageBits {
    levels: Vec<Vec<u64>>,
}

impl CoverageBits {
    fn new(bit_len: usize) -> Self {
        let mut levels = Vec::new();
        if bit_len == 0 {
            levels.push(Vec::new());
            return Self { levels };
        }
        levels.push(vec![0u64; (bit_len + 63) / 64]);
        while levels.last().map_or(0, Vec::len) > 1 {
            let words = levels[levels.len() - 1].len();
            levels.push(vec![0u64; (words + 63) / 64]);
        }
        Self { levels }
    }

    fn range_any(&self, start: usize, end: usize) -> bool {
        if start >= end {
            return false;
        }
        any_range(&self.levels, 0, start, end)
    }

    fn set_range(&mut self, start: usize, end: usize) {
        if start < end {
            set_range_levels(&mut self.levels, 0, start, end);
        }
    }
}

#[inline]
fn span_mask(start: usize, end: usize) -> u64 {
    let low = start & 63;
    let high = ((end - 1) & 63) + 1;
    if high >= 64 {
        !0u64 << low
    } else {
        ((1u64 << high) - 1) & (!0u64 << low)
    }
}

#[inline]
fn end_mask(end: usize) -> u64 {
    let high = end & 63;
    if high == 0 {
        !0u64
    } else {
        (1u64 << high) - 1
    }
}

fn any_range(levels: &[Vec<u64>], level: usize, start: usize, end: usize) -> bool {
    let words = &levels[level];
    let first = start >> 6;
    let last = (end - 1) >> 6;
    if first == last {
        return words[first] & span_mask(start, end) != 0;
    }
    if words[first] >> (start & 63) != 0 {
        return true;
    }
    if words[last] & end_mask(end) != 0 {
        return true;
    }
    let inner_start = first + 1;
    let inner_end = last;
    if inner_start >= inner_end {
        return false;
    }
    if level + 1 < levels.len() {
        any_range(levels, level + 1, inner_start, inner_end)
    } else {
        (inner_start..inner_end).any(|index| words[index] != 0)
    }
}

/// Sets bits in `[start, end)`, which the caller guarantees are all clear.
fn set_range_levels(levels: &mut [Vec<u64>], level: usize, start: usize, end: usize) {
    let words = &mut levels[level];
    let first = start >> 6;
    let last = (end - 1) >> 6;
    if first == last {
        let old = words[first];
        words[first] = old | span_mask(start, end);
        if old == 0 && level + 1 < levels.len() {
            set_range_levels(levels, level + 1, first, first + 1);
        }
        return;
    }
    let old_first = words[first];
    words[first] = old_first | (!0u64 << (start & 63));
    let old_last = words[last];
    words[last] = old_last | end_mask(end);
    let middle_start = first + 1;
    let middle_end = last;
    for index in middle_start..middle_end {
        words[index] = !0u64;
    }
    if level + 1 < levels.len() {
        if old_first == 0 {
            set_range_levels(levels, level + 1, first, first + 1);
        }
        if old_last == 0 {
            set_range_levels(levels, level + 1, last, last + 1);
        }
        if middle_start < middle_end {
            set_range_levels(levels, level + 1, middle_start, middle_end);
        }
    }
}

fn resolve_overlaps(
    mut leaves: LeafVec,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
    base_offset: usize,
    path_rank: &[u32],
    segment_rank: &[u32],
) -> LeafVec {
    // Common case: the leaves are pairwise disjoint (no duplicate or nested
    // spans). Ordering by offset and verifying disjointness in one pass
    // returns the exact same result as the shortest-span greedy algorithm
    // (nothing can be dropped), skipping the length ordering and coverage
    // bitset. Any zero-length, out-of-bounds, or overlapping leaf falls
    // through to the full algorithm.
    if !leaves.0.windows(2).all(|pair| pair[0].offset <= pair[1].offset) {
        let max_offset = leaves.0.iter().map(|leaf| leaf.offset).max().unwrap_or(0);
        if max_offset <= input.len() && input.len() <= 4 * 1024 * 1024 {
            let mut counts = vec![0u32; max_offset + 2];
            for leaf in &leaves.0 {
                counts[leaf.offset + 1] += 1;
            }
            let mut total = 0u32;
            for count in &mut counts {
                total += *count;
                *count = total;
            }
            let mut sorted = vec![
                Leaf {
                    offset: 0,
                    length: 0,
                    path: 0,
                    capture: 0,
                };
                leaves.0.len()
            ];
            for leaf in &leaves.0 {
                let position = counts[leaf.offset] as usize;
                sorted[position] = *leaf;
                counts[leaf.offset] += 1;
            }
            leaves.0 = sorted;
        } else {
            leaves.sort_unstable_by_key(|leaf| leaf.offset);
        }
    }
    {
        let mut disjoint = true;
        let mut max_end = 0usize;
        for leaf in leaves.0.iter() {
            if leaf.length == 0 || leaf.offset + leaf.length > input.len() {
                disjoint = false;
                break;
            }
            if leaf.offset < max_end {
                disjoint = false;
                break;
            }
            max_end = leaf.offset + leaf.length;
        }
        if disjoint {
            return leaves;
        }
    }
    leaves.sort_unstable_by(|a, b| {
        (
            a.offset,
            a.length,
            path_rank[a.path as usize],
            segment_rank[a.capture as usize],
        )
            .cmp(&(
                b.offset,
                b.length,
                path_rank[b.path as usize],
                segment_rank[b.capture as usize],
            ))
    });
    let mut deduped: Vec<Leaf> = Vec::with_capacity(leaves.len());
    for index in 0..leaves.len() {
        let leaf = leaves.0[index];
        if leaf.length == 0 {
            continue;
        }
        if leaf.offset + leaf.length > input.len() {
            diagnostics.push(new_diagnostic(
                "invalid-span",
                "warning",
                "parser produced a span outside the input".to_string(),
                Some(leaf.offset + base_offset),
            ));
            continue;
        }
        let duplicate = deduped.last().is_some_and(|existing| {
            existing.offset == leaf.offset && existing.length == leaf.length
        });
        if !duplicate {
            deduped.push(leaf);
        }
    }
    // `deduped` is ordered by offset (then length), and after dedup every
    // `(offset, length)` pair is unique, so stable length bucketing yields
    // the exact `(length, offset, path)` order of the original comparison sort
    // without sorting: within a bucket offsets stay ascending.
    let mut bucket_index: FastMap<usize, usize> =
        FastMap::with_capacity_and_hasher(16, FastBuild);
    let mut buckets: Vec<(usize, Vec<Leaf>)> = Vec::new();
    for leaf in deduped {
        match bucket_index.get(&leaf.length).copied() {
            Some(index) => buckets[index].1.push(leaf),
            None => {
                bucket_index.insert(leaf.length, buckets.len());
                buckets.push((leaf.length, vec![leaf]));
            }
        }
    }
    buckets.sort_unstable_by_key(|(length, _)| *length);
    let mut accepted: Vec<Leaf> = Vec::with_capacity(leaves_estimate(&buckets));
    let mut coverage = CoverageBits::new(input.len());
    for (_, bucket) in buckets {
        for leaf in bucket {
            let start = leaf.offset;
            let end = leaf.offset + leaf.length;
            if coverage.range_any(start, end) {
                continue;
            }
            coverage.set_range(start, end);
            accepted.push(leaf);
        }
    }
    accepted.sort_unstable_by_key(|a| (a.offset, a.length));
    LeafVec::from_vec(accepted)
}

fn leaves_estimate(buckets: &[(usize, Vec<Leaf>)]) -> usize {
    buckets.iter().map(|(_, bucket)| bucket.len()).sum()
}

fn push_gap(
    out: &mut Vec<Token>,
    start: usize,
    end: usize,
    input: &str,
    parsed_ok: bool,
    roles: &RolePool,
    defaults: &DefaultsSpec,
    base_offset: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if end <= start {
        return;
    }
    let Some(text) = input.get(start..end) else {
        return;
    };
    let mut recovered_modifiers: Option<Vec<String>> = None;
    let mut run_start = 0usize;
    let mut run_whitespace: Option<bool> = None;
    let push_run = |out: &mut Vec<Token>,
                        diagnostics: &mut Vec<Diagnostic>,
                        recovered_modifiers: &mut Option<Vec<String>>,
                        run_start: usize,
                        run_end: usize,
                        whitespace: bool| {
        if run_end <= run_start {
            return;
        }
        let (role, modifiers): (Arc<str>, Vec<String>) = if whitespace {
            (
                Arc::clone(&roles.whitespace),
                defaults.modifiers.clone(),
            )
        } else if parsed_ok {
            diagnostics.push(Diagnostic {
                code: "unparsed-region".to_string(),
                severity: "warning".to_string(),
                message: "grammar parse left a non-whitespace span uncovered (unparsed); check for duplicate capture names across nested scopes".to_string(),
                offset: Some(start + run_start + base_offset),
                end_offset: Some(start + run_end + base_offset),
                ..Diagnostic::default()
            });
            (Arc::clone(&roles.unparsed), defaults.modifiers.clone())
        } else {
            let recovered = recovered_modifiers.get_or_insert_with(|| {
                let mut modifiers = defaults.modifiers.clone();
                if !modifiers.iter().any(|value| value == "recovered") {
                    modifiers.push("recovered".to_string());
                    modifiers.sort();
                }
                modifiers
            });
            (Arc::clone(&roles.invalid), recovered.clone())
        };
        out.push(Token {
            offset: start + run_start + base_offset,
            length: run_end - run_start,
            line: 0,
            column: 0,
            role,
            modifiers,
            language: None,
        });
    };
    for (index, character) in text.char_indices() {
        let whitespace = character.is_whitespace();
        match run_whitespace {
            None => run_whitespace = Some(whitespace),
            Some(current) if current != whitespace => {
                push_run(
                    out,
                    diagnostics,
                    &mut recovered_modifiers,
                    run_start,
                    index,
                    current,
                );
                run_start = index;
                run_whitespace = Some(whitespace);
            }
            _ => {}
        }
    }
    push_run(
        out,
        diagnostics,
        &mut recovered_modifiers,
        run_start,
        text.len(),
        run_whitespace.unwrap_or(false),
    );
}

fn resolve_and_order(
    mut work: Vec<Token>,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<Token> {
    let _ = input;
    let mut ordered = true;
    for pair in work.windows(2) {
        if (pair[0].offset, pair[0].length, &pair[0].role)
            > (pair[1].offset, pair[1].length, &pair[1].role)
        {
            ordered = false;
            break;
        }
    }
    if !ordered {
        work.sort_by(|a, b| (a.offset, a.length, &a.role).cmp(&(b.offset, b.length, &b.role)));
    }
    {
        let mut cursor = 0usize;
        let mut contiguous = true;
        for token in &work {
            if token.offset != cursor {
                contiguous = false;
                break;
            }
            cursor = token.offset + token.length;
        }
        if contiguous {
            return work;
        }
    }
    let mut cursor = 0usize;
    let mut ordered = Vec::with_capacity(work.len());
    for token in work {
        if token.offset < cursor {
            diagnostics.push(new_diagnostic(
                "overlapping-token",
                "warning",
                "overlapping token dropped".to_string(),
                Some(token.offset),
            ));
            continue;
        }
        if token.offset > cursor {
            continue;
        }
        cursor = token.offset + token.length;
        ordered.push(token);
    }
    ordered
}

fn delegate(
    plan: &CompiledPlan,
    embed: &EmbedSpec,
    token: &Token,
    region_input: &str,
    base_offset: usize,
    depth: usize,
    stack: &mut Vec<String>,
    diagnostics: &mut Vec<Diagnostic>,
    profile: Option<&mut ProfileAccum>,
) -> Result<Option<Vec<Token>>, Error> {
    let next_depth = depth + 1;
    if next_depth > embed.max_depth || stack.iter().any(|value| value == &embed.language) {
        diagnostics.push(new_diagnostic(
            "embedded-depth-limit",
            "warning",
            format!(
                "embedded language {} not entered: depth/cycle limit reached",
                embed.language
            ),
            Some(token.offset),
        ));
        return Ok(None);
    }
    if plan.language(&embed.language).is_none() {
        diagnostics.push(new_diagnostic(
            "embedded-language-missing",
            "warning",
            format!("embedded language {} is not loaded", embed.language),
            Some(token.offset),
        ));
        return Ok(None);
    }
    let relative_start = token.offset - base_offset;
    let relative_end = relative_start + token.length;
    let Some(slice) = region_input.get(relative_start..relative_end) else {
        return Ok(None);
    };
    stack.push(embed.language.to_string());
    let nested = tokenize_region_by_id(
        plan,
        &embed.language,
        &embed.entry,
        slice,
        token.offset,
        next_depth,
        stack,
        diagnostics,
        profile,
    );
    stack.pop();
    match nested {
        Ok(mut tokens) => {
            for nested_token in &mut tokens {
                nested_token.language = Some(embed.language.to_string());
            }
            Ok(Some(tokens))
        }
        Err(error) if error.is_parse_recovery() => Err(error),
        Err(error) => {
            diagnostics.push(new_diagnostic(
                "embedded-parse-failed",
                "warning",
                error.to_string(),
                Some(token.offset),
            ));
            Ok(None)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn tokenize_region(
    plan: &CompiledPlan,
    spec: &LanguageSpec,
    entry: &EntrySpec,
    input: &str,
    base_offset: usize,
    depth: usize,
    stack: &mut Vec<String>,
    diagnostics: &mut Vec<Diagnostic>,
    mut profile: Option<&mut ProfileAccum>,
) -> Result<Vec<Token>, Error> {
    let mut parser = Parser::new(
        input,
        &entry.atoms,
        &entry.memo_modes,
        &plan.char_classes,
        &plan.ascii_classes,
        &entry.lazy_spines,
        &entry.text,
        &entry.dispatch,
        &entry.first_sets,
    );
    let parse_timer = profile.is_some().then(PhaseTimer::start);
    let raw = parser.parse(entry.root)?;
    if let (Some(accum), Some(timer)) = (profile.as_deref_mut(), parse_timer) {
        accum.parse_ns += timer.elapsed_ns();
    }
    let binding_timer = profile.is_some().then(PhaseTimer::start);
    // Destructure to release the PEG memo tables and scratch state before the
    // shape transform and leaf extraction run.
    let Parser {
        mut arena,
        mut interner,
        ..
    } = parser;
    let Some(raw) = raw else {
        return Err(Error::unsupported(
            "parse-recovery",
            format!(
                "strict parse failed for {}/{}; parser recovery is outside the generated subset",
                spec.id, entry.name
            ),
        ));
    };
    let mut leaves = LeafVec::with_capacity(input.len().saturating_mul(3) / 4 + 64);
    let mut path = PathState::new(spec);
    collect_captures(
        &mut arena,
        &mut interner,
        raw,
        input,
        &mut path,
        &mut leaves,
    );
    let (path_rank, segment_rank) = path.ranks();
    let accepted = resolve_overlaps(
        leaves,
        input,
        diagnostics,
        base_offset,
        &path_rank,
        &segment_rank,
    );
    let mut work: Vec<Token> =
        Vec::with_capacity(accepted.len() + input.len() / 6 + 16);
    let mut covered_until = 0usize;
    let defaults = &spec.defaults;
    for leaf_index in 0..accepted.len() {
        let leaf = accepted[leaf_index];
        if leaf.offset > covered_until {
            push_gap(
                &mut work,
                covered_until,
                leaf.offset,
                input,
                true,
                &spec.role_pool,
                defaults,
                base_offset,
                diagnostics,
            );
        }
        let (role, binding_modifiers) = path.binding_for(leaf.path, leaf.capture);
        let token = Token {
            offset: leaf.offset + base_offset,
            length: leaf.length,
            line: 0,
            column: 0,
            role,
            modifiers: binding_modifiers.to_vec(),
            language: None,
        };
        if let Some(embed) = path.embed_for(leaf.path, leaf.capture) {
            if let Some(replacement) = delegate(
                plan,
                embed,
                &token,
                input,
                base_offset,
                depth,
                stack,
                diagnostics,
                profile.as_deref_mut(),
            )? {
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
            true,
            &spec.role_pool,
            defaults,
            base_offset,
            diagnostics,
        );
    }
    drop(path);
    drop(arena);
    drop(interner);
    if let (Some(accum), Some(timer)) = (profile.as_deref_mut(), binding_timer) {
        accum.binding_ns += timer.elapsed_ns();
    }
    Ok(work)
}

#[allow(clippy::too_many_arguments)]
fn tokenize_region_by_id(
    plan: &CompiledPlan,
    language_id: &str,
    entry: &str,
    input: &str,
    base_offset: usize,
    depth: usize,
    stack: &mut Vec<String>,
    diagnostics: &mut Vec<Diagnostic>,
    profile: Option<&mut ProfileAccum>,
) -> Result<Vec<Token>, Error> {
    let spec = plan.language(language_id).ok_or_else(|| {
        Error::unsupported(
            "unknown-language",
            format!("unknown language: {language_id}"),
        )
    })?;
    let entry_spec = spec
        .entries
        .iter()
        .find(|candidate| candidate.name == entry)
        .ok_or_else(|| Error::unsupported("unknown-entry", format!("unknown entry: {entry}")))?;
    tokenize_region(
        plan,
        spec,
        entry_spec,
        input,
        base_offset,
        depth,
        stack,
        diagnostics,
        profile,
    )
}

const PLAN_KIND: &str = "semalume.compiled-plan";
const PLAN_SCHEMA_MAJOR: &str = "1.";
const PLAN_FORMAT_VERSION: u64 = 1;

fn is_sha256_prefixed(value: &str) -> bool {
    match value.strip_prefix("sha256:") {
        Some(hex) => hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => false,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompiledPlan {
    pub kind: String,
    pub schema_version: String,
    pub plan_format_version: u32,
    pub codegen_version: String,
    pub main_language: String,
    pub main_entry: String,
    #[serde(default)]
    pub sources: Vec<PlanSource>,
    #[serde(default)]
    pub char_classes: Vec<Vec<(u32, u32)>>,
    #[serde(default)]
    pub languages: Vec<LanguageSpec>,
    #[serde(skip)]
    language_index: FastMap<String, usize>,
    #[serde(skip)]
    ascii_classes: Vec<[u64; 2]>,
    pub checksum: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlanSource {
    pub language: String,
    pub grammar_checksum: String,
    pub semantics_checksum: String,
    pub source_hash: String,
}

impl CompiledPlan {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let kind = value
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| "compiled plan is missing `kind`".to_string())?;
        if kind != PLAN_KIND {
            return Err(format!("compiled plan kind {kind:?} is not {PLAN_KIND:?}"));
        }
        let schema = value
            .get("schema_version")
            .and_then(Value::as_str)
            .ok_or_else(|| "compiled plan is missing `schema_version`".to_string())?;
        if !schema.starts_with(PLAN_SCHEMA_MAJOR) {
            return Err(format!(
                "unsupported compiled plan schema_version {schema:?} (supported: {PLAN_SCHEMA_MAJOR}x)"
            ));
        }
        let format = value
            .get("plan_format_version")
            .and_then(Value::as_u64)
            .ok_or_else(|| "compiled plan is missing `plan_format_version`".to_string())?;
        if format != PLAN_FORMAT_VERSION {
            return Err(format!(
                "unsupported compiled plan format version {format} (supported: {PLAN_FORMAT_VERSION})"
            ));
        }
        let stored = value
            .get("checksum")
            .and_then(Value::as_str)
            .ok_or_else(|| "compiled plan is missing `checksum`".to_string())?;
        let computed = crate::canonical::checksum(&value, &["checksum"]);
        if stored != computed {
            return Err(format!(
                "compiled plan checksum mismatch: stored {stored}, computed {computed}"
            ));
        }
        let mut plan: CompiledPlan =
            serde_json::from_value(value).map_err(|error| error.to_string())?;
        plan.finalize()?;
        Ok(plan)
    }

    fn finalize(&mut self) -> Result<(), String> {
        self.ascii_classes = self
            .char_classes
            .iter()
            .map(|ranges| {
                let mut bits = [0u64; 2];
                for byte in 0u8..128 {
                    let code = byte as u32;
                    if ranges
                        .iter()
                        .any(|&(start, end)| start <= code && code <= end)
                    {
                        bits[(byte >> 6) as usize] |= 1u64 << (byte & 63);
                    }
                }
                bits
            })
            .collect();
        if self.main_language.is_empty() {
            return Err("compiled plan main_language is empty".to_string());
        }
        if self.sources.is_empty() {
            return Err("compiled plan sources must not be empty".to_string());
        }
        for source in &self.sources {
            if source.language.is_empty() {
                return Err("compiled plan source has an empty language id".to_string());
            }
            for (field, value) in [
                ("grammar_checksum", &source.grammar_checksum),
                ("semantics_checksum", &source.semantics_checksum),
                ("source_hash", &source.source_hash),
            ] {
                if !is_sha256_prefixed(value) {
                    return Err(format!(
                        "compiled plan source `{}` has invalid {field} `{value}`",
                        source.language
                    ));
                }
            }
        }
        let mut language_ids = std::collections::BTreeSet::new();
        for language in &mut self.languages {
            if language.id.is_empty() || !language_ids.insert(language.id.clone()) {
                return Err(format!(
                    "compiled plan has empty or duplicate language id `{}`",
                    language.id
                ));
            }
            language.default_binding_modifiers = {
                let mut modifiers = language.defaults.modifiers.clone();
                modifiers.sort();
                modifiers.dedup();
                modifiers
            };
            language.role_pool = RolePool {
                default: Arc::from(language.defaults.role.as_str()),
                whitespace: Arc::from(language.defaults.whitespace_role.as_str()),
                unparsed: Arc::from(language.defaults.unparsed_role.as_str()),
                invalid: Arc::from(language.defaults.invalid_role.as_str()),
            };
            language.binding_roles = language
                .bindings
                .iter()
                .map(|binding| Arc::from(binding.role.as_str()))
                .collect();
            let mut entry_names = std::collections::BTreeSet::new();
            for entry in &mut language.entries {
                if entry.name.is_empty() || !entry_names.insert(entry.name.clone()) {
                    return Err(format!(
                        "language `{}` has empty or duplicate entry `{}`",
                        language.id, entry.name
                    ));
                }
                if entry.root >= entry.atoms.len() {
                    return Err(format!(
                        "language `{}` entry `{}` root {} is out of range",
                        language.id, entry.name, entry.root
                    ));
                }
                if !entry.memo_modes.is_empty() && entry.memo_modes.len() != entry.atoms.len() {
                    return Err(format!(
                        "language `{}` entry `{}` memo_modes length does not match atoms",
                        language.id, entry.name
                    ));
                }
                validate_atoms(
                    &format!("{}/{}", language.id, entry.name),
                    &entry.atoms,
                    self.char_classes.len(),
                )?;
                entry.lazy_spines = entry
                    .atoms
                    .iter()
                    .enumerate()
                    .map(|(id, _)| lazy_spine_for(&entry.atoms, id))
                    .collect();
                entry.text = TextProgram::compile(&entry.atoms, &self.char_classes);
                entry.dispatch = compute_dispatch(
                    &entry.atoms,
                    &entry.memo_modes,
                    &entry.text.roots,
                    &entry.text.need_memo,
                );
                entry.first_sets = compute_first_sets(
                    &entry.atoms,
                    &self.char_classes,
                    &self.ascii_classes,
                );
            }
            if !entry_names.contains(&language.default_entry) {
                return Err(format!(
                    "language `{}` default_entry `{}` is not declared",
                    language.id, language.default_entry
                ));
            }
            for binding in &language.bindings {
                if binding.kind != "path" && binding.kind != "rule" {
                    return Err(format!(
                        "language `{}` has unsupported binding kind `{}`",
                        language.id, binding.kind
                    ));
                }
            }
            language.path_bindings.clear();
            language.rule_bindings.clear();
            let binding_selectors: Vec<(bool, String)> = language
                .bindings
                .iter()
                .map(|binding| (binding.kind == "path", binding.selector.clone()))
                .collect();
            for (index, (is_path, selector)) in binding_selectors.into_iter().enumerate() {
                let map = if is_path {
                    &mut language.path_bindings
                } else {
                    &mut language.rule_bindings
                };
                map.entry(selector).or_insert(index);
            }
            language.path_embeds.clear();
            language.rule_embeds.clear();
            let embed_selectors: Vec<(bool, String)> = language
                .embeds
                .iter()
                .map(|embed| (embed.path_selector, embed.selector.clone()))
                .collect();
            for (index, (is_path, selector)) in embed_selectors.into_iter().enumerate() {
                let map = if is_path {
                    &mut language.path_embeds
                } else {
                    &mut language.rule_embeds
                };
                map.entry(selector).or_insert(index);
            }
        }
        self.language_index = self
            .languages
            .iter()
            .enumerate()
            .map(|(index, language)| (language.id.clone(), index))
            .collect();
        for language in &self.languages {
            let Some(delegate) = &language.delegate else {
                continue;
            };
            match delegate {
                DelegateSpec::Delegating {
                    root,
                    language: inner,
                    ..
                } => {
                    validate_delegate_target(self, &language.id, root)?;
                    validate_delegate_target(self, &language.id, inner)?;
                }
                DelegateSpec::Literate { base, tex, .. } => {
                    validate_delegate_target(self, &language.id, base)?;
                    validate_delegate_target(self, &language.id, tex)?;
                }
            }
        }
        let main = self.language(&self.main_language).ok_or_else(|| {
            format!(
                "compiled plan main language `{}` is missing",
                self.main_language
            )
        })?;
        if !main
            .entries
            .iter()
            .any(|entry| entry.name == self.main_entry)
        {
            return Err(format!(
                "compiled plan main entry `{}` is missing from language `{}`",
                self.main_entry, self.main_language
            ));
        }
        Ok(())
    }

    pub fn language(&self, id: &str) -> Option<&LanguageSpec> {
        self.language_index
            .get(id)
            .and_then(|&index| self.languages.get(index))
    }

    /// Validates that the plan covers `language_id` and that its provenance
    /// matches the sealed language artifact.
    pub fn validate_for_language(
        &self,
        language_id: &str,
        grammar_checksum: Option<&str>,
        semantics_checksum: &str,
        source_hash: Option<&str>,
    ) -> Result<(), String> {
        if self.language(language_id).is_none() {
            return Err(format!(
                "compiled plan for `{language_id}` does not contain language `{language_id}`"
            ));
        }
        let source = self
            .sources
            .iter()
            .find(|source| source.language == language_id)
            .ok_or_else(|| {
                format!("compiled plan sources do not include language `{language_id}`")
            })?;
        if source.semantics_checksum != semantics_checksum {
            return Err(format!(
                "compiled plan semantics_checksum `{}` does not match language artifact `{semantics_checksum}`",
                source.semantics_checksum
            ));
        }
        if let Some(expected) = grammar_checksum {
            if source.grammar_checksum != expected {
                return Err(format!(
                    "compiled plan grammar_checksum `{}` does not match language artifact `{expected}`",
                    source.grammar_checksum
                ));
            }
        }
        if let Some(expected) = source_hash {
            if source.source_hash != expected {
                return Err(format!(
                    "compiled plan source_hash `{}` does not match language artifact `{expected}`",
                    source.source_hash
                ));
            }
        }
        Ok(())
    }

    pub fn main_language(&self) -> &str {
        &self.main_language
    }

    pub fn main_entry(&self) -> &str {
        &self.main_entry
    }

    pub fn tokenize(
        &self,
        language_id: &str,
        entry: Option<&str>,
        input: &str,
    ) -> Result<TokenStream, Error> {
        self.tokenize_internal(language_id, entry, input, None, 0)
    }

    /// Tokenizes and reports parse vs shape/binding phase timings.
    pub fn profile_tokenize(
        &self,
        language_id: &str,
        entry: Option<&str>,
        input: &str,
    ) -> Result<(TokenStream, TokenizeProfile), Error> {
        let mut accum = ProfileAccum::default();
        let stream = self.tokenize_internal(language_id, entry, input, Some(&mut accum), 0)?;
        Ok((
            stream,
            TokenizeProfile {
                parse_ms: accum.parse_ns as f64 / 1_000_000.0,
                binding_ms: accum.binding_ns as f64 / 1_000_000.0,
            },
        ))
    }

    fn tokenize_internal(
        &self,
        language_id: &str,
        entry: Option<&str>,
        input: &str,
        profile: Option<&mut ProfileAccum>,
        depth: usize,
    ) -> Result<TokenStream, Error> {
        #[cfg(feature = "compiled")]
        if language_id == "json"
            && entry.map_or(true, |value| value == "main")
            && crate::compiled::is_canonical_json_plan(self)
        {
            if let Some(stream) = crate::compiled::fast_json::tokenize(input) {
                return Ok(stream);
            }
        }
        #[cfg(feature = "compiled")]
        if language_id == "markdown"
            && entry.map_or(true, |value| value == "main")
            && crate::compiled::is_canonical_markdown_plan(self)
        {
            if let Some(stream) = crate::compiled::fast_markdown::tokenize(input) {
                return Ok(stream);
            }
        }
        let spec = self.language(language_id).ok_or_else(|| {
            Error::unsupported(
                "unknown-language",
                format!("unknown language: {language_id}"),
            )
        })?;
        let entry_name = entry.unwrap_or(spec.default_entry.as_str());
        let entry_spec = spec
            .entries
            .iter()
            .find(|candidate| candidate.name == entry_name)
            .ok_or_else(|| {
                Error::unsupported("unknown-entry", format!("unknown entry: {entry_name}"))
            })?;
        if let Some(delegate) = &spec.delegate {
            return self.tokenize_delegate(language_id, entry_name, input, delegate, depth);
        }
        let mut diagnostics = Vec::new();
        let mut stack = vec![language_id.to_string()];
        let work = tokenize_region(
            self,
            spec,
            entry_spec,
            input,
            0,
            0,
            &mut stack,
            &mut diagnostics,
            profile,
        )?;
        let mut ordered = resolve_and_order(work, input, &mut diagnostics);
        let ascii = input.is_ascii();
        let mut scan = 0usize;
        let mut line = 0usize;
        let mut line_start = 0usize;
        for raw in ordered.iter_mut() {
            let mut offset = raw.offset.min(input.len());
            while offset > 0 && !input.is_char_boundary(offset) {
                offset -= 1;
            }
            if offset > scan {
                for (index, byte) in input.as_bytes()[scan..offset].iter().enumerate() {
                    if *byte == b'\n' {
                        line += 1;
                        line_start = scan + index + 1;
                    }
                }
                scan = offset;
            }
            let column = if ascii {
                offset - line_start
            } else {
                input
                    .get(line_start..offset)
                    .map_or(0, |text| text.chars().count())
            };
            raw.line = line + 1;
            raw.column = column + 1;
        }
        if !diagnostics.is_empty() {
            let index = LineIndex::new(input);
            for diagnostic in &mut diagnostics {
                if let Some(offset) = diagnostic.offset {
                    let position = index.position_of(input, offset);
                    diagnostic.line = Some(position.0 + 1);
                    diagnostic.column = Some(position.1 + 1);
                }
            }
        }
        Ok(TokenStream {
            language: language_id.to_string(),
            entry: entry_name.to_string(),
            tokens: ordered,
            diagnostics,
        })
    }

    fn tokenize_delegate(
        &self,
        language_id: &str,
        entry: &str,
        input: &str,
        delegate: &DelegateSpec,
        depth: usize,
    ) -> Result<TokenStream, Error> {
        if depth >= crate::tokenize::MAX_DELEGATE_DEPTH {
            return Err(Error::unsupported(
                "delegate",
                format!(
                    "delegate composition for language {language_id} exceeded the depth limit ({})",
                    crate::tokenize::MAX_DELEGATE_DEPTH
                ),
            ));
        }
        let (composed, diagnostics) = match delegate {
            DelegateSpec::Delegating {
                root,
                language,
                needle,
            } => {
                let language_stream = self.tokenize_internal(
                    &language.language,
                    Some(&language.entry),
                    input,
                    None,
                    depth + 1,
                )?;
                let language_tokens: Vec<crate::tokenize::RoleToken> = language_stream
                    .tokens
                    .iter()
                    .map(|token| crate::tokenize::RoleToken {
                        length: token.length,
                        role: token.role.to_string(),
                    })
                    .collect();
                let (insertions, buffered) =
                    crate::tokenize::delegating_buffers(input, &language_tokens, needle)
                        .map_err(|error| Error::unsupported("delegate", error.to_string()))?;
                let buffered_text = std::str::from_utf8(&buffered).map_err(|error| {
                    Error::unsupported(
                        "delegate",
                        format!("delegate buffer is not valid UTF-8: {error}"),
                    )
                })?;
                let root_stream = self.tokenize_internal(
                    &root.language,
                    Some(&root.entry),
                    buffered_text,
                    None,
                    depth + 1,
                )?;
                let root_tokens: Vec<crate::tokenize::RoleToken> = root_stream
                    .tokens
                    .iter()
                    .map(|token| crate::tokenize::RoleToken {
                        length: token.length,
                        role: token.role.to_string(),
                    })
                    .collect();
                let merged = crate::tokenize::do_insertions(&insertions, &root_tokens);
                let mut diagnostics = language_stream.diagnostics;
                diagnostics.extend(root_stream.diagnostics);
                (merged, diagnostics)
            }
            DelegateSpec::Literate { base, tex, style } => {
                let style = crate::tokenize::resolve_literate_style(input, style)
                    .map_err(|error| Error::unsupported("delegate", error.to_string()))?;
                let mut diagnostics = Vec::new();
                let (code, insertions) = if style == "bird" {
                    crate::tokenize::literate_bird_buffers(input)
                } else {
                    let mut tex_diagnostics = Vec::new();
                    let mut tokenize_tex =
                        |chunk: &str| -> Result<Vec<crate::tokenize::RoleToken>, Error> {
                            let stream = self.tokenize_internal(
                                &tex.language,
                                Some(&tex.entry),
                                chunk,
                                None,
                                depth + 1,
                            )?;
                            tex_diagnostics.extend(stream.diagnostics);
                            Ok(stream
                                .tokens
                                .iter()
                                .map(|token| crate::tokenize::RoleToken {
                                    length: token.length,
                                    role: token.role.to_string(),
                                })
                                .collect())
                        };
                    let result = crate::tokenize::literate_latex_buffers(input, &mut tokenize_tex)?;
                    diagnostics.extend(tex_diagnostics);
                    result
                };
                let code_text = std::str::from_utf8(&code).map_err(|error| {
                    Error::unsupported(
                        "delegate",
                        format!("literate code buffer is not valid UTF-8: {error}"),
                    )
                })?;
                let base_stream = self.tokenize_internal(
                    &base.language,
                    Some(&base.entry),
                    code_text,
                    None,
                    depth + 1,
                )?;
                let base_tokens: Vec<crate::tokenize::RoleToken> = base_stream
                    .tokens
                    .iter()
                    .map(|token| crate::tokenize::RoleToken {
                        length: token.length,
                        role: token.role.to_string(),
                    })
                    .collect();
                let merged = crate::tokenize::do_insertions(&insertions, &base_tokens);
                diagnostics.extend(base_stream.diagnostics);
                (merged, diagnostics)
            }
        };
        let index = LineIndex::new(input);
        let mut tokens = Vec::with_capacity(composed.len());
        let mut offset = 0usize;
        let mut cursor = 0usize;
        let mut line = 0usize;
        let mut column = 0usize;
        for role_token in composed {
            if role_token.length == 0 {
                continue;
            }
            let (start_line, start_column) =
                if offset >= cursor && offset <= input.len() && input.is_char_boundary(offset) {
                    for ch in input[cursor..offset].chars() {
                        if ch == '\n' {
                            line += 1;
                            column = 0;
                        } else {
                            column += 1;
                        }
                    }
                    cursor = offset;
                    (line, column)
                } else {
                    index.position_of(input, offset)
                };
            tokens.push(Token {
                offset,
                length: role_token.length,
                line: start_line + 1,
                column: start_column + 1,
                role: Arc::from(role_token.role),
                modifiers: Vec::new(),
                language: None,
            });
            offset += role_token.length;
        }
        Ok(TokenStream {
            language: language_id.to_string(),
            entry: entry.to_string(),
            tokens,
            diagnostics,
        })
    }
}

fn validate_delegate_target(
    plan: &CompiledPlan,
    language_id: &str,
    reference: &LanguageRefSpec,
) -> Result<(), String> {
    let Some(target) = plan.language(&reference.language) else {
        return Err(format!(
            "language `{language_id}` delegate references missing language `{}`",
            reference.language
        ));
    };
    if !target
        .entries
        .iter()
        .any(|entry| entry.name == reference.entry)
    {
        return Err(format!(
            "language `{language_id}` delegate references missing entry `{}.{}`",
            reference.language, reference.entry
        ));
    }
    Ok(())
}

fn validate_atoms(context: &str, atoms: &[Atom], class_count: usize) -> Result<(), String> {
    let index_ok = |value: usize| value < atoms.len();
    let class_ok = |value: usize| value < class_count;
    for (index, atom) in atoms.iter().enumerate() {
        let fail = |detail: String| -> Result<(), String> {
            Err(format!("{context} atom {index}: {detail}"))
        };
        match atom {
            Atom::Str(_) | Atom::Cut => {}
            Atom::CharClass(class) => {
                if !class_ok(*class) {
                    return fail(format!("char class {class} is out of range"));
                }
            }
            Atom::CharSeq(classes) => {
                for &child in classes {
                    if !class_ok(child) {
                        return fail(format!("char class {child} is out of range"));
                    }
                }
            }
            Atom::Sequence(classes) | Atom::Alternative(classes) => {
                for &child in classes {
                    if !index_ok(child) {
                        return fail(format!("atom reference {child} is out of range"));
                    }
                }
            }
            Atom::Repetition { atom: child, .. } | Atom::LazyRepetition { atom: child, .. } => {
                if !index_ok(*child) {
                    return fail(format!("atom reference {child} is out of range"));
                }
            }
            Atom::Named { atom: child, .. }
            | Atom::Entity { atom: child }
            | Atom::Lookahead { atom: child, .. }
            | Atom::Capture { atom: child, .. }
            | Atom::Scope { atom: child }
            | Atom::Ignore { atom: child }
            | Atom::Trivia { atom: child } => {
                if !index_ok(*child) {
                    return fail(format!("atom reference {child} is out of range"));
                }
            }
            Atom::LookbehindLiteral { .. } | Atom::WordBoundary { .. } => {
                if let Atom::WordBoundary { class, .. } = atom {
                    if !class_ok(*class) {
                        return fail(format!("char class {class} is out of range"));
                    }
                }
            }
            Atom::LookbehindRegex { classes, .. } => {
                for &class in classes {
                    if !class_ok(class) {
                        return fail(format!("char class {class} is out of range"));
                    }
                }
            }
            Atom::StateSet { expr, .. } | Atom::StatePush { expr, .. } => {
                if let Some(child) = expr {
                    if !index_ok(*child) {
                        return fail(format!("atom reference {child} is out of range"));
                    }
                }
            }
            Atom::StatePop { .. }
            | Atom::StatePeek { .. }
            | Atom::StateShift { .. }
            | Atom::StateInc { .. }
            | Atom::StateDec { .. }
            | Atom::StateCount { .. }
            | Atom::StateCopy { .. }
            | Atom::StateEq { .. }
            | Atom::StateMatch { .. } => {}
            Atom::StateSwitch { arms, default, .. } => {
                for (_, child) in arms {
                    if !index_ok(*child) {
                        return fail(format!("atom reference {child} is out of range"));
                    }
                }
                if let Some(child) = default {
                    if !index_ok(*child) {
                        return fail(format!("atom reference {child} is out of range"));
                    }
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
pub struct EmbedSpec {
    pub selector: String,
    #[serde(default)]
    pub path_selector: bool,
    pub language: String,
    pub entry: String,
    #[serde(default = "default_embed_depth")]
    pub max_depth: usize,
}

fn default_embed_depth() -> usize {
    4
}

#[derive(Debug, Clone, Deserialize)]
pub struct BindingSpec {
    pub kind: String,
    pub selector: String,
    pub role: String,
    #[serde(default)]
    pub modifiers: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EntrySpec {
    pub name: String,
    pub root: usize,
    pub atoms: Vec<Atom>,
    #[serde(default)]
    pub memo_modes: Vec<u8>,
    #[serde(skip)]
    lazy_spines: Vec<Option<LazySpine>>,
    #[serde(skip)]
    text: TextProgram,
    #[serde(skip)]
    dispatch: Vec<AtomDispatch>,
    #[serde(skip)]
    first_sets: Vec<FirstSet>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DefaultsSpec {
    pub role: String,
    pub whitespace_role: String,
    pub unparsed_role: String,
    #[serde(default = "default_invalid_role")]
    pub invalid_role: String,
    #[serde(default)]
    pub modifiers: Vec<String>,
}

fn default_invalid_role() -> String {
    "invalid".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct LanguageRefSpec {
    pub language: String,
    pub entry: String,
}

fn default_delegate_needle() -> String {
    "other".to_string()
}

fn default_delegate_style() -> String {
    "auto".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DelegateSpec {
    Delegating {
        root: LanguageRefSpec,
        language: LanguageRefSpec,
        #[serde(default = "default_delegate_needle")]
        needle: String,
    },
    Literate {
        base: LanguageRefSpec,
        tex: LanguageRefSpec,
        #[serde(default = "default_delegate_style")]
        style: String,
    },
}

#[derive(Debug, Clone)]
struct RolePool {
    default: Arc<str>,
    whitespace: Arc<str>,
    unparsed: Arc<str>,
    invalid: Arc<str>,
}

impl Default for RolePool {
    fn default() -> Self {
        Self {
            default: Arc::from(""),
            whitespace: Arc::from(""),
            unparsed: Arc::from(""),
            invalid: Arc::from(""),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct LanguageSpec {
    pub id: String,
    pub entries: Vec<EntrySpec>,
    pub default_entry: String,
    pub defaults: DefaultsSpec,
    #[serde(default)]
    pub bindings: Vec<BindingSpec>,
    #[serde(default)]
    pub embeds: Vec<EmbedSpec>,
    #[serde(default)]
    pub delegate: Option<DelegateSpec>,
    #[serde(skip)]
    default_binding_modifiers: Vec<String>,
    #[serde(skip)]
    role_pool: RolePool,
    #[serde(skip)]
    binding_roles: Vec<Arc<str>>,
    #[serde(skip)]
    path_bindings: FastMap<String, usize>,
    #[serde(skip)]
    rule_bindings: FastMap<String, usize>,
    #[serde(skip)]
    path_embeds: FastMap<String, usize>,
    #[serde(skip)]
    rule_embeds: FastMap<String, usize>,
}

impl LanguageSpec {
    fn resolve_binding(&self, path: &str, capture: &str) -> (&str, &[String]) {
        if let Some(&index) = self.path_bindings.get(path) {
            let binding = &self.bindings[index];
            return (binding.role.as_str(), &binding.modifiers);
        }
        if let Some(&index) = self.rule_bindings.get(capture) {
            let binding = &self.bindings[index];
            return (binding.role.as_str(), &binding.modifiers);
        }
        (self.defaults.role.as_str(), &self.default_binding_modifiers)
    }

    fn resolve_embed(&self, path: &str, capture: &str) -> Option<&EmbedSpec> {
        match (
            self.path_embeds.get(path).copied(),
            self.rule_embeds.get(capture).copied(),
        ) {
            (None, None) => None,
            (Some(index), None) | (None, Some(index)) => self.embeds.get(index),
            (Some(path_index), Some(rule_index)) => self.embeds.get(path_index.min(rule_index)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan_with(bindings: Value, embeds: Value) -> CompiledPlan {
        let value = json!({
            "kind": "semalume.compiled-plan",
            "schema_version": "1.0.0",
            "plan_format_version": 1,
            "codegen_version": "test",
            "main_language": "x",
            "main_entry": "main",
            "sources": [{
                "language": "x",
                "grammar_checksum": format!("sha256:{}", "0".repeat(64)),
                "semantics_checksum": format!("sha256:{}", "0".repeat(64)),
                "source_hash": format!("sha256:{}", "0".repeat(64)),
            }],
            "char_classes": [],
            "languages": [{
                "id": "x",
                "entries": [{
                    "name": "main",
                    "root": 0,
                    "atoms": [{"Str": "x"}],
                    "memo_modes": [],
                }],
                "default_entry": "main",
                "defaults": {
                    "role": "text",
                    "whitespace_role": "whitespace",
                    "unparsed_role": "unparsed",
                    "invalid_role": "invalid",
                    "modifiers": ["m"],
                },
                "bindings": bindings,
                "embeds": embeds,
            }],
        });
        finalize_plan(value).expect("valid plan")
    }

    fn finalize_plan(mut value: Value) -> Result<CompiledPlan, String> {
        let checksum = crate::canonical::checksum(&value, &["checksum"]);
        value
            .as_object_mut()
            .unwrap()
            .insert("checksum".to_string(), Value::String(checksum));
        CompiledPlan::from_json(&value.to_string())
    }

    fn plan_with_languages(languages: Value) -> Result<CompiledPlan, String> {
        let sources: Vec<Value> = languages
            .as_array()
            .expect("languages array")
            .iter()
            .map(|language| {
                json!({
                    "language": language.get("id").cloned().expect("language id"),
                    "grammar_checksum": format!("sha256:{}", "0".repeat(64)),
                    "semantics_checksum": format!("sha256:{}", "0".repeat(64)),
                    "source_hash": format!("sha256:{}", "0".repeat(64)),
                })
            })
            .collect();
        finalize_plan(json!({
            "kind": "semalume.compiled-plan",
            "schema_version": "1.0.0",
            "plan_format_version": 1,
            "codegen_version": "test",
            "main_language": "x",
            "main_entry": "main",
            "sources": sources,
            "char_classes": [],
            "languages": languages,
        }))
    }

    fn language_spec(id: &str, atoms: Value, bindings: Value) -> Value {
        json!({
            "id": id,
            "entries": [{
                "name": "main",
                "root": 0,
                "atoms": atoms,
                "memo_modes": [],
            }],
            "default_entry": "main",
            "defaults": {
                "role": "text",
                "whitespace_role": "whitespace",
                "unparsed_role": "unparsed",
                "invalid_role": "invalid",
                "modifiers": [],
            },
            "bindings": bindings,
            "embeds": [],
        })
    }

    #[test]
    fn precomputed_lookup_indexes_preserve_first_match_order() {
        let plan = plan_with(
            json!([
                {"kind": "rule", "selector": "shared", "role": "rule.first", "modifiers": []},
                {"kind": "path", "selector": "shared", "role": "path.first", "modifiers": ["b"]},
                {"kind": "path", "selector": "shared", "role": "path.second", "modifiers": ["a"]}
            ]),
            json!([
                {"selector": "shared", "path_selector": false, "language": "rule-lang", "entry": "main", "max_depth": 1},
                {"selector": "shared", "path_selector": true, "language": "path-lang", "entry": "main", "max_depth": 2}
            ]),
        );
        let language = plan.language("x").expect("language");
        let (role, modifiers) = language.resolve_binding("shared", "shared");
        assert_eq!(role, "path.first");
        assert_eq!(modifiers, &vec!["b".to_string()]);
        assert_eq!(language.resolve_binding("other", "shared").0, "rule.first");
        assert_eq!(language.resolve_binding("other", "other").0, "text");
        assert_eq!(
            language.resolve_embed("shared", "shared").unwrap().language,
            "rule-lang"
        );
        assert_eq!(
            language.resolve_embed("shared", "other").unwrap().language,
            "path-lang"
        );
        assert!(language.resolve_embed("other", "other").is_none());
    }

    #[test]
    fn state_switch_falls_back_to_default_when_slot_is_unset() {
        let plan = plan_with_languages(json!([language_spec(
            "x",
            json!([
                {"Named": {"name": "tok", "atom": 1}},
                {"StateSwitch": {"slot": "sp", "arms": [["1", 2]], "default": 3}},
                {"Str": "wrong"},
                {"Str": "a"}
            ]),
            json!([])
        )]))
        .expect("valid plan");
        let stream = plan.tokenize("x", None, "a").expect("default arm matches");
        let tokens: Vec<(&str, usize)> = stream
            .tokens
            .iter()
            .map(|token| ((&*token.role), token.length))
            .collect();
        assert_eq!(tokens, vec![("text", 1)]);
    }

    #[test]
    fn duplicate_capture_names_in_one_sequence_all_survive() {
        let plan = plan_with_languages(json!([language_spec(
            "x",
            json!([
                {"Sequence": [1, 3]},
                {"Named": {"name": "w", "atom": 2}},
                {"Str": "a"},
                {"Named": {"name": "w", "atom": 4}},
                {"Str": "b"}
            ]),
            json!([{"kind": "rule", "selector": "w", "role": "entity.name", "modifiers": []}])
        )]))
        .expect("valid plan");
        let stream = plan.tokenize("x", None, "ab").expect("parse");
        let tokens: Vec<(&str, usize, usize)> = stream
            .tokens
            .iter()
            .map(|token| ((&*token.role), token.offset, token.length))
            .collect();
        assert_eq!(tokens, vec![("entity.name", 0, 1), ("entity.name", 1, 1)]);
    }

    #[test]
    fn delegate_referencing_missing_language_is_rejected() {
        let mut main = language_spec("x", json!([{"Str": "a"}]), json!([]));
        main["delegate"] = json!({
            "kind": "delegating",
            "root": {"language": "root", "entry": "main"},
            "language": {"language": "x", "entry": "main"},
            "needle": "other"
        });
        let error = plan_with_languages(json!([main])).expect_err("missing delegate target");
        assert!(
            error.contains("delegate references missing language `root`"),
            "{error}"
        );
    }

    #[test]
    fn delegating_plan_composes_inner_and_root_languages() {
        let mut main = language_spec("x", json!([{"Str": "a"}]), json!([]));
        main["delegate"] = json!({
            "kind": "delegating",
            "root": {"language": "root", "entry": "main"},
            "language": {"language": "inner", "entry": "main"},
            "needle": "other"
        });
        let inner = language_spec(
            "inner",
            json!([
                {"Named": {"name": "w", "atom": 1}},
                {"Str": "a"}
            ]),
            json!([{"kind": "rule", "selector": "w", "role": "other", "modifiers": []}]),
        );
        let root = language_spec(
            "root",
            json!([
                {"Named": {"name": "w", "atom": 1}},
                {"Str": "a"}
            ]),
            json!([{"kind": "rule", "selector": "w", "role": "keyword", "modifiers": []}]),
        );
        let plan = plan_with_languages(json!([main, inner, root])).expect("valid plan");
        let stream = plan.tokenize("x", None, "a").expect("delegate tokenizes");
        let tokens: Vec<(&str, usize, usize)> = stream
            .tokens
            .iter()
            .map(|token| ((&*token.role), token.offset, token.length))
            .collect();
        assert_eq!(tokens, vec![("keyword", 0, 1)]);
    }
}
