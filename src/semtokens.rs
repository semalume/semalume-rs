//! Semantic-token model and LSP encoding: full arrays, range filtering, and
//! incremental deltas, with UTF-8/16/32 position math from [`crate::position`].

use serde::{Deserialize, Serialize};

use crate::position::{LineIndex, PositionEncoding};
use crate::tokenize::Token;

pub const TOKEN_TYPES: &[&str] = &[
    "text", "keyword", "comment", "string", "number", "operator", "punctuation",
    "entity", "namespace", "type", "class", "function", "variable", "property",
    "invalid", "unparsed",
];

pub const TOKEN_MODIFIERS: &[&str] = &[
    "declaration", "definition", "readonly", "static", "deprecated", "abstract",
    "async", "modification", "documentation", "defaultLibrary", "recovered",
];

pub fn token_type_index(role: &str) -> u32 {
    let lower = role.to_ascii_lowercase();
    let index = if lower.contains("function") || lower.contains("method") {
        Some(11)
    } else if lower.contains("class") || lower.contains("struct") {
        Some(10)
    } else if lower.contains("namespace") {
        Some(8)
    } else if lower.contains("type") {
        Some(9)
    } else if lower.contains("variable")
        || lower.contains("parameter")
        || lower.contains("label")
        || lower.contains("property")
        || lower.contains("attribute")
    {
        Some(12)
    } else if lower.starts_with("entity") {
        Some(7)
    } else if lower.starts_with("keyword") {
        Some(1)
    } else if lower.starts_with("comment") {
        Some(2)
    } else if lower.starts_with("string") || lower == "regexp" {
        Some(3)
    } else if lower.starts_with("number") || lower == "literal" {
        Some(4)
    } else if lower == "operator" {
        Some(5)
    } else if lower.starts_with("punctuation") {
        Some(6)
    } else if lower == "invalid" {
        Some(14)
    } else if lower == "unparsed" {
        Some(15)
    } else {
        Some(0)
    };
    index.unwrap_or(0) as u32
}

pub fn token_type_name(role: &str) -> &'static str {
    TOKEN_TYPES[token_type_index(role) as usize]
}

pub fn modifier_mask(modifiers: &[String]) -> u32 {
    let mut mask = 0u32;
    for modifier in modifiers {
        if let Some(index) = TOKEN_MODIFIERS.iter().position(|name| *name == modifier) {
            mask |= 1 << index;
        }
    }
    mask
}

/// One line-local semantic-token segment (multi-line tokens are split).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTokenSegment {
    pub line: u32,
    pub start_character: u32,
    pub length: u32,
    pub token_type: String,
    pub modifiers: Vec<String>,
    pub language: Option<String>,
    pub offset: usize,
    pub byte_length: usize,
}

struct PositionCursor {
    offset: usize,
    line: u32,
    character: u32,
}

impl PositionCursor {
    fn new() -> Self {
        Self {
            offset: 0,
            line: 0,
            character: 0,
        }
    }

    fn position_at(
        &mut self,
        index: &LineIndex,
        text: &str,
        target: usize,
        encoding: PositionEncoding,
    ) -> (u32, u32) {
        if target < self.offset
            || target > text.len()
            || !text.is_char_boundary(target)
        {
            let position = index.position_of(text, target, encoding);
            return (position.line, position.character);
        }
        let mut line = self.line;
        let mut character = self.character;
        for ch in text[self.offset..target].chars() {
            if ch == '\n' {
                line += 1;
                character = 0;
            } else {
                character += encoding.units(ch) as u32;
            }
        }
        self.offset = target;
        self.line = line;
        self.character = character;
        (line, character)
    }
}

/// Splits the token stream into line-local segments under the given encoding.
pub fn segments(
    tokens: &[Token],
    text: &str,
    encoding: PositionEncoding,
) -> Vec<SemanticTokenSegment> {
    let index = LineIndex::new(text);
    let mut cursor = PositionCursor::new();
    let mut out = Vec::new();
    for token in tokens {
        let start = token.offset.min(text.len());
        let end = (token.offset + token.length).min(text.len());
        if end <= start {
            continue;
        }
        let start_line = index.line_of_offset(start);
        let end_line = index.line_of_offset(end.saturating_sub(1));
        for line in start_line..=end_line {
            let line_start = index.line_start(line).unwrap_or(0);
            let next_line_start = index.line_end(text, line);
            let mut content_end = next_line_start;
            if content_end > line_start && text.as_bytes()[content_end - 1] == b'\n' {
                content_end -= 1;
            }
            if content_end > line_start && text.as_bytes()[content_end - 1] == b'\r' {
                content_end -= 1;
            }
            let segment_start = start.max(line_start);
            let segment_end = end.min(content_end);
            if segment_end > segment_start {
                let (start_line_number, start_character) =
                    cursor.position_at(&index, text, segment_start, encoding);
                let slice = text.get(segment_start..segment_end).unwrap_or("");
                let length = encoded_length(slice, encoding);
                if length > 0 {
                    out.push(SemanticTokenSegment {
                        line: start_line_number,
                        start_character,
                        length,
                        token_type: token_type_name(&token.role).to_string(),
                        modifiers: token.modifiers.clone(),
                        language: token.language.clone(),
                        offset: segment_start,
                        byte_length: segment_end - segment_start,
                    });
                }
            }
            let _ = next_line_start;
        }
    }
    out
}

