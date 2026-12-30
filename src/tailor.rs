//! Deterministic extraction of Semalume tokenizer (lite) grammars from deep
//! PARG grammars and appearance bindings (semalume/grammars#117).
//!
//! The deep grammar is the canonical source and exposes the complete lexical
//! and structural CST. `.smls` appearance bindings select which captures and
//! capture paths become tokens and assign their roles. The lite grammar is the
//! deterministic projection of the deep grammar under those bindings:
//!
//! * every capture wrapper selected by a `rule`, `path` or `embed` selector is
//!   preserved verbatim (the same capture name, not a generated one);
//! * structural capture ancestors needed to keep a selected capture's path are
//!   preserved;
//! * unselected capture wrappers are inlined, leaving the deep grammar's
//!   parsing structure unchanged;
//! * a token-layer deep grammar (a `tokens { … }` block, rs#1105) keeps its
//!   block: the parser rules and entries, every token rule in declaration
//!   order with its lexer commands and mode blocks, and the captures inside
//!   token rule bodies (rs#1171) projected like any other capture — selected
//!   wrappers preserved verbatim, unselected wrappers inlined;
//! * no corpus alignment, runtime heuristics or generated capture names are
//!   involved.
//!
//! The appearance bindings are an input, not an output: `extract_tokenizer_grammar`
//! preserves their selectors exactly and only yields the projected grammar.

use std::collections::{BTreeSet, HashMap, HashSet};

use parsanol::parg::frontend::envelope::compile_source;
use parsanol::parg::frontend::parser::{self, Node};
use parsanol::portable::grammar::{TokenCommand, DEFAULT_TOKEN_MODE};
use parsanol::PargArtifact;
use serde::Serialize;

/// One appearance-binding selector read from a `.smls` source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindingSelector {
    pub kind: String,
    pub selector: String,
}

/// One extracted tokenizer grammar source plus capture bookkeeping.
#[derive(Debug, Clone, Serialize)]
pub struct TailoredGrammar {
    pub source: String,
    pub grammar_name: String,
    pub entry: String,
    pub selectors: Vec<BindingSelector>,
    pub selected_captures: Vec<String>,
    pub kept_captures: Vec<String>,
}

/// One projected token-layer rule: its name, projected body and lexer
/// commands, in the deep grammar's declaration order.
struct ProjectedTokenRule {
    name: String,
    node: Node,
    commands: Vec<TokenCommand>,
}

/// Compile an extracted grammar source into a PARG artifact.
pub fn compile_tailored(source: &str) -> Result<PargArtifact, String> {
    let envelope = compile_source(source)?;
    let text = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
    PargArtifact::from_json(&text).map_err(|e| e.to_string())
}

/// Parse the `rule`, `path`, and `embed` selectors from a `.smls` source.
pub fn parse_smls_selectors(source: &str) -> Result<Vec<BindingSelector>, String> {
    let mut selectors = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (index, raw) in source.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let keyword = tokens[0];
        if !matches!(keyword, "rule" | "path" | "embed") {
            continue;
        }
        let selector = tokens.get(1).ok_or_else(|| {
            format!(
                "line {}: {} selector is missing",
                index + 1,
                keyword
            )
        })?;
        let kind = match keyword {
            "rule" => {
                if selector.contains('.') {
                    return Err(format!(
                        "line {}: rule selector {selector:?} must be a single capture name",
                        index + 1
                    ));
                }
                "rule"
            }
            "path" => {
                let segments: Vec<&str> = selector.split('.').collect();
                if segments.len() < 2 || segments.iter().any(|segment| segment.is_empty()) {
                    return Err(format!(
                        "line {}: path selector {selector:?} must have at least two non-empty segments",
                        index + 1
                    ));
                }
                "path"
            }
            "embed" => {
                if selector.contains('.') {
                    "path"
                } else {
                    "rule"
                }
            }
            _ => unreachable!(),
        };
        let key = (kind.to_string(), selector.to_string());
        if seen.insert(key) {
            selectors.push(BindingSelector {
                kind: kind.to_string(),
                selector: selector.to_string(),
            });
        }
    }
    if selectors.is_empty() {
        return Err("no rule, path or embed selectors found in .smls source".to_string());
    }
    Ok(selectors)
}

