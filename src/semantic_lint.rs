//! Declarative semantic-lint profiles: artifact model (kind
//! `semalume.semantic-lint`, schema version `1.0.0`) and data-driven
//! evaluator over the lossless CST.
//!
//! Rules are language-scoped data: each rule selects CST leaves with
//! capture/path selectors and applies one generic analysis kind
//! (`duplicate-declaration`, `unresolved-reference`, `cycle`,
//! `label-pattern`, `duplicate-label`, `extended-type`,
//! `relation-reference`). Protocol adapters (LSP, SMP, CLI) only serialize
//! the resulting diagnostics; they contain no per-language rules.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::artifact::{verify_envelope, CompilerInfo, SourceRef};
use crate::cst::{Cst, CstNode};
use crate::error::{Result, SemalumeError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Normalize {
    #[default]
    Exact,
    Lowercase,
    Uppercase,
    /// Trims whitespace and strips matching surrounding quotes (`"A"` and
    /// `A` compare equal) — for grammars with quoted and unquoted spellings
    /// of the same identifier.
    Unquoted,
}

impl Normalize {
    fn apply(self, value: &str) -> String {
        match self {
            Normalize::Exact => value.to_string(),
            Normalize::Lowercase => value.to_lowercase(),
            Normalize::Uppercase => value.to_uppercase(),
            Normalize::Unquoted => crate::semantic_index::normalize_name(value),
        }
    }
}

fn de_string_or_vec<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    let value = OneOrMany::deserialize(deserializer)?;
    Ok(match value {
        OneOrMany::One(text) => vec![text],
        OneOrMany::Many(items) => items,
    })
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Selector {
    #[serde(default, deserialize_with = "de_string_or_vec")]
    pub capture: Vec<String>,
    #[serde(default, deserialize_with = "de_string_or_vec")]
    pub path: Vec<String>,
    #[serde(default, deserialize_with = "de_string_or_vec")]
    pub role: Vec<String>,
    #[serde(default, deserialize_with = "de_string_or_vec")]
    pub kind: Vec<String>,
    #[serde(default)]
    pub exclude_paths: Vec<String>,
}

impl Selector {
    fn constrained(&self) -> bool {
        !(self.capture.is_empty()
            && self.path.is_empty()
            && self.role.is_empty()
            && self.kind.is_empty())
    }

    fn matches(&self, node: &CstNode) -> bool {
        let path = node.path.as_deref().unwrap_or("");
        if !self.capture.is_empty() && !self.capture.iter().any(|value| value.as_str() == node.kind.as_ref()) {
            return false;
        }
        if !self.kind.is_empty() && !self.kind.iter().any(|value| value.as_str() == node.kind.as_ref()) {
            return false;
        }
        if !self.role.is_empty()
            && !self
                .role
                .iter()
                .any(|value| node.role.as_deref() == Some(value.as_str()))
        {
            return false;
        }
        if !self.path.is_empty() && !self.path.iter().any(|pattern| path_matches(pattern, path)) {
            return false;
        }
        if self
            .exclude_paths
            .iter()
            .any(|pattern| path_matches(pattern, path))
        {
            return false;
        }
        true
    }
}

/// Dot-separated CST path pattern matching. `*` matches one segment,
/// `**` matches any number of segments (including zero).
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('.').collect();
    let segments: Vec<&str> = if path.is_empty() {
        Vec::new()
    } else {
        path.split('.').collect()
    };
    let mut memo: HashMap<(usize, usize), bool> = HashMap::new();
    fn go(
        pattern: &[&str],
        segments: &[&str],
        pi: usize,
        si: usize,
        memo: &mut HashMap<(usize, usize), bool>,
    ) -> bool {
        if let Some(value) = memo.get(&(pi, si)) {
            return *value;
        }
        let result = if pi == pattern.len() {
            si == segments.len()
        } else if pattern[pi] == "**" {
            go(pattern, segments, pi + 1, si, memo)
                || (si < segments.len() && go(pattern, segments, pi, si + 1, memo))
        } else if si == segments.len() {
            false
        } else if pattern[pi] == "*" || pattern[pi] == segments[si] {
            go(pattern, segments, pi + 1, si + 1, memo)
        } else {
            false
        };
        memo.insert((pi, si), result);
        result
    }
    go(&pattern, &segments, 0, 0, &mut memo)
}