fn encoded_length(text: &str, encoding: PositionEncoding) -> u32 {
    if text.is_ascii() {
        return text.len() as u32;
    }
    match encoding {
        PositionEncoding::Utf8 => text.len() as u32,
        PositionEncoding::Utf16 => text.encode_utf16().count() as u32,
        PositionEncoding::Utf32 => text.chars().count() as u32,
    }
}

fn encode_filtered(
    tokens: &[Token],
    text: &str,
    encoding: PositionEncoding,
    range: Option<(usize, usize)>,
) -> Vec<u32> {
    let index = LineIndex::new(text);
    let mut cursor = PositionCursor::new();
    let mut data = Vec::with_capacity(tokens.len() * 5);
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;
    for token in tokens {
        if let Some((start_offset, end_offset)) = range {
            if token.offset + token.length <= start_offset || token.offset >= end_offset {
                continue;
            }
        }
        let start = token.offset.min(text.len());
        let end = (token.offset + token.length).min(text.len());
        if end <= start {
            continue;
        }
        let start_line = index.line_of_offset(start);
        let end_line = index.line_of_offset(end.saturating_sub(1));
        for line in start_line..=end_line {
            let line_start = index.line_start(line).unwrap_or(0);
            let mut content_end = index.line_end(text, line);
            if content_end > line_start && text.as_bytes()[content_end - 1] == b'\n' {
                content_end -= 1;
            }
            if content_end > line_start && text.as_bytes()[content_end - 1] == b'\r' {
                content_end -= 1;
            }
            let segment_start = start.max(line_start);
            let segment_end = end.min(content_end);
            if segment_end > segment_start {
                let (line_number, start_character) =
                    cursor.position_at(&index, text, segment_start, encoding);
                let slice = text.get(segment_start..segment_end).unwrap_or("");
                let length = encoded_length(slice, encoding);
                if length > 0 {
                    let delta_line = line_number - prev_line;
                    let delta_start = if delta_line == 0 {
                        start_character.saturating_sub(prev_start)
                    } else {
                        start_character
                    };
                    data.push(delta_line);
                    data.push(delta_start);
                    data.push(length);
                    data.push(token_type_index(&token.role));
                    data.push(modifier_mask(&token.modifiers));
                    prev_line = line_number;
                    prev_start = start_character;
                }
            }
        }
    }
    data
}

pub fn encode_full(tokens: &[Token], text: &str, encoding: PositionEncoding) -> Vec<u32> {
    encode_filtered(tokens, text, encoding, None)
}

pub fn encode_range(
    tokens: &[Token],
    text: &str,
    encoding: PositionEncoding,
    start_offset: usize,
    end_offset: usize,
) -> Vec<u32> {
    encode_filtered(tokens, text, encoding, Some((start_offset, end_offset)))
}

/// LSP `SemanticTokensEdit` over the relative-encoded data array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTokensEdit {
    pub start: u32,
    #[serde(rename = "deleteCount")]
    pub delete_count: u32,
    pub data: Vec<u32>,
}

