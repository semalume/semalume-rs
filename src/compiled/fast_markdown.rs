//! Specialized fast path for canonical Markdown tokenization.
//!
//! Handles the common core Markdown subset (ATX headings, paragraphs, inline
//! code, links with inline URLs/titles, emphasis/strong, bullet/numbered
//! lists, blockquotes, thematic breaks and escapes) with the exact token
//! segmentation and roles of the canonical lite Markdown grammar. Returns
//! `None` for anything outside the subset so callers fall back to the generic
//! compiled/interpreter path.

use std::sync::{Arc, OnceLock};

use crate::tokenize::{Token, TokenStream};

struct Roles {
    escape: Arc<str>,
    backtick: Arc<str>,
    heading: Arc<str>,
    subheading: Arc<str>,
    punctuation: Arc<str>,
    traceback: Arc<str>,
    variable: Arc<str>,
    other: Arc<str>,
    namespace: Arc<str>,
    text: Arc<str>,
    strong: Arc<str>,
    emphasis: Arc<str>,
    emphasis_strong: Arc<str>,
}

fn roles() -> &'static Roles {
    static ROLES: OnceLock<Roles> = OnceLock::new();
    ROLES.get_or_init(|| Roles {
        escape: Arc::from("string.escape"),
        backtick: Arc::from("string.quoted.backtick"),
        heading: Arc::from("markup.heading"),
        subheading: Arc::from("markup.subheading"),
        punctuation: Arc::from("punctuation"),
        traceback: Arc::from("markup.traceback"),
        variable: Arc::from("entity.name.variable"),
        other: Arc::from("string.other"),
        namespace: Arc::from("entity.name.namespace"),
        text: Arc::from("text"),
        strong: Arc::from("markup.strong"),
        emphasis: Arc::from("markup.emphasis"),
        emphasis_strong: Arc::from("markup.emphasis.strong"),
    })
}

#[derive(Clone, Copy)]
struct Position {
    line: usize,
    column: usize,
}

impl Position {
    fn start() -> Self {
        Self { line: 1, column: 1 }
    }

    fn advance(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                self.line += 1;
                self.column = 1;
            } else if byte & 0xC0 != 0x80 {
                self.column += 1;
            }
        }
    }
}

#[inline]
fn is_ws_ruby(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ')
}

fn scan_ws(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && is_ws_ruby(bytes[index]) {
        index += 1;
    }
    index
}

fn advance_char(bytes: &[u8], index: usize) -> usize {
    if index >= bytes.len() {
        return index;
    }
    let byte = bytes[index];
    if byte < 0x80 {
        index + 1
    } else if byte < 0xE0 {
        index + 2
    } else if byte < 0xF0 {
        index + 3
    } else {
        index + 4
    }
}

struct Emitter<'a> {
    bytes: &'a [u8],
    roles: &'static Roles,
    pos: Position,
    tokens: Vec<Token>,
}

impl<'a> Emitter<'a> {
    fn emit(&mut self, start: usize, end: usize, pos: Position, role: Arc<str>) {
        self.pos.advance(&self.bytes[start..end]);
        self.tokens.push(Token {
            offset: start,
            length: end - start,
            line: pos.line,
            column: pos.column,
            role,
            modifiers: Vec::new(),
            language: None,
        });
    }

    /// Emits with the current position captured before advancing.
    fn emit_current(&mut self, start: usize, end: usize, role: Arc<str>) {
        let pos = self.pos;
        self.emit(start, end, pos, role);
    }

    fn inline_code(&mut self, index: &mut usize) -> Option<()> {
        let start = *index;
        let bytes = self.bytes;
        let mut run = 0usize;
        while start + run < bytes.len() && bytes[start + run] == b'`' {
            run += 1;
        }
        for n in (1..=run.min(8)).rev() {
            let body_start = start + n;
            let mut j = body_start;
            let mut found = None;
            while j < bytes.len() {
                if bytes[j] == b'`'
                    && j + n <= bytes.len()
                    && bytes[j..j + n].iter().all(|&x| x == b'`')
                {
                    found = Some(j);
                    break;
                }
                let ch = bytes[j];
                if ch == b'\\' && j + 1 < bytes.len() && bytes[j + 1] != b'\n' {
                    j = advance_char(bytes, j + 1);
                } else {
                    j = advance_char(bytes, j);
                }
            }
            if let Some(j) = found {
                if j == body_start {
                    return None;
                }
                self.emit_current(start, start + n, self.roles.backtick.clone());
                self.emit_current(body_start, j, self.roles.backtick.clone());
                self.emit_current(j, j + n, self.roles.backtick.clone());
                *index = j + n;
                return Some(());
            }
        }
        None
    }

