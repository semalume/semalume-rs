//! Medium-neutral presentation expressions and medium-specific serializers.
//!
//! A presentation is a list of source spans carrying a resolved style
//! expression (foreground/background/weight/italic/decorations/family). HTML+CSS
//! is one backend; this module adds LaTeX, PDF, DOCX (OOXML WordprocessingML
//! in a stored ZIP container), ANSI (in [`crate::serialize`]), and editor
//! semantic-token descriptors.
//!
//! Style precedence (shared by every backend, resolved in
//! [`ThemeArtifact::resolve_with_profile`]):
//! 1. theme fallback style;
//! 2. theme selectors along the vocabulary parent-role chain (root to leaf),
//!    with modifier-specific selectors winning over general ones per role;
//! 3. profile overrides along the same chain (profile wins over theme);
//! 4. custom `named_styles` expand before inline properties; profile named
//!    styles replace theme named styles of the same name.

use serde_json::{json, Value};

use crate::artifact::{AppearanceProfile, ResolvedStyle, ThemeArtifact};
use crate::position::{LineIndex, PositionCursor, PositionEncoding};
use crate::semtokens;
use crate::tokenize::TokenStream;
use crate::vocabulary::Vocabulary;

pub struct StyleContext<'a> {
    pub theme: &'a ThemeArtifact,
    pub vocabulary: &'a Vocabulary,
    pub profile: Option<&'a AppearanceProfile>,
}

impl<'a> StyleContext<'a> {
    pub fn resolve(&self, role: &str, modifiers: &[String]) -> ResolvedStyle {
        self.theme
            .resolve_with_profile(self.profile, role, modifiers, self.vocabulary)
    }
}

pub fn resolved_style_value(style: &ResolvedStyle) -> Value {
    json!({
        "foreground": style.foreground,
        "background": style.background,
        "bold": style.bold,
        "italic": style.italic,
        "underline": style.underline,
        "overline": style.overline,
        "strikethrough": style.strikethrough,
        "superscript": style.superscript,
        "subscript": style.subscript,
        "highlight": style.highlight,
        "font_family": style.font_family,
        "font_style": style.font_style,
        "font_weight": style.font_weight,
        "font_width": style.font_width,
    })
}

/// The medium-neutral presentation model: every medium is a projection of it.
pub fn presentation_value(stream: &TokenStream, input: &str, context: &StyleContext) -> Value {
    let spans: Vec<Value> = stream
        .tokens
        .iter()
        .filter_map(|token| {
            let text = input.get(token.offset..token.offset + token.length)?;
            let style = context.resolve(&token.role, &token.modifiers);
            Some(json!({
                "offset": token.offset,
                "length": token.length,
                "text": text,
                "role": token.role,
                "modifiers": token.modifiers,
                "language": token.language,
                "style": resolved_style_value(&style),
            }))
        })
        .collect();
    json!({
        "kind": "semalume.presentation",
        "schema_version": "1.0.0",
        "medium": "neutral",
        "vocabulary_version": context.vocabulary.version,
        "theme": {
            "id": context.theme.id,
            "version": context.theme.version,
            "checksum": context.theme.checksum,
        },
        "profile": context.profile.map(|profile| json!({
            "id": profile.id,
            "checksum": profile.checksum,
        })),
        "media": ["html", "css", "ansi", "pdf", "latex", "docx", "editor"],
        "spans": spans,
    })
}

pub fn render_presentation_json(
    stream: &TokenStream,
    input: &str,
    context: &StyleContext,
) -> String {
    let value = presentation_value(stream, input, context);
    let mut out = crate::canonical::canonical_json(&value);
    out.push('\n');
    out
}

/// Editor semantic-token descriptor (legend + relative data + encodings).
pub fn render_editor_tokens(
    stream: &TokenStream,
    input: &str,
    encoding: PositionEncoding,
) -> Value {
    let data = semtokens::encode_full(&stream.tokens, input, encoding);
    json!({
        "kind": "semalume.editor-tokens",
        "schema_version": "1.0.0",
        "encoding": encoding.name(),
        "legend": {"tokenTypes": semtokens::TOKEN_TYPES, "tokenModifiers": semtokens::TOKEN_MODIFIERS},
        "resultId": semtokens::result_id(&crate::cst::text_hash(input), encoding),
        "data": data,
    })
}

// ---------------------------------------------------------------------------
// LaTeX
// ---------------------------------------------------------------------------