#[derive(Debug, Clone, Deserialize)]
pub struct LintRule {
    pub code: String,
    pub severity: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub declarations: Vec<Selector>,
    #[serde(default)]
    pub references: Vec<Selector>,
    #[serde(default)]
    pub nodes: Vec<Selector>,
    #[serde(default)]
    pub edges: Vec<Selector>,
    #[serde(default)]
    pub labels: Vec<Selector>,
    #[serde(default)]
    pub selectors: Vec<Selector>,
    #[serde(default)]
    pub scope: Vec<Selector>,
    #[serde(default)]
    pub normalize: Normalize,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub relation: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CatalogueEntry {
    pub code: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub expressir_id: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SemanticLintArtifact {
    pub kind: String,
    pub schema_version: String,
    pub language: String,
    #[serde(default)]
    pub language_version: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub compiler: Option<CompilerInfo>,
    #[serde(default)]
    pub source: Option<SourceRef>,
    pub rules: Vec<LintRule>,
    #[serde(default)]
    pub catalogue: Vec<CatalogueEntry>,
    pub checksum: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LintDiagnostic {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub rule: String,
    pub start: usize,
    pub end: usize,
}

const SEVERITIES: [&str; 3] = ["error", "warning", "info"];
const KINDS: [&str; 7] = [
    "duplicate-declaration",
    "unresolved-reference",
    "cycle",
    "label-pattern",
    "duplicate-label",
    "extended-type",
    "relation-reference",
];

impl SemanticLintArtifact {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        verify_envelope(&value, "semalume.semantic-lint")?;
        let artifact: SemanticLintArtifact = serde_json::from_value(value)?;
        artifact.validate()?;
        Ok(artifact)
    }

    fn validate(&self) -> Result<()> {
        let fail = |detail: String| SemalumeError::InvalidLint { detail };
        if self.rules.is_empty() {
            return Err(fail("artifact declares no rules".to_string()));
        }
        let mut codes: HashSet<&str> = HashSet::new();
        for rule in &self.rules {
            if rule.code.is_empty() {
                return Err(fail("rule with empty code".to_string()));
            }
            if !codes.insert(rule.code.as_str()) {
                return Err(fail(format!("duplicate rule code {}", rule.code)));
            }
            if !SEVERITIES.contains(&rule.severity.as_str()) {
                return Err(fail(format!(
                    "rule {}: unknown severity {}",
                    rule.code, rule.severity
                )));
            }
            if !KINDS.contains(&rule.kind.as_str()) {
                return Err(fail(format!(
                    "rule {}: unknown kind {}",
                    rule.code, rule.kind
                )));
            }
            let collections: &[(&str, &[Selector])] = &[
                ("declarations", &rule.declarations),
                ("references", &rule.references),
                ("nodes", &rule.nodes),
                ("edges", &rule.edges),
                ("labels", &rule.labels),
                ("selectors", &rule.selectors),
                ("scope", &rule.scope),
            ];
            for (name, selectors) in collections {
                for selector in *selectors {
                    if !selector.constrained() {
                        return Err(fail(format!(
                            "rule {}: {} selector needs capture/path/role/kind",
                            rule.code, name
                        )));
                    }
                }
            }
            let required: &[&str] = match rule.kind.as_str() {
                "duplicate-declaration" => &["declarations"],
                "unresolved-reference" => &["declarations", "references"],
                "cycle" => &["nodes", "edges"],
                "label-pattern" => &["selectors"],
                "duplicate-label" => &["labels"],
                "extended-type" => &["declarations", "selectors"],
                "relation-reference" => &["declarations", "selectors"],
                _ => &[],
            };
            for name in required {
                let selectors = match *name {
                    "declarations" => &rule.declarations,
                    "references" => &rule.references,
                    "nodes" => &rule.nodes,
                    "edges" => &rule.edges,
                    "labels" => &rule.labels,
                    "selectors" => &rule.selectors,
                    _ => &rule.scope,
                };
                if selectors.is_empty() {
                    return Err(fail(format!(
                        "rule {}: {} requires {}",
                        rule.code, rule.kind, name
                    )));
                }
            }
            if rule.kind == "label-pattern" {
                let pattern = rule.pattern.as_deref().unwrap_or("");
                if pattern.is_empty() {
                    return Err(fail(format!("rule {}: label-pattern requires pattern", rule.code)));
                }
                if let Err(error) = Regex::new(pattern) {
                    return Err(fail(format!(
                        "rule {}: invalid pattern {}: {error}",
                        rule.code, pattern
                    )));
                }
            }
        }
        Ok(())
    }

    /// Evaluates every rule against a document CST and returns structured
    /// diagnostics ordered by source position.
    pub fn evaluate(&self, cst: &Cst, input: &str) -> Vec<LintDiagnostic> {
        let context = Evaluator::new(cst, input);
        let mut out = Vec::new();
        for rule in &self.rules {
            out.extend(context.evaluate_rule(rule));
        }
        out.sort_by(|a, b| {
            (a.start, a.end, a.code.as_str(), a.message.as_str(), a.rule.as_str()).cmp(&(
                b.start,
                b.end,
                b.code.as_str(),
                b.message.as_str(),
                b.rule.as_str(),
            ))
        });
        out.dedup_by(|a, b| {
            a.code == b.code && a.start == b.start && a.end == b.end && a.message == b.message
        });
        out
    }
}

#[derive(Debug, Clone)]
struct Matched {
    index: usize,
    start: usize,
    end: usize,
    text: String,
}

#[derive(Debug, Clone)]
struct ScopeHit {
    text: String,
    /// Ancestor CST node that owns the scope name leaf; used as the grouping
    /// key so equally-named declarations in different scopes never collide.
    anchor: usize,
}

struct Evaluator<'a> {
    cst: &'a Cst,
    input: &'a str,
    parent: Vec<Option<usize>>,
    leaves: Vec<usize>,
}

impl<'a> Evaluator<'a> {
    fn new(cst: &'a Cst, input: &'a str) -> Self {
        let mut parent = vec![None; cst.nodes.len()];
        for (index, node) in cst.nodes.iter().enumerate() {
            for &child in &node.children {
                if child < parent.len() {
                    parent[child] = Some(index);
                }
            }
        }
        let mut leaves: Vec<usize> = cst
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                node.children.is_empty()
                    && !node.trivia
                    && !node.recovery
                    && !matches!(node.kind.as_ref(), "trivia" | "recovery" | "unparsed")
                    && !matches!(
                        node.role.as_deref(),
                        Some("whitespace") | Some("unparsed") | Some("invalid")
                    )
            })
            .map(|(index, _)| index)
            .collect();
        leaves.sort_by_key(|index| (cst.nodes[*index].start, cst.nodes[*index].end, *index));
        Self {
            cst,
            input,
            parent,
            leaves,
        }
    }

    fn matched_leaf(&self, index: usize) -> Option<Matched> {
        let node = self.cst.nodes.get(index)?;
        let raw = self.input.get(node.start..node.end)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let leading = raw.len() - raw.trim_start().len();
        let start = node.start + leading;
        Some(Matched {
            index,
            start,
            end: start + trimmed.len(),
            text: trimmed.to_string(),
        })
    }

    fn select_union(&self, selectors: &[Selector]) -> Vec<Matched> {
        let mut out = Vec::new();
        if selectors.is_empty() {
            return out;
        }
        let mut seen = HashSet::new();
        for &index in &self.leaves {
            let node = &self.cst.nodes[index];
            if selectors.iter().any(|selector| selector.matches(node)) && seen.insert(index) {
                if let Some(matched) = self.matched_leaf(index) {
                    out.push(matched);
                }
            }
        }
        out.sort_by_key(|matched| (matched.start, matched.end, matched.index));
        out
    }

    fn first_descendant_match(
        &self,
        root: usize,
        selectors: &[Selector],
        exclude: usize,
    ) -> Option<Matched> {
        fn walk(
            evaluator: &Evaluator<'_>,
            index: usize,
            selectors: &[Selector],
            exclude: usize,
        ) -> Option<Matched> {
            let node = evaluator.cst.nodes.get(index)?;
            if node.children.is_empty() {
                if index == exclude
                    || node.trivia
                    || node.recovery
                    || matches!(node.kind.as_ref(), "trivia" | "recovery" | "unparsed")
                    || matches!(
                        node.role.as_deref(),
                        Some("whitespace") | Some("unparsed") | Some("invalid")
                    )
                {
                    return None;
                }
                if selectors.iter().any(|selector| selector.matches(node)) {
                    return evaluator.matched_leaf(index);
                }
                return None;
            }
            for &child in &node.children {
                if let Some(found) = walk(evaluator, child, selectors, exclude) {
                    return Some(found);
                }
            }
            None
        }
        if selectors.is_empty() {
            return None;
        }
        // Only consider scope selectors inside the ancestor's subtree; the
        // nearest ancestor owning a matching name leaf wins.
        let node = self.cst.nodes.get(root)?;
        if node.children.is_empty() {
            return None;
        }
        for &child in &node.children {
            if let Some(found) = walk(self, child, selectors, exclude) {
                return Some(found);
            }
        }
        None
    }

    fn scope_for(&self, leaf_index: usize, scope_selectors: &[Selector]) -> Option<ScopeHit> {
        if scope_selectors.is_empty() {
            return None;
        }
        let mut current = self.parent.get(leaf_index).copied().flatten();
        while let Some(index) = current {
            if let Some(found) = self.first_descendant_match(index, scope_selectors, leaf_index) {
                return Some(ScopeHit {
                    text: found.text,
                    anchor: index,
                });
            }
            current = self.parent.get(index).copied().flatten();
        }
        None
    }

    fn render_message(
        &self,
        rule: &LintRule,
        name: &str,
        scope: Option<&str>,
        cycle: Option<&str>,
    ) -> String {
        let template = rule
            .message
            .as_deref()
            .or(rule.title.as_deref())
            .unwrap_or(&rule.code);
        let mut message = template
            .replace("{name}", name)
            .replace("{scope}", scope.unwrap_or(""));
        if let Some(pattern) = &rule.pattern {
            message = message.replace("{expected}", pattern);
        }
        if let Some(relation) = &rule.relation {
            message = message.replace("{relation}", relation);
        }
        if let Some(cycle) = cycle {
            message = message.replace("{cycle}", cycle);
        }
        message
    }

    fn diagnostic(&self, rule: &LintRule, matched: &Matched, message: String) -> LintDiagnostic {
        LintDiagnostic {
            code: rule.code.clone(),
            severity: rule.severity.clone(),
            message,
            rule: rule.code.clone(),
            start: matched.start,
            end: matched.end,
        }
    }

    fn evaluate_rule(&self, rule: &LintRule) -> Vec<LintDiagnostic> {
        match rule.kind.as_str() {
            "duplicate-declaration" => self.evaluate_duplicates(rule, &rule.declarations),
            "duplicate-label" => self.evaluate_duplicates(rule, &rule.labels),
            "unresolved-reference" => self.evaluate_unresolved(rule, &rule.references),
            "extended-type" => self.evaluate_unresolved(rule, &rule.selectors),
            "relation-reference" => self.evaluate_unresolved(rule, &rule.selectors),
            "cycle" => self.evaluate_cycle(rule),
            "label-pattern" => self.evaluate_label_pattern(rule),
            _ => Vec::new(),
        }
    }

    fn evaluate_duplicates(&self, rule: &LintRule, selectors: &[Selector]) -> Vec<LintDiagnostic> {
        let matched = self.select_union(selectors);
        let mut groups: BTreeMap<(Option<usize>, String), Vec<(Matched, Option<String>)>> =
            BTreeMap::new();
        for item in matched {
            let hit = self.scope_for(item.index, &rule.scope);
            let scope = hit.as_ref().map(|value| value.text.clone());
            let anchor = hit.as_ref().map(|value| value.anchor);
            let name_key = rule.normalize.apply(&item.text);
            groups
                .entry((anchor, name_key))
                .or_default()
                .push((item, scope));
        }
        let mut out = Vec::new();
        for entries in groups.values_mut() {
            if entries.len() < 2 {
                continue;
            }
            entries.sort_by_key(|(item, _)| (item.start, item.end));
            for (item, scope) in entries.iter().skip(1) {
                let message = self.render_message(
                    rule,
                    &item.text,
                    scope.as_deref(),
                    None,
                );
                out.push(self.diagnostic(rule, item, message));
            }
        }
        out
    }

    fn evaluate_unresolved(&self, rule: &LintRule, selectors: &[Selector]) -> Vec<LintDiagnostic> {
        let declared: BTreeSet<String> = self
            .select_union(&rule.declarations)
            .iter()
            .map(|item| rule.normalize.apply(&item.text))
            .collect();
        let allow: BTreeSet<String> = rule
            .allow
            .iter()
            .map(|value| rule.normalize.apply(value))
            .collect();
        let mut out = Vec::new();
        for item in self.select_union(selectors) {
            let name = rule.normalize.apply(&item.text);
            if name.is_empty() || declared.contains(&name) || allow.contains(&name) {
                continue;
            }
            let scope = self.scope_for(item.index, &rule.scope).map(|hit| hit.text);
            let message = self.render_message(rule, &item.text, scope.as_deref(), None);
            out.push(self.diagnostic(rule, &item, message));
        }
        out
    }

    fn evaluate_label_pattern(&self, rule: &LintRule) -> Vec<LintDiagnostic> {
        let Some(pattern) = rule.pattern.as_deref() else {
            return Vec::new();
        };
        let Ok(regex) = Regex::new(pattern) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in self.select_union(&rule.selectors) {
            if regex.is_match(&item.text) {
                continue;
            }
            let scope = self.scope_for(item.index, &rule.scope).map(|hit| hit.text);
            let message = self.render_message(rule, &item.text, scope.as_deref(), None);
            out.push(self.diagnostic(rule, &item, message));
        }
        out
    }

    fn evaluate_cycle(&self, rule: &LintRule) -> Vec<LintDiagnostic> {
        let nodes = self.select_union(&rule.nodes);
        let mut display: HashMap<String, String> = HashMap::new();
        let mut node_names: BTreeSet<String> = BTreeSet::new();
        for item in &nodes {
            let normalized = rule.normalize.apply(&item.text);
            node_names.insert(normalized.clone());
            display.entry(normalized).or_insert_with(|| item.text.clone());
        }
        let mut edges: Vec<(Matched, String, String, String)> = Vec::new();
        for item in self.select_union(&rule.edges) {
            let Some(source) = self.scope_for(item.index, &rule.scope).map(|hit| hit.text) else {
                continue;
            };
            let source_key = rule.normalize.apply(&source);
            let target = item.text.clone();
            let target_key = rule.normalize.apply(&target);
            if !node_names.contains(&target_key) {
                continue;
            }
            display.entry(source_key.clone()).or_insert_with(|| source.clone());
            display.entry(target_key.clone()).or_insert_with(|| target.clone());
            edges.push((item, source, source_key, target_key));
        }
        if edges.is_empty() {
            return Vec::new();
        }
        let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (_, _, source_key, target_key) in &edges {
            adjacency
                .entry(source_key.clone())
                .or_default()
                .push(target_key.clone());
        }
        let mut out = Vec::new();
        for (item, source, source_key, target_key) in &edges {
            let Some(path) = find_path(&adjacency, target_key, source_key) else {
                continue;
            };
            let mut names = vec![display
                .get(source_key)
                .cloned()
                .unwrap_or_else(|| source.clone())];
            for key in &path {
                names.push(
                    display
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| key.clone()),
                );
            }
            let cycle = names.join(" -> ");
            let message = self.render_message(rule, &item.text, Some(source), Some(&cycle));
            out.push(self.diagnostic(rule, item, message));
        }
        out
    }
}