    fn link(&mut self, index: &mut usize) -> Option<()> {
        let bytes = self.bytes;
        let start = *index;
        let open_len = if bytes[start] == b'!' { 2 } else { 1 };
        let label_start = start + open_len;
        let mut j = label_start;
        let mut closed = None;
        while j < bytes.len() {
            if bytes[j] == b'\\' && j + 1 < bytes.len() && bytes[j + 1] != b'\n' {
                j = advance_char(bytes, j + 1);
            } else if bytes[j] == b']' {
                closed = Some(j);
                break;
            } else if bytes[j] == b'\n' {
                break;
            } else {
                j = advance_char(bytes, j);
            }
        }
        let rb = closed?;
        if rb == label_start {
            return None;
        }
        let k0 = rb + 1;
        if bytes.get(k0) != Some(&b'(') {
            return None;
        }
        self.emit_current(start, label_start, self.roles.punctuation.clone());
        self.emit_current(label_start, rb, self.roles.variable.clone());
        self.emit_current(rb, rb + 1, self.roles.punctuation.clone());
        self.emit_current(k0, k0 + 1, self.roles.punctuation.clone());
        let mut k = k0 + 1;
        if k < bytes.len() && is_ws_ruby(bytes[k]) {
            return None;
        }
        if k < bytes.len() && bytes[k] != b')' {
            if bytes[k] == b'<' {
                return None;
            }
            let ustart = k;
            while k < bytes.len()
                && bytes[k] != b'<'
                && !is_ws_ruby(bytes[k])
                && bytes[k] != b')'
            {
                k = advance_char(bytes, k);
            }
            if k > ustart {
                self.emit_current(ustart, k, self.roles.other.clone());
            }
        }
        loop {
            if k >= bytes.len() {
                return None;
            }
            let ch = bytes[k];
            if ch == b'"' || ch == b'\'' {
                let quote = ch;
                let tstart = k;
                k += 1;
                let mut found = false;
                while k < bytes.len() {
                    if bytes[k] == b'\\' && k + 1 < bytes.len() && bytes[k + 1] != b'\n' {
                        k = advance_char(bytes, k + 1);
                    } else if bytes[k] == quote {
                        k += 1;
                        found = true;
                        break;
                    } else if bytes[k] == b'\n' {
                        return None;
                    } else {
                        k = advance_char(bytes, k);
                    }
                }
                if !found {
                    return None;
                }
                self.emit_current(tstart, k, self.roles.namespace.clone());
                continue;
            }
            if ch == b'(' {
                let tstart = k;
                k += 1;
                let mut found = false;
                while k < bytes.len() {
                    if bytes[k] == b'\\' && k + 1 < bytes.len() && bytes[k + 1] != b'\n' {
                        k = advance_char(bytes, k + 1);
                    } else if bytes[k] == b')' {
                        k += 1;
                        found = true;
                        break;
                    } else if bytes[k] == b'\n' {
                        return None;
                    } else {
                        k = advance_char(bytes, k);
                    }
                }
                if !found {
                    return None;
                }
                self.emit_current(tstart, k, self.roles.namespace.clone());
                continue;
            }
            if is_ws_ruby(ch) {
                let tstart = k;
                k = scan_ws(bytes, k);
                match bytes.get(k) {
                    Some(b'"') | Some(b'\'') | Some(b'(') | Some(b')') => {
                        self.emit_current(tstart, k, self.roles.text.clone());
                        continue;
                    }
                    _ => return None,
                }
            }
            break;
        }
        if bytes.get(k) != Some(&b')') {
            return None;
        }
        self.emit_current(k, k + 1, self.roles.punctuation.clone());
        *index = k + 1;
        Some(())
    }

