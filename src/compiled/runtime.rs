#![allow(dead_code)]
//! Shared compiled-plan tokenization runtime.
//!
//! Executes the accepted PARG subset from canonical `semalume.compiled-plan`
//! data produced by `semalume-codegen`. One runtime implementation serves all
//! compiled plans (embedded or loaded from verified cache/bundle data).

use std::rc::Rc;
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

/// A classified token span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub offset: usize,
    pub length: usize,
    pub line: usize,
    pub column: usize,
    pub role: String,
    pub modifiers: Vec<String>,
    pub language: Option<String>,
}

/// A tokenization diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diagnostic {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub rule: Option<String>,
    pub offset: Option<usize>,
    pub end_offset: Option<usize>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub end_line: Option<usize>,
    pub end_column: Option<usize>,
}

impl Diagnostic {
    fn new(code: &str, severity: &str, message: String, offset: Option<usize>) -> Self {
        Self {
            code: code.to_string(),
            severity: severity.to_string(),
            message,
            offset,
            ..Self::default()
        }
    }
}

/// The result of tokenizing one input string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenStream {
    pub language: String,
    pub entry: String,
    pub tokens: Vec<Token>,
    pub diagnostics: Vec<Diagnostic>,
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

impl TokenStream {
    /// Canonical JSON encoding matching `semalume-rs`'s
    /// `TokenStream::canonical_json` (sorted object keys, no whitespace).
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\"diagnostics\":[");
        for (index, diagnostic) in self.diagnostics.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            write_diagnostic_json(diagnostic, &mut out);
        }
        out.push_str("],\"entry\":");
        write_json_string(&self.entry, &mut out);
        out.push_str(",\"language\":");
        write_json_string(&self.language, &mut out);
        out.push_str(",\"tokens\":[");
        for (index, token) in self.tokens.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            write_token_json(token, &mut out);
        }
        out.push_str("]}");
        out
    }
}

fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

fn write_string_array(items: &[String], out: &mut String) {
    out.push('[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(item, out);
    }
    out.push(']');
}

fn write_token_json(token: &Token, out: &mut String) {
    out.push_str("{\"column\":");
    out.push_str(&token.column.to_string());
    if let Some(language) = &token.language {
        out.push_str(",\"language\":");
        write_json_string(language, out);
    }
    out.push_str(",\"length\":");
    out.push_str(&token.length.to_string());
    out.push_str(",\"line\":");
    out.push_str(&token.line.to_string());
    out.push_str(",\"modifiers\":");
    write_string_array(&token.modifiers, out);
    out.push_str(",\"offset\":");
    out.push_str(&token.offset.to_string());
    out.push_str(",\"role\":");
    write_json_string(&token.role, out);
    out.push('}');
}

fn write_diagnostic_json(diagnostic: &Diagnostic, out: &mut String) {
    out.push_str("{\"code\":");
    write_json_string(&diagnostic.code, out);
    if let Some(value) = diagnostic.column {
        out.push_str(",\"column\":");
        out.push_str(&value.to_string());
    }
    if let Some(value) = diagnostic.end_offset {
        out.push_str(",\"end\":");
        out.push_str(&value.to_string());
    }
    if let Some(value) = diagnostic.end_column {
        out.push_str(",\"endColumn\":");
        out.push_str(&value.to_string());
    }
    if let Some(value) = diagnostic.end_line {
        out.push_str(",\"endLine\":");
        out.push_str(&value.to_string());
    }
    if let Some(value) = diagnostic.end_offset {
        out.push_str(",\"endOffset\":");
        out.push_str(&value.to_string());
    }
    if let Some(value) = diagnostic.line {
        out.push_str(",\"line\":");
        out.push_str(&value.to_string());
    }
    out.push_str(",\"message\":");
    write_json_string(&diagnostic.message, out);
    if let Some(value) = diagnostic.offset {
        out.push_str(",\"offset\":");
        out.push_str(&value.to_string());
    }
    if let Some(rule) = &diagnostic.rule {
        out.push_str(",\"rule\":");
        write_json_string(rule, out);
    }
    out.push_str(",\"severity\":");
    write_json_string(&diagnostic.severity, out);
    if let Some(value) = diagnostic.offset {
        out.push_str(",\"start\":");
        out.push_str(&value.to_string());
    }
    out.push('}');
}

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

