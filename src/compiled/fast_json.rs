//! Specialized fast path for canonical JSON tokenization.
//!
//! Produces a byte-identical [`TokenStream`] to the generic compiled-plan
//! runtime for complete, valid JSON documents, and returns `None` for inputs
//! outside the canonical JSON grammar so callers fall back to the full
//! compiled/interpreter path (recovery, multiple documents, malformed input).

use std::sync::{Arc, OnceLock};

use crate::tokenize::{Token, TokenStream};

struct Roles {
    punctuation: Arc<str>,
    whitespace: Arc<str>,
    label: Arc<str>,
    string: Arc<str>,
    escape: Arc<str>,
    integer: Arc<str>,
    float: Arc<str>,
    keyword: Arc<str>,
}

fn roles() -> &'static Roles {
    static ROLES: OnceLock<Roles> = OnceLock::new();
    ROLES.get_or_init(|| Roles {
        punctuation: Arc::from("punctuation"),
        whitespace: Arc::from("whitespace"),
        label: Arc::from("entity.name.label"),
        string: Arc::from("string.quoted.double"),
        escape: Arc::from("string.escape"),
        integer: Arc::from("number.integer"),
        float: Arc::from("number.float"),
        keyword: Arc::from("keyword.constant"),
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
fn is_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

#[inline]
fn is_hex(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

#[inline]
fn simple_escape(byte: u8) -> bool {
    matches!(byte, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')
}

struct Emitter<'a> {
    bytes: &'a [u8],
    roles: &'static Roles,
    pos: Position,
    tokens: Vec<Token>,
}

impl<'a> Emitter<'a> {
    fn push(&mut self, offset: usize, length: usize, pos: Position, role: Arc<str>) {
        self.tokens.push(Token {
            offset,
            length,
            line: pos.line,
            column: pos.column,
            role,
            modifiers: Vec::new(),
            language: None,
        });
    }

    fn skip_ws(&mut self, index: &mut usize) -> Option<()> {
        let start = *index;
        if *index >= self.bytes.len() || !is_ws(self.bytes[*index]) {
            return Some(());
        }
        while *index < self.bytes.len() && is_ws(self.bytes[*index]) {
            *index += 1;
        }
        let pos = self.pos;
        self.pos.advance(&self.bytes[start..*index]);
        self.push(start, *index - start, pos, self.roles.whitespace.clone());
        Some(())
    }

    /// Parses a key string as one whole token (`entity.name.label`).
    fn key_string(&mut self, index: &mut usize) -> Option<()> {
        let start = *index;
        if self.bytes.get(start) != Some(&b'"') {
            return None;
        }
        let pos = self.pos;
        let mut i = start + 1;
        loop {
            match *self.bytes.get(i)? {
                b'"' => {
                    i += 1;
                    self.pos.advance(&self.bytes[start..i]);
                    self.push(start, i - start, pos, self.roles.label.clone());
                    *index = i;
                    return Some(());
                }
                b'\\' => {
                    i += 1;
                    let escaped = *self.bytes.get(i)?;
                    if escaped == b'u' {
                        i += 1;
                        let hex_start = i;
                        while i < self.bytes.len() && is_hex(self.bytes[i]) {
                            i += 1;
                        }
                        if i - hex_start < 4 {
                            return None;
                        }
                    } else if simple_escape(escaped) {
                        i += 1;
                    } else {
                        return None;
                    }
                }
                byte if byte < 0x20 => return None,
                _ => i += 1,
            }
        }
    }

    /// Parses a value string into open-quote, content, escape and close-quote
    /// tokens exactly matching the canonical grammar captures.
    fn value_string(&mut self, index: &mut usize) -> Option<()> {
        let start = *index;
        if self.bytes.get(start) != Some(&b'"') {
            return None;
        }
        let mut i = start;
        let pos = self.pos;
        self.pos.advance(&self.bytes[i..i + 1]);
        self.push(i, 1, pos, self.roles.string.clone());
        i += 1;
        loop {
            match *self.bytes.get(i)? {
                b'"' => {
                    let pos = self.pos;
                    self.pos.advance(&self.bytes[i..i + 1]);
                    self.push(i, 1, pos, self.roles.string.clone());
                    *index = i + 1;
                    return Some(());
                }
                b'\\' => {
                    let escape_start = i;
                    let pos = self.pos;
                    i += 1;
                    let escaped = *self.bytes.get(i)?;
                    if escaped == b'u' {
                        i += 1;
                        let hex_start = i;
                        while i < self.bytes.len() && is_hex(self.bytes[i]) {
                            i += 1;
                        }
                        if i - hex_start < 4 {
                            return None;
                        }
                    } else if simple_escape(escaped) {
                        i += 1;
                    } else {
                        return None;
                    }
                    self.pos.advance(&self.bytes[escape_start..i]);
                    self.push(escape_start, i - escape_start, pos, self.roles.escape.clone());
                }
                byte if byte < 0x20 => return None,
                _ => {
                    let content_start = i;
                    let pos = self.pos;
                    while i < self.bytes.len() {
                        let byte = self.bytes[i];
                        if byte == b'"' || byte == b'\\' {
                            break;
                        }
                        if byte < 0x20 {
                            return None;
                        }
                        i += 1;
                    }
                    if i == content_start {
                        return None;
                    }
                    self.pos.advance(&self.bytes[content_start..i]);
                    self.push(
                        content_start,
                        i - content_start,
                        pos,
                        self.roles.string.clone(),
                    );
                }
            }
        }
    }

    fn number(&mut self, index: &mut usize) -> Option<()> {
        let start = *index;
        let pos = self.pos;
        let mut i = start;
        if self.bytes.get(i) == Some(&b'-') {
            i += 1;
        }
        match *self.bytes.get(i)? {
            b'0' => i += 1,
            b'1'..=b'9' => {
                i += 1;
                while matches!(self.bytes.get(i), Some(b'0'..=b'9')) {
                    i += 1;
                }
            }
            _ => return None,
        }
        let mut is_float = false;
        if self.bytes.get(i) == Some(&b'.') {
            is_float = true;
            i += 1;
            let digits = i;
            while matches!(self.bytes.get(i), Some(b'0'..=b'9')) {
                i += 1;
            }
            if i == digits {
                return None;
            }
        }
        if matches!(self.bytes.get(i), Some(b'e' | b'E')) {
            is_float = true;
            i += 1;
            if matches!(self.bytes.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            let digits = i;
            while matches!(self.bytes.get(i), Some(b'0'..=b'9')) {
                i += 1;
            }
            if i == digits {
                return None;
            }
        }
        self.pos.advance(&self.bytes[start..i]);
        let role = if is_float {
            self.roles.float.clone()
        } else {
            self.roles.integer.clone()
        };
        self.push(start, i - start, pos, role);
        *index = i;
        Some(())
    }

    fn keyword(&mut self, index: &mut usize) -> Option<()> {
        let start = *index;
        let pos = self.pos;
        let rest = &self.bytes[start..];
        let length = if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(b"true") {
            4
        } else if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case(b"false") {
            5
        } else if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(b"null") {
            4
        } else {
            return None;
        };
        let end = start + length;
        self.pos.advance(&self.bytes[start..end]);
        self.push(start, length, pos, self.roles.keyword.clone());
        *index = end;
        Some(())
    }

    fn value(&mut self, index: &mut usize, depth: usize) -> Option<()> {
        if depth > 512 {
            return None;
        }
        let byte = *self.bytes.get(*index)?;
        match byte {
            b'{' => {
                self.punctuation(index);
                self.skip_ws(index)?;
                if self.bytes.get(*index) == Some(&b'}') {
                    self.punctuation(index);
                    return Some(());
                }
                loop {
                    self.skip_ws(index)?;
                    self.key_string(index)?;
                    self.skip_ws(index)?;
                    if self.bytes.get(*index) != Some(&b':') {
                        return None;
                    }
                    self.punctuation(index);
                    self.skip_ws(index)?;
                    self.value(index, depth + 1)?;
                    self.skip_ws(index)?;
                    match self.bytes.get(*index) {
                        Some(b',') => self.punctuation(index),
                        Some(b'}') => {
                            self.punctuation(index);
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.punctuation(index);
                self.skip_ws(index)?;
                if self.bytes.get(*index) == Some(&b']') {
                    self.punctuation(index);
                    return Some(());
                }
                loop {
                    self.skip_ws(index)?;
                    self.value(index, depth + 1)?;
                    self.skip_ws(index)?;
                    match self.bytes.get(*index) {
                        Some(b',') => self.punctuation(index),
                        Some(b']') => {
                            self.punctuation(index);
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'"' => self.value_string(index)?,
            b'-' | b'0'..=b'9' => self.number(index)?,
            _ => self.keyword(index)?,
        }
        Some(())
    }

    fn punctuation(&mut self, index: &mut usize) {
        let start = *index;
        let pos = self.pos;
        self.pos.advance(&self.bytes[start..start + 1]);
        self.push(start, 1, pos, self.roles.punctuation.clone());
        *index = start + 1;
    }
}

/// Tokenizes a complete canonical JSON document with the specialized lexer.
/// Returns `None` when the input is not a single complete JSON value accepted
/// by the canonical grammar, leaving all other cases to the full runtime.
pub fn tokenize(input: &str) -> Option<TokenStream> {
    let mut emitter = Emitter {
        bytes: input.as_bytes(),
        roles: roles(),
        pos: Position::start(),
        tokens: Vec::with_capacity(input.len() * 3 / 4 + 32),
    };
    let mut index = 0usize;
    emitter.skip_ws(&mut index)?;
    emitter.value(&mut index, 0)?;
    emitter.skip_ws(&mut index)?;
    if index != input.len() {
        return None;
    }
    Some(TokenStream {
        language: "json".to_string(),
        entry: "main".to_string(),
        tokens: emitter.tokens,
        diagnostics: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::tokenize;

    #[test]
    fn tokenizes_canonical_json_with_grammar_splits() {
        let stream = tokenize(" {\"a\": [1, -2.5e+2, true, \"x\\ny\"]}").unwrap();
        let summary: Vec<(usize, usize, &str, usize, usize)> = stream
            .tokens
            .iter()
            .map(|t| (t.offset, t.length, &*t.role, t.line, t.column))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, 1, "whitespace", 1, 1),
                (1, 1, "punctuation", 1, 2),
                (2, 3, "entity.name.label", 1, 3),
                (5, 1, "punctuation", 1, 6),
                (6, 1, "whitespace", 1, 7),
                (7, 1, "punctuation", 1, 8),
                (8, 1, "number.integer", 1, 9),
                (9, 1, "punctuation", 1, 10),
                (10, 1, "whitespace", 1, 11),
                (11, 7, "number.float", 1, 12),
                (18, 1, "punctuation", 1, 19),
                (19, 1, "whitespace", 1, 20),
                (20, 4, "keyword.constant", 1, 21),
                (24, 1, "punctuation", 1, 25),
                (25, 1, "whitespace", 1, 26),
                (26, 1, "string.quoted.double", 1, 27),
                (27, 1, "string.quoted.double", 1, 28),
                (28, 2, "string.escape", 1, 29),
                (30, 1, "string.quoted.double", 1, 31),
                (31, 1, "string.quoted.double", 1, 32),
                (32, 1, "punctuation", 1, 33),
                (33, 1, "punctuation", 1, 34),
            ]
        );
    }

    #[test]
    fn falls_back_on_invalid_or_multiple_documents() {
        assert!(tokenize("{\"a\": 1} garbage").is_none());
        assert!(tokenize("{\"a\": 1}{\"b\": 2}").is_none());
        assert!(tokenize("").is_none());
        assert!(tokenize("\"control\n\"").is_none());
    }

    #[test]
    fn keys_are_single_tokens_and_unicode_columns_count_characters() {
        let stream = tokenize("{\"é\": \"😀\"}").unwrap();
        let summary: Vec<(usize, usize, &str, usize, usize)> = stream
            .tokens
            .iter()
            .map(|t| (t.offset, t.length, &*t.role, t.line, t.column))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, 1, "punctuation", 1, 1),
                (1, 4, "entity.name.label", 1, 2),
                (5, 1, "punctuation", 1, 5),
                (6, 1, "whitespace", 1, 6),
                (7, 1, "string.quoted.double", 1, 7),
                (8, 4, "string.quoted.double", 1, 8),
                (12, 1, "string.quoted.double", 1, 9),
                (13, 1, "punctuation", 1, 10),
            ]
        );
    }
}
