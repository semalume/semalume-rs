//! Declarative semantic-overlay artifacts (kind `semalume.semantic-overlay`,
//! schema version `1.0.0`).
//!
//! An overlay artifact pairs a [`SemanticOverlay`] (scope delimiters, role
//! prefixes, role-to-symbol-kind overrides, and lossless-CST selector rules)
//! with the grammar and semantics artifacts it was authored for. Loading an
//! overlay into a [`crate::Lexicon`] verifies the pairing checksums so an
//! overlay can never be applied to a different grammar revision.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::artifact::{verify_envelope, CompilerInfo, SourceRef};
use crate::canonical;
use crate::error::{Result, SemalumeError};
use crate::semantic_index::SemanticOverlay;

pub const SEMANTIC_OVERLAY_KIND: &str = "semalume.semantic-overlay";
pub const SEMANTIC_OVERLAY_SCHEMA_VERSION: &str = "1.0.0";

/// Symbol kinds accepted both in `overlay.symbol_kinds` values and in
/// selector-rule `symbol_kind` overrides.
pub const OVERLAY_SYMBOL_KINDS: &[&str] = &[
    "function",
    "method",
    "class",
    "struct",
    "enum",
    "trait",
    "interface",
    "namespace",
    "module",
    "constant",
    "type",
    "tag",
    "label",
    "property",
    "field",
    "macro",
    "decorator",
    "exception",
    "declaration",
    "variable",
];

/// Classifications accepted by a selector rule.
pub const OVERLAY_CLASSIFICATIONS: &[&str] = &["definition", "reference", "import", "export"];

/// Versioned, checksummed semantic-overlay artifact paired with a grammar
/// and semantics package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticOverlayArtifact {
    pub kind: String,
    pub schema_version: String,
    pub language: String,
    /// Canonical checksum of the paired grammar artifact (`grammar.checksum`).
    pub grammar_checksum: String,
    /// Canonical checksum of the paired semantics artifact
    /// (`classification.checksum`).
    pub semantics_checksum: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiler: Option<CompilerInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceRef>,
    pub overlay: SemanticOverlay,
    #[serde(default)]
    pub checksum: String,
}

impl SemanticOverlayArtifact {
    /// Builds an unsealed artifact over `overlay` paired with the given
    /// grammar and semantics checksums. Call [`Self::seal`] before writing.
    pub fn new(
        language: impl Into<String>,
        grammar_checksum: impl Into<String>,
        semantics_checksum: impl Into<String>,
        overlay: SemanticOverlay,
    ) -> Self {
        Self {
            kind: SEMANTIC_OVERLAY_KIND.to_string(),
            schema_version: SEMANTIC_OVERLAY_SCHEMA_VERSION.to_string(),
            language: language.into(),
            grammar_checksum: grammar_checksum.into(),
            semantics_checksum: semantics_checksum.into(),
            language_version: None,
            title: None,
            description: None,
            compiler: None,
            source: None,
            overlay,
            checksum: String::new(),
        }
    }