/// Compact open-addressed memo table for `(atom_id, pos, consume_all)` keys.
/// Replaces a general-purpose HashMap in the parser's hottest lookup path.
struct MemoTable {
    keys: Vec<u64>,
    values: Vec<u64>,
    mask: usize,
    len: usize,
}

impl MemoTable {
    fn with_capacity(capacity_hint: usize) -> Self {
        let capacity = capacity_hint
            .saturating_mul(2)
            .next_power_of_two()
            .clamp(64, 1 << 22);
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
    InputRef { offset: usize, length: usize },
    Str(String),
    Array { start: u32, len: u32 },
    Hash { start: u32, len: u32 },
}

/// Flat arena of parse-tree nodes: memo entries and transform results are
/// `NodeId` handles, so cache hits and tree rewrites never deep-clone nodes.
/// Array items and hash pairs live in contiguous side arenas, avoiding a heap
/// allocation for every sequence and named capture node.
#[derive(Default)]
struct AstArena {
    nodes: Vec<NodeData>,
    array_items: Vec<NodeId>,
    hash_pairs: Vec<(Key, NodeId)>,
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
#[derive(Default)]
struct Interner {
    next_id: usize,
    input_offsets: Vec<usize>,
    texts: FastMap<String, (Option<usize>, Rc<str>)>,
}

impl Interner {
    fn new() -> Self {
        Self {
            next_id: 0,
            input_offsets: Vec::with_capacity(64),
            texts: FastMap::with_capacity_and_hasher(64, FastBuild),
        }
    }

    fn allocate(&mut self, input_offset: usize) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        self.input_offsets.push(input_offset);
        id
    }

    /// `string_pool` entry inserted by `store_hash`: not added to the intern
    /// lookup map.
    fn store_hash_key(&mut self, text: &str) -> Key {
        let (existing_id, cached) = match self.texts.get(text) {
            Some((id, cached)) => (*id, Some(cached.clone())),
            None => (None, None),
        };
        if let Some(cached) = cached {
            let id = match existing_id {
                Some(id) => id,
                None => self.allocate(0),
            };
            return Key { id, text: cached };
        }
        let id = self.allocate(0);
        let cached: Rc<str> = Rc::from(text);
        self.texts.insert(text.to_string(), (None, cached.clone()));
        Key { id, text: cached }
    }

    fn intern_string_index(&mut self, text: &str) -> usize {
        if let Some((Some(id), _)) = self.texts.get(text) {
            return *id;
        }
        let id = self.allocate(0);
        if let Some((slot, _)) = self.texts.get_mut(text) {
            *slot = Some(id);
        } else {
            self.texts
                .insert(text.to_string(), (Some(id), Rc::from(text)));
        }
        id
    }

    fn intern_string(&mut self, arena: &mut AstArena, text: &str) -> NodeId {
        self.intern_string_index(text);
        arena.alloc(NodeData::Str(text.to_string()))
    }