    fn inline_emphasis(&mut self, index: &mut usize) -> Option<()> {
        let bytes = self.bytes;
        let start = *index;
        let line_end = bytes[start..]
            .iter()
            .position(|&x| x == b'\n')
            .map(|p| start + p)
            .unwrap_or(bytes.len());
        // strong_star
        if bytes[start..].starts_with(b"**") {
            if let Some(&first) = bytes.get(start + 2) {
                if first != b'*' && first != b' ' && first != b'\n' && start + 2 < line_end {
                    let mut j = start + 3;
                    let mut close = None;
                    while j < line_end {
                        if bytes[j] == b'*' {
                            if j + 1 < line_end && bytes[j + 1] == b'*' {
                                close = Some(j);
                            }
                            break;
                        }
                        j += 1;
                    }
                    if let Some(cpos) = close {
                        if cpos > start + 2 {
                            self.emit_current(start, cpos + 2, self.roles.strong.clone());
                            *index = cpos + 2;
                            return Some(());
                        }
                    }
                }
            }
        }
        // emphstrong_star
        if bytes[start..].starts_with(b"***") {
            if let Some(&first) = bytes.get(start + 3) {
                if first != b'*' && first != b' ' && first != b'\n' && start + 3 < line_end {
                    let mut j = start + 4;
                    let mut close = None;
                    while j < line_end {
                        if bytes[j] == b'*' {
                            if j + 2 < line_end && bytes[j + 1] == b'*' && bytes[j + 2] == b'*' {
                                close = Some(j);
                            }
                            break;
                        }
                        j += 1;
                    }
                    if let Some(cpos) = close {
                        if cpos > start + 3 {
                            self.emit_current(start, cpos + 3, self.roles.emphasis_strong.clone());
                            *index = cpos + 3;
                            return Some(());
                        }
                    }
                }
            }
        }
        // emph_star
        let mut j = start + 1;
        let mut close = None;
        while j < line_end {
            if bytes[j] == b'\\' && j + 1 < line_end && bytes[j + 1] != b'\n' {
                j += 2;
                continue;
            }
            if bytes[j] == b'*' {
                close = Some(j);
                break;
            }
            j += 1;
        }
        if let Some(cpos) = close {
            if cpos > start + 1 {
                self.emit_current(start, cpos + 1, self.roles.emphasis.clone());
                *index = cpos + 1;
                return Some(());
            }
        }
        None
    }
}