/// Deterministically extract a tokenizer grammar from a deep PARG grammar
/// under the given appearance-binding selectors.
pub fn extract_tokenizer_grammar(
    deep_source: &str,
    selectors: &[BindingSelector],
) -> Result<TailoredGrammar, String> {
    let (parsed, _mode, _glue, states, token_decls) =
        parser::parse_grammar_with_tokens(deep_source).map_err(|e| e.to_string())?;
    if !states.is_empty() {
        return Err(
            "deep grammar declares state slots; extraction preserves stateless grammars only"
                .to_string(),
        );
    }
    let document = parsed.document;
    let atomic_rules: HashSet<String> = parsed.atomic_rules.iter().cloned().collect();
    let rule_map: HashMap<String, Node> = document
        .rules
        .iter()
        .map(|(name, node)| (name.clone(), node.clone()))
        .collect();

    let mut all_captures: BTreeSet<String> = BTreeSet::new();
    for (_, node) in &document.rules {
        collect_capture_names(node, &mut all_captures);
    }
    for mode in &token_decls.modes {
        for rule in &mode.rules {
            collect_capture_names(&rule.node, &mut all_captures);
        }
    }

    let mut required: HashSet<String> = HashSet::new();
    let mut selected: BTreeSet<String> = BTreeSet::new();
    for selector in selectors {
        let segments: Vec<&str> = if selector.kind == "path" {
            selector.selector.split('.').collect()
        } else {
            vec![selector.selector.as_str()]
        };
        for segment in segments {
            if segment.is_empty() || !all_captures.contains(segment) {
                return Err(format!(
                    "{} selector {:?} names capture {:?}, which the deep grammar does not expose",
                    selector.kind, selector.selector, segment
                ));
            }
            required.insert(segment.to_string());
            selected.insert(segment.to_string());
        }
    }

    let mut skip_seeds = Vec::new();
    if let Some(skip) = &document.skip_declaration {
        collect_refs(skip, &mut skip_seeds);
    }
    let skip_closure = closure(skip_seeds, &rule_map);

    // Compute which rules can produce a selected capture (through refs), so
    // structural capture ancestors of selected leaves are preserved.
    let mut rule_has_required: HashMap<String, bool> = document
        .rules
        .iter()
        .map(|(name, _)| (name.clone(), false))
        .collect();
    loop {
        let mut changed = false;
        for (name, node) in &document.rules {
            if *rule_has_required.get(name).unwrap_or(&false) {
                continue;
            }
            if expr_has_required(node, &required, &rule_has_required) {
                rule_has_required.insert(name.clone(), true);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut transformed_rules: Vec<(String, Node)> = Vec::with_capacity(document.rules.len());
    for (name, node) in &document.rules {
        if skip_closure.contains(name) {
            transformed_rules.push((name.clone(), node.clone()));
        } else {
            let (filtered, _) = project_node(node.clone(), &required, &rule_has_required);
            transformed_rules.push((name.clone(), filtered));
        }
    }

    // Token-layer rules project like parser rules: selected capture wrappers
    // inside token rule bodies (rs#1171) stay verbatim, unselected wrappers
    // are inlined; the rule, its order, its mode and its lexer commands are
    // preserved so the layer's longest-match contest is unchanged.
    let mut transformed_modes: Vec<(String, Vec<ProjectedTokenRule>)> =
        Vec::with_capacity(token_decls.modes.len());
    for mode in &token_decls.modes {
        let mut rules = Vec::with_capacity(mode.rules.len());
        for rule in &mode.rules {
            let (filtered, _) = project_node(rule.node.clone(), &required, &rule_has_required);
            rules.push(ProjectedTokenRule {
                name: rule.name.clone(),
                node: filtered,
                commands: rule.commands.clone(),
            });
        }
        transformed_modes.push((mode.name.clone(), rules));
    }
    let default_mode = if token_decls.default_mode.is_empty() {
        DEFAULT_TOKEN_MODE.to_string()
    } else {
        token_decls.default_mode.clone()
    };

    let mut kept_captures: BTreeSet<String> = BTreeSet::new();
    for (_, node) in &transformed_rules {
        collect_capture_names(node, &mut kept_captures);
    }
    for (_, rules) in &transformed_modes {
        for rule in rules {
            collect_capture_names(&rule.node, &mut kept_captures);
        }
    }

    let entry = document
        .entries
        .first()
        .map(|(name, _)| name.clone())
        .unwrap_or_else(|| "main".to_string());

    let mut source = String::new();
    source.push_str("# Semalume tokenizer grammar extracted from a deep PARG grammar.\n");
    source.push_str(
        "# Generated deterministically by semalume-rs tailor from the deep grammar and .smls\n",
    );
    source.push_str("# appearance bindings -- edit the deep grammar or bindings, not this file.\n");
    source.push_str(&format!(
        "grammar {} version \"{}\" edition 2 {{\n",
        document.grammar_name, document.version
    ));
    if let Some(skip) = &document.skip_declaration {
        source.push_str(&format!("  skip = {}\n", render_node(skip)?));
    }
    for (name, node) in &transformed_rules {
        let prefix = if atomic_rules.contains(name) {
            "atomic "
        } else {
            ""
        };
        source.push_str(&format!("  {prefix}{name} = {}\n", render_node(node)?));
    }
    if transformed_modes.iter().any(|(_, rules)| !rules.is_empty()) {
        source.push_str("  tokens {\n");
        // Rules of the default mode sit at the top level of the block; every
        // other mode is a `mode NAME { … }` block, in the deep grammar's
        // mode order. Rules keep their declaration order (longest-match tie
        // break).
        for (name, rules) in &transformed_modes {
            if *name != default_mode {
                continue;
            }
            for rule in rules {
                source.push_str(&format!(
                    "    {} = {}{}\n",
                    rule.name,
                    render_node(&rule.node)?,
                    render_token_commands(&rule.commands)
                ));
            }
        }
        for (name, rules) in &transformed_modes {
            if *name == default_mode {
                continue;
            }
            source.push_str(&format!("    mode {name} {{\n"));
            for rule in rules {
                source.push_str(&format!(
                    "      {} = {}{}\n",
                    rule.name,
                    render_node(&rule.node)?,
                    render_token_commands(&rule.commands)
                ));
            }
            source.push_str("    }\n");
        }
        source.push_str("  }\n");
    }
    for (name, target) in &document.entries {
        source.push_str(&format!("  entry {name}: {target}\n"));
    }
    source.push_str("}\n");

    Ok(TailoredGrammar {
        source,
        grammar_name: document.grammar_name.clone(),
        entry,
        selectors: selectors.to_vec(),
        selected_captures: selected.into_iter().collect(),
        kept_captures: kept_captures.into_iter().collect(),
    })
}

fn closure(seeds: Vec<String>, rules: &HashMap<String, Node>) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut queue = seeds;
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(node) = rules.get(&name) {
            let mut next = Vec::new();
            collect_refs(node, &mut next);
            queue.extend(next);
        }
    }
    seen
}

fn collect_refs(node: &Node, out: &mut Vec<String>) {
    match node.kind.as_str() {
        "ref" => {
            if let Some(name) = &node.name {
                out.push(name.clone());
            }
        }
        "seq" => {
            if let Some(items) = &node.items {
                for item in items {
                    collect_refs(item, out);
                }
            }
        }
        "alt" => {
            if let Some(branches) = &node.branches {
                for branch in branches {
                    collect_refs(branch, out);
                }
            }
        }
        "rep" | "lazy_rep" | "opt" | "lazy_opt" | "cap" | "pred" => {
            if let Some(child) = &node.child {
                collect_refs(child, out);
            }
        }
        _ => {}
    }
}

fn collect_capture_names(node: &Node, out: &mut BTreeSet<String>) {
    match node.kind.as_str() {
        "cap" => {
            if let Some(name) = &node.name {
                out.insert(name.clone());
            }
            if let Some(child) = &node.child {
                collect_capture_names(child, out);
            }
        }
        "seq" => {
            if let Some(items) = &node.items {
                for item in items {
                    collect_capture_names(item, out);
                }
            }
        }
        "alt" => {
            if let Some(branches) = &node.branches {
                for branch in branches {
                    collect_capture_names(branch, out);
                }
            }
        }
        "rep" | "lazy_rep" | "opt" | "lazy_opt" | "pred" => {
            if let Some(child) = &node.child {
                collect_capture_names(child, out);
            }
        }
        _ => {}
    }
}

fn expr_has_required(
    node: &Node,
    required: &HashSet<String>,
    rule_has_required: &HashMap<String, bool>,
) -> bool {
    match node.kind.as_str() {
        "cap" => {
            node.name
                .as_ref()
                .map(|name| required.contains(name))
                .unwrap_or(false)
                || node
                    .child
                    .as_deref()
                    .map(|child| expr_has_required(child, required, rule_has_required))
                    .unwrap_or(false)
        }
        "ref" => node
            .name
            .as_ref()
            .and_then(|name| rule_has_required.get(name))
            .copied()
            .unwrap_or(false),
        "seq" => node
            .items
            .as_ref()
            .map(|items| {
                items
                    .iter()
                    .any(|item| expr_has_required(item, required, rule_has_required))
            })
            .unwrap_or(false),
        "alt" => node
            .branches
            .as_ref()
            .map(|branches| {
                branches
                    .iter()
                    .any(|branch| expr_has_required(branch, required, rule_has_required))
            })
            .unwrap_or(false),
        "rep" | "lazy_rep" | "opt" | "lazy_opt" | "pred" => node
            .child
            .as_deref()
            .map(|child| expr_has_required(child, required, rule_has_required))
            .unwrap_or(false),
        _ => false,
    }
}

fn project_node(
    mut node: Node,
    required: &HashSet<String>,
    rule_has_required: &HashMap<String, bool>,
) -> (Node, bool) {
    let kind = node.kind.clone();
    match kind.as_str() {
        "cap" => {
            let name = node.name.clone().unwrap_or_default();
            let child = node.child.take();
            let (new_child, child_has) = match child {
                Some(child) => {
                    let (filtered, has) =
                        project_node(*child, required, rule_has_required);
                    (Some(Box::new(filtered)), has)
                }
                None => (None, false),
            };
            let selected = required.contains(&name);
            if selected || child_has {
                let mut out = node;
                out.name = Some(name);
                out.child = new_child;
                (out, true)
            } else {
                let inner = new_child.map(|boxed| *boxed).unwrap_or_default();
                (inner, false)
            }
        }
        "seq" => {
            let mut node = node;
            let mut any = false;
            if let Some(items) = node.items.take() {
                let filtered = items
                    .into_iter()
                    .map(|item| {
                        let (node, has) = project_node(item, required, rule_has_required);
                        any |= has;
                        node
                    })
                    .collect();
                node.items = Some(filtered);
            }
            (node, any)
        }
        "alt" => {
            let mut node = node;
            let mut any = false;
            if let Some(branches) = node.branches.take() {
                let filtered = branches
                    .into_iter()
                    .map(|branch| {
                        let (node, has) = project_node(branch, required, rule_has_required);
                        any |= has;
                        node
                    })
                    .collect();
                node.branches = Some(filtered);
            }
            (node, any)
        }
        "rep" | "lazy_rep" | "opt" | "lazy_opt" | "pred" => {
            let mut node = node;
            let (child, has) = match node.child.take() {
                Some(child) => {
                    let (filtered, has) = project_node(*child, required, rule_has_required);
                    (Some(Box::new(filtered)), has)
                }
                None => (None, false),
            };
            node.child = child;
            (node, has)
        }
        "ref" => {
            let has = node
                .name
                .as_ref()
                .and_then(|name| rule_has_required.get(name))
                .copied()
                .unwrap_or(false);
            (node, has)
        }
        _ => (node, false),
    }
}

fn render_node(node: &Node) -> Result<String, String> {
    match node.kind.as_str() {
        "ref" => node
            .name
            .clone()
            .ok_or_else(|| "ref node without name".to_string()),
        "lit" => {
            let text = node.text.clone().unwrap_or_default();
            let quoted = quote_parg(&text);
            Ok(if node.fold == Some(true) {
                format!("%i{quoted}")
            } else {
                quoted
            })
        }
        "class" => {
            let ranges = node
                .ranges
                .as_ref()
                .ok_or_else(|| "class without ranges".to_string())?;
            let parts: Vec<String> = ranges
                .iter()
                .map(|(lo, hi)| {
                    if lo == hi {
                        format!("%x{lo:02X}")
                    } else {
                        format!("%x{lo:02X}-{hi:02X}")
                    }
                })
                .collect();
            if parts.len() == 1 {
                Ok(parts[0].clone())
            } else {
                Ok(format!("( {} )", parts.join(" / ")))
            }
        }
        "category" => Ok(format!("%p{{{}}}", node.code.clone().unwrap_or_default())),
        "named_class" => Ok(format!("%c{{{}}}", node.code.clone().unwrap_or_default())),
        "shorthand" => Ok(format!("\\{}", node.code.clone().unwrap_or_default())),
        "boundary" => Ok(if node.positive == Some(true) {
            "\\b".to_string()
        } else {
            "\\B".to_string()
        }),
        "seq" => {
            let items = node
                .items
                .as_ref()
                .ok_or_else(|| "seq without items".to_string())?;
            let rendered: Result<Vec<String>, String> = items.iter().map(render_node).collect();
            Ok(format!("( {} )", rendered?.join(" ")))
        }
        "alt" => {
            let branches = node
                .branches
                .as_ref()
                .ok_or_else(|| "alt without branches".to_string())?;
            let rendered: Result<Vec<String>, String> = branches.iter().map(render_node).collect();
            Ok(format!("( {} )", rendered?.join(" / ")))
        }
        "opt" => Ok(format!(
            "[ {} ]",
            render_node(
                node.child
                    .as_deref()
                    .ok_or_else(|| "opt without child".to_string())?
            )?
        )),
        "lazy_opt" => Ok(format!(
            "[? {} ]",
            render_node(
                node.child
                    .as_deref()
                    .ok_or_else(|| "lazy_opt without child".to_string())?
            )?
        )),
        "rep" | "lazy_rep" => {
            let child = render_node(
                node.child
                    .as_deref()
                    .ok_or_else(|| "rep without child".to_string())?,
            )?;
            let min = node.min.unwrap_or(0);
            let lazy = if node.kind == "lazy_rep" { "?" } else { "" };
            let prefix = match node.max {
                None if min == 0 => "*".to_string(),
                None if min == 1 => "1*".to_string(),
                None => format!("{min}*"),
                Some(max) if max == min => format!("{min}"),
                Some(max) if min == 0 => format!("*{max}"),
                Some(max) => format!("{min}*{max}"),
            };
            Ok(format!("{prefix}{lazy}( {child} )"))
        }
        "pred" => {
            let sign = if node.positive == Some(true) {
                "&"
            } else {
                "!"
            };
            let behind = if node.behind == Some(true) { "<" } else { "" };
            Ok(format!(
                "{sign}{behind}( {} )",
                render_node(
                    node.child
                        .as_deref()
                        .ok_or_else(|| "pred without child".to_string())?
                )?
            ))
        }
        "cap" => Ok(format!(
            "( {} ) as {}",
            render_node(
                node.child
                    .as_deref()
                    .ok_or_else(|| "cap without child".to_string())?
            )?,
            node.name.clone().unwrap_or_default()
        )),
        other => Err(format!(
            "unsupported PARG node kind {other:?} in extracted grammar"
        )),
    }
}

fn render_token_commands(commands: &[TokenCommand]) -> String {
    if commands.is_empty() {
        return String::new();
    }
    let rendered: Vec<String> = commands
        .iter()
        .map(|command| match command {
            TokenCommand::Skip => "skip".to_string(),
            TokenCommand::More => "more".to_string(),
            TokenCommand::PopMode => "popMode".to_string(),
            TokenCommand::Type(name) => format!("type({name})"),
            TokenCommand::Channel(name) => format!("channel({name})"),
            TokenCommand::Mode(name) => format!("mode({name})"),
            TokenCommand::PushMode(name) => format!("pushMode({name})"),
        })
        .collect();
    format!(" -> {}", rendered.join(", "))
}

fn quote_parg(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use parsanol::PargArtifact;

    const DEEP_GRAMMAR: &str = r#"grammar T version "1.0.0" edition 2 {
  ws = *( %x20 )
  atomic WORD = 1*( %x61-7A )
  value = word
  word = ( ( WORD ) as word_capture ) ( "!" ) as bang_capture ( "?" ) as unbound_capture
  entry main: value
}
"#;

    fn selectors(pairs: &[(&str, &str)]) -> Vec<BindingSelector> {
        pairs
            .iter()
            .map(|(kind, selector)| BindingSelector {
                kind: kind.to_string(),
                selector: selector.to_string(),
            })
            .collect()
    }

    #[test]
    fn parses_rule_path_and_embed_selectors() {
        let source = r#"
semalume_semantics "1.0" language demo {
  grammar "demo.parg" entry "main"
  rule word_capture -> scope keyword
  path group.word_capture -> scope entity.name
  embed stream with grammar "../json/json.parg" entry "main"
}
"#;
        let parsed = parse_smls_selectors(source).expect("selectors parse");
        assert_eq!(
            parsed,
            selectors(&[
                ("rule", "word_capture"),
                ("path", "group.word_capture"),
                ("rule", "stream"),
            ])
        );
    }

    #[test]
    fn rejects_path_selector_with_one_segment() {
        let source = "semalume_semantics \"1.0\" language demo {\n  path lone -> scope text\n}\n";
        assert!(parse_smls_selectors(source).is_err());
    }

    #[test]
    fn extracts_only_selected_captures_deterministically() {
        let bindings = selectors(&[("rule", "word_capture"), ("rule", "bang_capture")]);
        let extracted = extract_tokenizer_grammar(DEEP_GRAMMAR, &bindings).expect("extract");
        assert!(extracted.source.contains("as word_capture"));
        assert!(extracted.source.contains("as bang_capture"));
        assert!(!extracted.source.contains("unbound_capture"));
        assert_eq!(extracted.entry, "main");
        assert_eq!(
            extracted.selected_captures,
            vec!["bang_capture".to_string(), "word_capture".to_string()]
        );

        let again = extract_tokenizer_grammar(DEEP_GRAMMAR, &bindings).expect("extract again");
        assert_eq!(extracted.source, again.source);

        let artifact = compile_tailored(&extracted.source).expect("extracted grammar compiles");
        let shape = artifact.parse_shape("main", "abc!?").expect("shape");
        let mut leaves = Vec::new();
        let mut path = Vec::new();
        collect_shape_leaf_captures(&shape, &mut path, &mut leaves);
        assert_eq!(leaves, vec!["bang_capture".to_string(), "word_capture".to_string()]);
    }

    #[test]
    fn preserves_structural_capture_ancestors_of_selected_leaves() {
        let deep = r#"grammar T version "1.0.0" edition 2 {
  ws = *( %x20 )
  item = ( "a" ) as selected
  group = ( item ) as container
  document = group
  entry main: document
}
"#;
        let extracted = extract_tokenizer_grammar(
            deep,
            &selectors(&[("path", "container.selected")]),
        )
        .expect("extract path");
        assert!(extracted.source.contains("as container"));
        assert!(extracted.source.contains("as selected"));
        let artifact: PargArtifact =
            compile_tailored(&extracted.source).expect("extracted path grammar compiles");
        assert!(artifact.parse_shape("main", "a").is_ok());
    }

    #[test]
    fn rejects_selector_missing_from_deep_grammar() {
        let error = extract_tokenizer_grammar(DEEP_GRAMMAR, &selectors(&[("rule", "missing")]))
            .expect_err("missing capture must fail");
        assert!(error.contains("missing"));
    }

    const TOKEN_LAYER_GRAMMAR: &str = r#"grammar Tok version "1.0.0" edition 2 {
  doc = 1*( item )
  item = WORD COMMA
  tokens {
    WORD = ( 1*( %x61-7A ) ) as WORD
    COMMA = ( "," ) as COMMA
    SEMI = ( ";" ) as SEMI -> type(COMMA)
    WS = ( 1*( %x20 ) ) as WS -> skip
  }
  entry main: doc
}
"#;

    #[test]
    fn extracts_token_layer_captures_and_commands() {
        let bindings = selectors(&[("rule", "WORD"), ("rule", "COMMA")]);
        let extracted =
            extract_tokenizer_grammar(TOKEN_LAYER_GRAMMAR, &bindings).expect("extract token layer");
        assert!(extracted.source.contains("  tokens {\n"));
        assert!(extracted.source.contains("as WORD"));
        assert!(extracted.source.contains("as COMMA"));
        assert!(!extracted.source.contains("as SEMI"));
        assert!(!extracted.source.contains("as WS"));
        assert!(extracted.source.contains("-> type(COMMA)"));
        assert!(extracted.source.contains("-> skip"));
        assert!(extracted.source.contains("entry main: doc"));
        assert_eq!(extracted.grammar_name, "Tok");
        assert_eq!(extracted.entry, "main");
        assert_eq!(
            extracted.selected_captures,
            vec!["COMMA".to_string(), "WORD".to_string()]
        );

        let again = extract_tokenizer_grammar(TOKEN_LAYER_GRAMMAR, &bindings).expect("again");
        assert_eq!(extracted.source, again.source);

        let artifact = compile_tailored(&extracted.source).expect("token-layer grammar compiles");
        let shape = artifact.parse_shape("main", "ab,").expect("token-layer shape");
        let mut leaves = Vec::new();
        let mut path = Vec::new();
        collect_shape_leaf_captures(&shape, &mut path, &mut leaves);
        assert!(leaves.contains(&"WORD".to_string()), "leaves: {leaves:?}");
        assert!(leaves.contains(&"COMMA".to_string()), "leaves: {leaves:?}");
    }

    #[test]
    fn renders_token_layer_modes_and_lexer_commands() {
        let deep = r#"grammar Mod version "1.0.0" edition 2 {
  doc = 1*( VALUE )
  tokens {
    ENTER = ( ":" ) as ENTER -> pushMode(VALUE_MODE)
    VALUE = ( 1*( %x30-39 ) ) as VALUE -> popMode
    mode VALUE_MODE {
      LETTERS = ( 1*( %x61-7A ) ) as LETTERS -> more
      TYPED = ( 1*( %x41-5A ) ) as TYPED -> type(VALUE), popMode
      HIDDEN = ( "_" ) as HIDDEN -> channel(HIDDEN)
      mode INNER {
        X = ( "x" ) as X -> skip
      }
    }
  }
  entry main: doc
}
"#;
        let extracted = extract_tokenizer_grammar(deep, &selectors(&[("rule", "VALUE")]))
            .expect("extract modes");
        for needle in [
            "mode VALUE_MODE {",
            "mode INNER {",
            "-> pushMode(VALUE_MODE)",
            "-> type(VALUE), popMode",
            "-> more",
            "-> channel(HIDDEN)",
            "-> skip",
            "as VALUE",
        ] {
            assert!(extracted.source.contains(needle), "missing {needle:?}:\n{}", extracted.source);
        }
        assert!(!extracted.source.contains("as LETTERS"));
        assert!(!extracted.source.contains("as TYPED"));
        let artifact = compile_tailored(&extracted.source).expect("mode grammar compiles");
        let shape = artifact.parse_shape("main", "12").expect("mode shape");
        let mut leaves = Vec::new();
        let mut path = Vec::new();
        collect_shape_leaf_captures(&shape, &mut path, &mut leaves);
        assert!(leaves.contains(&"VALUE".to_string()), "leaves: {leaves:?}");
    }

    #[test]
    fn token_free_grammars_emit_no_tokens_block() {
        let extracted =
            extract_tokenizer_grammar(DEEP_GRAMMAR, &selectors(&[("rule", "word_capture")]))
                .expect("extract");
        assert!(!extracted.source.contains("tokens {"));
    }

    fn collect_shape_leaf_captures(
        value: &serde_json::Value,
        path: &mut Vec<String>,
        out: &mut Vec<String>,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                if map.get("offset").is_some() && map.get("value").is_some() {
                    if let Some(capture) = path.last() {
                        out.push(capture.clone());
                    }
                    return;
                }
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for key in keys {
                    path.push(key.clone());
                    collect_shape_leaf_captures(&map[key], path, out);
                    path.pop();
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_shape_leaf_captures(item, path, out);
                }
            }
            _ => {}
        }
    }
}
