//! Tokenization: PARG parse tree -> total-coverage semantic token stream.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::artifact::{
    verify_pairing, ClassificationArtifact, Embed, LoadedGrammar,
};
use crate::canonical;
use crate::error::{Result, SemalumeError};
use crate::semantic_lint::SemanticLintArtifact;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub offset: usize,
    pub length: usize,
    pub line: usize,
    pub column: usize,
    pub role: String,
    pub modifiers: Vec<String>,
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diagnostic {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub offset: Option<usize>,
    /// Exclusive end byte offset (present for semantic-lint diagnostics).
    pub end_offset: Option<usize>,
    /// Stable rule identifier (present for declarative semantic-lint
    /// diagnostics; equals the profile rule code).
    pub rule: Option<String>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub end_line: Option<usize>,
    pub end_column: Option<usize>,
}

impl Diagnostic {
    pub fn to_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("code".to_string(), Value::String(self.code.clone()));
        map.insert("severity".to_string(), Value::String(self.severity.clone()));
        map.insert("message".to_string(), Value::String(self.message.clone()));
        if let Some(rule) = &self.rule {
            map.insert("rule".to_string(), Value::String(rule.clone()));
        }
        if let Some(offset) = self.offset {
            map.insert("offset".to_string(), Value::from(offset as u64));
            map.insert("start".to_string(), Value::from(offset as u64));
        }
        if let Some(end) = self.end_offset {
            map.insert("endOffset".to_string(), Value::from(end as u64));
            map.insert("end".to_string(), Value::from(end as u64));
        }
        if let Some(line) = self.line {
            map.insert("line".to_string(), Value::from(line as u64));
        }
        if let Some(column) = self.column {
            map.insert("column".to_string(), Value::from(column as u64));
        }
        if let Some(line) = self.end_line {
            map.insert("endLine".to_string(), Value::from(line as u64));
        }
        if let Some(column) = self.end_column {
            map.insert("endColumn".to_string(), Value::from(column as u64));
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone)]
pub struct TokenStream {
    pub language: String,
    pub entry: String,
    pub tokens: Vec<Token>,
    pub diagnostics: Vec<Diagnostic>,
}

impl TokenStream {
    pub fn to_value(&self) -> Value {
        let tokens = self
            .tokens
            .iter()
            .map(|token| {
                let mut map = serde_json::Map::new();
                map.insert("offset".to_string(), Value::from(token.offset as u64));
                map.insert("length".to_string(), Value::from(token.length as u64));
                map.insert("line".to_string(), Value::from(token.line as u64));
                map.insert("column".to_string(), Value::from(token.column as u64));
                map.insert("role".to_string(), Value::String(token.role.clone()));
                map.insert(
                    "modifiers".to_string(),
                    Value::Array(token.modifiers.iter().cloned().map(Value::String).collect()),
                );
                if let Some(language) = &token.language {
                    map.insert("language".to_string(), Value::String(language.clone()));
                }
                Value::Object(map)
            })
            .collect();
        let diagnostics = self.diagnostics.iter().map(Diagnostic::to_value).collect();
        let mut map = serde_json::Map::new();
        map.insert("language".to_string(), Value::String(self.language.clone()));
        map.insert("entry".to_string(), Value::String(self.entry.clone()));
        map.insert("tokens".to_string(), Value::Array(tokens));
        map.insert("diagnostics".to_string(), Value::Array(diagnostics));
        Value::Object(map)
    }

    pub fn canonical_json(&self) -> String {
        canonical::canonical_json(&self.to_value())
    }

    pub fn reconstructs(&self, input: &str) -> bool {
        let mut cursor = 0usize;
        for token in &self.tokens {
            if token.offset != cursor {
                return false;
            }
            cursor += token.length;
        }
        cursor == input.len()
    }
}

pub struct LoadedLanguage {
    pub id: String,
    pub classification: ClassificationArtifact,
    pub grammar: LoadedGrammar,
    pub semantic_lint: Option<SemanticLintArtifact>,
}