    fn intern_string_with_offset(
        &mut self,
        arena: &mut AstArena,
        text: &str,
        offset: usize,
    ) -> NodeId {
        if let Some((Some(id), _)) = self.texts.get(text) {
            if self.input_offsets[*id] == offset {
                return arena.alloc(NodeData::InputRef {
                    offset,
                    length: text.len(),
                });
            }
        }
        let id = self.allocate(offset);
        if let Some((slot, _)) = self.texts.get_mut(text) {
            *slot = Some(id);
        } else {
            self.texts
                .insert(text.to_string(), (Some(id), Rc::from(text)));
        }
        arena.alloc(NodeData::InputRef {
            offset,
            length: text.len(),
        })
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
    lazy_spines: &'a [Option<LazySpine>],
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
}

impl<'a> Parser<'a> {
    fn new(
        input: &'a str,
        atoms: &'a [Atom],
        memo_modes: &'a [u8],
        char_classes: &'a [Vec<(u32, u32)>],
        lazy_spines: &'a [Option<LazySpine>],
    ) -> Self {
        let memo_capacity = (input.len() / 8).clamp(64, 16_384);
        let arena_capacity = (input.len() * 2).clamp(256, 65_536);
        Self {
            input,
            atoms,
            memo_modes,
            char_classes,
            lazy_spines,
            memo: MemoTable::with_capacity(memo_capacity),
            dyn_memo: FastMap::with_capacity_and_hasher(16, FastBuild),
            depth: 0,
            interner: Interner::new(),
            arena: AstArena::with_capacity(arena_capacity),
            sequence_tag: None,
            repetition_tag: None,
            maybe_tag: None,
            state: StateStore::default(),
            stateful: !memo_modes.is_empty(),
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

    fn match_atom(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<Option<(usize, NodeId)>, Error> {
        let mode = self.memo_mode(atom_id);
        let trivial = mode == 0
            && matches!(
                self.atoms.get(atom_id),
                Some(Atom::Str(_) | Atom::CharClass(_) | Atom::CharSeq(_) | Atom::Cut)
            );
        if trivial {
            let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
            return Ok(self.apply_consume_all(raw, consume_all));
        }
        if mode == 0 {
            if let Some(Atom::Entity { atom }) = self.atoms.get(atom_id) {
                let target = *atom;
                self.depth += 1;
                if self.depth > MAX_RECURSION_DEPTH {
                    self.depth -= 1;
                    return Err(Error::unsupported(
                        "recursion-limit",
                        format!("parser recursion limit {MAX_RECURSION_DEPTH} exceeded"),
                    ));
                }
                let result = self.match_atom(target, pos, consume_all);
                self.depth -= 1;
                return result;
            }
        }
        match mode {
            2 => self.match_atom_uncached(atom_id, pos, consume_all),
            1 => {
                let signature = self.state.signature();
                let key = (atom_id, pos, consume_all, signature);
                if let Some(cached) = self.dyn_memo.get(&key).copied() {
                    return Ok(self.apply_consume_all(cached, consume_all));
                }
                let raw = self.match_atom_uncached(atom_id, pos, consume_all)?;
                self.dyn_memo.insert(key, raw);
                Ok(self.apply_consume_all(raw, consume_all))
            }
            _ => {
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
                let outcome = (|| -> Result<Option<(usize, NodeId)>, Error> {
                    let mut current = pos;
                    let mut items = Vec::with_capacity(atoms.len() + 1);
                    for (index, &child) in atoms.iter().enumerate() {
                        let last = index + 1 == atoms.len();
                        match self.match_atom(child, current, consume_all && last)? {
                            Some((end, node)) => {
                                items.push(node);
                                current = end;
                            }
                            None => return Ok(None),
                        }
                    }
                    self.interner.intern_string_index(":sequence");
                    let tag = self.tag_node(":sequence");
                    let node = self.arena.alloc_array_with_prefix(tag, &items);
                    Ok(Some((current, node)))
                })();
                if self.stateful {
                    match &outcome {
                        Ok(Some(_)) => self.state.commit_scope(),
                        _ => self.state.pop_scope(),
                    }
                }
                outcome
            }
            Atom::Alternative(atoms) => {
                for &child in atoms {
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
                    let key = self.interner.store_hash_key(name);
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
        });
        Some((end, node))
    }

    fn match_class(&mut self, class_id: usize, pos: usize) -> Option<(usize, NodeId)> {
        let char_classes = self.char_classes;
        let ranges = char_classes.get(class_id)?;
        self.match_ranges(ranges, pos)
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
        });
        Some((pos + length, node))
    }

    fn match_class_seq(&mut self, classes: &[usize], pos: usize) -> Option<(usize, NodeId)> {
        let mut current = pos;
        let char_classes = self.char_classes;
        for &class_id in classes {
            let ranges = char_classes.get(class_id)?;
            let (end, _) = self.match_ranges(ranges, current)?;
            current = end;
        }
        let node = self.arena.alloc(NodeData::InputRef {
            offset: pos,
            length: current - pos,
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
        let mut items: Vec<NodeId> = Vec::new();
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
                    items.push(node);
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
                    if self.stateful {
                        self.state.pop_scope();
                        self.state.pop_scope();
                    }
                    return Err(error);
                }
            }
        }
        if count < min {
            if self.stateful {
                self.state.pop_scope();
            }
            return Ok(None);
        }
        if self.stateful {
            self.state.commit_scope();
        }
        if consume_all && current != self.input.len() {
            return Ok(None);
        }
        if tag == RepetitionTag::Maybe && items.len() == 1 {
            let value = items.pop().expect("one item");
            return Ok(Some((current, value)));
        }
        let tag_name = match tag {
            RepetitionTag::Repetition => ":repetition",
            RepetitionTag::Maybe => ":maybe",
        };
        self.interner.intern_string_index(tag_name);
        let tag_node = self.tag_node(tag_name);
        let node = self.arena.alloc_array_with_prefix(tag_node, &items);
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
        self.interner.intern_string_index(tag_name);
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
            self.interner.intern_string_index(":sequence");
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
        NodeData::InputRef { offset, length } => input
            .get(*offset..*offset + *length)
            .is_some_and(|text| text.starts_with(':')),
        _ => false,
    }
}

fn tag_equals(arena: &AstArena, node: NodeId, input: &str, expected: &str) -> bool {
    match arena.get(node) {
        NodeData::Str(text) => text == expected,
        NodeData::InputRef { offset, length } => input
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
    let shape = match arena.get(node) {
        NodeData::Array { start, len } => Shape::Array(*start, *len),
        NodeData::Hash { start, len } => Shape::Hash(*start, *len),
        _ => return node,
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
            NodeData::InputRef { offset, length } => {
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

    let mut key_counts: Vec<(usize, usize)> = Vec::new();
    for &item in items {
        count_keys_in_item(arena, item, &mut key_counts);
    }
    let has_repetition = key_counts.iter().any(|&(_, count)| count > 1);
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

    let mut merged_hash: Vec<(Key, NodeId)> = Vec::new();
    let mut string_parts: Vec<String> = Vec::new();
    let mut first_input_offset: Option<usize> = None;
    let mut next_expected: Option<usize> = None;
    let mut contiguous = true;
    let mut hash_count = 0usize;
    let mut total_items = 0usize;

    for &item in items {
        match arena.get(item) {
            NodeData::Hash { start, len } => {
                let start = *start as usize;
                let len = *len as usize;
                for index in 0..len {
                    let (key, value) = &arena.hash_pairs[start + index];
                    if let Some(position) = merged_hash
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
            NodeData::InputRef { offset, length } => {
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
                total_items += 1;
            }
            NodeData::Str(text) => {
                if !text.starts_with(':') {
                    string_parts.push(text.clone());
                }
                total_items += 1;
            }
            NodeData::Array { .. } => {}
            NodeData::Nil => {}
        }
    }

    if hash_count == total_items && hash_count > 1 {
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
        NodeData::InputRef { offset, length } => {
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

fn merge_hash_pairs(left: &[(Key, NodeId)], right: &[(Key, NodeId)]) -> Vec<(Key, NodeId)> {
    let mut merged: Vec<(Key, NodeId)> = left.to_vec();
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
            let merged = merge_hash_pairs(&left_pairs, &right_pairs);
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
            let mut items = arena.array(left_start, left_len).to_vec();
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
            let mut out = arena.array(left_start, left_len).to_vec();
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
                    NodeData::InputRef { offset, length } => Some((*offset, *length)),
                    _ => None,
                };
                let right_ref = match &right_data {
                    NodeData::InputRef { offset, length } => Some((*offset, *length)),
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

#[derive(Debug, Clone)]
struct Leaf {
    offset: usize,
    length: usize,
    path: Rc<str>,
    capture: Rc<str>,
}

#[derive(Default)]
struct PathState {
    buf: String,
    lens: Vec<usize>,
    segments: Vec<Rc<str>>,
    paths: FastMap<String, Rc<str>>,
}

impl PathState {
    fn new() -> Self {
        Self {
            buf: String::with_capacity(64),
            lens: Vec::with_capacity(8),
            segments: Vec::with_capacity(8),
            paths: FastMap::with_capacity_and_hasher(32, FastBuild),
        }
    }

    fn push_rc(&mut self, segment: Rc<str>) {
        self.lens.push(self.buf.len());
        if !self.buf.is_empty() {
            self.buf.push('.');
        }
        self.buf.push_str(&segment);
        self.segments.push(segment);
    }

    fn push_str(&mut self, segment: &str) {
        self.push_rc(Rc::from(segment));
    }

    fn pop(&mut self) {
        let len = self.lens.pop().unwrap_or(0);
        self.buf.truncate(len);
        self.segments.pop();
    }

    fn capture(&self) -> Rc<str> {
        self.segments
            .last()
            .cloned()
            .unwrap_or_else(|| Rc::from(""))
    }

    fn intern_path(&mut self) -> Rc<str> {
        if let Some(value) = self.paths.get(self.buf.as_str()) {
            return value.clone();
        }
        let value: Rc<str> = Rc::from(self.buf.as_str());
        self.paths.insert(self.buf.clone(), value.clone());
        value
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
    path: &mut PathState,
    out: &mut Vec<Leaf>,
) {
    match arena.get(node) {
        NodeData::Hash { start, len } => {
            let start = *start as usize;
            let len = *len as usize;
            for index in 0..len {
                let key = arena.hash_pairs[start + index].0.clone();
                let value = arena.hash_pairs[start + index].1;
                let shaped = to_parslet_compatible(value, input, arena, interner);
                path.push_rc(key.text);
                collect_leaves(arena, shaped, input, path, out);
                path.pop();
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

fn collect_leaves(
    arena: &AstArena,
    node: NodeId,
    input: &str,
    path: &mut PathState,
    out: &mut Vec<Leaf>,
) {
    match arena.get(node) {
        NodeData::InputRef { offset, length } => {
            let value_len = input.get(*offset..*offset + *length).map_or(0, str::len);
            let leaf_path = path.intern_path();
            let capture = path.capture();
            out.push(Leaf {
                offset: *offset,
                length: value_len,
                path: leaf_path,
                capture,
            });
        }
        NodeData::Array { start, len } => {
            let start = *start as usize;
            let len = *len as usize;
            for index in 0..len {
                let item = arena.array_items[start + index];
                collect_leaves(arena, item, input, path, out);
            }
        }
        NodeData::Hash { start, len } => {
            let start = *start as usize;
            let len = *len as usize;
            if len == 1 {
                let key = arena.hash_pairs[start].0.text.clone();
                let value = arena.hash_pairs[start].1;
                path.push_rc(key);
                collect_leaves(arena, value, input, path, out);
                path.pop();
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
                collect_leaves(arena, value, input, path, out);
                path.pop();
            }
        }
        NodeData::Nil | NodeData::Str(_) => {}
    }
}

#[derive(Debug, Clone)]
struct WorkToken {
    offset: usize,
    length: usize,
    role: String,
    modifiers: Vec<String>,
    language: Option<String>,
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

fn resolve_overlaps(
    mut leaves: Vec<Leaf>,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
    base_offset: usize,
) -> Vec<Leaf> {
    leaves.sort_by(|a, b| {
        (a.offset, a.length, &a.path, &a.capture).cmp(&(b.offset, b.length, &b.path, &b.capture))
    });
    let mut deduped: Vec<Leaf> = Vec::with_capacity(leaves.len());
    for leaf in leaves {
        if leaf.length == 0 {
            continue;
        }
        if leaf.offset + leaf.length > input.len() {
            diagnostics.push(Diagnostic::new(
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
    let mut by_length = deduped;
    by_length.sort_by(|a, b| (a.length, a.offset, &a.path).cmp(&(b.length, b.offset, &b.path)));
    let mut accepted: Vec<Leaf> = Vec::with_capacity(by_length.len());
    let mut intervals: Vec<(usize, usize)> = Vec::with_capacity(by_length.len());
    for leaf in by_length {
        let start = leaf.offset;
        let end = leaf.offset + leaf.length;
        let index = intervals.partition_point(|&(interval_start, _)| interval_start < start);
        let overlaps_prev = index > 0 && intervals[index - 1].1 > start;
        let overlaps_next = index < intervals.len() && intervals[index].0 < end;
        if overlaps_prev || overlaps_next {
            continue;
        }
        intervals.insert(index, (start, end));
        accepted.push(leaf);
    }
    accepted.sort_by_key(|a| (a.offset, a.length));
    accepted
}

fn push_gap(
    out: &mut Vec<WorkToken>,
    start: usize,
    end: usize,
    input: &str,
    parsed_ok: bool,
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
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    let mut run_start = 0usize;
    let mut run_whitespace: Option<bool> = None;
    for (index, character) in text.char_indices() {
        let whitespace = character.is_whitespace();
        match run_whitespace {
            None => run_whitespace = Some(whitespace),
            Some(current) if current != whitespace => {
                runs.push((run_start, index, current));
                run_start = index;
                run_whitespace = Some(whitespace);
            }
            _ => {}
        }
    }
    runs.push((run_start, text.len(), run_whitespace.unwrap_or(false)));

    let recovered_modifiers: Vec<String> = {
        let mut modifiers = defaults.modifiers.clone();
        if !modifiers.iter().any(|value| value == "recovered") {
            modifiers.push("recovered".to_string());
            modifiers.sort();
        }
        modifiers
    };

    for (run_start, run_end, whitespace) in runs {
        if run_end <= run_start {
            continue;
        }
        let (role, modifiers): (&str, Vec<String>) = if whitespace {
            (
                defaults.whitespace_role.as_str(),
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
            (defaults.unparsed_role.as_str(), defaults.modifiers.clone())
        } else {
            (defaults.invalid_role.as_str(), recovered_modifiers.clone())
        };
        out.push(WorkToken {
            offset: start + run_start + base_offset,
            length: run_end - run_start,
            role: role.to_string(),
            modifiers,
            language: None,
        });
    }
}

fn resolve_and_order(
    mut work: Vec<WorkToken>,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<WorkToken> {
    let _ = input;
    work.sort_by(|a, b| (a.offset, a.length, &a.role).cmp(&(b.offset, b.length, &b.role)));
    let mut cursor = 0usize;
    let mut ordered = Vec::with_capacity(work.len());
    for token in work {
        if token.offset < cursor {
            diagnostics.push(Diagnostic::new(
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
    token: &WorkToken,
    region_input: &str,
    base_offset: usize,
    depth: usize,
    stack: &mut Vec<String>,
    diagnostics: &mut Vec<Diagnostic>,
    profile: Option<&mut ProfileAccum>,
) -> Result<Option<Vec<WorkToken>>, Error> {
    let next_depth = depth + 1;
    if next_depth > embed.max_depth || stack.iter().any(|value| value == &embed.language) {
        diagnostics.push(Diagnostic::new(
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
        diagnostics.push(Diagnostic::new(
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
            diagnostics.push(Diagnostic::new(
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
) -> Result<Vec<WorkToken>, Error> {
    let mut parser = Parser::new(
        input,
        &entry.atoms,
        &entry.memo_modes,
        &plan.char_classes,
        &entry.lazy_spines,
    );
    let parse_timer = profile.is_some().then(PhaseTimer::start);
    let raw = parser.parse(entry.root)?;
    if let (Some(accum), Some(timer)) = (profile.as_deref_mut(), parse_timer) {
        accum.parse_ns += timer.elapsed_ns();
    }
    let binding_timer = profile.is_some().then(PhaseTimer::start);
    let mut arena = parser.arena;
    let mut interner = parser.interner;
    let Some(raw) = raw else {
        return Err(Error::unsupported(
            "parse-recovery",
            format!(
                "strict parse failed for {}/{}; parser recovery is outside the generated subset",
                spec.id, entry.name
            ),
        ));
    };
    let mut leaves = Vec::new();
    let mut path = PathState::new();
    collect_captures(
        &mut arena,
        &mut interner,
        raw,
        input,
        &mut path,
        &mut leaves,
    );
    let accepted = resolve_overlaps(leaves, input, diagnostics, base_offset);

    let mut work: Vec<WorkToken> = Vec::new();
    let mut covered_until = 0usize;
    let defaults = &spec.defaults;
    for leaf in accepted {
        if leaf.offset > covered_until {
            push_gap(
                &mut work,
                covered_until,
                leaf.offset,
                input,
                true,
                defaults,
                base_offset,
                diagnostics,
            );
        }
        let (role, binding_modifiers) = spec.resolve_binding(&leaf.path, &leaf.capture);
        let token = WorkToken {
            offset: leaf.offset + base_offset,
            length: leaf.length,
            role: role.to_string(),
            modifiers: binding_modifiers.to_vec(),
            language: None,
        };
        if let Some(embed) = spec.resolve_embed(&leaf.path, &leaf.capture) {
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
            defaults,
            base_offset,
            diagnostics,
        );
    }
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
) -> Result<Vec<WorkToken>, Error> {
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
        let ordered = resolve_and_order(work, input, &mut diagnostics);
        let index = LineIndex::new(input);
        let mut tokens = Vec::with_capacity(ordered.len());
        for raw in ordered {
            let position = index.position_of(input, raw.offset);
            tokens.push(Token {
                offset: raw.offset,
                length: raw.length,
                line: position.0 + 1,
                column: position.1 + 1,
                role: raw.role,
                modifiers: raw.modifiers,
                language: raw.language,
            });
        }
        for diagnostic in &mut diagnostics {
            if let Some(offset) = diagnostic.offset {
                let position = index.position_of(input, offset);
                diagnostic.line = Some(position.0 + 1);
                diagnostic.column = Some(position.1 + 1);
            }
        }
        Ok(TokenStream {
            language: language_id.to_string(),
            entry: entry_name.to_string(),
            tokens,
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
                        role: token.role.clone(),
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
                        role: token.role.clone(),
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
                                    role: token.role.clone(),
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
                        role: token.role.clone(),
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
        for role_token in composed {
            if role_token.length == 0 {
                continue;
            }
            let position = index.position_of(input, offset);
            tokens.push(Token {
                offset,
                length: role_token.length,
                line: position.0 + 1,
                column: position.1 + 1,
                role: role_token.role,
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
            .map(|token| (token.role.as_str(), token.length))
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
            .map(|token| (token.role.as_str(), token.offset, token.length))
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
            .map(|token| (token.role.as_str(), token.offset, token.length))
            .collect();
        assert_eq!(tokens, vec![("keyword", 0, 1)]);
    }
}