/// Tokenizes a complete document in the supported canonical Markdown subset.
pub fn tokenize(input: &str) -> Option<TokenStream> {
    let bytes = input.as_bytes();
    let mut emitter = Emitter {
        bytes,
        roles: roles(),
        pos: Position::start(),
        tokens: Vec::with_capacity(input.len() / 2 + 32),
    };
    let mut i = 0usize;
    let line_start = |index: usize| index == 0 || bytes[index - 1] == b'\n';
    while i < bytes.len() {
        let c = bytes[i];
        // md_escape_tok
        if c == b'\\' {
            let next = *bytes.get(i + 1)?;
            if next == b'\n' {
                return None;
            }
            let end = advance_char(bytes, i + 1);
            emitter.emit_current(i, end, emitter.roles.escape.clone());
            i = end;
            continue;
        }
        // Unsupported block constructs: fenced/indented code
        if line_start(i) {
            if bytes[i..].starts_with(b"```") || bytes[i..].starts_with(b"~~~") {
                return None;
            }
            if bytes[i..].starts_with(b"    ") || c == b'\t' {
                return None;
            }
        }
        if c == b'`' {
            emitter.inline_code(&mut i)?;
            continue;
        }
        if line_start(i) && c == b'#' {
            let next = bytes.get(i + 1).copied();
            if let Some(n) = next {
                if n != b'#' {
                    let end = bytes[i..]
                        .iter()
                        .position(|&x| x == b'\n')
                        .map(|p| i + p)
                        .unwrap_or(bytes.len());
                    emitter.emit_current(i, end, emitter.roles.heading.clone());
                    i = end;
                    continue;
                }
            }
            let mut j = i;
            while j < bytes.len() && bytes[j] == b'#' {
                j += 1;
            }
            while j < bytes.len() && bytes[j] != b'\n' {
                j = advance_char(bytes, j);
            }
            emitter.emit_current(i, j, emitter.roles.subheading.clone());
            i = j;
            continue;
        }
        // Setext headings -> generic fallback
        if line_start(i) && c != b'\n' {
            if let Some(nl) = bytes[i..].iter().position(|&x| x == b'\n').map(|p| i + p) {
                let next = nl + 1;
                if next < bytes.len() && (bytes[next] == b'-' || bytes[next] == b'=') {
                    let marker = bytes[next];
                    let mut j = next;
                    while j < bytes.len() && bytes[j] == marker {
                        j += 1;
                    }
                    if j - next >= 2 && bytes.get(j) == Some(&b'\n') {
                        return None;
                    }
                }
            }
        }
        // linebreak_star / linebreak_dash
        if line_start(i) && (c == b'-' || c == b'*' || is_ws_ruby(c)) {
            let marker = if c == b'-' || c == b'*' {
                Some(c)
            } else {
                None
            };
            let mut linebreak_done = false;
            for &m in &[b'-', b'*'] {
                if marker.is_some() && marker != Some(m) {
                    continue;
                }
                let mut j = i;
                let mut units = 0usize;
                loop {
                    let k = scan_ws(bytes, j);
                    if k < bytes.len() && bytes[k] == m {
                        j = k + 1;
                        units += 1;
                    } else {
                        break;
                    }
                }
                if units >= 3 {
                    if j == bytes.len() || bytes[j] == b'\n' {
                        if j < bytes.len() && bytes[j] == b'\n' {
                            let k = scan_ws(bytes, j);
                            if k == bytes.len() {
                                j = k;
                            }
                        }
                        emitter.emit_current(i, j, emitter.roles.punctuation.clone());
                        i = j;
                        linebreak_done = true;
                        break;
                    } else {
                        return None;
                    }
                }
                if linebreak_done {
                    break;
                }
            }
            if linebreak_done {
                continue;
            }
        }
        // bullet_list
        if line_start(i) {
            let k = scan_ws(bytes, i);
            if k < bytes.len()
                && matches!(bytes[k], b'*' | b'+' | b'-')
                && bytes.get(k + 1).is_some_and(|&x| is_ws_ruby(x))
            {
                emitter.emit_current(i, k + 1, emitter.roles.punctuation.clone());
                i = k + 1;
                continue;
            }
        }
        // numbered_list
        if line_start(i) {
            let k = scan_ws(bytes, i);
            let mut j = k;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > k && bytes.get(j) == Some(&b'.') {
                emitter.emit_current(i, j + 1, emitter.roles.punctuation.clone());
                i = j + 1;
                continue;
            }
        }
        // blockquote
        if line_start(i) {
            let k = scan_ws(bytes, i);
            if bytes.get(k) == Some(&b'>') {
                let end = bytes[k..]
                    .iter()
                    .position(|&x| x == b'\n')
                    .map(|p| k + p)
                    .unwrap_or(bytes.len());
                emitter.emit_current(i, end, emitter.roles.traceback.clone());
                i = end;
                continue;
            }
        }
        // Link reference definitions -> generic fallback
        if line_start(i) {
            let k = scan_ws(bytes, i);
            if bytes.get(k) == Some(&b'[') {
                if let Some(rel) = bytes[k..].iter().position(|&x| x == b']') {
                    let j = scan_ws(bytes, k + rel + 1);
                    if bytes.get(j) == Some(&b':') {
                        return None;
                    }
                }
            }
        }
        // inline_link
        if c == b'[' || (c == b'!' && bytes.get(i + 1) == Some(&b'[')) {
            emitter.link(&mut i)?;
            continue;
        }
        // emphasis / strong
        if c == b'*' || c == b'_' {
            if c == b'_' {
                return None;
            }
            emitter.inline_emphasis(&mut i)?;
            continue;
        }
        // unsupported html/entities -> generic fallback
        if c == b'<' || c == b'&' {
            return None;
        }
        // md_text_tok
        if !matches!(c, b'\\' | b'`' | b'[' | b'*' | b'\n' | b'&' | b'<') {
            let start = i;
            let mut j = i;
            while j < bytes.len()
                && !matches!(bytes[j], b'\\' | b'`' | b'[' | b'*' | b'\n' | b'&' | b'<')
            {
                j = advance_char(bytes, j);
            }
            if j > start {
                emitter.emit_current(start, j, emitter.roles.text.clone());
                i = j;
                continue;
            }
        }
        // newline_tok
        if c == b'\n' {
            emitter.emit_current(i, i + 1, emitter.roles.text.clone());
            i += 1;
            continue;
        }
        return None;
    }
    Some(TokenStream {
        language: "markdown".to_string(),
        entry: "main".to_string(),
        tokens: emitter.tokens,
        diagnostics: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::tokenize;

    #[test]
    fn tokenizes_common_markdown_constructs() {
        let stream = tokenize("# Title\n\n**bold** and `code` and [link](http://x \"T\").\n").unwrap();
        let summary: Vec<(usize, usize, &str)> = stream
            .tokens
            .iter()
            .map(|t| (t.offset, t.length, &*t.role))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, 7, "markup.heading"),
                (7, 1, "text"),
                (8, 1, "text"),
                (9, 8, "markup.strong"),
                (17, 5, "text"),
                (22, 1, "string.quoted.backtick"),
                (23, 4, "string.quoted.backtick"),
                (27, 1, "string.quoted.backtick"),
                (28, 5, "text"),
                (33, 1, "punctuation"),
                (34, 4, "entity.name.variable"),
                (38, 1, "punctuation"),
                (39, 1, "punctuation"),
                (40, 8, "string.other"),
                (48, 1, "text"),
                (49, 3, "entity.name.namespace"),
                (52, 1, "punctuation"),
                (53, 1, "text"),
                (54, 1, "text"),
            ]
        );
    }

    #[test]
    fn falls_back_on_unsupported_constructs() {
        assert!(tokenize("```rust\nfn main() {}\n```\n").is_none());
        assert!(tokenize("<div>x</div>\n").is_none());
        assert!(tokenize("| a | b |\n").is_some());
        assert!(tokenize("_em_\n").is_none());
    }
}
