//! Shared position service: byte offsets <-> line/column under negotiated
//! UTF-8 / UTF-16 / UTF-32 encodings (LSP 3.18 `positionEncoding`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionEncoding {
    Utf8,
    Utf16,
    Utf32,
}

impl PositionEncoding {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "utf-8" => Some(Self::Utf8),
            "utf-16" => Some(Self::Utf16),
            "utf-32" => Some(Self::Utf32),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16 => "utf-16",
            Self::Utf32 => "utf-32",
        }
    }

    /// Unit width of `character` in this encoding.
    pub fn units(self, character: char) -> usize {
        match self {
            Self::Utf8 => character.len_utf8(),
            Self::Utf16 => character.len_utf16(),
            Self::Utf32 => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

/// Sorted byte offsets of line starts. CRLF is not split: the `\n` starts the
/// next line, `\r` belongs to the previous line's text.
#[derive(Debug, Clone)]
pub struct LineIndex {
    starts: Vec<usize>,
    len: usize,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0usize];
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(index + 1);
            }
        }
        Self {
            starts,
            len: text.len(),
        }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line_starts(&self) -> &[usize] {
        &self.starts
    }

    pub fn line_start(&self, line: usize) -> Option<usize> {
        self.starts.get(line).copied()
    }

    /// End of the line's content, excluding the trailing `\n` (and keeping `\r`
    /// inside the line text so positions stay lossless).
    pub fn line_end(&self, text: &str, line: usize) -> usize {
        match self.starts.get(line + 1) {
            Some(next) => *next,
            None => text.len(),
        }
    }

    pub fn line_of_offset(&self, offset: usize) -> usize {
        let clamped = offset.min(self.len);
        match self.starts.binary_search(&clamped) {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        }
    }

    pub fn position_of(&self, text: &str, offset: usize, encoding: PositionEncoding) -> Position {
        let clamped = clamp_to_char_boundary(text, offset.min(self.len));
        let line = self.line_of_offset(clamped);
        let start = self.starts[line];
        let slice = text.get(start..clamped).unwrap_or("");
        let character = match encoding {
            PositionEncoding::Utf8 => slice.len(),
            PositionEncoding::Utf16 => slice.encode_utf16().count(),
            PositionEncoding::Utf32 => slice.chars().count(),
        };
        Position {
            line: line as u32,
            character: character as u32,
        }
    }

    pub fn offset_of(&self, text: &str, position: Position, encoding: PositionEncoding) -> usize {
        let line = position.line as usize;
        let Some(start) = self.starts.get(line).copied() else {
            return text.len();
        };
        let end = self.line_end(text, line);
        let slice = text.get(start..end).unwrap_or("");
        let target = position.character as usize;
        let mut units = 0usize;
        let mut offset = end;
        for (index, character) in slice.char_indices() {
            if units >= target {
                offset = start + index;
                break;
            }
            let width = encoding.units(character);
            if units + width > target {
                // Position inside a multi-unit character: clamp to its start.
                offset = start + index;
                break;
            }
            units += width;
        }
        offset.min(end)
    }

    pub fn range_of(&self, text: &str, start: usize, end: usize, encoding: PositionEncoding) -> Range {
        Range {
            start: self.position_of(text, start, encoding),
            end: self.position_of(text, end, encoding),
        }
    }
}

