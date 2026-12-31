//! Shared compiled-plan tokenizer backend.
//!
//! Plans are canonical data-only artifacts produced by `semalume-codegen` and
//! executed by one shared runtime. Top-language plans are embedded; verified
//! plans from cache/bundle data can be loaded through [`CompiledPlan`].

mod runtime;

pub mod fast_json;
pub mod fast_markdown;

pub use runtime::CompiledPlan;

#[cfg(feature = "compiled")]
use std::sync::OnceLock;

use crate::tokenize::TokenStream;

pub const LANGUAGES: &[&str] = &[
    "json",
    "markdown",
    "adoc",
    "ruby",
    "python",
    "html",
    "css",
    "javascript",
];

#[cfg(feature = "compiled")]
macro_rules! plan_slot {
    ($name:ident) => {
        static $name: OnceLock<Result<CompiledPlan, String>> = OnceLock::new();
    };
}

#[cfg(feature = "compiled")]
plan_slot!(JSON_PLAN);
#[cfg(feature = "compiled")]
plan_slot!(MARKDOWN_PLAN);
#[cfg(feature = "compiled")]
plan_slot!(ADOC_PLAN);
#[cfg(feature = "compiled")]
plan_slot!(RUBY_PLAN);
#[cfg(feature = "compiled")]
plan_slot!(PYTHON_PLAN);
#[cfg(feature = "compiled")]
plan_slot!(HTML_PLAN);
#[cfg(feature = "compiled")]
plan_slot!(CSS_PLAN);
#[cfg(feature = "compiled")]
plan_slot!(JAVASCRIPT_PLAN);

#[cfg(feature = "compiled")]
fn cached_plan(
    slot: &'static OnceLock<Result<CompiledPlan, String>>,
    json: &str,
) -> Option<&'static CompiledPlan> {
    slot.get_or_init(|| CompiledPlan::from_json(json))
        .as_ref()
        .ok()
}

#[cfg(feature = "compiled")]
fn embedded_plan_for(language_id: &str) -> Option<&'static CompiledPlan> {
    match language_id {
        "json" => cached_plan(&JSON_PLAN, include_str!("plans/json.json")),
        "markdown" => cached_plan(&MARKDOWN_PLAN, include_str!("plans/markdown.json")),
        "adoc" => cached_plan(&ADOC_PLAN, include_str!("plans/adoc.json")),
        "ruby" => cached_plan(&RUBY_PLAN, include_str!("plans/ruby.json")),
        "python" => cached_plan(&PYTHON_PLAN, include_str!("plans/python.json")),
        "html" => cached_plan(&HTML_PLAN, include_str!("plans/html.json")),
        "css" => cached_plan(&CSS_PLAN, include_str!("plans/css.json")),
        "javascript" => cached_plan(&JAVASCRIPT_PLAN, include_str!("plans/javascript.json")),
        _ => None,
    }
}

#[cfg(not(feature = "compiled"))]
fn embedded_plan_for(_language_id: &str) -> Option<&'static CompiledPlan> {
    None
}

/// Validates a canonical compiled plan JSON document.
pub fn validate_plan_text(text: &str) -> Result<(), String> {
    CompiledPlan::from_json(text).map(|_| ())
}

/// Loads and validates a compiled plan from a local file.
pub fn load_plan_file(path: &std::path::Path) -> Result<CompiledPlan, String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    CompiledPlan::from_json(&text)
}

/// Tokenizes with a specific plan and preserves the failure detail.
pub fn tokenize_plan_checked(
    plan: &CompiledPlan,
    language_id: &str,
    entry: Option<&str>,
    input: &str,
) -> Result<TokenStream, String> {
    plan.tokenize(language_id, entry, input)
        .map_err(|error| error.to_string())
}

/// Tokenizes with a specific plan. Returns `None` when the plan does not cover
/// the language/entry or reports an explicit `Unsupported` condition.
pub fn tokenize_plan(
    plan: &CompiledPlan,
    language_id: &str,
    entry: Option<&str>,
    input: &str,
) -> Option<TokenStream> {
    tokenize_plan_checked(plan, language_id, entry, input).ok()
}

/// Returns the embedded compiled plan covering `language_id`, when present.
pub fn embedded_plan(language_id: &str) -> Option<&'static CompiledPlan> {
    embedded_plan_for(language_id)
}

#[cfg(feature = "compiled")]
fn plan_json_checksum(plan_json: &str) -> Option<String> {
    let marker = "\"checksum\":\"";
    let start = plan_json.rfind(marker)? + marker.len();
    let end = plan_json[start..].find('"')? + start;
    Some(plan_json[start..end].to_string())
}

#[cfg(feature = "compiled")]
fn has_canonical_plan_checksum(
    plan: &CompiledPlan,
    plan_json: &str,
    cell: &'static OnceLock<Option<String>>,
) -> bool {
    let expected = cell.get_or_init(|| plan_json_checksum(plan_json));
    expected.as_deref() == Some(plan.checksum.as_str())
}

/// True when `plan` is the canonical embedded JSON plan. The specialized JSON
/// lexer is only valid for that exact grammar/classification pairing.
#[cfg(feature = "compiled")]
pub(crate) fn is_canonical_json_plan(plan: &CompiledPlan) -> bool {
    static CHECKSUM: OnceLock<Option<String>> = OnceLock::new();
    has_canonical_plan_checksum(plan, include_str!("plans/json.json"), &CHECKSUM)
}

/// True when `plan` is the canonical embedded Markdown plan. The specialized
/// Markdown lexer is only valid for that exact grammar/classification pairing.
#[cfg(feature = "compiled")]
pub(crate) fn is_canonical_markdown_plan(plan: &CompiledPlan) -> bool {
    static CHECKSUM: OnceLock<Option<String>> = OnceLock::new();
    has_canonical_plan_checksum(plan, include_str!("plans/markdown.json"), &CHECKSUM)
}

/// Runs the compiled fast path when an embedded top-language plan covers the
/// request. Returns `None` for unsupported/uncovered requests so the caller can
/// fall back to the interpreter.
pub fn try_tokenize(language_id: &str, entry: Option<&str>, input: &str) -> Option<TokenStream> {
    let plan = embedded_plan_for(language_id)?;
    tokenize_plan(plan, language_id, entry, input)
}