fn latex_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '$' => out.push_str("\\$"),
            '&' => out.push_str("\\&"),
            '#' => out.push_str("\\#"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            other => out.push(other),
        }
    }
    out
}

fn latex_color(hex: &str) -> Option<String> {
    let value = hex.trim().trim_start_matches('#');
    let expanded = match value.len() {
        3 => format!("{}{}{}{}{}{}", &value[0..1], &value[0..1], &value[1..2], &value[1..2], &value[2..3], &value[2..3]),
        6 | 8 => value[0..6].to_string(),
        _ => return None,
    };
    Some(expanded.to_uppercase())
}

fn latex_style(style: &ResolvedStyle, text: &str) -> String {
    let mut out = text.to_string();
    if style.superscript {
        out = format!("\\textsuperscript{{{out}}}");
    } else if style.subscript {
        out = format!("\\textsubscript{{{out}}}");
    }
    if style.strikethrough {
        out = format!("\\sout{{{out}}}");
    }
    if style.overline {
        out = format!("\\overline{{{out}}}");
    }
    if style.underline {
        out = format!("\\underline{{{out}}}");
    }
    if style.italic || style.font_style.as_deref() == Some("italic") || style.font_style.as_deref() == Some("oblique") {
        out = format!("\\textit{{{out}}}");
    }
    if style.bold || style.font_weight.as_deref().map(|weight| weight == "bold" || weight.ends_with("00")).unwrap_or(false) {
        out = format!("\\textbf{{{out}}}");
    }
    if let Some(family) = &style.font_family {
        let lower = family.to_ascii_lowercase();
        if lower.contains("mono") || lower == "courier" {
            out = format!("\\texttt{{{out}}}");
        } else if lower.contains("sans") {
            out = format!("\\textsf{{{out}}}");
        } else if lower.contains("serif") {
            out = format!("\\textrm{{{out}}}");
        }
    }
    if let Some(background) = style.highlight.as_ref().or(style.background.as_ref()) {
        if let Some(color) = latex_color(background) {
            out = format!("\\colorbox[HTML]{{{color}}}{{{out}}}");
        }
    }
    if let Some(foreground) = &style.foreground {
        if let Some(color) = latex_color(foreground) {
            out = format!("\\textcolor[HTML]{{{color}}}{{{out}}}");
        }
    }
    out
}

/// LaTeX projection: a deterministic fragment with xcolor/ulem commands.
pub fn render_latex(stream: &TokenStream, input: &str, context: &StyleContext) -> String {
    let mut out = String::new();
    for token in &stream.tokens {
        let Some(text) = input.get(token.offset..token.offset + token.length) else {
            continue;
        };
        let style = context.resolve(&token.role, &token.modifiers);
        let escaped = latex_escape(text);
        out.push_str(&latex_style(&style, &escaped));
    }
    out
}

// ---------------------------------------------------------------------------
// DOCX (OOXML WordprocessingML in a stored ZIP)
// ---------------------------------------------------------------------------

fn docx_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn docx_color(hex: &str) -> Option<String> {
    let value = hex.trim().trim_start_matches('#');
    match value.len() {
        3 => Some(format!("{}{}{}{}{}{}", &value[0..1], &value[0..1], &value[1..2], &value[1..2], &value[2..3], &value[2..3]).to_uppercase()),
        6 | 8 => Some(value[0..6].to_uppercase()),
        _ => None,
    }
}