    /// Computes and stores the canonical checksum over the artifact envelope
    /// (excluding the `checksum` field).
    pub fn seal(mut self) -> Result<Self> {
        let value = serde_json::to_value(&self)?;
        canonical::validate(&value).map_err(|detail| SemalumeError::InvalidCanonical { detail })?;
        self.checksum = canonical::checksum(&value, &["checksum"]);
        Ok(self)
    }

    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        verify_envelope(&value, SEMANTIC_OVERLAY_KIND)?;
        let artifact: SemanticOverlayArtifact = serde_json::from_value(value)?;
        artifact.validate()?;
        Ok(artifact)
    }

    /// Serializes the sealed artifact with canonical key ordering.
    pub fn to_canonical_json(&self) -> Result<String> {
        let value = serde_json::to_value(self)?;
        canonical::validate(&value).map_err(|detail| SemalumeError::InvalidCanonical { detail })?;
        Ok(canonical::canonical_json(&value))
    }

    /// Validates the artifact envelope fields and the overlay rules.
    pub fn validate(&self) -> Result<()> {
        let fail = |detail: String| invalid_overlay(detail);
        if self.language.trim().is_empty() {
            return Err(fail("overlay artifact has empty language".to_string()));
        }
        if self.grammar_checksum.trim().is_empty() {
            return Err(fail("overlay artifact has empty grammar_checksum".to_string()));
        }
        if self.semantics_checksum.trim().is_empty() {
            return Err(fail("overlay artifact has empty semantics_checksum".to_string()));
        }
        self.overlay.validate().map_err(fail)
    }

    /// Returns an error when the artifact was authored for a different
    /// language, grammar checksum, or semantics checksum.
    pub fn verify_pairing(
        &self,
        language: &str,
        grammar_checksum: &str,
        semantics_checksum: &str,
    ) -> Result<()> {
        if self.language != language {
            return Err(invalid_overlay(format!(
                "semantic-overlay language {} does not match loaded language {}",
                self.language, language
            )));
        }
        if self.grammar_checksum != grammar_checksum {
            return Err(invalid_overlay(format!(
                "semantic-overlay expects grammar checksum {}, loaded {}",
                self.grammar_checksum, grammar_checksum
            )));
        }
        if self.semantics_checksum != semantics_checksum {
            return Err(invalid_overlay(format!(
                "semantic-overlay expects semantics checksum {}, loaded {}",
                self.semantics_checksum, semantics_checksum
            )));
        }
        Ok(())
    }
}

fn invalid_overlay(detail: String) -> SemalumeError {
    SemalumeError::InvalidManifest {
        kind: SEMANTIC_OVERLAY_KIND.to_string(),
        detail,
    }
}

/// Validates a [`SemanticOverlay`] rule-by-rule; shared by direct
/// `SemanticOverlay::from_json` use and sealed artifact loading.
pub(crate) fn validate_overlay(overlay: &SemanticOverlay) -> std::result::Result<(), String> {
    if overlay.scopes.is_empty()
        && overlay.definition_roles.is_empty()
        && overlay.reference_roles.is_empty()
        && overlay.import_roles.is_empty()
        && overlay.export_roles.is_empty()
        && overlay.symbol_kinds.is_empty()
        && overlay.selectors.is_empty()
    {
        return Err("overlay declares no scopes, role rules, symbol kinds, or selectors".to_string());
    }
    for pair in &overlay.scopes {
        if pair.open.is_empty() || pair.close.is_empty() {
            return Err("scope pair needs non-empty open and close delimiters".to_string());
        }
    }
    let role_lists: &[(&str, &[String])] = &[
        ("definition_roles", &overlay.definition_roles),
        ("reference_roles", &overlay.reference_roles),
        ("import_roles", &overlay.import_roles),
        ("export_roles", &overlay.export_roles),
    ];
    for (name, roles) in role_lists {
        for role in *roles {
            if role.trim().is_empty() {
                return Err(format!("{name} contains an empty role prefix"));
            }
        }
    }
    for (prefix, kind) in &overlay.symbol_kinds {
        if prefix.trim().is_empty() {
            return Err("symbol_kinds contains an empty role prefix".to_string());
        }
        if !OVERLAY_SYMBOL_KINDS.contains(&kind.as_str()) {
            return Err(format!(
                "symbol_kinds.{prefix}: unknown symbol kind {kind}"
            ));
        }
    }
    for rule in &overlay.selectors {
        if !rule.constrained() {
            return Err("selector rule needs capture/path/role/kind".to_string());
        }
        if rule.classification.is_none() && rule.symbol_kind.is_none() {
            return Err("selector rule needs classification or symbol_kind".to_string());
        }
        if let Some(classification) = rule.classification.as_deref() {
            if !OVERLAY_CLASSIFICATIONS.contains(&classification) {
                return Err(format!("unknown selector classification {classification}"));
            }
        }
        if let Some(kind) = rule.symbol_kind.as_deref() {
            if !OVERLAY_SYMBOL_KINDS.contains(&kind) {
                return Err(format!("unknown selector symbol_kind {kind}"));
            }
        }
    }
    Ok(())
}
