use std::path::PathBuf;

use semalume::present::{
    render_docx, render_docx_xml, render_editor_tokens, render_latex, render_pdf,
    render_presentation_json, StyleContext,
};
use semalume::{
    canonical, AppearanceProfile, Lexicon, PositionEncoding, ThemeArtifact, Vocabulary,
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn json_lexicon() -> Lexicon {
    let dir = root().join("build/artifacts/languages/json");
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language("json", &dir.join("json.parg.json"), &dir.join("json.smls.json"))
        .unwrap();
    lexicon
}

fn vocabulary() -> Vocabulary {
    Vocabulary::load(&root().join("grammars/vocabulary/semalume-vocabulary.json")).unwrap()
}

fn github_theme() -> ThemeArtifact {
    ThemeArtifact::load(&root().join("build/artifacts/themes/github.smlt.json")).unwrap()
}

fn derived_theme(name: &str) -> ThemeArtifact {
    ThemeArtifact::load(&root().join(format!("build/artifacts/themes/{name}.smlt.json"))).unwrap()
}

const INPUT: &str = "{\"a\": [1, true], \"b\": \"x\"}\n";

fn tiny_theme(selectors: serde_json::Value, named: serde_json::Value) -> ThemeArtifact {
    let mut value = serde_json::json!({
        "kind": "semalume.theme",
        "schema_version": "1.0.0",
        "id": "tiny",
        "name": "tiny",
        "version": "1.0.0",
        "vocabulary_version": "1.0.0",
        "selectors": selectors,
        "fallback": {"role": "text", "style": {"foreground": "#000000"}},
        "media": {
            "html": {"class_prefix": "sl-"},
            "ansi": {"default_mode": "truecolor", "modes": ["16", "256", "truecolor"]}
        }
    });
    if !named.is_null() {
        value["named_styles"] = named;
    }
    let checksum = canonical::checksum(&value, &["checksum"]);
    value["checksum"] = serde_json::Value::String(checksum);
    ThemeArtifact::from_json(&value.to_string()).unwrap()
}

#[test]
fn profile_precedence_and_named_styles() {
    let vocab = vocabulary();
    let theme = tiny_theme(
        serde_json::json!([
            {"role": "string.quoted.double", "modifiers": [], "style": {"foreground": "#999999", "italic": true}},
            {"role": "keyword", "modifiers": [], "style": {"named": ["x"]}}
        ]),
        serde_json::json!({"x": {"bold": true}}),
    );
    // Theme selector resolves directly.
    let style = theme.resolve("string.quoted.double", &[], &vocab);
    assert_eq!(style.foreground.as_deref(), Some("#999999"));
    assert!(style.italic);

    // Profile parent-role override wins over a more specific theme selector.
    let profile = AppearanceProfile::from_json(
        &serde_json::json!({
            "kind": "semalume.appearance",
            "schema_version": "1.0.0",
            "id": "precedence",
            "named_styles": {"x": {"italic": true}},
            "overrides": [
                {"role": "string", "modifiers": [], "style": {"foreground": "#111111"}},
                {"role": "string.quoted.double", "modifiers": ["documentation"], "style": {"foreground": "#222222"}}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let style = theme.resolve_with_profile(Some(&profile), "string.quoted.double", &[], &vocab);
    assert_eq!(style.foreground.as_deref(), Some("#111111"));
    assert!(style.italic, "theme child selector still applies below the profile");
    // Modifier-specific profile override beats general profile override.
    let style_doc = theme.resolve_with_profile(
        Some(&profile),
        "string.quoted.double",
        &["documentation".to_string()],
        &vocab,
    );
    assert_eq!(style_doc.foreground.as_deref(), Some("#222222"));
    // Profile named style replaces the theme's named style of the same name.
    let keyword = theme.resolve_with_profile(Some(&profile), "keyword", &[], &vocab);
    assert!(keyword.italic);
    assert!(!keyword.bold, "profile named style replaced theme named style");
}

#[test]
fn medium_backends_reflect_flavor_overrides() {
    let lexicon = json_lexicon();
    let vocab = vocabulary();
    let theme_a = derived_theme("example-flavor");
    let theme_b = derived_theme("bold-flavor");
    let stream = lexicon.tokenize("json", None, INPUT).unwrap();
    let ctx_a = StyleContext {
        theme: &theme_a,
        vocabulary: &vocab,
        profile: None,
    };
    let ctx_b = StyleContext {
        theme: &theme_b,
        vocabulary: &vocab,
        profile: None,
    };
    let _ = github_theme();

    // Medium-neutral presentation expression.
    let neutral = render_presentation_json(&stream, INPUT, &ctx_a);
    assert!(neutral.contains("\"kind\":\"semalume.presentation\""));
    assert!(neutral.contains("\"medium\":\"neutral\""));
    assert!(neutral.contains("\"underline\":true"));
    assert!(neutral.contains("\"id\":\"example-flavor\""));

    // LaTeX: underline flavor vs bold+recolor flavor.
    let latex_a = render_latex(&stream, INPUT, &ctx_a);
    let latex_b = render_latex(&stream, INPUT, &ctx_b);
    assert!(latex_a.contains("\\underline{"), "{latex_a}");
    assert!(latex_a.contains("\\textcolor[HTML]{"), "{latex_a}");
    assert!(!latex_b.contains("\\underline{"));
    assert!(latex_b.contains("\\textbf{"), "{latex_b}");
    assert!(latex_b.contains("\\textcolor[HTML]{AA0000}"), "{latex_b}");
    assert_ne!(latex_a, latex_b);

    // PDF: valid structure, bold flavor uses the bold Courier font face and
    // its recolor; underline flavor emits a stroke line.
    let pdf_a = render_pdf(&stream, INPUT, &ctx_a);
    let pdf_b = render_pdf(&stream, INPUT, &ctx_b);
    for pdf in [&pdf_a, &pdf_b] {
        assert!(pdf.starts_with(b"%PDF-1.4"));
        let tail = String::from_utf8_lossy(&pdf[pdf.len().saturating_sub(32)..]);
        assert!(tail.contains("%%EOF"), "{tail:?}");
        let body = String::from_utf8_lossy(pdf);
        assert!(body.contains("/BaseFont /Courier"));
        assert!(body.contains("BT /F1"));
        assert!(body.contains("rg"));
    }
    let body_a = String::from_utf8_lossy(&pdf_a);
    let body_b = String::from_utf8_lossy(&pdf_b);
    assert!(body_a.contains(" l S"), "underline stroke missing in flavor A PDF");
    assert!(body_b.contains("/F2"), "bold font missing in flavor B PDF");
    assert!(body_b.contains("0.667 0.000 0.000 rg"), "recolor missing in flavor B PDF: {body_b}");

    // DOCX: OOXML run properties differ per flavor; ZIP container is valid.
    let xml_a = render_docx_xml(&stream, INPUT, &ctx_a);
    let xml_b = render_docx_xml(&stream, INPUT, &ctx_b);
    assert!(xml_a.contains("<w:u w:val=\"single\"/>"));
    assert!(xml_b.contains("<w:b/>"));
    assert!(xml_b.contains("<w:color w:val=\"AA0000\"/>"));
    assert!(!xml_b.contains("<w:u w:val=\"single\"/>"));
    let zip = render_docx(&stream, INPUT, &ctx_a);
    assert!(zip.starts_with(b"PK\x03\x04"));
    let needle = b"word/document.xml";
    assert!(zip.windows(needle.len()).any(|window| window == needle));
    let content_types = b"[Content_Types].xml";
    assert!(zip.windows(content_types.len()).any(|window| window == content_types));
}

#[test]
fn editor_tokens_encodings_and_astral_lengths() {
    let lexicon = json_lexicon();
    let input = "{\"😀\": 1}";
    let stream = lexicon.tokenize("json", None, input).unwrap();
    let utf16 = render_editor_tokens(&stream, input, PositionEncoding::Utf16);
    let utf32 = render_editor_tokens(&stream, input, PositionEncoding::Utf32);
    let utf8 = render_editor_tokens(&stream, input, PositionEncoding::Utf8);
    assert_eq!(utf16["encoding"], "utf-16");
    let data16 = utf16["data"].as_array().unwrap();
    let data32 = utf32["data"].as_array().unwrap();
    let data8 = utf8["data"].as_array().unwrap();
    assert_eq!(data16.len() % 5, 0);
    // Second token is the key `"😀"`: quote + emoji + quote.
    assert_eq!(data16[7], 4); // 1 + 2 (utf-16 emoji) + 1
    assert_eq!(data32[7], 3); // 1 + 1 + 1
    assert_eq!(data8[7], 6); // 1 + 4 + 1
    assert_eq!(utf16["legend"]["tokenTypes"].as_array().unwrap().len(), 16);
}

#[test]
fn css_emits_modifier_qualified_rules() {
    let vocab = vocabulary();
    let theme = tiny_theme(
        serde_json::json!([
            {"role": "string.quoted", "modifiers": [], "style": {"foreground": "#009900"}},
            {"role": "string.quoted", "modifiers": ["declaration"], "style": {"foreground": "#990000", "underline": true}}
        ]),
        serde_json::json!(null),
    );
    let css = semalume::serialize::render_css(&theme, &vocab, None);
    assert!(css.contains(".sl-string-quoted{color:#009900}"), "{css}");
    assert!(
        css.contains(".sl-string-quoted.sl-mod-declaration{color:#990000;text-decoration:underline}"),
        "{css}"
    );
    // Modifier class names in HTML match the emitted CSS selector classes.
    let theme_classes = semalume::serialize::html_class_list(
        &theme,
        "string.quoted",
        &["declaration".to_string()],
    );
    assert_eq!(theme_classes, "sl-string-quoted sl-mod-declaration");
}