fn docx_run_properties(style: &ResolvedStyle) -> String {
    let mut parts = Vec::new();
    if style.bold || style.font_weight.as_deref() == Some("bold") {
        parts.push("<w:b/>".to_string());
    }
    if style.italic || style.font_style.as_deref() == Some("italic") {
        parts.push("<w:i/>".to_string());
    }
    if style.underline {
        parts.push("<w:u w:val=\"single\"/>".to_string());
    }
    if style.strikethrough {
        parts.push("<w:strike/>".to_string());
    }
    if style.superscript {
        parts.push("<w:vertAlign w:val=\"superscript\"/>".to_string());
    }
    if style.subscript {
        parts.push("<w:vertAlign w:val=\"subscript\"/>".to_string());
    }
    if let Some(family) = &style.font_family {
        let lower = family.to_ascii_lowercase();
        let name = if lower.contains("mono") || lower == "courier" {
            "Courier New"
        } else if lower.contains("sans") {
            "Arial"
        } else {
            "Times New Roman"
        };
        parts.push(format!(
            "<w:rFonts w:ascii=\"{name}\" w:hAnsi=\"{name}\"/>"
        ));
    }
    if let Some(foreground) = &style.foreground {
        if let Some(color) = docx_color(foreground) {
            parts.push(format!("<w:color w:val=\"{color}\"/>"));
        }
    }
    if let Some(highlight) = style.highlight.as_ref().or(style.background.as_ref()) {
        if let Some(color) = docx_color(highlight) {
            parts.push(format!(
                "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{color}\"/>"
            ));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("<w:rPr>{}</w:rPr>", parts.join(""))
    }
}

/// WordprocessingML `word/document.xml` body for the styled token stream.
pub fn render_docx_xml(stream: &TokenStream, input: &str, context: &StyleContext) -> String {
    let mut body = String::new();
    let mut paragraph = String::new();
    let flush_paragraph = |paragraph: &mut String, body: &mut String| {
        if paragraph.is_empty() {
            body.push_str("<w:p/>");
        } else {
            body.push_str("<w:p>");
            body.push_str(paragraph);
            body.push_str("</w:p>");
        }
        paragraph.clear();
    };
    for token in &stream.tokens {
        let Some(text) = input.get(token.offset..token.offset + token.length) else {
            continue;
        };
        let style = context.resolve(&token.role, &token.modifiers);
        let props = docx_run_properties(&style);
        let mut segments = text.split('\n');
        let mut first = true;
        while let Some(segment) = segments.next() {
            if !first {
                flush_paragraph(&mut paragraph, &mut body);
            }
            first = false;
            if !segment.is_empty() {
                paragraph.push_str(&format!(
                    "<w:r>{props}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
                    docx_escape(segment)
                ));
            }
        }
    }
    if !paragraph.is_empty() || body.is_empty() {
        flush_paragraph(&mut paragraph, &mut body);
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
<w:body>{body}<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/></w:sectPr></w:body></w:document>"
    )
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for index in 0..256u32 {
        let mut value = index;
        for _ in 0..8 {
            if value & 1 == 1 {
                value = 0xEDB88320 ^ (value >> 1);
            } else {
                value >>= 1;
            }
        }
        table[index as usize] = value;
    }
    let mut crc = 0xFFFFFFFFu32;
    for byte in data {
        crc = table[((crc ^ *byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFFFFFF
}

fn write_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Minimal stored (uncompressed) ZIP writer with correct CRC32/local/central
/// headers — enough for a valid OOXML `.docx` package.
pub fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut offsets: Vec<u32> = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        offsets.push(offset);
        let crc = crc32(data);
        let name_bytes = name.as_bytes();
        write_u32(&mut out, 0x04034b50);
        write_u16(&mut out, 20);
        write_u16(&mut out, 0);
        write_u16(&mut out, 0); // stored
        write_u16(&mut out, 0);
        write_u16(&mut out, 0);
        write_u32(&mut out, crc);
        write_u32(&mut out, data.len() as u32);
        write_u32(&mut out, data.len() as u32);
        write_u16(&mut out, name_bytes.len() as u16);
        write_u16(&mut out, 0);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        write_u32(&mut central, 0x02014b50);
        write_u16(&mut central, 20);
        write_u16(&mut central, 20);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u32(&mut central, crc);
        write_u32(&mut central, data.len() as u32);
        write_u32(&mut central, data.len() as u32);
        write_u16(&mut central, name_bytes.len() as u16);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u32(&mut central, 0);
        write_u32(&mut central, offset);
        central.extend_from_slice(name_bytes);
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    write_u32(&mut out, 0x06054b50);
    write_u16(&mut out, 0);
    write_u16(&mut out, 0);
    write_u16(&mut out, entries.len() as u16);
    write_u16(&mut out, entries.len() as u16);
    write_u32(&mut out, central_size);
    write_u32(&mut out, central_offset);
    write_u16(&mut out, 0);
    out
}

/// Complete `.docx` package bytes.
pub fn render_docx(stream: &TokenStream, input: &str, context: &StyleContext) -> Vec<u8> {
    let document = render_docx_xml(stream, input, context);
    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>";
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>";
    build_stored_zip(&[
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/document.xml", document.as_bytes()),
    ])
}

// ---------------------------------------------------------------------------
// PDF (deterministic minimal PDF 1.4, Courier family, 1-based pages)
// ---------------------------------------------------------------------------

fn pdf_escape(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\r' => {}
            '\t' => out.push_str("    "),
            other if (other as u32) >= 0x20 && (other as u32) <= 0xFF => out.push(other),
            other if (other as u32) > 0xFF => out.push('?'),
            _ => {}
        }
    }
    out
}

fn hex_rgb(hex: &str) -> Option<(f64, f64, f64)> {
    let value = hex.trim().trim_start_matches('#');
    let expanded = match value.len() {
        3 => format!("{}{}{}{}{}{}", &value[0..1], &value[0..1], &value[1..2], &value[1..2], &value[2..3], &value[2..3]),
        6 | 8 => value[0..6].to_string(),
        _ => return None,
    };
    let red = u8::from_str_radix(&expanded[0..2], 16).ok()? as f64 / 255.0;
    let green = u8::from_str_radix(&expanded[2..4], 16).ok()? as f64 / 255.0;
    let blue = u8::from_str_radix(&expanded[4..6], 16).ok()? as f64 / 255.0;
    Some((red, green, blue))
}

fn pdf_font(bold: bool, italic: bool) -> &'static str {
    match (bold, italic) {
        (false, false) => "F1",
        (true, false) => "F2",
        (false, true) => "F3",
        (true, true) => "F4",
    }
}

#[derive(Clone)]
struct PdfSegment {
    text: String,
    style: ResolvedStyle,
    line: usize,
    start_column: usize,
}

fn pdf_segments(stream: &TokenStream, input: &str, context: &StyleContext) -> Vec<PdfSegment> {
    let index = LineIndex::new(input);
    let mut position_cursor = PositionCursor::new();
    let mut out = Vec::new();
    for token in &stream.tokens {
        if input.get(token.offset..token.offset + token.length).is_none() {
            continue;
        }
        let style = context.resolve(&token.role, &token.modifiers);
        let start_position = position_cursor.position_at(
            &index,
            input,
            token.offset,
            PositionEncoding::Utf32,
        );
        let mut cursor = token.offset;
        let end = token.offset + token.length;
        let mut segment = String::new();
        let mut segment_line = start_position.line as usize;
        let mut segment_column = start_position.character as usize;
        let flush = |out: &mut Vec<PdfSegment>, segment: &mut String, line: usize, column: usize, style: &ResolvedStyle| {
            if !segment.is_empty() {
                out.push(PdfSegment {
                    text: std::mem::take(segment),
                    style: style.clone(),
                    line,
                    start_column: column,
                });
            }
        };
        while cursor < end {
            let byte = input.as_bytes()[cursor];
            if byte == b'\n' {
                flush(&mut out, &mut segment, segment_line, segment_column, &style);
                segment_line += 1;
                segment_column = 0;
                cursor += 1;
                continue;
            }
            let character = input[cursor..].chars().next().unwrap();
            if character != '\r' {
                segment.push(character);
            }
            cursor += character.len_utf8();
        }
        flush(&mut out, &mut segment, segment_line, segment_column, &style);
    }
    out
}

/// Deterministic PDF 1.4 rendering: Courier at 9pt, A4 pages, true-color
/// fill/background/decorations. Returns the complete PDF bytes.
pub fn render_pdf(stream: &TokenStream, input: &str, context: &StyleContext) -> Vec<u8> {
    let segments = pdf_segments(stream, input, context);
    let page_width = 595.0f64;
    let page_height = 842.0f64;
    let margin = 40.0f64;
    let font_size = 9.0f64;
    let char_width = 5.4f64;
    let line_height = 12.0f64;
    let max_columns = ((page_width - 2.0 * margin) / char_width).floor() as usize;
    let max_lines = ((page_height - 2.0 * margin) / line_height).floor() as usize;

    // Wrap each source line at column boundaries. `rows[line]` is the list of
    // visual rows produced for that source line.
    let max_line = segments.iter().map(|segment| segment.line).max().unwrap_or(0);
    let mut rows: Vec<Vec<Vec<PdfSegment>>> = vec![Vec::new(); max_line + 1];
    for segment in &segments {
        let chars: Vec<char> = segment.text.chars().collect();
        if chars.is_empty() {
            continue;
        }
        let mut offset = 0usize;
        let mut row_index = 0usize;
        let mut first_piece = true;
        while offset < chars.len() {
            let start_column = if first_piece { segment.start_column } else { 0 };
            let capacity = max_columns.saturating_sub(start_column).max(1);
            let take = (chars.len() - offset).min(capacity);
            let piece: String = chars[offset..offset + take].iter().collect();
            let target_rows = &mut rows[segment.line];
            while target_rows.len() <= row_index {
                target_rows.push(Vec::new());
            }
            target_rows[row_index].push(PdfSegment {
                text: piece,
                style: segment.style.clone(),
                line: segment.line,
                start_column,
            });
            offset += take;
            row_index += 1;
            first_piece = false;
        }
    }
    // Flatten into visual rows; a source line with no segments is one blank row.
    let mut visual_rows: Vec<Vec<PdfSegment>> = Vec::new();
    for line_rows in rows {
        if line_rows.is_empty() {
            visual_rows.push(Vec::new());
        } else {
            visual_rows.extend(line_rows);
        }
    }

    // Paginate.
    let mut pages: Vec<Vec<Vec<PdfSegment>>> = Vec::new();
    let mut current: Vec<Vec<PdfSegment>> = Vec::new();
    for row in visual_rows {
        if current.len() >= max_lines {
            pages.push(std::mem::take(&mut current));
        }
        current.push(row);
    }
    if current.is_empty() && pages.is_empty() {
        current.push(Vec::new());
    }
    if !current.is_empty() {
        pages.push(current);
    }

    let mut page_streams: Vec<Vec<u8>> = Vec::new();
    for page in &pages {
        let mut content = String::new();
        let mut y = page_height - margin - font_size;
        for row in page {
            content.push_str("0 0 0 rg 0 0 0 RG\n");
            for segment in row {
                let x = margin + segment.start_column as f64 * char_width;
                let advance = segment.text.chars().count() as f64 * char_width;
                let style = &segment.style;
                if let Some(background) = style.highlight.as_ref().or(style.background.as_ref()) {
                    if background != "transparent" {
                        if let Some((r, g, b)) = hex_rgb(background) {
                            content.push_str(&format!(
                                "{r:.3} {g:.3} {b:.3} rg\n{x:.2} {:.2} {advance:.2} {:.2} re f\n",
                                y - 2.0,
                                line_height - 1.0
                            ));
                        }
                    }
                }
                let bold = style.bold || style.font_weight.as_deref() == Some("bold");
                let italic = style.italic || style.font_style.as_deref() == Some("italic");
                let font = pdf_font(bold, italic);
                let (r, g, b) = style
                    .foreground
                    .as_ref()
                    .and_then(|value| hex_rgb(value))
                    .unwrap_or((0.0, 0.0, 0.0));
                content.push_str(&format!("{r:.3} {g:.3} {b:.3} rg\n"));
                content.push_str(&format!(
                    "BT /{font} {font_size:.1} Tf {x:.2} {y:.2} Td ({}) Tj ET\n",
                    pdf_escape(&segment.text)
                ));
                if style.underline {
                    content.push_str(&format!(
                        "{r:.3} {g:.3} {b:.3} RG\n0.6 w {x:.2} {:.2} m {:.2} {:.2} l S\n",
                        y - 2.0,
                        x + advance,
                        y - 2.0
                    ));
                }
                if style.strikethrough {
                    content.push_str(&format!(
                        "{r:.3} {g:.3} {b:.3} RG\n0.6 w {x:.2} {:.2} m {:.2} {:.2} l S\n",
                        y + 2.5,
                        x + advance,
                        y + 2.5
                    ));
                }
                if style.overline {
                    content.push_str(&format!(
                        "{r:.3} {g:.3} {b:.3} RG\n0.6 w {x:.2} {:.2} m {:.2} {:.2} l S\n",
                        y + font_size + 1.0,
                        x + advance,
                        y + font_size + 1.0
                    ));
                }
            }
            y -= line_height;
        }
        page_streams.push(content.into_bytes());
    }

    // Object numbering: 1 Catalog, 2 Pages, 3-6 fonts, then page/content pairs.
    let font_objects: Vec<(&str, &str)> = vec![
        ("F1", "Courier"),
        ("F2", "Courier-Bold"),
        ("F3", "Courier-Oblique"),
        ("F4", "Courier-BoldOblique"),
    ];
    let first_page_object = 3 + font_objects.len();
    let mut objects: Vec<Vec<u8>> = Vec::new();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids: Vec<String> = (0..page_streams.len())
        .map(|index| format!("{} 0 R", first_page_object + index * 2))
        .collect();
    objects.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), page_streams.len()).into_bytes());
    for (_name, base) in &font_objects {
        objects.push(format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base} /Encoding /WinAnsiEncoding >>").into_bytes());
    }
    for (index, content) in page_streams.iter().enumerate() {
        let content_object = first_page_object + index * 2 + 1;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_width:.0} {page_height:.0}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> >> /Contents {content_object} 0 R >>"
        ).into_bytes());
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"endstream");
        objects.push(stream);
    }

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}