fn clamp_to_char_boundary(text: &str, mut offset: usize) -> usize {
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Monotone byte-offset cursor for converting sorted token/segment offsets to
/// line/character positions without rescanning from the start of the line for
/// every token (which is quadratic on single-line documents).
#[derive(Debug, Clone, Copy)]
pub(crate) struct PositionCursor {
    offset: usize,
    line: u32,
    character: u32,
}

impl PositionCursor {
    pub(crate) fn new() -> Self {
        Self {
            offset: 0,
            line: 0,
            character: 0,
        }
    }

    /// Returns the position at `target`, advancing once through `text` from
    /// the previous target. Non-monotone or non-boundary targets fall back to
    /// `LineIndex::position_of` without disturbing the cursor.
    pub(crate) fn position_at(
        &mut self,
        index: &LineIndex,
        text: &str,
        target: usize,
        encoding: PositionEncoding,
    ) -> Position {
        if target < self.offset || target > text.len() || !text.is_char_boundary(target) {
            return index.position_of(text, target, encoding);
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
        Position { line, character }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn astral_positions_differ_by_encoding() {
        let text = "a😀b\n";
        let index = LineIndex::new(text);
        // 'a' at byte 0, emoji at 1..5, 'b' at 5.
        let offset_b = 5;
        assert_eq!(
            index.position_of(text, offset_b, PositionEncoding::Utf8),
            Position { line: 0, character: 5 }
        );
        assert_eq!(
            index.position_of(text, offset_b, PositionEncoding::Utf16),
            Position { line: 0, character: 3 }
        );
        assert_eq!(
            index.position_of(text, offset_b, PositionEncoding::Utf32),
            Position { line: 0, character: 2 }
        );
        assert_eq!(index.offset_of(text, Position { line: 0, character: 5 }, PositionEncoding::Utf8), 5);
        assert_eq!(index.offset_of(text, Position { line: 0, character: 3 }, PositionEncoding::Utf16), 5);
        assert_eq!(index.offset_of(text, Position { line: 0, character: 2 }, PositionEncoding::Utf32), 5);
    }

    #[test]
    fn crlf_lines_and_eof() {
        let text = "one\r\ntwo\r\n";
        let index = LineIndex::new(text);
        assert_eq!(index.line_count(), 3);
        assert_eq!(index.line_start(1), Some(5));
        assert_eq!(index.offset_of(text, Position { line: 1, character: 0 }, PositionEncoding::Utf16), 5);
        // Past the end of line 1 clamps to line end.
        assert_eq!(index.offset_of(text, Position { line: 1, character: 99 }, PositionEncoding::Utf16), 10);
        // Out-of-range line clamps to EOF.
        assert_eq!(index.offset_of(text, Position { line: 99, character: 0 }, PositionEncoding::Utf16), text.len());
        assert_eq!(index.position_of(text, text.len(), PositionEncoding::Utf16), Position { line: 2, character: 0 });
    }

    #[test]
    fn combining_marks_preserve_units() {
        let text = "e\u{0301}x";
        let index = LineIndex::new(text);
        let offset = text.find('x').unwrap();
        assert_eq!(index.position_of(text, offset, PositionEncoding::Utf16), Position { line: 0, character: 2 });
        assert_eq!(index.position_of(text, offset, PositionEncoding::Utf32), Position { line: 0, character: 2 });
        assert_eq!(index.position_of(text, offset, PositionEncoding::Utf8), Position { line: 0, character: 3 });
    }

    #[test]
    fn monotone_cursor_matches_index_in_every_encoding() {
        let text = "a😀b c\nnext\r\n最後 😀\n";
        let index = LineIndex::new(text);
        for encoding in [
            PositionEncoding::Utf8,
            PositionEncoding::Utf16,
            PositionEncoding::Utf32,
        ] {
            let mut cursor = PositionCursor::new();
            let mut last = 0usize;
            let mut targets: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
            targets.push(text.len());
            for target in targets {
                assert_eq!(
                    cursor.position_at(&index, text, target, encoding),
                    index.position_of(text, target, encoding),
                    "encoding {:?} target {}",
                    encoding,
                    target
                );
                assert!(target >= last);
                last = target;
            }
            // Out-of-order target falls back without breaking the next target.
            let backward = cursor.position_at(&index, text, 0, encoding);
            assert_eq!(backward, index.position_of(text, 0, encoding));
            assert_eq!(
                cursor.position_at(&index, text, text.len(), encoding),
                index.position_of(text, text.len(), encoding)
            );
        }
    }
}
