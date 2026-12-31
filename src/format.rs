//! Formatting as a projection of the lossless token model: a typed layout IR
//! (Wadler/Prettier-style document algebra), a declarative formatting model
//! artifact, and full/range/on-type formatters that are minimal, idempotent,
//! token-preserving, trivia-preserving, and malformed-safe.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::incremental::diff_span;
use crate::tokenize::TokenStream;

// ---------------------------------------------------------------------------
// Layout IR: Wadler-style document algebra
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Doc {
    Nil,
    Text(String),
    Concat(Vec<Doc>),
    /// A space when flat, a newline + indent when broken.
    Line,
    /// Nothing when flat, a newline + indent when broken.
    SoftLine,
    /// Always a newline + indent; forces enclosing groups to break.
    HardLine,
    Nest(usize, Box<Doc>),
    Group(Box<Doc>),
    IfBreak(Box<Doc>, Box<Doc>),
}

impl Doc {
    pub fn text(value: impl Into<String>) -> Self {
        Doc::Text(value.into())
    }

    pub fn concat(items: Vec<Doc>) -> Self {
        Doc::Concat(items)
    }

    pub fn to_value(&self) -> Value {
        match self {
            Doc::Nil => serde_json::json!({"kind": "nil"}),
            Doc::Text(text) => serde_json::json!({"kind": "text", "value": text}),
            Doc::Concat(items) => serde_json::json!({
                "kind": "concat",
                "items": items.iter().map(Doc::to_value).collect::<Vec<_>>()
            }),
            Doc::Line => serde_json::json!({"kind": "line"}),
            Doc::SoftLine => serde_json::json!({"kind": "softline"}),
            Doc::HardLine => serde_json::json!({"kind": "hardline"}),
            Doc::Nest(indent, inner) => serde_json::json!({
                "kind": "nest", "indent": indent, "inner": inner.to_value()
            }),
            Doc::Group(inner) => serde_json::json!({"kind": "group", "inner": inner.to_value()}),
            Doc::IfBreak(broken, flat) => serde_json::json!({
                "kind": "ifbreak", "broken": broken.to_value(), "flat": flat.to_value()
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Flat,
    Break,
}

/// Renders a layout document with a maximum line width (columns).
pub fn render(doc: &Doc, width: usize) -> String {
    let mut out = String::new();
    let mut column = 0usize;
    let mut stack: Vec<(usize, Mode, &Doc)> = vec![(0, Mode::Break, doc)];
    while let Some((indent, mode, current)) = stack.pop() {
        match current {
            Doc::Nil => {}
            Doc::Text(text) => {
                out.push_str(text);
                column += text.chars().count();
            }
            Doc::Concat(items) => {
                for item in items.iter().rev() {
                    stack.push((indent, mode, item));
                }
            }
            Doc::Nest(extra, inner) => stack.push((indent + extra, mode, inner)),
            Doc::Line => match mode {
                Mode::Flat => {
                    out.push(' ');
                    column += 1;
                }
                Mode::Break => newline(&mut out, &mut column, indent),
            },
            Doc::SoftLine => {
                if mode == Mode::Break {
                    newline(&mut out, &mut column, indent);
                }
            }
            Doc::HardLine => newline(&mut out, &mut column, indent),
            Doc::Group(inner) => {
                let mut probe: Vec<(usize, Mode, &Doc)> = stack.clone();
                probe.push((indent, Mode::Flat, inner));
                let remaining = width as isize - column as isize;
                if fits(remaining, &probe) {
                    stack.push((indent, Mode::Flat, inner));
                } else {
                    stack.push((indent, Mode::Break, inner));
                }
            }
            Doc::IfBreak(broken, flat) => {
                let chosen = if mode == Mode::Break { broken } else { flat };
                stack.push((indent, mode, chosen));
            }
        }
    }
    out
}

fn newline(out: &mut String, column: &mut usize, indent: usize) {
    out.push('\n');
    for _ in 0..indent {
        out.push(' ');
    }
    *column = indent;
}

fn fits(mut remaining: isize, stack: &[(usize, Mode, &Doc)]) -> bool {
    let mut work: Vec<(usize, Mode, &Doc)> = stack.to_vec();
    while remaining >= 0 {
        let Some((indent, mode, current)) = work.pop() else {
            return true;
        };
        match current {
            Doc::Nil => {}
            Doc::Text(text) => remaining -= text.chars().count() as isize,
            Doc::Concat(items) => {
                for item in items.iter().rev() {
                    work.push((indent, mode, item));
                }
            }
            Doc::Nest(extra, inner) => work.push((indent + extra, mode, inner)),
            Doc::Line => match mode {
                Mode::Flat => remaining -= 1,
                Mode::Break => return true,
            },
            Doc::SoftLine => {
                if mode == Mode::Break {
                    return true;
                }
            }
            Doc::HardLine => return mode == Mode::Break,
            Doc::Group(inner) => work.push((indent, Mode::Flat, inner)),
            Doc::IfBreak(broken, flat) => {
                let chosen = if mode == Mode::Break { broken } else { flat };
                work.push((indent, mode, chosen));
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Formatting model artifact
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Pair {
    pub open: String,
    pub close: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormattingOptions {
    #[serde(default = "default_indent")]
    pub indent_width: usize,
    #[serde(default = "default_width")]
    pub line_width: usize,
    #[serde(default = "default_line_ending")]
    pub line_ending: String,
    #[serde(default = "default_true")]
    pub final_newline: bool,
    #[serde(default = "default_blank")]
    pub max_blank_lines: usize,
}

fn default_indent() -> usize {
    2
}
fn default_width() -> usize {
    80
}
fn default_line_ending() -> String {
    "lf".to_string()
}
fn default_true() -> bool {
    true
}
fn default_blank() -> usize {
    1
}

impl Default for FormattingOptions {
    fn default() -> Self {
        Self {
            indent_width: 2,
            line_width: 80,
            line_ending: "lf".to_string(),
            final_newline: true,
            max_blank_lines: 1,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Constructs {
    #[serde(default)]
    pub pairs: Vec<Pair>,
    #[serde(default)]
    pub separators: Vec<String>,
    /// Tokens that attach to the following token without a space (e.g. `:`).
    #[serde(default)]
    pub space_after: Vec<String>,
    /// Tokens that never take a space before them (e.g. `,`, `;`).
    #[serde(default)]
    pub no_space_before: Vec<String>,
    /// Tokens that never take a space after them (e.g. `.`).
    #[serde(default)]
    pub no_space_after: Vec<String>,
    #[serde(default)]
    pub on_type_triggers: Vec<String>,
    /// Block-document constructs (SML4 block extension, e.g. Markdown/AsciiDoc).
    #[serde(default)]
    pub blocks: BlockConstructs,
}

// ---------------------------------------------------------------------------
// SML4 block constructs: block-document formatting vocabulary
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HeadingBlock {
    pub marker: String,
    #[serde(default = "default_heading_max")]
    pub max_level: usize,
    #[serde(default = "default_true")]
    pub space_after: bool,
    #[serde(default = "default_true")]
    pub trim_indent: bool,
}

fn default_heading_max() -> usize {
    6
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FenceBlock {
    pub marker: String,
    #[serde(default = "default_fence_min")]
    pub min_length: usize,
    /// Whether an opening fence line may carry trailing info text (```lang).
    #[serde(default)]
    pub allow_info: bool,
}

fn default_fence_min() -> usize {
    3
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ListBlock {
    #[serde(default)]
    pub bullets: Vec<String>,
    #[serde(default)]
    pub ordered: Vec<String>,
    /// Repeated markers (AsciiDoc `*`, `**`, `.`, `..`) instead of digits.
    #[serde(default)]
    pub repeat: bool,
    #[serde(default = "default_indent_mode")]
    pub indent: String,
}

fn default_indent_mode() -> String {
    "content".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TableBlock {
    pub delimiter: String,
    #[serde(default)]
    pub align_columns: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CalloutBlock {
    pub open: String,
    pub close: String,
    #[serde(default)]
    pub align_columns: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct BlockConstructs {
    #[serde(default)]
    pub headings: Vec<HeadingBlock>,
    #[serde(default)]
    pub fences: Vec<FenceBlock>,
    #[serde(default)]
    pub lists: Vec<ListBlock>,
    #[serde(default)]
    pub tables: Vec<TableBlock>,
    #[serde(default)]
    pub callouts: Vec<CalloutBlock>,
}

impl BlockConstructs {
    pub fn is_empty(&self) -> bool {
        self.headings.is_empty()
            && self.fences.is_empty()
            && self.lists.is_empty()
            && self.tables.is_empty()
            && self.callouts.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormattingModel {
    pub kind: String,
    pub schema_version: String,
    pub language: String,
    #[serde(default)]
    pub options: FormattingOptions,
    #[serde(default)]
    pub constructs: Constructs,
}

impl FormattingModel {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let kind = value.get("kind").and_then(Value::as_str).unwrap_or_default();
        if kind != "semalume.formatting" {
            return Err(format!("unexpected formatting-model kind: {kind}"));
        }
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        Self::from_json(&text)
    }

    /// A generic default model for brace/paren/bracket languages.
    pub fn generic(language: &str) -> Self {
        Self {
            kind: "semalume.formatting".to_string(),
            schema_version: "1.0.0".to_string(),
            language: language.to_string(),
            options: FormattingOptions::default(),
            constructs: Constructs {
                pairs: vec![
                    Pair { open: "{".into(), close: "}".into() },
                    Pair { open: "[".into(), close: "]".into() },
                    Pair { open: "(".into(), close: ")".into() },
                ],
                separators: vec![",".into()],
                space_after: vec![":".into()],
                no_space_before: vec![
                    ",".into(),
                    ";".into(),
                    "(".into(),
                    ")".into(),
                    "}".into(),
                    "]".into(),
                ],
                no_space_after: vec![
                    ".".into(),
                    "(".into(),
                    "{".into(),
                    "[".into(),
                ],
                on_type_triggers: vec![
                    "}".into(),
                    "]".into(),
                    ")".into(),
                    "\n".into(),
                    ";".into(),
                ],
                blocks: BlockConstructs::default(),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Formatter
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    #[serde(rename = "newText")]
    pub new_text: String,
}

impl TextEdit {
    pub fn to_value(&self) -> Value {
        serde_json::json!({"start": self.start, "end": self.end, "newText": self.new_text})
    }
}

pub fn apply_edits(text: &str, edits: &[TextEdit]) -> String {
    let mut out = text.to_string();
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by(|a, b| b.start.cmp(&a.start));
    for edit in sorted {
        if edit.start <= edit.end && edit.end <= out.len() {
            out.replace_range(edit.start..edit.end, &edit.new_text);
        }
    }
    out
}

#[derive(Debug, Clone)]
struct SigToken<'a> {
    offset: usize,
    length: usize,
    text: &'a str,
    role: &'a str,
    blank_before: bool,
    space_before: bool,
}

fn significant<'a>(stream: &'a TokenStream, input: &'a str) -> Vec<SigToken<'a>> {
    let mut out: Vec<SigToken<'a>> = Vec::new();
    let mut previous_end: Option<usize> = None;
    for token in &stream.tokens {
        let Some(text) = input.get(token.offset..token.offset + token.length) else {
            continue;
        };
        if &*token.role == "whitespace" || text.chars().all(char::is_whitespace) {
            continue;
        }
        let blank_before = previous_end
            .map(|end| {
                input
                    .get(end..token.offset)
                    .map(|gap| gap.bytes().filter(|byte| *byte == b'\n').count() >= 2)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let space_before = previous_end
            .map(|end| end < token.offset)
            .unwrap_or(false);
        previous_end = Some(token.offset + token.length);
        out.push(SigToken {
            offset: token.offset,
            length: token.length,
            text,
            role: &token.role,
            blank_before,
            space_before,
        });
    }
    out
}

fn is_comment(role: &str) -> bool {
    role.starts_with("comment")
}

/// Malformed input safety: recovery regions are never rewritten.
fn has_recovery(stream: &TokenStream) -> bool {
    stream.tokens.iter().any(|token| {
        matches!(&*token.role, "invalid" | "unparsed")
            || token.modifiers.iter().any(|modifier| modifier == "recovered")
    })
}

struct FormatCtx<'a> {
    model: &'a FormattingModel,
}

impl<'a> FormatCtx<'a> {
    fn pair_for_open(&self, text: &str) -> Option<usize> {
        self.model.constructs.pairs.iter().position(|pair| pair.open == text)
    }
    fn pair_for_close(&self, text: &str) -> Option<usize> {
        self.model.constructs.pairs.iter().position(|pair| pair.close == text)
    }
    fn is_separator(&self, text: &str) -> bool {
        self.model.constructs.separators.iter().any(|value| value == text)
    }
    fn is_space_after(&self, text: &str) -> bool {
        self.model.constructs.space_after.iter().any(|value| value == text)
    }
    fn is_no_space_before(&self, text: &str) -> bool {
        self.model.constructs.no_space_before.iter().any(|value| value == text)
    }
    fn is_no_space_after(&self, text: &str) -> bool {
        self.model.constructs.no_space_after.iter().any(|value| value == text)
    }
}

struct Sequence {
    items: Vec<Doc>,
    /// Last plain atom text, for spacing decisions.
    last_text: Option<String>,
    /// Last plain atom role: contiguous tokens of the same role are one
    /// lexical unit (e.g. the quote/content/quote tokens of a string) and
    /// stay together without synthetic spaces.
    last_role: Option<String>,
    empty: bool,
}

impl Sequence {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            last_text: None,
            last_role: None,
            empty: true,
        }
    }

    fn push(
        &mut self,
        doc: Doc,
        text: Option<&str>,
        ctx: &FormatCtx,
        space_before: bool,
        role: Option<&str>,
    ) {
        self.push_bounded(doc, text, text, role, role, ctx, space_before);
    }

    /// Push a nested doc whose boundary text differs from the atom text (a
    /// pair container: the open delimiter leads it and the close delimiter
    /// trails it), so the surrounding spacing rules apply across the
    /// boundary: space before the open delimiter and after the close one.
    fn push_bounded(
        &mut self,
        doc: Doc,
        first_text: Option<&str>,
        last_text: Option<&str>,
        first_role: Option<&str>,
        last_role: Option<&str>,
        ctx: &FormatCtx,
        space_before: bool,
    ) {
        let joined_role = |role: &str| role.starts_with("string") || role.starts_with("comment");
        let same_role = !space_before
            && self.last_role.as_deref().is_some_and(joined_role)
            && first_role.is_some_and(joined_role);
        let needs_space = if self.empty {
            false
        } else if let (Some(last), Some(first)) = (&self.last_text, first_text) {
            !same_role && !ctx.is_no_space_after(last) && !ctx.is_no_space_before(first)
        } else {
            false
        };
        if needs_space {
            self.items.push(Doc::Text(" ".to_string()));
        }
        self.items.push(doc);
        self.last_text = last_text.map(str::to_string);
        self.last_role = last_role.map(str::to_string);
        self.empty = false;
    }

    fn push_break(&mut self, doc: Doc) {
        self.items.push(doc);
        self.last_text = None;
        self.last_role = None;
        self.empty = false;
    }

    fn push_blank_line(&mut self) {
        if !matches!(
            self.items.last(),
            Some(Doc::Line | Doc::SoftLine | Doc::HardLine)
        ) {
            self.items.push(Doc::HardLine);
        }
        self.items.push(Doc::HardLine);
        self.last_text = None;
        self.last_role = None;
        self.empty = false;
    }

    fn into_doc(self) -> Doc {
        match self.items.len() {
            0 => Doc::Nil,
            1 => self.items.into_iter().next().unwrap(),
            _ => Doc::Concat(self.items),
        }
    }
}

/// Builds the layout IR for a balanced token slice. Returns an error when
/// delimiters are unbalanced (the caller leaves malformed input untouched).
fn build_docs(
    tokens: &[SigToken],
    ctx: &FormatCtx,
) -> Result<Doc, String> {
    let mut frames: Vec<(usize, Sequence, bool, String)> = vec![(0, Sequence::new(), false, String::new())];
    for token in tokens {
        let text = token.text;
        if let Some(pair_index) = ctx.pair_for_open(text) {
            frames.push((pair_index, Sequence::new(), token.space_before, token.role.to_string()));
            continue;
        }
        if let Some(pair_index) = ctx.pair_for_close(text) {
            let Some((open_pair, sequence, open_space_before, open_role)) = frames.pop() else {
                return Err("unmatched closing delimiter".to_string());
            };
            if open_pair != pair_index || frames.is_empty() {
                return Err("mismatched closing delimiter".to_string());
            }
            let open = &ctx.model.constructs.pairs[pair_index].open;
            let close = &ctx.model.constructs.pairs[pair_index].close;
            // A separator leaves a trailing Line that already renders a
            // flat space; suppress the adjacent pad there (no double space
            // before the close delimiter).
            let starts_break = matches!(sequence.items.first(), Some(Doc::Line));
            let ends_break = matches!(sequence.items.last(), Some(Doc::Line));
            let inner = sequence.into_doc();
            let container = if matches!(inner, Doc::Nil) {
                Doc::Text(format!("{open}{close}"))
            } else {
                let indent = ctx.model.options.indent_width;
                // A space inside the pair while the group stays flat
                // (`{ a }`); a newline + indent once it breaks. The model
                // can suppress the flat padding via `no_space_after` the
                // open delimiter or `no_space_before` the close delimiter
                // (`(a, b)`, `[1, 2, 3]`).
                let left_pad = !ctx.is_no_space_after(open);
                let right_pad = !ctx.is_no_space_before(close);
                let pad = |already_spaced: bool, allowed: bool| {
                    Doc::IfBreak(
                        Box::new(Doc::SoftLine),
                        Box::new(if already_spaced || !allowed {
                            Doc::Text(String::new())
                        } else {
                            Doc::Text(" ".to_string())
                        }),
                    )
                };
                Doc::Group(Box::new(Doc::Concat(vec![
                    Doc::Text(open.clone()),
                    Doc::Nest(
                        indent,
                        Box::new(Doc::Concat(vec![pad(starts_break, left_pad), inner])),
                    ),
                    pad(ends_break, right_pad),
                    Doc::Text(close.clone()),
                ])))
            };
            let parent = &mut frames.last_mut().unwrap().1;
            parent.push_bounded(
                container,
                Some(open),
                Some(close),
                Some(&open_role),
                Some(&*token.role),
                ctx,
                open_space_before,
            );
            continue;
        }
        let pending_blank = token.blank_before;
        let frame = &mut frames.last_mut().unwrap().1;
        if is_comment(&token.role) {
            if pending_blank && ctx.model.options.max_blank_lines > 0 {
                frame.push_blank_line();
            }
            frame.push_break(Doc::Text(text.to_string()));
            if !text.contains('\n') {
                frame.push_break(Doc::HardLine);
            }
            continue;
        }
        if ctx.is_separator(text) {
            frame.push(Doc::Text(text.to_string()), Some(text), ctx, token.space_before, Some(&*token.role));
            frame.push_break(Doc::Line);
            continue;
        }
        if ctx.is_space_after(text) {
            frame.push(
                Doc::Text(format!("{text} ")),
                None,
                ctx,
                token.space_before,
                Some(&*token.role),
            );
            continue;
        }
        if pending_blank && ctx.model.options.max_blank_lines > 0 && !frame.empty {
            frame.push_blank_line();
        }
        frame.push(
            Doc::Text(text.to_string()),
            Some(text),
            ctx,
            token.space_before,
            Some(&*token.role),
        );
    }
    if frames.len() != 1 {
        return Err("unclosed delimiter".to_string());
    }
    let sequence = frames.pop().unwrap().1;
    Ok(sequence.into_doc())
}

fn finish(mut text: String, input: &str, options: &FormattingOptions) -> String {
    // Trim trailing whitespace on every line.
    let trimmed: String = text
        .split('\n')
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    text = trimmed;
    if options.final_newline {
        if !text.ends_with('\n') {
            text.push('\n');
        }
    } else {
        while text.ends_with('\n') {
            text.pop();
        }
    }
    let crlf = match options.line_ending.as_str() {
        "crlf" => true,
        "auto" => input.contains("\r\n"),
        _ => false,
    };
    if crlf {
        text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    } else {
        text = text.replace("\r\n", "\n");
    }
    text
}

// ---------------------------------------------------------------------------
// Block-document formatting (SML4 block constructs)
// ---------------------------------------------------------------------------

/// Malformed-input gate for block formatting: hard invalid tokens and
/// recovered regions are never rewritten. `unparsed` regions are tolerated
/// because the block grammars leave block markers unparsed.
fn has_block_recovery(stream: &TokenStream) -> bool {
    stream.tokens.iter().any(|token| {
        &*token.role == "invalid"
            || token.modifiers.iter().any(|modifier| modifier == "recovered")
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockLineKind {
    Normal,
    FenceOpen,
    FenceClose,
    FenceBody,
}

fn fence_marker_char(spec: &FenceBlock) -> Option<char> {
    spec.marker.chars().next()
}

fn fence_open_match(blocks: &BlockConstructs, line: &str) -> Option<(usize, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    for (index, spec) in blocks.fences.iter().enumerate() {
        let Some(ch) = fence_marker_char(spec) else { continue };
        let run = trimmed.chars().take_while(|c| *c == ch).count();
        if run < spec.min_length.max(1) {
            continue;
        }
        let rest: String = trimmed.chars().skip(run).collect();
        if !rest.trim().is_empty() && !spec.allow_info {
            continue;
        }
        return Some((index, run));
    }
    None
}

fn fence_close_match(blocks: &BlockConstructs, line: &str, index: usize, open_run: usize) -> bool {
    let Some(spec) = blocks.fences.get(index) else { return false };
    let Some(ch) = fence_marker_char(spec) else { return false };
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let run = trimmed.chars().take_while(|c| *c == ch).count();
    if run < open_run {
        return false;
    }
    trimmed.chars().skip(run).all(|c| c == ' ' || c == '\t')
}

fn classify_block_lines(blocks: &BlockConstructs, lines: &[String]) -> Vec<BlockLineKind> {
    let mut kinds = vec![BlockLineKind::Normal; lines.len()];
    let mut open: Option<(usize, usize)> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some((fi, run)) = open {
            if fence_close_match(blocks, line, fi, run) {
                kinds[i] = BlockLineKind::FenceClose;
                open = None;
            } else {
                kinds[i] = BlockLineKind::FenceBody;
            }
        } else if let Some((fi, run)) = fence_open_match(blocks, line) {
            kinds[i] = BlockLineKind::FenceOpen;
            open = Some((fi, run));
        }
    }
    kinds
}

fn render_heading_line(blocks: &BlockConstructs, line: &str) -> Option<String> {
    for spec in &blocks.headings {
        if spec.marker.chars().count() != 1 {
            continue;
        }
        let Some(ch) = spec.marker.chars().next() else { continue };
        let trimmed = if spec.trim_indent {
            line.trim_start_matches(' ')
        } else {
            line
        };
        let run = trimmed.chars().take_while(|c| *c == ch).count();
        if run == 0 || run > spec.max_level {
            continue;
        }
        let marker: String = trimmed.chars().take(run).collect();
        let rest: String = trimmed.chars().skip(run).collect();
        let body = rest.trim();
        let rendered = if body.is_empty() {
            marker
        } else if spec.space_after {
            format!("{marker} {body}")
        } else {
            format!("{marker}{rest}")
        };
        return Some(rendered);
    }
    None
}

struct ListMatch {
    indent: usize,
    marker: String,
    rest: String,
}

fn parse_list_item(blocks: &BlockConstructs, line: &str) -> Option<ListMatch> {
    for spec in &blocks.lists {
        let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        let rest_line: String = line.chars().skip(indent).collect();
        for bullet in &spec.bullets {
            let Some(ch) = bullet.chars().next() else { continue };
            let run = rest_line.chars().take_while(|c| *c == ch).count();
            if run == 0 {
                continue;
            }
            if run > 1 && !spec.repeat {
                continue;
            }
            let after: String = rest_line.chars().skip(run).collect();
            if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
                continue;
            }
            let marker: String = rest_line.chars().take(run).collect();
            return Some(ListMatch {
                indent,
                marker,
                rest: after.trim().to_string(),
            });
        }
        for delim in &spec.ordered {
            let Some(d) = delim.chars().next() else { continue };
            if spec.repeat {
                let run = rest_line.chars().take_while(|c| *c == d).count();
                if run == 0 {
                    continue;
                }
                let after: String = rest_line.chars().skip(run).collect();
                if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
                    continue;
                }
                let marker: String = rest_line.chars().take(run).collect();
                return Some(ListMatch {
                    indent,
                    marker,
                    rest: after.trim().to_string(),
                });
            } else {
                let digits = rest_line.chars().take_while(|c| c.is_ascii_digit()).count();
                if digits == 0 {
                    continue;
                }
                if rest_line.chars().nth(digits) != Some(d) {
                    continue;
                }
                let after: String = rest_line.chars().skip(digits + 1).collect();
                if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
                    continue;
                }
                let marker: String = rest_line.chars().take(digits + 1).collect();
                return Some(ListMatch {
                    indent,
                    marker,
                    rest: after.trim().to_string(),
                });
            }
        }
    }
    None
}

fn table_char(table: &TableBlock) -> Option<char> {
    table.delimiter.chars().next()
}

fn is_table_row(line: &str, table: &TableBlock) -> bool {
    let Some(d) = table_char(table) else { return false };
    let trimmed = line.trim();
    trimmed.starts_with(d) && trimmed.chars().filter(|c| *c == d).count() >= 2
}

fn split_table_cells(line: &str, d: char) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix(d).unwrap_or(trimmed);
    let inner = inner.strip_suffix(d).unwrap_or(inner);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            cur.push(ch);
            if let Some(next) = chars.next() {
                cur.push(next);
            }
            continue;
        }
        if ch == d {
            cells.push(cur.trim().to_string());
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    cells.push(cur.trim().to_string());
    cells
}

fn is_separator_cell(cell: &str) -> bool {
    !cell.is_empty()
        && cell.chars().all(|c| c == '-' || c == ':')
        && cell.contains('-')
}

fn column_alignment(cell: &str) -> char {
    let left = cell.starts_with(':');
    let right = cell.ends_with(':');
    match (left, right) {
        (true, true) => 'c',
        (true, _) => 'l',
        (_, true) => 'r',
        _ => 'n',
    }
}

fn pad_cell(content: &str, width: usize, align: char) -> String {
    let len = content.chars().count();
    if len >= width {
        return content.to_string();
    }
    let pad = width - len;
    match align {
        'r' => format!("{}{}", " ".repeat(pad), content),
        'c' => {
            let left = pad / 2;
            let right = pad - left;
            format!("{}{}{}", " ".repeat(left), content, " ".repeat(right))
        }
        _ => format!("{}{}", content, " ".repeat(pad)),
    }
}

fn format_table(lines: &[String], table: &TableBlock) -> Option<Vec<String>> {
    if !table.align_columns {
        return None;
    }
    let d = table_char(table)?;
    let rows: Vec<Vec<String>> = lines.iter().map(|line| split_table_cells(line, d)).collect();
    let ncols = rows.first()?.len();
    if ncols == 0 || rows.iter().any(|row| row.len() != ncols) {
        return None;
    }
    let separator: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.iter().all(|cell| is_separator_cell(cell)))
        .map(|(index, _)| index)
        .collect();
    if separator.is_empty() {
        return None;
    }
    let aligns: Vec<char> = rows[separator[0]]
        .iter()
        .map(|cell| column_alignment(cell))
        .collect();
    let mut widths = vec![0usize; ncols];
    for row in &rows {
        for (col, cell) in row.iter().enumerate() {
            widths[col] = widths[col].max(cell.chars().count());
        }
    }
    for width in &mut widths {
        *width = (*width).max(3);
    }
    let mut out = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let mut cells = Vec::with_capacity(ncols);
        if separator.contains(&index) {
            // Separator cell text (dashes + alignment colons) is preserved
            // verbatim so non-whitespace characters are never rewritten.
            for col in 0..ncols {
                cells.push(pad_cell(&row[col], widths[col], 'n'));
            }
        } else {
            for col in 0..ncols {
                let align = aligns.get(col).copied().unwrap_or('n');
                cells.push(pad_cell(&row[col], widths[col], align));
            }
        }
        out.push(format!("| {} |", cells.join(" | ")));
    }
    Some(out)
}

fn parse_callout_line(line: &str, callouts: &[CalloutBlock]) -> Option<(String, String)> {
    let trimmed_end = line.trim_end();
    for callout in callouts {
        if callout.open.is_empty() || callout.close.is_empty() {
            continue;
        }
        let Some(pos) = trimmed_end.rfind(&callout.open) else { continue };
        let tail = &trimmed_end[pos..];
        if !tail.ends_with(&callout.close) {
            continue;
        }
        let end_len = tail.len() - callout.close.len();
        if end_len < callout.open.len() {
            continue;
        }
        let inner = &tail[callout.open.len()..end_len];
        if inner.is_empty() || !inner.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let prefix = trimmed_end[..pos].trim_end().to_string();
        if prefix.is_empty() {
            continue;
        }
        return Some((prefix, tail.to_string()));
    }
    None
}

fn align_callouts(lines: &mut [String], callouts: &[CalloutBlock]) {
    let mut i = 0usize;
    while i < lines.len() {
        if parse_callout_line(&lines[i], callouts).is_none() {
            i += 1;
            continue;
        }
        let mut group: Vec<(usize, String, String)> = Vec::new();
        let mut j = i;
        while j < lines.len() {
            match parse_callout_line(&lines[j], callouts) {
                Some((prefix, marker)) => {
                    group.push((j, prefix, marker));
                    j += 1;
                }
                None => break,
            }
        }
        if group.len() >= 2 {
            let max_width = group
                .iter()
                .map(|(_, prefix, _)| prefix.chars().count())
                .max()
                .unwrap_or(0);
            for (index, prefix, marker) in group {
                let padding = max_width - prefix.chars().count();
                lines[index] = format!("{prefix}{} {marker}", " ".repeat(padding));
            }
        }
        i = j;
    }
}

fn format_block_lines(lines: &[String], model: &FormattingModel) -> Vec<String> {
    let blocks = &model.constructs.blocks;
    let kinds = classify_block_lines(blocks, lines);
    let table_spec = blocks.tables.first();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut verbatim: Vec<bool> = Vec::with_capacity(lines.len());
    let mut list_ctx: Option<(usize, usize)> = None;
    let mut i = 0usize;
    while i < lines.len() {
        match kinds[i] {
            BlockLineKind::FenceOpen | BlockLineKind::FenceClose => {
                out.push(lines[i].trim_end().to_string());
                verbatim.push(true);
                list_ctx = None;
                i += 1;
            }
            BlockLineKind::FenceBody => {
                let mut j = i;
                while j < lines.len() && kinds[j] == BlockLineKind::FenceBody {
                    j += 1;
                }
                let mut body: Vec<String> = lines[i..j].to_vec();
                if blocks.callouts.iter().any(|c| c.align_columns) {
                    align_callouts(&mut body, &blocks.callouts);
                }
                for line in body {
                    out.push(line);
                    verbatim.push(true);
                }
                i = j;
            }
            BlockLineKind::Normal => {
                let line = &lines[i];
                if line.trim().is_empty() {
                    out.push(String::new());
                    verbatim.push(false);
                    i += 1;
                    continue;
                }
                if let Some(table) = table_spec {
                    if table.align_columns && is_table_row(line, table) {
                        let mut j = i;
                        while j < lines.len()
                            && kinds[j] == BlockLineKind::Normal
                            && is_table_row(&lines[j], table)
                        {
                            j += 1;
                        }
                        if j - i >= 2 {
                            if let Some(formatted) = format_table(&lines[i..j], table) {
                                let count = formatted.len();
                                out.extend(formatted);
                                verbatim.extend(std::iter::repeat(false).take(count));
                                i = j;
                                list_ctx = None;
                                continue;
                            }
                        }
                    }
                }
                if let Some(rendered) = render_heading_line(blocks, line) {
                    out.push(rendered);
                    verbatim.push(false);
                    list_ctx = None;
                    i += 1;
                    continue;
                }
                if let Some(item) = parse_list_item(blocks, line) {
                    let marker_len = item.marker.chars().count();
                    let content_col = item.indent + marker_len + 1;
                    out.push(format!(
                        "{}{} {}",
                        " ".repeat(item.indent),
                        item.marker,
                        item.rest
                    ));
                    verbatim.push(false);
                    list_ctx = Some((item.indent, content_col));
                    i += 1;
                    continue;
                }
                if let Some((base, content_col)) = list_ctx {
                    let lead = line
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .count();
                    if lead > base {
                        let body = line.trim();
                        out.push(format!("{}{}", " ".repeat(content_col), body));
                        verbatim.push(false);
                        i += 1;
                        continue;
                    }
                    list_ctx = None;
                }
                out.push(line.trim_end().to_string());
                verbatim.push(false);
                i += 1;
            }
        }
    }
    let max_blank = model.options.max_blank_lines;
    let mut collapsed: Vec<String> = Vec::with_capacity(out.len());
    let mut blank_run = 0usize;
    for (index, line) in out.into_iter().enumerate() {
        let is_blank = !verbatim[index] && line.trim().is_empty();
        if is_blank {
            blank_run += 1;
            if blank_run <= max_blank {
                collapsed.push(String::new());
            }
        } else {
            blank_run = 0;
            collapsed.push(line);
        }
    }
    collapsed
}

fn split_block_lines(input: &str) -> Vec<String> {
    let normalized = input.replace("\r\n", "\n");
    let body = normalized.strip_suffix('\n').unwrap_or(&normalized);
    body.split('\n').map(str::to_string).collect()
}

fn format_block_document(input: &str, model: &FormattingModel) -> String {
    if input.is_empty() {
        return String::new();
    }
    let lines = split_block_lines(input);
    let formatted_lines = format_block_lines(&lines, model);
    let mut text = formatted_lines.join("\n");
    if model.options.final_newline {
        if !text.ends_with('\n') {
            text.push('\n');
        }
    } else {
        while text.ends_with('\n') {
            text.pop();
        }
    }
    let crlf = match model.options.line_ending.as_str() {
        "crlf" => true,
        "auto" => input.contains("\r\n"),
        _ => false,
    };
    if crlf {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        text.replace("\r\n", "\n")
    }
}

fn block_line_spans(input: &str) -> Vec<(usize, usize, usize)> {
    let mut spans = Vec::new();
    let bytes = input.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let content_end = if i > start && bytes[i - 1] == b'\r' { i - 1 } else { i };
            spans.push((start, content_end, i + 1));
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        spans.push((start, bytes.len(), bytes.len()));
    }
    spans
}

fn format_range_blocks(
    input: &str,
    model: &FormattingModel,
    range_start: usize,
    range_end: usize,
) -> Vec<TextEdit> {
    if input.is_empty() {
        return Vec::new();
    }
    let spans = block_line_spans(input);
    if spans.is_empty() {
        return Vec::new();
    }
    let lines: Vec<String> = spans
        .iter()
        .map(|(start, content_end, _)| input[*start..*content_end].to_string())
        .collect();
    let kinds = classify_block_lines(&model.constructs.blocks, &lines);
    let selected: Vec<usize> = spans
        .iter()
        .enumerate()
        .filter(|(_, (start, _, end))| *start >= range_start && *end <= range_end)
        .map(|(index, _)| index)
        .collect();
    if selected.is_empty() {
        return Vec::new();
    }
    let mut index = 0usize;
    while index < spans.len() {
        if kinds[index] == BlockLineKind::Normal {
            index += 1;
            continue;
        }
        let mut end = index;
        while end < spans.len() && kinds[end] != BlockLineKind::Normal {
            end += 1;
        }
        let any_selected = (index..end).any(|i| selected.contains(&i));
        let all_selected = (index..end).all(|i| selected.contains(&i));
        if any_selected && !all_selected {
            return Vec::new();
        }
        index = end;
    }
    let first = *selected.first().unwrap();
    let last = *selected.last().unwrap();
    let slice_start = spans[first].0;
    let slice_end = spans[last].2;
    let original = &input[slice_start..slice_end];
    if original.contains('\r') {
        return Vec::new();
    }
    let slice_lines: Vec<String> = lines[first..=last].to_vec();
    let formatted_lines = format_block_lines(&slice_lines, model);
    let mut new_text = formatted_lines.join("\n");
    if spans[last].2 > spans[last].1 {
        new_text.push('\n');
    }
    if new_text == original {
        return Vec::new();
    }
    vec![TextEdit {
        start: slice_start,
        end: slice_end,
        new_text,
    }]
}

/// Full-document formatting: returns a single minimal edit, or no edits when
/// the document is already formatted. Malformed (unbalanced) input yields an
/// empty edit list (unsafe regions are left untouched).
pub fn format_document(
    stream: &TokenStream,
    input: &str,
    model: &FormattingModel,
) -> Result<Vec<TextEdit>, String> {
    if !model.constructs.blocks.is_empty() {
        if input.is_empty() || has_block_recovery(stream) {
            return Ok(Vec::new());
        }
        let formatted = format_block_document(input, model);
        if formatted == input {
            return Ok(Vec::new());
        }
        let (start, old_end, new_end) = diff_span(input, &formatted);
        return Ok(vec![TextEdit {
            start,
            end: old_end,
            new_text: formatted[start.min(new_end)..new_end].to_string(),
        }]);
    }
    let tokens = significant(stream, input);
    if tokens.is_empty() || has_recovery(stream) {
        return Ok(Vec::new());
    }
    let ctx = FormatCtx { model };
    let doc = match build_docs(&tokens, &ctx) {
        Ok(doc) => doc,
        Err(_) => return Ok(Vec::new()),
    };
    let rendered = render(&doc, model.options.line_width);
    let formatted = finish(rendered, input, &model.options);
    if formatted == input {
        return Ok(Vec::new());
    }
    let (start, old_end, new_end) = diff_span(input, &formatted);
    Ok(vec![TextEdit {
        start,
        end: old_end,
        new_text: formatted[start.min(new_end)..new_end].to_string(),
    }])
}

fn line_span(input: &str, offset: usize) -> (usize, usize) {
    let clamped = offset.min(input.len());
    let start = input[..clamped].rfind('\n').map(|index| index + 1).unwrap_or(0);
    let end = input[clamped..]
        .find('\n')
        .map(|index| clamped + index)
        .unwrap_or(input.len());
    (start, end)
}

fn line_indent(input: &str, line_start: usize) -> String {
    input[line_start..]
        .chars()
        .take_while(|character| *character == ' ' || *character == '\t')
        .collect()
}

/// Range formatting: formats the outermost balanced groups fully contained in
/// the range (and nothing outside it). Interior/misaligned ranges yield no
/// edits so unrelated text is never rewritten.
pub fn format_range(
    stream: &TokenStream,
    input: &str,
    model: &FormattingModel,
    range_start: usize,
    range_end: usize,
) -> Result<Vec<TextEdit>, String> {
    if !model.constructs.blocks.is_empty() {
        if has_block_recovery(stream) {
            return Ok(Vec::new());
        }
        return Ok(format_range_blocks(input, model, range_start, range_end));
    }
    if has_recovery(stream) {
        return Ok(Vec::new());
    }
    let tokens = significant(stream, input);
    let ctx = FormatCtx { model };
    let mut stack: Vec<(usize, usize, usize)> = Vec::new(); // (pair, open_index, token_index)
    let mut groups: Vec<(usize, usize, usize)> = Vec::new(); // (open_offset, close_end, open_token_idx)
    for (index, token) in tokens.iter().enumerate() {
        if let Some(pair) = ctx.pair_for_open(token.text) {
            stack.push((pair, token.offset, index));
        } else if let Some(pair) = ctx.pair_for_close(token.text) {
            if let Some((open_pair, open_offset, open_index)) = stack.pop() {
                if open_pair == pair {
                    groups.push((open_offset, token.offset + token.length, open_index));
                }
            }
        }
    }
    groups.sort_by_key(|group| (group.0, std::cmp::Reverse(group.1)));
    let mut candidates: Vec<(usize, usize, usize)> = Vec::new();
    for group in &groups {
        if group.0 >= range_start && group.1 <= range_end {
            let contained = candidates
                .iter()
                .any(|outer| outer.0 <= group.0 && group.1 <= outer.1);
            if !contained {
                candidates.push(*group);
            }
        }
    }
    let mut edits = Vec::new();
    for (open_offset, close_end, open_index) in candidates {
        // Token slice for this group (inclusive of nested delimiters).
        let mut depth = 0usize;
        let mut end_index = open_index;
        for (index, token) in tokens.iter().enumerate().skip(open_index) {
            if ctx.pair_for_open(token.text).is_some() {
                depth += 1;
            } else if ctx.pair_for_close(token.text).is_some() {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end_index = index;
                    break;
                }
            }
        }
        let slice = &tokens[open_index..=end_index.min(tokens.len().saturating_sub(1))];
        let Ok(doc) = build_docs(slice, &ctx) else {
            continue;
        };
        let base_indent = line_indent(input, line_span(input, open_offset).0);
        let rendered = render(&doc, model.options.line_width);
        let mut formatted = rendered
            .split('\n')
            .enumerate()
            .map(|(index, line)| {
                if index == 0 {
                    line.to_string()
                } else {
                    format!("{base_indent}{line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        formatted = formatted
            .split('\n')
            .map(|line| line.trim_end())
            .collect::<Vec<_>>()
            .join("\n");
        let original = &input[open_offset..close_end];
        if formatted != original {
            edits.push(TextEdit {
                start: open_offset,
                end: close_end,
                new_text: formatted,
            });
        }
    }
    Ok(edits)
}

pub fn on_type_triggers(model: &FormattingModel) -> &[String] {
    &model.constructs.on_type_triggers
}

/// On-type formatting: when the typed character is a configured trigger,
/// format the line containing `offset` using range formatting.
pub fn format_on_type(
    stream: &TokenStream,
    input: &str,
    model: &FormattingModel,
    offset: usize,
    typed: &str,
) -> Result<Vec<TextEdit>, String> {
    let triggered = model
        .constructs
        .on_type_triggers
        .iter()
        .any(|trigger| trigger == typed || (trigger == "\n" && typed == "\n"));
    if !triggered {
        return Ok(Vec::new());
    }
    let (start, end) = line_span(input, offset.saturating_sub(1));
    format_range(stream, input, model, start, end + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_ir_groups_and_breaks() {
        let doc = Doc::Group(Box::new(Doc::Concat(vec![
            Doc::Text("[".into()),
            Doc::Nest(
                2,
                Box::new(Doc::Concat(vec![
                    Doc::SoftLine,
                    Doc::Text("1,".into()),
                    Doc::Line,
                    Doc::Text("2".into()),
                ])),
            ),
            Doc::SoftLine,
            Doc::Text("]".into()),
        ])));
        assert_eq!(render(&doc, 80), "[1, 2]");
        assert_eq!(render(&doc, 3), "[\n  1,\n  2\n]");
    }

    #[test]
    fn layout_ir_hardline_forces_break_and_ifbreak() {
        let doc = Doc::Group(Box::new(Doc::Concat(vec![
            Doc::Text("a".into()),
            Doc::IfBreak(Box::new(Doc::Text("B".into())), Box::new(Doc::Text("F".into()))),
            Doc::HardLine,
            Doc::Text("c".into()),
        ])));
        assert_eq!(render(&doc, 80), "aB\nc");
    }

    fn demo_model() -> FormattingModel {
        FormattingModel {
            kind: "semalume.formatting".into(),
            schema_version: "1.0.0".into(),
            language: "demo".into(),
            options: FormattingOptions::default(),
            constructs: Constructs {
                pairs: vec![Pair {
                    open: "{".into(),
                    close: "}".into(),
                }],
                separators: vec![";".into()],
                no_space_before: vec![";".into()],
                ..Constructs::default()
            },
        }
    }

    fn sig_tokens<'a>(pairs: &'a [(&'a str, &'a str)]) -> Vec<SigToken<'a>> {
        pairs
            .iter()
            .enumerate()
            .map(|(index, (text, role))| SigToken {
                offset: 0,
                length: text.len(),
                text,
                role,
                blank_before: false,
                space_before: index > 0,
            })
            .collect()
    }

    #[test]
    fn pair_containers_take_boundary_spacing_and_flat_padding() {
        let model = demo_model();
        let ctx = FormatCtx { model: &model };
        let tokens = sig_tokens(&[
            ("class", "text"),
            ("A", "text"),
            ("{", "punctuation"),
            ("int", "text"),
            ("x", "text"),
            ("=", "text"),
            ("1", "number"),
            (";", "punctuation"),
            ("}", "punctuation"),
        ]);
        let doc = build_docs(&tokens, &ctx).expect("balanced");
        // Space before the open delimiter, around the flat contents and
        // after the close delimiter; a separator's trailing Line already
        // renders the flat space before `}` (no double space).
        assert_eq!(render(&doc, 80), "class A { int x = 1; }");
    }

    #[test]
    fn pair_containers_break_when_the_group_overflows() {
        let model = demo_model();
        let ctx = FormatCtx { model: &model };
        let tokens = sig_tokens(&[
            ("class", "text"),
            ("A", "text"),
            ("{", "punctuation"),
            ("int", "text"),
            ("x", "text"),
            ("}", "punctuation"),
        ]);
        let doc = build_docs(&tokens, &ctx).expect("balanced");
        assert_eq!(render(&doc, 80), "class A { int x }");
        assert_eq!(render(&doc, 10), "class A {\n  int x\n}");
    }

    #[test]
    fn flat_padding_is_model_driven() {
        let mut model = demo_model();
        model.constructs.pairs.push(Pair {
            open: "(".into(),
            close: ")".into(),
        });
        model.constructs.pairs.push(Pair {
            open: "[".into(),
            close: "]".into(),
        });
        model.constructs.separators.push(",".into());
        model.constructs.no_space_before.extend(
            ["(", ")", ",", "]"].into_iter().map(str::to_string),
        );
        model
            .constructs
            .no_space_after
            .extend(["(", "["].into_iter().map(str::to_string));
        let ctx = FormatCtx { model: &model };
        let tokens = sig_tokens(&[
            ("f", "text"),
            ("(", "punctuation"),
            ("a", "text"),
            (",", "punctuation"),
            ("b", "text"),
            (")", "punctuation"),
            ("[", "punctuation"),
            ("1", "punctuation"),
            ("]", "punctuation"),
        ]);
        let doc = build_docs(&tokens, &ctx).expect("balanced");
        // `no_space_before "("` keeps `f(` together; `no_space_after "("`
        // and `no_space_before ")"` suppress the flat inner padding; the
        // `[`/`]` pair suppresses only its inner padding (space before `[`
        // remains).
        assert_eq!(render(&doc, 80), "f(a, b) [1]");
    }

    #[test]
    fn generic_model_keeps_json_compact() {
        let model = FormattingModel::generic("json");
        let ctx = FormatCtx { model: &model };
        let tokens = sig_tokens(&[
            ("{", "punctuation"),
            ("\"a\"", "string"),
            (":", "punctuation"),
            ("1", "number"),
            ("}", "punctuation"),
        ]);
        let doc = build_docs(&tokens, &ctx).expect("balanced");
        assert_eq!(render(&doc, 80), "{\"a\": 1}");
    }
}