fn find_path(
    adjacency: &BTreeMap<String, Vec<String>>,
    start: &str,
    goal: &str,
) -> Option<Vec<String>> {
    let mut stack: Vec<(String, Vec<String>)> = vec![(start.to_string(), vec![start.to_string()])];
    let mut visited: HashSet<String> = HashSet::new();
    while let Some((current, path)) = stack.pop() {
        if current == goal {
            return Some(path);
        }
        if !visited.insert(current.clone()) {
            continue;
        }
        if let Some(nexts) = adjacency.get(&current) {
            for next in nexts {
                if next == goal {
                    let mut extended = path.clone();
                    extended.push(next.clone());
                    return Some(extended);
                }
                if !visited.contains(next) {
                    let mut extended = path.clone();
                    extended.push(next.clone());
                    stack.push((next.clone(), extended));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::Normalize;

    #[test]
    fn unquoted_normalization_strips_matching_quotes() {
        assert_eq!(Normalize::Unquoted.apply("\"Quoted\""), "Quoted");
        assert_eq!(Normalize::Unquoted.apply("Plain"), "Plain");
        assert_eq!(Normalize::Unquoted.apply("\"A"), "\"A");
        assert_eq!(Normalize::Unquoted.apply("'single'"), "single");
        assert_eq!(Normalize::Exact.apply("\"Quoted\""), "\"Quoted\"");
    }
}
