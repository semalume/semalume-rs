//! Presentation projections: HTML, CSS, ANSI, and canonical JSON.

use crate::artifact::{ResolvedStyle, ThemeArtifact};
use crate::tokenize::TokenStream;

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

pub fn role_class(prefix: &str, role: &str) -> String {
    format!("{prefix}{}", role.replace('.', "-"))
}

pub fn html_class_list(theme: &ThemeArtifact, role: &str, modifiers: &[String]) -> String {
    let prefix = &theme.media.html.class_prefix;
    let mut classes = vec![role_class(prefix, role)];
    for modifier in modifiers {
        classes.push(format!("{prefix}mod-{modifier}"));
    }
    classes.join(" ")
}

pub fn render_html(stream: &TokenStream, input: &str, theme: &ThemeArtifact) -> String {
    let mut out = String::new();
    for token in &stream.tokens {
        let Some(text) = input.get(token.offset..token.offset + token.length) else {
            continue;
        };
        let classes = html_class_list(theme, &token.role, &token.modifiers);
        out.push_str("<span class=\"");
        out.push_str(&escape_html(&classes));
        out.push_str("\">");
        out.push_str(&escape_html(text));
        out.push_str("</span>");
    }
    out
}

fn css_declarations(style: &ResolvedStyle) -> String {
    let mut parts = Vec::new();
    if let Some(foreground) = &style.foreground {
        parts.push(format!("color:{foreground}"));
    }
    if let Some(background) = &style.background {
        parts.push(format!("background-color:{background}"));
    }
    if let Some(highlight) = &style.highlight {
        parts.push(format!("background-color:{highlight}"));
    }
    if let Some(weight) = &style.font_weight {
        parts.push(format!("font-weight:{weight}"));
    } else if style.bold {
        parts.push("font-weight:bold".to_string());
    }
    if let Some(font_style) = &style.font_style {
        if font_style == "italic" || font_style == "oblique" {
            parts.push(format!("font-style:{font_style}"));
        } else if style.italic {
            parts.push("font-style:italic".to_string());
        }
    } else if style.italic {
        parts.push("font-style:italic".to_string());
    }
    if let Some(family) = &style.font_family {
        parts.push(format!("font-family:{family}"));
    }
    if let Some(width) = &style.font_width {
        parts.push(format!("font-stretch:{width}"));
    }
    let mut decorations = Vec::new();
    if style.underline {
        decorations.push("underline");
    }
    if style.overline {
        decorations.push("overline");
    }
    if style.strikethrough {
        decorations.push("line-through");
    }
    if !decorations.is_empty() {
        parts.push(format!("text-decoration:{}", decorations.join(" ")));
    }
    if style.superscript {
        parts.push("vertical-align:super".to_string());
        parts.push("font-size:smaller".to_string());
    }
    if style.subscript {
        parts.push("vertical-align:sub".to_string());
        parts.push("font-size:smaller".to_string());
    }
    parts.join(";")
}

pub fn render_css(
    theme: &ThemeArtifact,
    vocabulary: &crate::vocabulary::Vocabulary,
    profile: Option<&crate::artifact::AppearanceProfile>,
) -> String {
    let prefix = &theme.media.html.class_prefix;
    let mut out = String::new();
    if let Some(base) = &theme.base {
        let mut parts = Vec::new();
        if let Some(foreground) = &base.foreground {
            parts.push(format!("color:{foreground}"));
        }
        if let Some(background) = &base.background {
            parts.push(format!("background-color:{background}"));
        }
        if !parts.is_empty() {
            out.push_str(&format!(".{}root{{{}}}\n", prefix, parts.join(";")));
        }
    }
    let mut modifier_sets: std::collections::BTreeSet<Vec<String>> =
        std::collections::BTreeSet::new();
    for selector in &theme.selectors {
        if !selector.modifiers.is_empty() {
            let mut modifiers = selector.modifiers.clone();
            modifiers.sort();
            modifiers.dedup();
            modifier_sets.insert(modifiers);
        }
    }
    if let Some(profile) = profile {
        for selector in &profile.overrides {
            if !selector.modifiers.is_empty() {
                let mut modifiers = selector.modifiers.clone();
                modifiers.sort();
                modifiers.dedup();
                modifier_sets.insert(modifiers);
            }
        }
    }
    for role in vocabulary.role_names() {
        let style = theme.resolve_with_profile(profile, &role, &[], vocabulary);
        let declarations = css_declarations(&style);
        let role_class_name = role_class(prefix, &role);
        if !declarations.is_empty() {
            out.push_str(&format!(
                ".{}{{{}}}\n",
                role_class_name,
                declarations
            ));
        }
        for modifiers in &modifier_sets {
            let modified = theme.resolve_with_profile(profile, &role, modifiers, vocabulary);
            let modified_declarations = css_declarations(&modified);
            if modified_declarations.is_empty()
                || modified_declarations == declarations
            {
                continue;
            }
            let modifier_classes: String = modifiers
                .iter()
                .map(|modifier| format!(".{prefix}mod-{modifier}"))
                .collect();
            out.push_str(&format!(
                ".{}{}{{{}}}\n",
                role_class_name, modifier_classes, modified_declarations
            ));
        }
    }
    out
}

