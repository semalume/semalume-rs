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
                no_space_before: vec![",".into(), ";".into()],
                no_space_after: vec![".".into()],
                on_type_triggers: vec![
                    "}".into(),
                    "]".into(),
                    ")".into(),
                    "\n".into(),
                    ";".into(),
                ],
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
}

fn significant<'a>(stream: &'a TokenStream, input: &'a str) -> Vec<SigToken<'a>> {
    let mut out: Vec<SigToken<'a>> = Vec::new();
    let mut previous_end: Option<usize> = None;
    for token in &stream.tokens {
        let Some(text) = input.get(token.offset..token.offset + token.length) else {
            continue;
        };
        if token.role == "whitespace" {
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
        previous_end = Some(token.offset + token.length);
        out.push(SigToken {
            offset: token.offset,
            length: token.length,
            text,
            role: &token.role,
            blank_before,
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
        matches!(token.role.as_str(), "invalid" | "unparsed")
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
    empty: bool,
}

impl Sequence {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            last_text: None,
            empty: true,
        }
    }

    fn push(&mut self, doc: Doc, first_text: Option<&str>, ctx: &FormatCtx) {
        let needs_space = if self.empty {
            false
        } else if let (Some(last), Some(first)) = (&self.last_text, first_text) {
            !ctx.is_no_space_after(last) && !ctx.is_no_space_before(first)
        } else {
            false
        };
        if needs_space {
            self.items.push(Doc::Text(" ".to_string()));
        }
        self.items.push(doc);
        self.last_text = first_text.map(str::to_string);
        self.empty = false;
    }

    fn push_break(&mut self, doc: Doc) {
        self.items.push(doc);
        self.last_text = None;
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
    let mut frames: Vec<(usize, Sequence)> = vec![(0, Sequence::new())];
    for token in tokens {
        let text = token.text;
        if let Some(pair_index) = ctx.pair_for_open(text) {
            frames.push((pair_index, Sequence::new()));
            continue;
        }
        if let Some(pair_index) = ctx.pair_for_close(text) {
            let Some((open_pair, sequence)) = frames.pop() else {
                return Err("unmatched closing delimiter".to_string());
            };
            if open_pair != pair_index || frames.is_empty() {
                return Err("mismatched closing delimiter".to_string());
            }
            let open = &ctx.model.constructs.pairs[pair_index].open;
            let close = &ctx.model.constructs.pairs[pair_index].close;
            let inner = sequence.into_doc();
            let container = if matches!(inner, Doc::Nil) {
                Doc::Text(format!("{open}{close}"))
            } else {
                let indent = ctx.model.options.indent_width;
                Doc::Group(Box::new(Doc::Concat(vec![
                    Doc::Text(open.clone()),
                    Doc::Nest(
                        indent,
                        Box::new(Doc::Concat(vec![Doc::SoftLine, inner])),
                    ),
                    Doc::SoftLine,
                    Doc::Text(close.clone()),
                ])))
            };
            let parent = &mut frames.last_mut().unwrap().1;
            parent.push(container, None, ctx);
            continue;
        }
        let pending_blank = token.blank_before;
        let frame = &mut frames.last_mut().unwrap().1;
        if is_comment(token.role) {
            if pending_blank && ctx.model.options.max_blank_lines > 0 {
                frame.push_break(Doc::HardLine);
            }
            frame.push_break(Doc::Text(text.to_string()));
            if !text.contains('\n') {
                frame.push_break(Doc::HardLine);
            }
            continue;
        }
        if ctx.is_separator(text) {
            frame.push(Doc::Text(text.to_string()), Some(text), ctx);
            frame.push_break(Doc::Line);
            continue;
        }
        if ctx.is_space_after(text) {
            frame.push(Doc::Text(format!("{text} ")), None, ctx);
            continue;
        }
        if pending_blank && ctx.model.options.max_blank_lines > 0 && !frame.empty {
            frame.push_break(Doc::HardLine);
        }
        frame.push(Doc::Text(text.to_string()), Some(text), ctx);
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

/// Full-document formatting: returns a single minimal edit, or no edits when
/// the document is already formatted. Malformed (unbalanced) input yields an
/// empty edit list (unsafe regions are left untouched).
pub fn format_document(
    stream: &TokenStream,
    input: &str,
    model: &FormattingModel,
) -> Result<Vec<TextEdit>, String> {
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
}