#[derive(Default)]
pub struct Lexicon {
    languages: HashMap<String, LoadedLanguage>,
}

impl Lexicon {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_language(
        &mut self,
        language_id: &str,
        grammar_path: &std::path::Path,
        classification_path: &std::path::Path,
    ) -> Result<()> {
        let classification = ClassificationArtifact::load(classification_path)?;
        let grammar = LoadedGrammar::load(grammar_path)?;
        verify_pairing(&classification, &grammar)?;
        if classification.language != language_id {
            return Err(SemalumeError::UnknownLanguage {
                language: language_id.to_string(),
            });
        }
        self.languages.insert(
            language_id.to_string(),
            LoadedLanguage {
                id: language_id.to_string(),
                classification,
                grammar,
                semantic_lint: None,
            },
        );
        Ok(())
    }

    /// Loads a language and resolves every embedded language it declares from
    /// sibling language directories (`<languages_dir>/<lang>/<lang>.parg.json`
    /// + `<lang>.smls.json`). Unresolvable embedded languages are skipped
    /// (delegation reports `embedded-language-missing` diagnostics at runtime).
    pub fn load_language_with_embedded(
        &mut self,
        language_id: &str,
        grammar_path: &std::path::Path,
        classification_path: &std::path::Path,
    ) -> Result<()> {
        self.load_language(language_id, grammar_path, classification_path)?;
        let mut visited = std::collections::HashSet::new();
        let mut queue: Vec<(String, std::path::PathBuf)> = vec![(
            language_id.to_string(),
            classification_path.to_path_buf(),
        )];
        while let Some((id, cp)) = queue.pop() {
            if !visited.insert(id.clone()) {
                continue;
            }
            let embedded = match self.languages.get(&id) {
                Some(language) => language.classification.embedded.clone(),
                None => continue,
            };
            let base = cp
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            for embed in embedded {
                if self.languages.contains_key(&embed.language) {
                    continue;
                }
                let mut candidates = vec![base.join(format!("{}.parg.json", embed.language))];
                if let Some(parent) = base.parent() {
                    candidates.push(
                        parent
                            .join(&embed.language)
                            .join(format!("{}.parg.json", embed.language)),
                    );
                }
                for grammar_candidate in candidates {
                    if !grammar_candidate.exists() {
                        continue;
                    }
                    let Some(class_candidate) = grammar_candidate
                        .parent()
                        .map(|dir| dir.join(format!("{}.smls.json", embed.language)))
                    else {
                        continue;
                    };
                    if !class_candidate.exists() {
                        continue;
                    }
                    if self
                        .load_language(&embed.language, &grammar_candidate, &class_candidate)
                        .is_ok()
                    {
                        queue.push((embed.language.clone(), class_candidate));
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn load_language_from_json(
        &mut self,
        language_id: &str,
        grammar_json: &str,
        classification_json: &str,
    ) -> Result<()> {
        let classification = ClassificationArtifact::from_json(classification_json)?;
        let grammar =
            LoadedGrammar::from_text(grammar_json, std::path::PathBuf::from("<inline>"))?;
        verify_pairing(&classification, &grammar)?;
        if classification.language != language_id {
            return Err(SemalumeError::UnknownLanguage {
                language: language_id.to_string(),
            });
        }
        self.languages.insert(
            language_id.to_string(),
            LoadedLanguage {
                id: language_id.to_string(),
                classification,
                grammar,
                semantic_lint: None,
            },
        );
        Ok(())
    }

    /// Attaches a declarative semantic-lint profile (`*.smll.json`) to an
    /// already-loaded language. Rules are evaluated from the artifact data
    /// only; the profile language must match the loaded language id.
    pub fn load_semantic_lint(
        &mut self,
        language_id: &str,
        path: &std::path::Path,
    ) -> Result<()> {
        let artifact = SemanticLintArtifact::load(path)?;
        self.attach_semantic_lint(language_id, artifact)
    }

    pub fn load_semantic_lint_from_json(&mut self, language_id: &str, json: &str) -> Result<()> {
        let artifact = SemanticLintArtifact::from_json(json)?;
        self.attach_semantic_lint(language_id, artifact)
    }

    pub fn attach_semantic_lint(
        &mut self,
        language_id: &str,
        artifact: SemanticLintArtifact,
    ) -> Result<()> {
        if artifact.language != language_id {
            return Err(SemalumeError::InvalidLint {
                detail: format!(
                    "semantic-lint profile language {} does not match {}",
                    artifact.language, language_id
                ),
            });
        }
        let language = self
            .languages
            .get_mut(language_id)
            .ok_or_else(|| SemalumeError::UnknownLanguage {
                language: language_id.to_string(),
            })?;
        language.semantic_lint = Some(artifact);
        Ok(())
    }

    pub fn semantic_lint(&self, language_id: &str) -> Option<&SemanticLintArtifact> {
        self.languages
            .get(language_id)
            .and_then(|language| language.semantic_lint.as_ref())
    }

    pub fn language(&self, language_id: &str) -> Option<&LoadedLanguage> {
        self.languages.get(language_id)
    }

    pub fn classification(&self, language_id: &str) -> Option<&ClassificationArtifact> {
        self.languages
            .get(language_id)
            .map(|language| &language.classification)
    }

    pub fn language_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.languages.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn tokenize(&self, language_id: &str, entry: Option<&str>, input: &str) -> Result<TokenStream> {
        let language = self
            .languages
            .get(language_id)
            .ok_or_else(|| SemalumeError::UnknownLanguage {
                language: language_id.to_string(),
            })?;
        let entry = language.classification.grammar_entry_for(entry)?;
        let mut diagnostics = Vec::new();
        let mut stack = vec![language_id.to_string()];
        let work = self.tokenize_region(language_id, &entry, input, 0, 0, &mut stack, &mut diagnostics)?;
        let ordered = resolve_and_order(work, input, &mut diagnostics);
        let index = crate::position::LineIndex::new(input);
        let mut tokens = Vec::with_capacity(ordered.len());
        for raw in ordered {
            let position =
                index.position_of(input, raw.offset, crate::position::PositionEncoding::Utf32);
            tokens.push(Token {
                offset: raw.offset,
                length: raw.length,
                line: position.line as usize + 1,
                column: position.character as usize + 1,
                role: raw.role,
                modifiers: raw.modifiers,
                language: raw.language,
            });
        }
        for diagnostic in &mut diagnostics {
            if let Some(offset) = diagnostic.offset {
                let position =
                    index.position_of(input, offset, crate::position::PositionEncoding::Utf32);
                diagnostic.line = Some(position.line as usize + 1);
                diagnostic.column = Some(position.character as usize + 1);
            }
        }
        Ok(TokenStream {
            language: language.id.clone(),
            entry,
            tokens,
            diagnostics,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn tokenize_region(
        &self,
        language_id: &str,
        entry: &str,
        input: &str,
        base_offset: usize,
        depth: usize,
        stack: &mut Vec<String>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<Vec<WorkToken>> {
        let language = self
            .languages
            .get(language_id)
            .ok_or_else(|| SemalumeError::UnknownLanguage {
                language: language_id.to_string(),
            })?;
        if !language.grammar.entries.iter().any(|value| value == entry) {
            return Err(SemalumeError::UnknownEntry {
                entry: entry.to_string(),
            });
        }

        let mut leaves = Vec::new();
        let mut parsed_ok = false;
        let mut fast_path = false;
        if let Some(Ok(fast_leaves)) = language.grammar.parse_leaves_fast(entry, input) {
            leaves = fast_leaves
                .into_iter()
                .map(|leaf| Leaf {
                    offset: leaf.offset,
                    length: leaf.length,
                    path: leaf.path,
                    capture: leaf.capture,
                })
                .collect();
            parsed_ok = true;
            fast_path = true;
        }
        if !fast_path {
            parsed_ok = match language.grammar.artifact.parse_shape(entry, input) {
            Ok(shape) => {
                collect_leaves(&shape, &mut Vec::new(), &mut leaves);
                true
            }
            Err(_) => {
                match language.grammar.artifact.parse_shape_recovering(entry, input) {
                    Ok(envelope) => {
                        if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
                            if let Some(shape) = envelope.get("shape") {
                                collect_leaves(shape, &mut Vec::new(), &mut leaves);
                            }
                            true
                        } else {
                            for key in ["captures", "partial", "shape"] {
                                if let Some(subtree) = envelope.get(key) {
                                    collect_leaves(subtree, &mut Vec::new(), &mut leaves);
                                }
                            }
                            if let Some(error) = envelope.get("error") {
                                let offset = error
                                    .get("offset")
                                    .and_then(Value::as_u64)
                                    .map(|value| value as usize);
                                let message = error
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("parse failed")
                                    .to_string();
                                diagnostics.push(Diagnostic {
                                    code: "parse-recovery".to_string(),
                                    severity: "warning".to_string(),
                                    message,
                                    offset: offset.map(|value| value + base_offset),
                                    ..Diagnostic::default()
                                });
                            }
                            false
                        }
                    }
                    Err(error) => {
                        diagnostics.push(Diagnostic {
                            code: "parse-failed".to_string(),
                            severity: "error".to_string(),
                            message: error.to_string(),
                            offset: None,
                            ..Diagnostic::default()
                        });
                        false
                    }
                }
            }
        };
        }

        let accepted = resolve_overlaps(&mut leaves, input, diagnostics, base_offset);
        let mut work: Vec<WorkToken> = Vec::new();
        let mut covered_until = 0usize;
        let defaults = &language.classification.defaults;

        for leaf in accepted {
            if leaf.offset > covered_until {
                push_gap(
                    &mut work,
                    covered_until,
                    leaf.offset,
                    input,
                    parsed_ok,
                    defaults,
                    base_offset,
                );
            }
            let (role, modifiers) = bind_role(&language.classification, &leaf.path, &leaf.capture);
            let token = WorkToken {
                offset: leaf.offset + base_offset,
                length: leaf.length,
                role,
                modifiers,
                language: None,
                path: Some(leaf.path.clone()),
                capture: Some(leaf.capture.clone()),
            };
            if let Some(embed) = language.classification.embedded_language_for(&leaf.path, &leaf.capture) {
                if let Some(replacement) = self.delegate(
                    embed,
                    &token,
                    input,
                    base_offset,
                    depth,
                    stack,
                    diagnostics,
                ) {
                    work.extend(replacement);
                    covered_until = leaf.offset + leaf.length;
                    continue;
                }
            }
            work.push(token);
            covered_until = leaf.offset + leaf.length;
        }
        if covered_until < input.len() {
            push_gap(
                &mut work,
                covered_until,
                input.len(),
                input,
                parsed_ok,
                defaults,
                base_offset,
            );
        }
        Ok(work)
    }

    #[allow(clippy::too_many_arguments)]
    fn delegate(
        &self,
        embed: &Embed,
        token: &WorkToken,
        region_input: &str,
        base_offset: usize,
        depth: usize,
        stack: &mut Vec<String>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<Vec<WorkToken>> {
        let next_depth = depth + 1;
        if next_depth > embed.max_depth || stack.iter().any(|value| value == &embed.language) {
            diagnostics.push(Diagnostic {
                code: "embedded-depth-limit".to_string(),
                severity: "warning".to_string(),
                message: format!(
                    "embedded language {} not entered: depth/cycle limit reached",
                    embed.language
                ),
                offset: Some(token.offset),
                ..Diagnostic::default()
            });
            return None;
        }
        if self.languages.get(&embed.language).is_none() {
            diagnostics.push(Diagnostic {
                code: "embedded-language-missing".to_string(),
                severity: "warning".to_string(),
                message: format!("embedded language {} is not loaded", embed.language),
                offset: Some(token.offset),
                ..Diagnostic::default()
            });
            return None;
        }
        let relative_start = token.offset - base_offset;
        let relative_end = relative_start + token.length;
        let Some(slice) = region_input.get(relative_start..relative_end) else {
            return None;
        };
        stack.push(embed.language.clone());
        let nested = self.tokenize_region(
            &embed.language,
            &embed.entry,
            slice,
            token.offset,
            next_depth,
            stack,
            diagnostics,
        );
        stack.pop();
        match nested {
            Ok(mut tokens) => {
                for nested_token in &mut tokens {
                    nested_token.language = Some(embed.language.clone());
                    nested_token.path = None;
                    nested_token.capture = None;
                }
                Some(tokens)
            }
            Err(error) => {
                diagnostics.push(Diagnostic {
                    code: "embedded-parse-failed".to_string(),
                    severity: "warning".to_string(),
                    message: error.to_string(),
                    offset: Some(token.offset),
                    ..Diagnostic::default()
                });
                None
            }
        }
    }
}

#[derive(Debug, Clone)]
struct WorkToken {
    offset: usize,
    length: usize,
    role: String,
    modifiers: Vec<String>,
    language: Option<String>,
    path: Option<String>,
    capture: Option<String>,
}

#[derive(Debug, Clone)]
struct Leaf {
    offset: usize,
    length: usize,
    path: String,
    capture: String,
}

fn push_gap(
    out: &mut Vec<WorkToken>,
    start: usize,
    end: usize,
    input: &str,
    parsed_ok: bool,
    defaults: &crate::artifact::Defaults,
    base_offset: usize,
) {
    if end <= start {
        return;
    }
    let Some(text) = input.get(start..end) else {
        return;
    };
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    let mut run_start = 0usize;
    let mut run_whitespace: Option<bool> = None;
    for (index, character) in text.char_indices() {
        let whitespace = character.is_whitespace();
        match run_whitespace {
            None => {
                run_whitespace = Some(whitespace);
            }
            Some(current) if current != whitespace => {
                runs.push((run_start, index, current));
                run_start = index;
                run_whitespace = Some(whitespace);
            }
            _ => {}
        }
    }
    runs.push((run_start, text.len(), run_whitespace.unwrap_or(false)));

    let recovered_modifiers = {
        let mut modifiers = defaults.modifiers.clone();
        if !modifiers.iter().any(|value| value == "recovered") {
            modifiers.push("recovered".to_string());
            modifiers.sort();
        }
        modifiers
    };

    for (run_start, run_end, whitespace) in runs {
        if run_end <= run_start {
            continue;
        }
        let (role, modifiers) = if whitespace {
            (defaults.whitespace_role.clone(), defaults.modifiers.clone())
        } else if parsed_ok {
            (defaults.unparsed_role.clone(), defaults.modifiers.clone())
        } else {
            (defaults.invalid_role.clone(), recovered_modifiers.clone())
        };
        out.push(WorkToken {
            offset: start + run_start + base_offset,
            length: run_end - run_start,
            role,
            modifiers,
            language: None,
            path: None,
            capture: None,
        });
    }
}

pub(crate) fn bind_role(artifact: &ClassificationArtifact, path: &str, capture: &str) -> (String, Vec<String>) {
    let mut chosen: Option<(&crate::artifact::Binding, u8)> = None;
    for binding in &artifact.bindings {
        let score = if binding.kind == "path" && binding.selector == path {
            2
        } else if binding.kind == "rule" && binding.selector == capture {
            1
        } else {
            0
        };
        if score == 0 {
            continue;
        }
        match chosen {
            Some((_, best)) if best >= score => {}
            _ => chosen = Some((binding, score)),
        }
    }
    match chosen {
        Some((binding, _)) => {
            let mut modifiers = binding.modifiers.clone();
            modifiers.sort();
            modifiers.dedup();
            (binding.role.clone(), modifiers)
        }
        None => {
            let mut modifiers = artifact.defaults.modifiers.clone();
            modifiers.sort();
            modifiers.dedup();
            (artifact.defaults.role.clone(), modifiers)
        }
    }
}

fn collect_leaves(value: &Value, path: &mut Vec<String>, out: &mut Vec<Leaf>) {
    match value {
        Value::Object(map) => {
            if let Some(slice) = slice_of(map) {
                let capture = path.last().cloned().unwrap_or_default();
                out.push(Leaf {
                    offset: slice.0,
                    length: slice.1,
                    path: path.join("."),
                    capture,
                });
                return;
            }
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                path.push(key.clone());
                collect_leaves(&map[key], path, out);
                path.pop();
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_leaves(item, path, out);
            }
        }
        _ => {}
    }
}

fn slice_of(map: &serde_json::Map<String, Value>) -> Option<(usize, usize)> {
    let value = map.get("value")?.as_str()?;
    let offset = map.get("offset")?.as_u64()? as usize;
    let _declared_length = map.get("length")?.as_u64()? as usize;
    Some((offset, value.len()))
}

fn resolve_overlaps(
    leaves: &mut Vec<Leaf>,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
    base_offset: usize,
) -> Vec<Leaf> {
    let mut deduped: Vec<Leaf> = Vec::new();
    leaves.sort_by(|a, b| {
        (a.offset, a.length, a.path.clone(), a.capture.clone())
            .cmp(&(b.offset, b.length, b.path.clone(), b.capture.clone()))
    });
    for leaf in leaves.drain(..) {
        if leaf.length == 0 {
            continue;
        }
        if leaf.offset + leaf.length > input.len() {
            diagnostics.push(Diagnostic {
                code: "invalid-span".to_string(),
                severity: "warning".to_string(),
                message: "parser produced a span outside the input".to_string(),
                offset: Some(leaf.offset + base_offset),
                ..Diagnostic::default()
            });
            continue;
        }
        let duplicate = deduped
            .iter()
            .any(|existing| existing.offset == leaf.offset && existing.length == leaf.length);
        if !duplicate {
            deduped.push(leaf);
        }
    }
    // Innermost (shortest) spans win when a grammar nests captures.
    let mut by_length = deduped.clone();
    by_length.sort_by(|a, b| (a.length, a.offset, a.path.clone()).cmp(&(b.length, b.offset, b.path.clone())));
    let mut accepted: Vec<Leaf> = Vec::new();
    let mut intervals: BTreeMap<usize, usize> = BTreeMap::new();
    for leaf in by_length {
        let start = leaf.offset;
        let end = leaf.offset + leaf.length;
        let overlaps_prev = intervals
            .range(..=start)
            .next_back()
            .map(|(prev_start, prev_end)| *prev_end > start)
            .unwrap_or(false);
        let overlaps_next = intervals
            .range(start..)
            .next()
            .map(|(next_start, _)| next_start < &end)
            .unwrap_or(false);
        if overlaps_prev || overlaps_next {
            continue;
        }
        intervals.insert(start, end);
        accepted.push(leaf);
    }
    accepted.sort_by(|a, b| (a.offset, a.length).cmp(&(b.offset, b.length)));
    accepted
}

fn resolve_and_order(
    mut work: Vec<WorkToken>,
    input: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<WorkToken> {
    work.sort_by(|a, b| (a.offset, a.length, a.role.clone()).cmp(&(b.offset, b.length, b.role.clone())));
    let mut cursor = 0usize;
    let mut ordered = Vec::with_capacity(work.len());
    for token in work {
        if token.offset < cursor {
            diagnostics.push(Diagnostic {
                code: "overlapping-token".to_string(),
                severity: "warning".to_string(),
                message: "overlapping token dropped".to_string(),
                offset: Some(token.offset),
                ..Diagnostic::default()
            });
            continue;
        }
        if token.offset > cursor {
            continue;
        }
        cursor = token.offset + token.length;
        ordered.push(token);
    }
    let _ = input;
    ordered
}

pub fn line_column(input: &str, offset: usize) -> (usize, usize) {
    let bytes = input.as_bytes();
    let limit = offset.min(bytes.len());
    let mut line = 1usize;
    let mut line_start = 0usize;
    for (index, byte) in bytes.iter().enumerate().take(limit) {
        if *byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    let column = input
        .get(line_start..limit)
        .map(|slice| slice.chars().count())
        .unwrap_or(0)
        + 1;
    (line, column)
}