/// Computes the minimal single splice delta between two data arrays (common
/// prefix + common suffix trim; data arrays are 5-tuples so trimming happens
/// on whole tokens where possible).
pub fn delta(previous: &[u32], current: &[u32]) -> Vec<SemanticTokensEdit> {
    if previous == current {
        return Vec::new();
    }
    let mut prefix = 0usize;
    while prefix < previous.len() && prefix < current.len() && previous[prefix] == current[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < previous.len() - prefix
        && suffix < current.len() - prefix
        && previous[previous.len() - 1 - suffix] == current[current.len() - 1 - suffix]
    {
        suffix += 1;
    }
    // Keep the delta on token boundaries when the arrays are valid 5-tuples.
    if previous.len() % 5 == 0 && current.len() % 5 == 0 {
        prefix -= prefix % 5;
        suffix -= suffix % 5;
    }
    let delete_count = previous.len() - prefix - suffix;
    let inserted = current[prefix..current.len() - suffix].to_vec();
    vec![SemanticTokensEdit {
        start: prefix as u32,
        delete_count: delete_count as u32,
        data: inserted,
    }]
}

pub fn apply_edits(previous: &[u32], edits: &[SemanticTokensEdit]) -> Vec<u32> {
    let mut data = previous.to_vec();
    for edit in edits {
        let start = edit.start as usize;
        let delete = edit.delete_count as usize;
        let end = (start + delete).min(data.len());
        data.splice(start..end, edit.data.iter().copied());
    }
    data
}

pub fn result_id(text_hash: &str, encoding: PositionEncoding) -> String {
    let short = text_hash.strip_prefix("sha256:").unwrap_or(text_hash);
    format!("{}:{}", &short[..short.len().min(16)], encoding.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(offset: usize, length: usize, role: &str, modifiers: &[&str]) -> Token {
        Token {
            offset,
            length,
            line: 1,
            column: 1,
            role: std::sync::Arc::from(role),
            modifiers: modifiers.iter().map(|m| m.to_string()).collect(),
            language: None,
        }
    }

    #[test]
    fn multiline_tokens_split_per_line() {
        let text = "a /* x\ny */ b";
        let tokens = vec![token(0, 1, "text", &[]), token(2, 8, "comment", &[])];
        let segs = segments(&tokens, text, PositionEncoding::Utf16);
        assert_eq!(segs.len(), 3);
        assert_eq!((segs[1].line, segs[1].start_character, segs[1].length), (0, 2, 4));
        assert_eq!((segs[2].line, segs[2].start_character, segs[2].length), (1, 0, 3));
    }

    #[test]
    fn astral_token_lengths_follow_encoding() {
        let text = "\"😀\" x";
        let tokens = vec![token(0, 6, "string", &[]), token(7, 1, "text", &[])];
        let utf8 = encode_full(&tokens, text, PositionEncoding::Utf8);
        let utf16 = encode_full(&tokens, text, PositionEncoding::Utf16);
        let utf32 = encode_full(&tokens, text, PositionEncoding::Utf32);
        assert_eq!(utf8[2], 6);
        assert_eq!(utf16[2], 4);
        assert_eq!(utf32[2], 3);
        assert_eq!(utf16[5], 0);
        assert_eq!(utf16[6], 5);
        assert_eq!(utf32[6], 4);
    }

    #[test]
    fn delta_roundtrip() {
        let previous = vec![0, 0, 1, 0, 0, 0, 2, 3, 1, 0];
        let current = vec![0, 0, 1, 0, 0, 0, 5, 2, 3, 0, 1, 0, 1, 1, 0];
        let edits = delta(&previous, &current);
        assert_eq!(apply_edits(&previous, &edits), current);
        assert!(delta(&current, &current).is_empty());
    }

    #[test]
    fn range_filters_overlapping_tokens() {
        let text = "abc def";
        let tokens = vec![token(0, 3, "text", &[]), token(4, 3, "text", &[])];
        let data = encode_range(&tokens, text, PositionEncoding::Utf16, 4, 7);
        assert_eq!(data.len(), 5);
        assert_eq!(data[0], 0);
        assert_eq!(data[1], 4);
        assert_eq!(data[2], 3);
    }

    #[test]
    fn sorted_tokens_track_positions_in_every_encoding() {
        let text = "a😀b c\nnext";
        let tokens = vec![
            token(0, 1, "text", &[]),
            token(1, 4, "string", &[]),
            token(5, 3, "text", &[]),
            token(9, 4, "text", &[]),
        ];
        for encoding in [
            PositionEncoding::Utf8,
            PositionEncoding::Utf16,
            PositionEncoding::Utf32,
        ] {
            let index = LineIndex::new(text);
            let segments = segments(&tokens, text, encoding);
            assert_eq!(segments.len(), 4);
            for (segment, token) in segments.iter().zip(tokens.iter()) {
                let expected = index.position_of(text, token.offset, encoding);
                assert_eq!(segment.line, expected.line);
                assert_eq!(segment.start_character, expected.character);
            }
        }
    }

    #[test]
    fn direct_encode_matches_segment_encode() {
        let text = "a😀b c\nnext";
        let tokens = vec![
            token(0, 1, "keyword.declaration", &["declaration"]),
            token(1, 4, "string", &[]),
            token(5, 3, "property", &["readonly"]),
            token(9, 4, "comment.line", &["documentation"]),
        ];
        for encoding in [
            PositionEncoding::Utf8,
            PositionEncoding::Utf16,
            PositionEncoding::Utf32,
        ] {
            let mut baseline = Vec::new();
            let mut prev_line = 0u32;
            let mut prev_start = 0u32;
            for segment in segments(&tokens, text, encoding) {
                let delta_line = segment.line - prev_line;
                let delta_start = if delta_line == 0 {
                    segment.start_character.saturating_sub(prev_start)
                } else {
                    segment.start_character
                };
                baseline.extend([
                    delta_line,
                    delta_start,
                    segment.length,
                    token_type_index(&segment.token_type),
                    modifier_mask(&segment.modifiers),
                ]);
                prev_line = segment.line;
                prev_start = segment.start_character;
            }
            assert_eq!(encode_full(&tokens, text, encoding), baseline);
        }
    }
}
