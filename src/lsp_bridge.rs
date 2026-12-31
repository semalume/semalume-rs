//! Deterministic SMLS-role/modifier -> LSP semantic-token legend bridge.
//!
//! LSP clients receive a fixed `tokenTypes`/`tokenModifiers` legend advertised
//! by the server (`semtokens::TOKEN_TYPES` / `TOKEN_MODIFIERS`). SML/6 exposes
//! a much larger role vocabulary (~90 roles), so this module publishes:
//!
//! - [`LSP_STANDARD_TOKEN_TYPES`]: the LSP 3.18/3.19 standard token-type set.
//! - [`LegendMapping`]: the lossless role input plus the deterministic legend
//!   name/index and modifier mask the encoder emits.
//! - [`map_role`]: heuristic mapping over the shared token model (identical to
//!   `semtokens::token_type_index` / `modifier_mask` used by full/range/delta
//!   encoding).
//! - [`map_role_with_vocabulary`]: vocabulary-aware mapping that falls back to
//!   a vocabulary role's declared `lsp_type` (ancestor chain) when the
//!   heuristic has no category, reporting `fallback` / `lsp_type` metadata for
//!   optional client diagnostics.
//! - [`legend_metadata`]: deterministic machine-readable table for clients that
//!   want SMLS-role metadata alongside LSP semantic tokens.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::semtokens::{self, TOKEN_MODIFIERS, TOKEN_TYPES};
use crate::vocabulary::Vocabulary;

/// Standard LSP token types (LSP 3.18/3.19 specification).
pub const LSP_STANDARD_TOKEN_TYPES: &[&str] = &[
    "namespace",
    "type",
    "class",
    "enum",
    "interface",
    "struct",
    "typeParameter",
    "parameter",
    "variable",
    "property",
    "enumMember",
    "event",
    "function",
    "method",
    "macro",
    "keyword",
    "modifier",
    "comment",
    "string",
    "number",
    "regexp",
    "operator",
    "decorator",
];

/// Standard LSP token modifiers (LSP 3.18/3.19 specification).
pub const LSP_STANDARD_TOKEN_MODIFIERS: &[&str] = &[
    "declaration",
    "definition",
    "readonly",
    "static",
    "deprecated",
    "abstract",
    "async",
    "modification",
    "documentation",
    "defaultLibrary",
];

/// Deterministic legend mapping for one SMLS role/modifier set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegendMapping {
    /// Original SMLS role string.
    pub role: String,
    /// Emitted LSP legend token type (one of `semtokens::TOKEN_TYPES`).
    pub token_type: String,
    /// Index of `token_type` in the advertised legend.
    pub token_type_index: u32,
    /// Emitted token modifiers in SMLS order.
    pub modifiers: Vec<String>,
    /// Bitmask over `semtokens::TOKEN_MODIFIERS`.
    pub modifier_mask: u32,
    /// True when neither the role heuristic nor the vocabulary supplies a
    /// category and the bridge falls back to `text`.
    pub fallback: bool,
    /// Standard LSP token type declared by the vocabulary role chain, when
    /// available (optional client metadata).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lsp_type: Option<String>,
}

impl LegendMapping {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

fn known_role(role: &str) -> bool {
    let lower = role.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "text" | "whitespace" | "other" | "invalid" | "unparsed"
    ) || lower.contains("function")
        || lower.contains("method")
        || lower.contains("class")
        || lower.contains("struct")
        || lower.contains("namespace")
        || lower.contains("type")
        || lower.contains("variable")
        || lower.contains("parameter")
        || lower.contains("label")
        || lower.contains("property")
        || lower.contains("attribute")
        || lower.starts_with("entity")
        || lower.starts_with("keyword")
        || lower.starts_with("comment")
        || lower.starts_with("string")
        || lower == "regexp"
        || lower.starts_with("number")
        || lower == "literal"
        || lower == "operator"
        || lower.starts_with("punctuation")
}

fn standard_to_legend(token_type: &str) -> Option<&'static str> {
    match token_type {
        "namespace" => Some("namespace"),
        "type" | "interface" | "enum" | "struct" | "typeParameter" => Some("type"),
        "class" => Some("class"),
        "variable" | "parameter" | "event" | "modifier" | "enumMember" => Some("variable"),
        "property" => Some("property"),
        "function" | "method" | "macro" | "decorator" => Some("function"),
        "keyword" => Some("keyword"),
        "comment" => Some("comment"),
        "string" | "regexp" => Some("string"),
        "number" => Some("number"),
        "operator" => Some("operator"),
        "punctuation" => Some("punctuation"),
        _ => None,
    }
}

fn legend_index(token_type: &str) -> u32 {
    TOKEN_TYPES
        .iter()
        .position(|name| *name == token_type)
        .unwrap_or(0) as u32
}

/// Maps one SMLS role and modifier list to the advertised LSP legend using the
/// same deterministic heuristic as the semantic-token encoder.
pub fn map_role(role: &str, modifiers: &[String]) -> LegendMapping {
    let token_type = semtokens::token_type_name(role).to_string();
    let fallback = token_type == "text" && !known_role(role);
    LegendMapping {
        role: role.to_string(),
        token_type_index: semtokens::token_type_index(role),
        token_type,
        modifiers: modifiers.to_vec(),
        modifier_mask: semtokens::modifier_mask(modifiers),
        fallback,
        lsp_type: None,
    }
}

/// Vocabulary-aware mapping: keeps heuristic parity for known roles and uses
/// the role's declared `lsp_type` (walking ancestors) when the heuristic
/// falls back to `text`. The leaf role's declared `lsp_type` is reported as
/// optional client metadata whether or not the fallback is used.
pub fn map_role_with_vocabulary(
    vocabulary: &Vocabulary,
    role: &str,
    modifiers: &[String],
) -> LegendMapping {
    let mut mapping = map_role(role, modifiers);
    let chain = vocabulary.role_chain(role);
    let declared = chain
        .iter()
        .rev()
        .find_map(|name| vocabulary.role(name).and_then(|info| info.lsp_type.clone()));
    mapping.lsp_type = declared.clone();
    if mapping.fallback {
        if let Some(lsp_type) = declared {
            if let Some(legend_type) = standard_to_legend(&lsp_type) {
                mapping.token_type = legend_type.to_string();
                mapping.token_type_index = legend_index(legend_type);
                mapping.fallback = false;
            }
        }
    }
    mapping
}

/// Deterministic metadata table over every vocabulary role (plus modifier
/// names) for optional client-side inspection of the SMLS -> LSP mapping.
pub fn legend_metadata(vocabulary: &Vocabulary) -> Value {
    let roles: Vec<Value> = vocabulary
        .role_names()
        .into_iter()
        .map(|role| map_role_with_vocabulary(vocabulary, &role, &[]).to_value())
        .collect();
    json!({
        "kind": "semalume.lsp-legend-bridge",
        "schema_version": "1.0.0",
        "legend": {
            "tokenTypes": TOKEN_TYPES,
            "tokenModifiers": TOKEN_MODIFIERS,
        },
        "standard": {
            "tokenTypes": LSP_STANDARD_TOKEN_TYPES,
            "tokenModifiers": LSP_STANDARD_TOKEN_MODIFIERS,
        },
        "roles": roles,
    })
}

/// Returns all modifiers not representable in the advertised legend (empty
/// for the shipped vocabulary; retained for custom vocabularies).
pub fn unmapped_modifiers(modifiers: &[String]) -> Vec<String> {
    modifiers
        .iter()
        .filter(|modifier| !TOKEN_MODIFIERS.contains(&modifier.as_str()))
        .cloned()
        .collect()
}