fn parse_hex(color: &str) -> Option<(u8, u8, u8)> {
    let text = color.strip_prefix('#')?;
    if text.len() < 6 {
        return None;
    }
    let red = u8::from_str_radix(&text[0..2], 16).ok()?;
    let green = u8::from_str_radix(&text[2..4], 16).ok()?;
    let blue = u8::from_str_radix(&text[4..6], 16).ok()?;
    Some((red, green, blue))
}

fn ansi16_palette() -> [(u8, u8, u8); 16] {
    [
        (0, 0, 0),
        (128, 0, 0),
        (0, 128, 0),
        (128, 128, 0),
        (0, 0, 128),
        (128, 0, 128),
        (0, 128, 128),
        (192, 192, 192),
        (128, 128, 128),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (0, 0, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ]
}

fn nearest(rgb: (u8, u8, u8), candidates: &[(u8, u8, u8)]) -> usize {
    let mut best = 0usize;
    let mut best_distance = u32::MAX;
    for (index, candidate) in candidates.iter().enumerate() {
        let dr = rgb.0 as i32 - candidate.0 as i32;
        let dg = rgb.1 as i32 - candidate.1 as i32;
        let db = rgb.2 as i32 - candidate.2 as i32;
        let distance = (dr * dr + dg * dg + db * db) as u32;
        if distance < best_distance {
            best_distance = distance;
            best = index;
        }
    }
    best
}

fn xterm256_palette() -> Vec<(u8, u8, u8)> {
    let mut palette = Vec::with_capacity(256);
    let basic = ansi16_palette();
    for color in basic.iter() {
        palette.push(*color);
    }
    let levels = [0u8, 95, 135, 175, 215, 255];
    for red in levels {
        for green in levels {
            for blue in levels {
                palette.push((red, green, blue));
            }
        }
    }
    for index in 0..24u8 {
        let value = 8 + index * 10;
        palette.push((value, value, value));
    }
    palette
}

fn color_codes(color: &str, background: bool, mode: &str, palette256: &[(u8, u8, u8)]) -> Option<String> {
    let rgb = parse_hex(color)?;
    match mode {
        "truecolor" => Some(format!(
            "{};2;{};{};{}",
            if background { 48 } else { 38 },
            rgb.0,
            rgb.1,
            rgb.2
        )),
        "256" => {
            let index = nearest(rgb, palette256);
            Some(format!("{};5;{}", if background { 48 } else { 38 }, index))
        }
        _ => {
            let palette = ansi16_palette();
            let index = nearest(rgb, &palette);
            let code = if background {
                if index < 8 {
                    40 + index
                } else {
                    100 + (index - 8)
                }
            } else if index < 8 {
                30 + index
            } else {
                90 + (index - 8)
            };
            Some(code.to_string())
        }
    }
}

pub fn render_ansi(
    stream: &TokenStream,
    input: &str,
    theme: &ThemeArtifact,
    mode: &str,
    vocabulary: &crate::vocabulary::Vocabulary,
    profile: Option<&crate::artifact::AppearanceProfile>,
) -> String {
    let palette256 = xterm256_palette();
    let mut out = String::new();
    for token in &stream.tokens {
        let Some(text) = input.get(token.offset..token.offset + token.length) else {
            continue;
        };
        let style = theme.resolve_with_profile(profile, &token.role, &token.modifiers, vocabulary);
        let mut codes = Vec::new();
        if let Some(foreground) = &style.foreground {
            if let Some(code) = color_codes(foreground, false, mode, &palette256) {
                codes.push(code);
            }
        }
        if let Some(background) = &style.background {
            if let Some(code) = color_codes(background, true, mode, &palette256) {
                codes.push(code);
            }
        }
        if style.bold {
            codes.push("1".to_string());
        }
        if style.italic {
            codes.push("3".to_string());
        }
        if style.underline {
            codes.push("4".to_string());
        }
        if style.strikethrough {
            codes.push("9".to_string());
        }
        if style.overline {
            codes.push("53".to_string());
        }
        if codes.is_empty() {
            out.push_str(&neutralize_control(text));
        } else {
            out.push_str(&format!("\x1b[{}m", codes.join(";")));
            out.push_str(&neutralize_control(text));
            out.push_str("\x1b[0m");
        }
    }
    out
}

fn neutralize_control(text: &str) -> String {
    text.chars()
        .filter(|character| *character != '\x1b')
        .collect::<String>()
}
