//! Sealed artifact models and verification: classification artifacts
//! (`.smls.json`), paired PARG grammar packages (`.parg.json`), and
//! theme artifacts (`.smlt`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical;
use crate::error::{Result, SemalumeError};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CompilerInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GrammarRef {
    pub file: String,
    pub entry: String,
    pub checksum: String,
    pub source_hash: String,
    #[serde(default)]
    pub checked_entries: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SourceRef {
    pub file: String,
    pub hash: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Defaults {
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

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Binding {
    pub kind: String,
    pub selector: String,
    pub role: String,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Embed {
    pub selector: String,
    #[serde(default)]
    pub selector_kind: Option<String>,
    pub language: String,
    pub entry: String,
    #[serde(default = "default_depth")]
    pub max_depth: usize,
}

fn default_depth() -> usize {
    4
}

/// A reference to a composed language entry (`language` id + grammar entry).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct LanguageRef {
    pub language: String,
    pub entry: String,
}

fn default_needle() -> String {
    "other".to_string()
}

fn default_style() -> String {
    "auto".to_string()
}

/// Lexer composition declared by a semantics package:
/// Pygments `DelegatingLexer` (`delegating`) or `LiterateLexer` (`literate`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Delegate {
    Delegating {
        root: LanguageRef,
        language: LanguageRef,
        #[serde(default = "default_needle")]
        needle: String,
    },
    Literate {
        base: LanguageRef,
        tex: LanguageRef,
        #[serde(default = "default_style")]
        style: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedBinding {
    role: String,
    modifiers: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ClassificationArtifact {
    pub kind: String,
    pub schema_version: String,
    pub language: String,
    pub vocabulary_version: String,
    pub compiler: CompilerInfo,
    pub grammar: GrammarRef,
    pub source: SourceRef,
    pub defaults: Defaults,
    pub bindings: Vec<Binding>,
    #[serde(default)]
    pub embedded: Vec<Embed>,
    #[serde(default)]
    pub delegate: Option<Delegate>,
    pub checksum: String,
    #[serde(skip)]
    binding_path: HashMap<String, ResolvedBinding>,
    #[serde(skip)]
    binding_rule: HashMap<String, ResolvedBinding>,
    #[serde(skip)]
    default_binding: Option<ResolvedBinding>,
    #[serde(skip)]
    embedded_path: HashMap<String, usize>,
    #[serde(skip)]
    embedded_rule: HashMap<String, usize>,
}

pub struct LoadedGrammar {
    pub path: std::path::PathBuf,
    pub checksum: String,
    pub source_hash: String,
    pub artifact: parsanol::PargArtifact,
    pub entries: Vec<String>,
    pub raw: Value,
    fast_cache: crate::fastparse::ParseCache,
}

impl LoadedGrammar {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_text(&text, path.to_path_buf())
    }

    pub fn from_text(text: &str, path: std::path::PathBuf) -> Result<Self> {
        let raw: Value = serde_json::from_str(text)?;
        let artifact = parsanol::PargArtifact::from_json(text)
            .map_err(|error| SemalumeError::ParseFailed { detail: error.to_string() })?;
        let checksum = raw
            .get("checksum")
            .and_then(Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField { field: "checksum".to_string() })?
            .to_string();
        let source_hash = raw
            .get("source_hash")
            .and_then(Value::as_str)
            .ok_or_else(|| SemalumeError::MissingField { field: "source_hash".to_string() })?
            .to_string();
        let entries = artifact.entry_names().into_iter().map(str::to_string).collect();
        Ok(Self {
            path,
            checksum,
            source_hash: format!("sha256:{source_hash}"),
            artifact,
            entries,
            raw,
            fast_cache: crate::fastparse::ParseCache::new(),
        })
    }

    /// Fast in-arena parse returning shape leaves; `None` when the fast path
    /// is unsupported for this grammar (caller falls back to `parse_shape`).
    pub fn parse_leaves_fast(
        &self,
        entry: &str,
        input: &str,
    ) -> Option<std::result::Result<Vec<crate::fastparse::ShapeLeaf>, ()>> {
        crate::fastparse::parse_shape_leaves(&self.artifact, &self.fast_cache, entry, input)
    }
}

impl ClassificationArtifact {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        verify_envelope(&value, "semalume.semantics")?;
        let mut artifact: ClassificationArtifact = serde_json::from_value(value)?;
        artifact.build_lookup();
        Ok(artifact)
    }

    fn resolved_binding(binding: &Binding) -> ResolvedBinding {
        let mut modifiers = binding.modifiers.clone();
        modifiers.sort();
        modifiers.dedup();
        ResolvedBinding {
            role: binding.role.clone(),
            modifiers,
        }
    }

    fn build_lookup(&mut self) {
        self.binding_path.clear();
        self.binding_rule.clear();
        for binding in &self.bindings {
            let resolved = Self::resolved_binding(binding);
            match binding.kind.as_str() {
                "path" => {
                    self.binding_path
                        .entry(binding.selector.clone())
                        .or_insert_with(|| resolved.clone());
                }
                "rule" => {
                    self.binding_rule
                        .entry(binding.selector.clone())
                        .or_insert_with(|| resolved.clone());
                }
                _ => {}
            }
        }
        let mut default_modifiers = self.defaults.modifiers.clone();
        default_modifiers.sort();
        default_modifiers.dedup();
        self.default_binding = Some(ResolvedBinding {
            role: self.defaults.role.clone(),
            modifiers: default_modifiers,
        });
        self.embedded_path.clear();
        self.embedded_rule.clear();
        for (index, embed) in self.embedded.iter().enumerate() {
            let kind = embed
                .selector_kind
                .as_deref()
                .unwrap_or(if embed.selector.contains('.') { "path" } else { "rule" });
            match kind {
                "path" => {
                    self.embedded_path.entry(embed.selector.clone()).or_insert(index);
                }
                _ => {
                    self.embedded_rule.entry(embed.selector.clone()).or_insert(index);
                }
            }
        }
    }

    /// Resolve a token's role and modifiers through the precompiled binding
    /// indexes. Path bindings take priority over rule bindings; the first
    /// matching binding wins, matching the historical linear scan.
    pub fn bind_role(&self, path: &str, capture: &str) -> (String, Vec<String>) {
        let chosen = self
            .binding_path
            .get(path)
            .or_else(|| self.binding_rule.get(capture))
            .or(self.default_binding.as_ref());
        match chosen {
            Some(binding) => (binding.role.clone(), binding.modifiers.clone()),
            None => (self.defaults.role.clone(), Vec::new()),
        }
    }

    pub fn grammar_entry_for(&self, entry: Option<&str>) -> Result<String> {
        match entry {
            Some(value) => Ok(value.to_string()),
            None => Ok(self.grammar.entry.clone()),
        }
    }

    pub fn embedded_language_for(&self, path: &str, capture: &str) -> Option<&Embed> {
        self.embedded_path
            .get(path)
            .or_else(|| self.embedded_rule.get(capture))
            .and_then(|index| self.embedded.get(*index))
    }

    /// Dependency language ids this artifact needs for tokenization: embedded
    /// languages plus delegate composition references (root + language for
    /// delegating; base + tex for literate). Sorted and deduplicated.
    pub fn dependency_languages(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .embedded
            .iter()
            .map(|embed| embed.language.clone())
            .collect();
        if let Some(delegate) = &self.delegate {
            match delegate {
                Delegate::Delegating { root, language, .. } => {
                    ids.push(root.language.clone());
                    ids.push(language.language.clone());
                }
                Delegate::Literate { base, tex, .. } => {
                    ids.push(base.language.clone());
                    ids.push(tex.language.clone());
                }
            }
        }
        ids.sort();
        ids.dedup();
        ids
    }
}

pub fn verify_envelope(value: &Value, expected_kind: &str) -> Result<String> {
    let kind = value
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| SemalumeError::MissingField { field: "kind".to_string() })?;
    if kind != expected_kind {
        return Err(SemalumeError::ArtifactKind {
            expected: expected_kind.to_string(),
            actual: kind.to_string(),
        });
    }
    let schema = value
        .get("schema_version")
        .and_then(Value::as_str)
        .ok_or_else(|| SemalumeError::MissingField { field: "schema_version".to_string() })?;
    if schema != "1.0.0" {
        return Err(SemalumeError::UnsupportedSchema { got: schema.to_string() });
    }
    let stored = value
        .get("checksum")
        .and_then(Value::as_str)
        .ok_or_else(|| SemalumeError::MissingField { field: "checksum".to_string() })?;
    canonical::validate(value).map_err(|detail| SemalumeError::InvalidCanonical { detail })?;
    let computed = canonical::checksum(value, &["checksum"]);
    if stored != computed {
        return Err(SemalumeError::ChecksumMismatch {
            stored: stored.to_string(),
            computed,
        });
    }
    Ok(computed)
}

pub fn verify_pairing(classification: &ClassificationArtifact, grammar: &LoadedGrammar) -> Result<()> {
    if classification.grammar.checksum != grammar.checksum {
        return Err(SemalumeError::GrammarPairing {
            detail: format!(
                "classification expects grammar checksum {}, loaded {}",
                classification.grammar.checksum, grammar.checksum
            ),
        });
    }
    if classification.grammar.source_hash != grammar.source_hash {
        return Err(SemalumeError::GrammarPairing {
            detail: format!(
                "classification expects grammar source_hash {}, loaded {}",
                classification.grammar.source_hash, grammar.source_hash
            ),
        });
    }
    if !grammar.entries.iter().any(|entry| entry == &classification.grammar.entry) {
        return Err(SemalumeError::UnknownEntry {
            entry: classification.grammar.entry.clone(),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Theme artifacts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Style {
    #[serde(default)]
    pub foreground: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub bold: Option<bool>,
    #[serde(default)]
    pub italic: Option<bool>,
    #[serde(default)]
    pub underline: Option<bool>,
    #[serde(default)]
    pub overline: Option<bool>,
    #[serde(default)]
    pub strikethrough: Option<bool>,
    #[serde(default)]
    pub superscript: Option<bool>,
    #[serde(default)]
    pub subscript: Option<bool>,
    #[serde(default)]
    pub highlight: Option<String>,
    #[serde(default)]
    pub font_family: Option<String>,
    #[serde(default)]
    pub font_style: Option<String>,
    #[serde(default)]
    pub font_weight: Option<String>,
    #[serde(default)]
    pub font_width: Option<String>,
    /// Names of custom named styles (from `named_styles`) this style
    /// composes, applied before the inline properties.
    #[serde(default)]
    pub named: Option<Vec<String>>,
}

impl Style {
    pub fn merge_over(&self, base: &Style) -> Style {
        Style {
            foreground: self.foreground.clone().or_else(|| base.foreground.clone()),
            background: self.background.clone().or_else(|| base.background.clone()),
            bold: self.bold.or(base.bold),
            italic: self.italic.or(base.italic),
            underline: self.underline.or(base.underline),
            overline: self.overline.or(base.overline),
            strikethrough: self.strikethrough.or(base.strikethrough),
            superscript: self.superscript.or(base.superscript),
            subscript: self.subscript.or(base.subscript),
            highlight: self.highlight.clone().or_else(|| base.highlight.clone()),
            font_family: self.font_family.clone().or_else(|| base.font_family.clone()),
            font_style: self.font_style.clone().or_else(|| base.font_style.clone()),
            font_weight: self.font_weight.clone().or_else(|| base.font_weight.clone()),
            font_width: self.font_width.clone().or_else(|| base.font_width.clone()),
            named: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThemeSelector {
    pub role: String,
    #[serde(default)]
    pub modifiers: Vec<String>,
    pub style: Style,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThemeFallback {
    pub role: String,
    pub style: Style,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThemeBase {
    #[serde(default)]
    pub foreground: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThemeMediaHtml {
    pub class_prefix: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThemeMediaAnsi {
    pub default_mode: String,
    pub modes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThemeMedia {
    pub html: ThemeMediaHtml,
    pub ansi: ThemeMediaAnsi,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThemeArtifact {
    pub kind: String,
    pub schema_version: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub vocabulary_version: String,
    #[serde(default)]
    pub variant_of: Option<String>,
    #[serde(default)]
    pub base: Option<ThemeBase>,
    pub selectors: Vec<ThemeSelector>,
    pub fallback: ThemeFallback,
    #[serde(default)]
    pub aliases: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub named_styles: Option<std::collections::BTreeMap<String, Style>>,
    pub media: ThemeMedia,
    pub checksum: String,
}

/// Document-style appearance profile: named styles and per-role/modifier
/// overrides supplied by a consumer pipeline (e.g. a Metanorma flavor) on
/// top of a base theme artifact, without recompiling artifacts.
#[derive(Debug, Clone, Deserialize)]
pub struct AppearanceProfile {
    pub kind: String,
    pub schema_version: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub base_theme: Option<String>,
    #[serde(default)]
    pub named_styles: Option<std::collections::BTreeMap<String, Style>>,
    #[serde(default)]
    pub overrides: Vec<ThemeSelector>,
    #[serde(default)]
    pub checksum: Option<String>,
}

impl AppearanceProfile {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let kind = value
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("semalume.appearance");
        if kind != "semalume.appearance" {
            return Err(SemalumeError::ArtifactKind {
                expected: "semalume.appearance".to_string(),
                actual: kind.to_string(),
            });
        }
        if let Some(checksum) = value.get("checksum").and_then(Value::as_str) {
            canonical::validate(&value)
                .map_err(|detail| SemalumeError::InvalidCanonical { detail })?;
            let computed = canonical::checksum(&value, &["checksum"]);
            if checksum != computed {
                return Err(SemalumeError::ChecksumMismatch {
                    stored: checksum.to_string(),
                    computed,
                });
            }
        }
        Ok(serde_json::from_value(value)?)
    }
}

impl ThemeArtifact {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        verify_envelope(&value, "semalume.theme")?;
        let theme: ThemeArtifact = serde_json::from_value(value)?;
        Ok(theme)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedStyle {
    pub foreground: Option<String>,
    pub background: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub overline: bool,
    pub strikethrough: bool,
    pub superscript: bool,
    pub subscript: bool,
    pub highlight: Option<String>,
    pub font_family: Option<String>,
    pub font_style: Option<String>,
    pub font_weight: Option<String>,
    pub font_width: Option<String>,
}

impl ResolvedStyle {
    fn from_style(style: &Style) -> Self {
        Self {
            foreground: style.foreground.clone(),
            background: style.background.clone(),
            bold: style.bold.unwrap_or(false),
            italic: style.italic.unwrap_or(false),
            underline: style.underline.unwrap_or(false),
            overline: style.overline.unwrap_or(false),
            strikethrough: style.strikethrough.unwrap_or(false),
            superscript: style.superscript.unwrap_or(false),
            subscript: style.subscript.unwrap_or(false),
            highlight: style.highlight.clone(),
            font_family: style.font_family.clone(),
            font_style: style.font_style.clone(),
            font_weight: style.font_weight.clone(),
            font_width: style.font_width.clone(),
        }
    }

    fn apply(&mut self, style: &Style) {
        if style.foreground.is_some() {
            self.foreground = style.foreground.clone();
        }
        if style.background.is_some() {
            self.background = style.background.clone();
        }
        if let Some(value) = style.bold {
            self.bold = value;
        }
        if let Some(value) = style.italic {
            self.italic = value;
        }
        if let Some(value) = style.underline {
            self.underline = value;
        }
        if let Some(value) = style.overline {
            self.overline = value;
        }
        if let Some(value) = style.strikethrough {
            self.strikethrough = value;
        }
        if let Some(value) = style.superscript {
            self.superscript = value;
        }
        if let Some(value) = style.subscript {
            self.subscript = value;
        }
        if style.highlight.is_some() {
            self.highlight = style.highlight.clone();
        }
        if style.font_family.is_some() {
            self.font_family = style.font_family.clone();
        }
        if style.font_style.is_some() {
            self.font_style = style.font_style.clone();
        }
        if style.font_weight.is_some() {
            self.font_weight = style.font_weight.clone();
        }
        if style.font_width.is_some() {
            self.font_width = style.font_width.clone();
        }
    }
}

fn expand_style(
    style: &Style,
    defs: &std::collections::BTreeMap<String, Style>,
) -> Style {
    let mut out = Style::default();
    if let Some(names) = &style.named {
        for name in names {
            if let Some(definition) = defs.get(name) {
                let expanded = expand_style(definition, defs);
                out = expanded.merge_over(&out);
            }
        }
    }
    style.merge_over(&out)
}

fn best_selector_in(
    selectors: &[ThemeSelector],
    role: &str,
    modifiers: &[String],
) -> Option<Style> {
    let mut best: Option<(&ThemeSelector, usize)> = None;
    for selector in selectors {
        if selector.role != role {
            continue;
        }
        let all_present = selector
            .modifiers
            .iter()
            .all(|modifier| modifiers.iter().any(|value| value == modifier));
        if !all_present {
            continue;
        }
        let score = selector.modifiers.len();
        match best {
            Some((_, best_score)) if best_score >= score => {}
            _ => best = Some((selector, score)),
        }
    }
    best.map(|(selector, _)| selector.style.clone())
}

impl ThemeArtifact {
    /// Resolves the effective style for a semantic role and modifier set.
    /// Resolution order (SAS 5): modifier-specific selectors over the role,
    /// vocabulary parent-role cascade with merged properties, role aliases,
    /// custom named styles, and the required fallback style.
    pub fn resolve(
        &self,
        role: &str,
        modifiers: &[String],
        vocabulary: &crate::vocabulary::Vocabulary,
    ) -> ResolvedStyle {
        let empty = std::collections::BTreeMap::new();
        self.resolve_internal(role, modifiers, vocabulary, self.named_styles.as_ref().unwrap_or(&empty), None)
    }

    /// Resolves a style with a document-style appearance profile layered on
    /// top: theme resolution first, then profile 8overrides (exact role +
    /// modifier matches over parent roles). Named styles from the profile
    /// extend/override the theme's named styles.
    pub fn resolve_with_profile(
        &self,
        profile: Option<&AppearanceProfile>,
        role: &str,
        modifiers: &[String],
        vocabulary: &crate::vocabulary::Vocabulary,
    ) -> ResolvedStyle {
        let Some(profile) = profile else {
            return self.resolve(role, modifiers, vocabulary);
        };
        let mut defs = self
            .named_styles
            .clone()
            .unwrap_or_default();
        if let Some(profile_defs) = &profile.named_styles {
            for (name, style) in profile_defs {
                defs.insert(name.clone(), style.clone());
            }
        }
        self.resolve_internal(role, modifiers, vocabulary, &defs, Some(&profile.overrides))
    }

    fn resolve_internal(
        &self,
        role: &str,
        modifiers: &[String],
        vocabulary: &crate::vocabulary::Vocabulary,
        named_defs: &std::collections::BTreeMap<String, Style>,
        profile_overrides: Option<&[ThemeSelector]>,
    ) -> ResolvedStyle {
        let mut resolved = ResolvedStyle::from_style(&expand_style(&self.fallback.style, named_defs));
        let target_role = self.aliases.as_ref().and_then(|map| map.get(role)).cloned();
        let effective_role = target_role.as_deref().unwrap_or(role);
        let role_chain = if vocabulary.role(effective_role).is_some() {
            vocabulary.role_chain(effective_role)
        } else {
            dotted_chain(effective_role)
        };
        for chain_role in &role_chain {
            if let Some(style) = best_selector_in(&self.selectors, chain_role, modifiers) {
                resolved.apply(&expand_style(&style, named_defs));
            }
        }
        if let Some(overrides) = profile_overrides {
            for chain_role in &role_chain {
                if let Some(style) = best_selector_in(overrides, chain_role, modifiers) {
                    resolved.apply(&expand_style(&style, named_defs));
                }
            }
        }
        resolved
    }
}

fn dotted_chain(role: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut current = role.to_string();
    loop {
        chain.push(current.clone());
        if let Some(index) = current.rfind('.') {
            current.truncate(index);
        } else {
            break;
        }
    }
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegate_deserializes_both_kinds() {
        let delegating: Delegate = serde_json::from_value(serde_json::json!({
            "kind": "delegating",
            "root": { "language": "html", "entry": "main" },
            "language": { "language": "php", "entry": "main" },
            "needle": "other"
        }))
        .unwrap();
        assert_eq!(
            delegating,
            Delegate::Delegating {
                root: LanguageRef {
                    language: "html".into(),
                    entry: "main".into(),
                },
                language: LanguageRef {
                    language: "php".into(),
                    entry: "main".into(),
                },
                needle: "other".into(),
            }
        );

        let literate: Delegate = serde_json::from_value(serde_json::json!({
            "kind": "literate",
            "base": { "language": "haskell", "entry": "main" },
            "tex": { "language": "tex", "entry": "main" },
            "style": "bird"
        }))
        .unwrap();
        assert!(matches!(literate, Delegate::Literate { style, .. } if style == "bird"));
    }
}
