//! Model Context Protocol (MCP) stdio server over the Semalume model engine.
//!
//! Transport: newline-delimited JSON-RPC 2.0 on stdio (the same framing as
//! the SMP adapter). Supports the MCP lifecycle (`initialize`,
//! `notifications/initialized`, `ping`) and the tool surface:
//! `tokenize`, `semantic_tokens`, `diagnostics`, `format`, `cst`, `stream`,
//! `hover`, `symbols`, `context`, and `diff`.

use std::io::{self, BufRead, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::format::{
    apply_edits, format_document, format_on_type, format_range, FormattingModel,
};
use crate::position::{LineIndex, Position, PositionEncoding};
use crate::semtokens;
use crate::tokenize::Diagnostic;
use crate::Lexicon;

/// Default protocol version used when the client requests an unknown one.
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// MCP protocol revisions this server understands (newest first).
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

pub struct McpServer {
    lexicon: Lexicon,
    language: String,
    entry: Option<String>,
    format_model: Option<FormattingModel>,
}

type ToolResult = Result<Value, (i32, String)>;

fn params_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn require_input<'a>(args: &'a Value) -> Result<&'a str, (i32, String)> {
    match args.get("input") {
        Some(Value::String(text)) => Ok(text.as_str()),
        Some(_) => Err((-32602, "argument `input` must be a string".to_string())),
        None => Err((-32602, "missing required argument: `input`".to_string())),
    }
}

fn parse_encoding(args: &Value) -> Result<PositionEncoding, (i32, String)> {
    let name = params_str(args, "encoding").unwrap_or("utf-16");
    PositionEncoding::parse(name)
        .ok_or_else(|| (-32602, format!("unsupported encoding: {name}")))
}

/// Parses an optional byte-offset `range` argument in one of the accepted
/// shapes: `{"start": N, "end": M}`, `[N, M]`, or `"N:M"`.
fn parse_range_arg(args: &Value, input_len: usize) -> Result<Option<(usize, usize)>, (i32, String)> {
    let Some(range) = args.get("range") else {
        return Ok(None);
    };
    if range.is_null() {
        return Ok(None);
    }
    let (start, end) = match range {
        Value::Object(map) => (
            map.get("start").and_then(Value::as_u64),
            map.get("end").and_then(Value::as_u64),
        ),
        Value::Array(items) if items.len() == 2 => {
            (items[0].as_u64(), items[1].as_u64())
        }
        Value::String(text) => {
            let (left, right) = text
                .split_once(':')
                .ok_or_else(|| (-32602, "range string must be \"START:END\"".to_string()))?;
            let start = left
                .parse::<u64>()
                .map_err(|_| (-32602, "bad range start".to_string()))?;
            let end = right
                .parse::<u64>()
                .map_err(|_| (-32602, "bad range end".to_string()))?;
            (Some(start), Some(end))
        }
        _ => {
            return Err((
                -32602,
                "range must be {start,end}, [start,end], or \"start:end\"".to_string(),
            ))
        }
    };
    let start = start.ok_or_else(|| (-32602, "range requires `start`".to_string()))? as usize;
    let end = end.ok_or_else(|| (-32602, "range requires `end`".to_string()))? as usize;
    if start > end || end > input_len {
        return Err((
            -32602,
            format!("invalid range {start}:{end} for input length {input_len}"),
        ));
    }
    Ok(Some((start, end)))
}

fn parse_nonnegative_usize(
    args: &Value,
    key: &str,
    default: usize,
    max: Option<usize>,
) -> Result<usize, (i32, String)> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(number)) => {
            let value = number.as_u64().ok_or_else(|| {
                (-32602, format!("argument `{key}` must be a non-negative integer"))
            })? as usize;
            if let Some(limit) = max {
                if value > limit {
                    return Err((-32602, format!("argument `{key}` must be <= {limit}")));
                }
            }
            Ok(value)
        }
        Some(_) => Err((-32602, format!("argument `{key}` must be a non-negative integer"))),
    }
}

fn clamp_char_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn parse_offset_arg(args: &Value, input: &str, encoding: PositionEncoding) -> Result<Option<usize>, (i32, String)> {
    match args.get("offset") {
        Some(Value::Number(number)) => {
            let value = number.as_u64().ok_or_else(|| {
                (-32602, "argument `offset` must be a non-negative integer".to_string())
            })? as usize;
            if value > input.len() {
                return Err((
                    -32602,
                    format!("offset {value} is beyond input length {}", input.len()),
                ));
            }
            Ok(Some(clamp_char_boundary(input, value)))
        }
        Some(Value::Null) | None => match args.get("position") {
            Some(position) => {
                let line = position
                    .get("line")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        (-32602, "position requires a non-negative integer `line`".to_string())
                    })? as u32;
                let character = position
                    .get("character")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        (
                            -32602,
                            "position requires a non-negative integer `character`".to_string(),
                        )
                    })? as u32;
                let index = LineIndex::new(input);
                Ok(Some(index.offset_of(
                    input,
                    Position { line, character },
                    encoding,
                )))
            }
            None => Ok(None),
        },
        Some(_) => Err((
            -32602,
            "argument `offset` must be a non-negative integer".to_string(),
        )),
    }
}

fn cst_node_summary(node: &crate::cst::CstNode) -> Value {
    json!({
        "id": node.id,
        "kind": node.kind.as_ref(),
        "field": node.field.as_deref(),
        "path": node.path.as_deref(),
        "start": node.start,
        "end": node.end,
        "role": node.role.as_deref(),
        "modifiers": node.modifiers,
        "language": node.language.as_deref(),
        "trivia": node.trivia,
        "recovery": node.recovery,
    })
}

fn cst_context_chain(tree: &crate::Cst, offset: usize) -> Vec<Value> {
    let mut chain = Vec::new();
    let mut current = Some(tree.root);
    while let Some(index) = current {
        let Some(node) = tree.nodes.get(index) else {
            break;
        };
        chain.push(cst_node_summary(node));
        let next = node.children.iter().copied().find(|&child_index| {
            match tree.nodes.get(child_index) {
                Some(child) if child.start == child.end => child.start == offset,
                Some(child) => offset >= child.start && offset < child.end,
                None => false,
            }
        });
        current = next;
        if chain.len() >= 64 {
            break;
        }
    }
    chain
}

fn derive_language(classification: &str) -> String {
    let name = Path::new(classification)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("language");
    name.strip_suffix(".smls.json")
        .or_else(|| name.strip_suffix(".smlc"))
        .or_else(|| name.strip_suffix(".smls"))
        .or_else(|| name.strip_suffix(".json"))
        .unwrap_or(name)
        .to_string()
}

fn build_cst(
    lexicon: &Lexicon,
    language: &str,
    stream: &crate::TokenStream,
    input: &str,
) -> Option<crate::Cst> {
    let loaded = lexicon.language(language)?;
    let entry = stream.entry.clone();
    let (shape, complete) = if loaded.classification.delegate.is_some() {
        // Delegate-composed languages tokenize through sub-lexers; the
        // wrapper grammar's parse tree does not describe those tokens.
        (None, true)
    } else {
        match loaded.grammar.artifact.parse_shape(&entry, input) {
            Ok(shape) => (Some(shape), true),
            Err(_) => match loaded.grammar.artifact.parse_shape_recovering(&entry, input) {
                Ok(envelope) => {
                    if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
                        (envelope.get("shape").cloned(), true)
                    } else {
                        (
                            envelope
                                .get("shape")
                                .cloned()
                                .or_else(|| envelope.get("partial").cloned()),
                            false,
                        )
                    }
                }
                Err(_) => (None, false),
            },
        }
    };
    Some(crate::cst::build(
        stream,
        input,
        shape.as_ref(),
        complete,
        Some(&loaded.classification),
    ))
}

fn common_properties() -> serde_json::Map<String, Value> {
    let mut properties = serde_json::Map::new();
    properties.insert(
        "input".to_string(),
        json!({"type": "string", "description": "Source text to process."}),
    );
    properties.insert(
        "language".to_string(),
        json!({"type": "string", "description": "Language id; defaults to the server's --language."}),
    );
    properties.insert(
        "entry".to_string(),
        json!({"type": "string", "description": "Grammar entry point; defaults to the server's --entry."}),
    );
    properties.insert(
        "grammar".to_string(),
        json!({"type": "string", "description": "Grammar artifact path overriding --grammar; requires classification."}),
    );
    properties.insert(
        "classification".to_string(),
        json!({"type": "string", "description": "Semantics artifact path overriding --classification; requires grammar."}),
    );
    properties.insert(
        "lint".to_string(),
        json!({"type": "string", "description": "Semantic-lint artifact path used when grammar/classification are overridden."}),
    );
    properties.insert(
        "overlay".to_string(),
        json!({"type": "string", "description": "Semantic-overlay artifact path (paired with the loaded grammar and semantics checksums)."}),
    );
    properties
}

fn schema_with(extra: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut properties = common_properties();
    for (name, value) in extra {
        properties.insert(name.to_string(), value);
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "tokenize",
            "description": "Tokenize source text into the Semalume semantic token stream (offsets, lengths, roles, modifiers, embedded language, diagnostics).",
            "inputSchema": schema_with(Vec::new(), &["input"]),
        }),
        json!({
            "name": "semantic_tokens",
            "description": "Encode the semantic token stream as relative LSP semanticTokens 5-tuples under utf-8, utf-16, or utf-32.",
            "inputSchema": schema_with(
                vec![
                    ("encoding", json!({"type": "string", "enum": ["utf-8", "utf-16", "utf-32"], "description": "Position encoding; defaults to utf-16."})),
                    ("range", json!({"description": "Optional byte range {start,end}, [start,end], or \"start:end\"."})),
                ],
                &["input"],
            ),
        }),
        json!({
            "name": "diagnostics",
            "description": "Return token (and attached semantic-lint) diagnostics for the input.",
            "inputSchema": schema_with(Vec::new(), &["input"]),
        }),
        json!({
            "name": "format",
            "description": "Format input with the Semalume formatting model; returns minimal edits and the formatted text.",
            "inputSchema": schema_with(
                vec![
                    ("model", json!({"type": "string", "description": "Formatting model artifact path overriding --model."})),
                    ("mode", json!({"type": "string", "enum": ["full", "range", "on-type"], "description": "Formatting mode; inferred from range/typed when omitted."})),
                    ("range", json!({"description": "Byte range for range mode: {start,end}, [start,end], or \"start:end\"."})),
                    ("offset", json!({"type": "integer", "minimum": 0, "description": "Byte offset for on-type mode."})),
                    ("typed", json!({"type": "string", "description": "Character just typed for on-type mode."})),
                    ("ch", json!({"type": "string", "description": "Alias for `typed`."})),
                ],
                &["input"],
            ),
        }),
        json!({
            "name": "cst",
            "description": "Build the lossless concrete syntax tree for input and return info (default), leaves, nodes, or the node at a byte offset.",
            "inputSchema": schema_with(
                vec![
                    ("query", json!({"type": "string", "enum": ["info", "leaves", "nodes", "nodeAt"], "description": "CST query; defaults to info."})),
                    ("offset", json!({"type": "integer", "minimum": 0, "description": "Byte offset for query=nodeAt."})),
                ],
                &["input"],
            ),
        }),
        json!({
            "name": "stream",
            "description": "Replay chunks through a streaming semantic-token session and return updates, state, checkpoint, and the final token stream.",
            "inputSchema": schema_with(
                vec![
                    ("chunks", json!({"type": "array", "items": {"type": "string"}, "description": "Chunks appended in order to the streaming session."})),
                    ("uri", json!({"type": "string", "description": "Document URI for the session; defaults to file:///stream.<language>."})),
                ],
                &["chunks"],
            ),
        }),
        json!({
            "name": "hover",
            "description": "Describe the token at a byte offset or line/character position (role, modifiers, embedded language).",
            "inputSchema": schema_with(
                vec![
                    ("offset", json!({"type": "integer", "minimum": 0, "description": "Byte offset into the input."})),
                    ("position", json!({"type": "object", "properties": {"line": {"type": "integer", "minimum": 0}, "character": {"type": "integer", "minimum": 0}}, "description": "Zero-based position under `encoding`."})),
                    ("encoding", json!({"type": "string", "enum": ["utf-8", "utf-16", "utf-32"], "description": "Encoding for `position`; defaults to utf-16."})),
                ],
                &["input"],
            ),
        }),
        json!({
            "name": "symbols",
            "description": "List document symbols (declarations, named entities and definitions) with exact byte, line, and character spans, roles, modifiers, and symbol kinds.",
            "inputSchema": schema_with(
                vec![
                    ("query", json!({"type": "string", "description": "Optional case-insensitive substring filter on symbol names."})),
                    ("kind", json!({"type": "string", "description": "Optional symbol kind or role filter (for example function, class, label, entity.name.function)."})),
                    ("definitions_only", json!({"type": "boolean", "description": "Only return symbols classified as definitions/declarations; defaults to false."})),
                    ("encoding", json!({"type": "string", "enum": ["utf-8", "utf-16", "utf-32"], "description": "Position encoding; defaults to utf-16."})),
                    ("uri", json!({"type": "string", "description": "Document URI for the result; defaults to file:///document."})),
                ],
                &["input"],
            ),
        }),
        json!({
            "name": "context",
            "description": "Return a deterministic, byte-exact context window around an offset, position, or explicit byte range with exact line bounds, CST node path, and nearby diagnostics.",
            "inputSchema": schema_with(
                vec![
                    ("offset", json!({"type": "integer", "minimum": 0, "description": "Byte offset into the input; defaults to 0."})),
                    ("position", json!({"type": "object", "properties": {"line": {"type": "integer", "minimum": 0}, "character": {"type": "integer", "minimum": 0}}, "description": "Zero-based position under `encoding`."})),
                    ("range", json!({"description": "Explicit byte range {start,end}, [start,end], or \"start:end\"."})),
                    ("encoding", json!({"type": "string", "enum": ["utf-8", "utf-16", "utf-32"], "description": "Encoding for `position` and window positions; defaults to utf-16."})),
                    ("before_lines", json!({"type": "integer", "minimum": 0, "description": "Lines before the target line for an automatic window; defaults to 3."})),
                    ("after_lines", json!({"type": "integer", "minimum": 0, "description": "Lines after the target line for an automatic window; defaults to 3."})),
                    ("max_bytes", json!({"type": "integer", "minimum": 1, "maximum": 1048576, "description": "Maximum bytes for an automatic window; defaults to 8192."})),
                    ("uri", json!({"type": "string", "description": "Document URI for the result; defaults to file:///document."})),
                ],
                &["input"],
            ),
        }),
        json!({
            "name": "diff",
            "description": "Compare two source texts (before/after) and return the minimal changed byte span, token-stream change flag, and semantic-token delta edits.",
            "inputSchema": schema_with(
                vec![
                    ("before", json!({"type": "string", "description": "Original source text."})),
                    ("after", json!({"type": "string", "description": "Updated source text."})),
                    ("encoding", json!({"type": "string", "enum": ["utf-8", "utf-16", "utf-32"], "description": "Position encoding for semantic-token edits; defaults to utf-16."})),
                ],
                &["before", "after"],
            ),
        }),
    ]
}

fn tool_content(value: Value) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "null".to_string());
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": value,
    })
}

fn run_stream_session(
    lexicon: Lexicon,
    language: &str,
    entry: Option<&str>,
    uri: &str,
    chunks: &[String],
    encoding: PositionEncoding,
) -> (ToolResult, Lexicon) {
    let mut session = crate::StreamingTokenizer::with_uri(lexicon, language, entry, uri);
    let outcome = (|| -> ToolResult {
        let mut updates = Vec::new();
        for chunk in chunks {
            let update = session
                .append(chunk)
                .map_err(|error| (-32000, error.to_string()))?;
            updates.push(update.to_value());
        }
        let tokens = session
            .tokens()
            .map(|stream| stream.to_value())
            .unwrap_or(Value::Null);
        let semantic_tokens = session
            .semantic_tokens(encoding)
            .map_err(|error| (-32000, error.to_string()))?;
        Ok(json!({
            "kind": "semalume.stream-result",
            "schema_version": "1.0.0",
            "language": language,
            "entry": entry,
            "uri": uri,
            "chunks": chunks.len(),
            "updates": updates,
            "state": session.state_value(),
            "checkpoint": session.checkpoint(),
            "tokens": tokens,
            "semanticTokens": {
                "encoding": encoding.name(),
                "data": semantic_tokens,
            },
        }))
    })();
    let lexicon = session.into_engine().into_lexicon();
    (outcome, lexicon)
}

impl McpServer {
    pub fn new(
        lexicon: Lexicon,
        language: &str,
        entry: Option<&str>,
        format_model: Option<FormattingModel>,
    ) -> Self {
        Self {
            lexicon,
            language: language.to_string(),
            entry: entry.map(str::to_string),
            format_model,
        }
    }

    fn initialize_result(&self, params: &Value) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let protocol_version = match requested {
            Some(version) if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) => version.to_string(),
            _ => DEFAULT_PROTOCOL_VERSION.to_string(),
        };
        json!({
            "protocolVersion": protocol_version,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "semalume-rs", "version": crate::VERSION},
        })
    }

    /// Runs `run` against either an inline lexicon override (when the call
    /// supplies `grammar` + `classification`) or the server's configured
    /// lexicon.
    fn with_lexicon<T>(
        &self,
        args: &Value,
        run: impl FnOnce(&Lexicon, &str, Option<&str>) -> Result<T, (i32, String)>,
    ) -> Result<T, (i32, String)> {
        let override_grammar = params_str(args, "grammar");
        let override_classification = params_str(args, "classification");
        if override_grammar.is_some() || override_classification.is_some() {
            let grammar = override_grammar.ok_or_else(|| {
                (-32602, "argument `grammar` is required with `classification`".to_string())
            })?;
            let classification = override_classification.ok_or_else(|| {
                (-32602, "argument `classification` is required with `grammar`".to_string())
            })?;
            let language = match params_str(args, "language") {
                Some(value) => value.to_string(),
                None => derive_language(classification),
            };
            let mut lexicon = Lexicon::new();
            lexicon
                .load_language_with_embedded(
                    &language,
                    Path::new(grammar),
                    Path::new(classification),
                )
                .map_err(|error| (-32000, error.to_string()))?;
            if let Some(compiled_plan) = params_str(args, "compiled_plan") {
                lexicon
                    .load_compiled_plan(Path::new(compiled_plan))
                    .map_err(|error| (-32602, error.to_string()))?;
            }
            if let Some(lint) = params_str(args, "lint") {
                lexicon
                    .load_semantic_lint(&language, Path::new(lint))
                    .map_err(|error| (-32602, error.to_string()))?;
            }
            if let Some(overlay) = params_str(args, "overlay") {
                lexicon
                    .load_semantic_overlay(&language, Path::new(overlay))
                    .map_err(|error| (-32602, error.to_string()))?;
            }
            let entry = params_str(args, "entry").map(str::to_string);
            run(&lexicon, &language, entry.as_deref())
        } else {
            let language = params_str(args, "language")
                .unwrap_or(&self.language)
                .to_string();
            let entry = params_str(args, "entry")
                .map(str::to_string)
                .or_else(|| self.entry.clone());
            run(&self.lexicon, &language, entry.as_deref())
        }
    }

    fn tool_stream(&mut self, args: &Value) -> ToolResult {
        let chunks: Vec<String> = args
            .get("chunks")
            .and_then(Value::as_array)
            .ok_or_else(|| (-32602, "missing required argument: `chunks`".to_string()))?
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| (-32602, "`chunks` entries must be strings".to_string()))
            })
            .collect::<Result<_, _>>()?;
        let encoding = parse_encoding(args)?;
        let override_grammar = params_str(args, "grammar");
        let override_classification = params_str(args, "classification");
        if override_grammar.is_some() || override_classification.is_some() {
            let grammar = override_grammar.ok_or_else(|| {
                (-32602, "argument `grammar` is required with `classification`".to_string())
            })?;
            let classification = override_classification.ok_or_else(|| {
                (-32602, "argument `classification` is required with `grammar`".to_string())
            })?;
            let language = match params_str(args, "language") {
                Some(value) => value.to_string(),
                None => derive_language(classification),
            };
            let mut lexicon = Lexicon::new();
            lexicon
                .load_language_with_embedded(
                    &language,
                    Path::new(grammar),
                    Path::new(classification),
                )
                .map_err(|error| (-32000, error.to_string()))?;
            if let Some(compiled_plan) = params_str(args, "compiled_plan") {
                lexicon
                    .load_compiled_plan(Path::new(compiled_plan))
                    .map_err(|error| (-32602, error.to_string()))?;
            }
            if let Some(lint) = params_str(args, "lint") {
                lexicon
                    .load_semantic_lint(&language, Path::new(lint))
                    .map_err(|error| (-32602, error.to_string()))?;
            }
            let entry = params_str(args, "entry").map(str::to_string);
            let uri = params_str(args, "uri")
                .map(str::to_string)
                .unwrap_or_else(|| format!("file:///stream.{language}"));
            let (result, _lexicon) = run_stream_session(
                lexicon,
                &language,
                entry.as_deref(),
                &uri,
                &chunks,
                encoding,
            );
            result
        } else {
            let language = params_str(args, "language")
                .unwrap_or(&self.language)
                .to_string();
            let entry = params_str(args, "entry")
                .map(str::to_string)
                .or_else(|| self.entry.clone());
            let uri = params_str(args, "uri")
                .map(str::to_string)
                .unwrap_or_else(|| format!("file:///stream.{language}"));
            let lexicon = std::mem::take(&mut self.lexicon);
            let (result, lexicon) =
                run_stream_session(lexicon, &language, entry.as_deref(), &uri, &chunks, encoding);
            self.lexicon = lexicon;
            result
        }
    }

    fn tool_tokenize(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            Ok(stream.to_value())
        })
    }

    fn tool_semantic_tokens(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        let encoding = parse_encoding(args)?;
        let range = parse_range_arg(args, input.len())?;
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            let data = match range {
                Some((start, end)) => {
                    semtokens::encode_range(&stream.tokens, input, encoding, start, end)
                }
                None => semtokens::encode_full(&stream.tokens, input, encoding),
            };
            let result_id = semtokens::result_id(&crate::cst::text_hash(input), encoding);
            Ok(json!({
                "kind": "semalume.semantic-tokens",
                "schema_version": "1.0.0",
                "language": language,
                "entry": stream.entry,
                "encoding": encoding.name(),
                "resultId": result_id,
                "legend": {
                    "tokenTypes": semtokens::TOKEN_TYPES,
                    "tokenModifiers": semtokens::TOKEN_MODIFIERS,
                },
                "data": data,
            }))
        })
    }

    fn tool_diagnostics(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            let mut diagnostics: Vec<Value> =
                stream.diagnostics.iter().map(Diagnostic::to_value).collect();
            if let Some(loaded) = lexicon.language(language) {
                if let Some(lint) = &loaded.semantic_lint {
                    if let Some(tree) = build_cst(lexicon, language, &stream, input) {
                        let index = LineIndex::new(input);
                        let encoding = PositionEncoding::Utf32;
                        for item in lint.evaluate(&tree, input) {
                            let start = item.start.min(input.len());
                            let end = item.end.min(input.len());
                            let start_pos = index.position_of(input, start, encoding);
                            let end_pos = index.position_of(input, end, encoding);
                            diagnostics.push(json!({
                                "code": item.code,
                                "severity": item.severity,
                                "message": item.message,
                                "rule": item.rule,
                                "offset": start,
                                "start": start,
                                "endOffset": end,
                                "end": end,
                                "line": start_pos.line + 1,
                                "column": start_pos.character + 1,
                                "endLine": end_pos.line + 1,
                                "endColumn": end_pos.character + 1,
                            }));
                        }
                    }
                }
            }
            Ok(json!({
                "kind": "semalume.diagnostics",
                "schema_version": "1.0.0",
                "language": language,
                "entry": stream.entry,
                "count": diagnostics.len(),
                "diagnostics": diagnostics,
            }))
        })
    }

    fn tool_format(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        let range = parse_range_arg(args, input.len())?;
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            let model = match params_str(args, "model") {
                Some(path) => {
                    FormattingModel::load(Path::new(path)).map_err(|error| (-32602, error))?
                }
                None => self
                    .format_model
                    .clone()
                    .unwrap_or_else(|| FormattingModel::generic(language)),
            };
            let mode = params_str(args, "mode")
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if range.is_some() {
                        "range".to_string()
                    } else if params_str(args, "typed").is_some() || params_str(args, "ch").is_some()
                    {
                        "on-type".to_string()
                    } else {
                        "full".to_string()
                    }
                });
            let edits = match mode.as_str() {
                "full" | "document" => format_document(&stream, input, &model),
                "range" => {
                    let (start, end) = range.ok_or_else(|| {
                        (-32602, "format mode `range` requires a `range`".to_string())
                    })?;
                    format_range(&stream, input, &model, start, end)
                }
                "on-type" => {
                    let offset = match args.get("offset") {
                        Some(Value::Number(number)) => number.as_u64().ok_or_else(|| {
                            (-32602, "argument `offset` must be a non-negative integer".to_string())
                        })? as usize,
                        Some(Value::Null) | None => 0,
                        Some(_) => {
                            return Err((
                                -32602,
                                "argument `offset` must be a non-negative integer".to_string(),
                            ))
                        }
                    };
                    let typed = params_str(args, "typed")
                        .or_else(|| params_str(args, "ch"))
                        .unwrap_or("");
                    format_on_type(&stream, input, &model, offset, typed)
                }
                other => return Err((-32602, format!("unknown format mode: {other}"))),
            }
            .map_err(|error| (-32000, error))?;
            let formatted = apply_edits(input, &edits);
            Ok(json!({
                "kind": "semalume.format-edits",
                "schema_version": "1.0.0",
                "language": language,
                "mode": mode,
                "edits": edits.iter().map(|edit| edit.to_value()).collect::<Vec<_>>(),
                "formatted": formatted,
            }))
        })
    }

    fn tool_cst(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        let query = params_str(args, "query").unwrap_or("info").to_string();
        if !matches!(query.as_str(), "info" | "leaves" | "nodes" | "nodeAt") {
            return Err((-32602, format!("unknown cst query: {query}")));
        }
        let offset = match args.get("offset") {
            Some(Value::Number(number)) => Some(number.as_u64().ok_or_else(|| {
                (-32602, "argument `offset` must be a non-negative integer".to_string())
            })? as usize),
            Some(Value::Null) | None => None,
            Some(_) => {
                return Err((
                    -32602,
                    "argument `offset` must be a non-negative integer".to_string(),
                ))
            }
        };
        if query == "nodeAt" && offset.is_none() {
            return Err((-32602, "cst query `nodeAt` requires `offset`".to_string()));
        }
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            let tree = build_cst(lexicon, language, &stream, input)
                .ok_or_else(|| (-32000, format!("unknown language: {language}")))?;
            match query.as_str() {
                "nodeAt" => {
                    let offset = offset.unwrap_or(0);
                    match tree.node_at(offset) {
                        Some(index) => {
                            let node = &tree.nodes[index];
                            Ok(json!({
                                "node": node,
                                "text": input.get(node.start..node.end),
                                "ancestors": [],
                            }))
                        }
                        None => Ok(json!({"node": null})),
                    }
                }
                "leaves" => Ok(json!({
                    "textHash": tree.text_hash,
                    "leaves": tree.leaves().iter().map(|index| {
                        let node = &tree.nodes[*index];
                        json!({
                            "id": node.id,
                            "kind": node.kind,
                            "start": node.start,
                            "end": node.end,
                            "role": node.role,
                            "modifiers": node.modifiers,
                            "trivia": node.trivia,
                            "recovery": node.recovery,
                            "language": node.language,
                        })
                    }).collect::<Vec<_>>(),
                })),
                "nodes" => Ok(json!({
                    "textHash": tree.text_hash,
                    "root": tree.root,
                    "nodes": tree.nodes,
                })),
                _ => {
                    let mut kinds: Vec<String> =
                        tree.nodes.iter().map(|node| node.kind.to_string()).collect();
                    kinds.sort();
                    kinds.dedup();
                    Ok(json!({
                        "kind": "semalume.cst-info",
                        "schema_version": "1.0.0",
                        "language": language,
                        "textHash": tree.text_hash,
                        "complete": tree.complete,
                        "root": tree.root,
                        "nodeCount": tree.nodes.len(),
                        "leafCount": tree.leaves().len(),
                        "reconstructs": tree.reconstructs(input),
                        "nodeKinds": kinds,
                    }))
                }
            }
        })
    }

    fn tool_hover(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        let encoding = parse_encoding(args)?;
        let offset = match args.get("offset") {
            Some(Value::Number(number)) => Some(number.as_u64().ok_or_else(|| {
                (-32602, "argument `offset` must be a non-negative integer".to_string())
            })? as usize),
            Some(Value::Null) | None => None,
            Some(_) => {
                return Err((
                    -32602,
                    "argument `offset` must be a non-negative integer".to_string(),
                ))
            }
        };
        let offset = match offset {
            Some(offset) => offset,
            None => match args.get("position") {
                Some(position) => {
                    let line = position
                        .get("line")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| {
                            (-32602, "position requires a non-negative integer `line`".to_string())
                        })? as u32;
                    let character = position
                        .get("character")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| {
                            (
                                -32602,
                                "position requires a non-negative integer `character`".to_string(),
                            )
                        })? as u32;
                    LineIndex::new(input).offset_of(
                        input,
                        Position { line, character },
                        encoding,
                    )
                }
                None => {
                    return Err((-32602, "hover requires `offset` or `position`".to_string()))
                }
            },
        };
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            let hit = stream
                .tokens
                .iter()
                .find(|token| offset >= token.offset && offset < token.offset + token.length);
            match hit {
                Some(token) => {
                    let text = input
                        .get(token.offset..token.offset + token.length)
                        .unwrap_or("");
                    let markdown = crate::lsp::hover_markdown(token, text);
                    Ok(json!({
                        "token": {
                            "offset": token.offset,
                            "length": token.length,
                            "text": text,
                            "role": token.role,
                            "modifiers": token.modifiers,
                            "language": token.language,
                        },
                        "contents": {"kind": "markdown", "value": markdown},
                        "markdown": markdown,
                    }))
                }
                None => Ok(json!({"token": null, "contents": null, "markdown": null})),
            }
        })
    }

    fn tool_symbols(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        let encoding = parse_encoding(args)?;
        let query_raw = params_str(args, "query");
        let query = query_raw.map(|value| value.to_ascii_lowercase());
        let kind_filter = params_str(args, "kind");
        let definitions_only = args
            .get("definitions_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let uri = params_str(args, "uri").unwrap_or("file:///document");
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            let index = LineIndex::new(input);
            let mut symbols = Vec::new();
            for token in &stream.tokens {
                let declared = token
                    .modifiers
                    .iter()
                    .any(|modifier| modifier == "declaration" || modifier == "definition");
                if !token.role.starts_with("entity.name") && !declared {
                    continue;
                }
                let Some(raw) = input.get(token.offset..token.offset + token.length) else {
                    continue;
                };
                let normalized = crate::semantic_index::normalize_name(raw);
                let name = if normalized.is_empty() {
                    raw.to_string()
                } else {
                    normalized
                };
                if name.trim().is_empty() {
                    continue;
                }
                let definition =
                    declared || crate::semantic_index::is_definition_role(&token.role);
                if definitions_only && !definition {
                    continue;
                }
                let kind = crate::semantic_index::symbol_kind(&token.role);
                if let Some(filter) = kind_filter {
                    if kind != filter && token.role.as_ref() != filter {
                        continue;
                    }
                }
                if let Some(needle) = &query {
                    if !name.to_ascii_lowercase().contains(needle) {
                        continue;
                    }
                }
                let position = index.position_of(input, token.offset, encoding);
                let end = index.position_of(
                    input,
                    (token.offset + token.length).min(input.len()),
                    encoding,
                );
                symbols.push(json!({
                    "name": name,
                    "raw": raw,
                    "kind": kind,
                    "definition": definition,
                    "role": token.role,
                    "modifiers": token.modifiers,
                    "language": token.language,
                    "offset": token.offset,
                    "length": token.length,
                    "start": token.offset,
                    "endOffset": token.offset + token.length,
                    "position": {"line": position.line, "character": position.character},
                    "range": {
                        "start": {"line": position.line, "character": position.character},
                        "end": {"line": end.line, "character": end.character},
                    },
                }));
            }
            Ok(json!({
                "kind": "semalume.symbols",
                "schema_version": "1.0.0",
                "language": language,
                "entry": stream.entry,
                "uri": uri,
                "encoding": encoding.name(),
                "query": query_raw,
                "kindFilter": kind_filter,
                "definitionsOnly": definitions_only,
                "count": symbols.len(),
                "symbols": symbols,
            }))
        })
    }

    fn tool_context(&self, args: &Value) -> ToolResult {
        let input = require_input(args)?;
        let encoding = parse_encoding(args)?;
        let range = parse_range_arg(args, input.len())?;
        let before_lines = parse_nonnegative_usize(args, "before_lines", 3, Some(1_000_000))?;
        let after_lines = parse_nonnegative_usize(args, "after_lines", 3, Some(1_000_000))?;
        let max_bytes = parse_nonnegative_usize(args, "max_bytes", 8192, Some(1_048_576))?;
        let uri = params_str(args, "uri").unwrap_or("file:///document");
        let index = LineIndex::new(input);
        let (target_offset, explicit_range) = if let Some((start, end)) = range {
            let start = clamp_char_boundary(input, start);
            let end = clamp_char_boundary(input, end.max(start));
            (start, Some((start, end)))
        } else {
            (parse_offset_arg(args, input, encoding)?.unwrap_or(0), None)
        };
        self.with_lexicon(args, |lexicon, language, entry| {
            let stream = lexicon
                .tokenize(language, entry, input)
                .map_err(|error| (-32000, error.to_string()))?;
            let (start, end, truncated_before, truncated_after) = match explicit_range {
                Some((start, end)) => (start, end, false, false),
                None => {
                    let line = index.line_of_offset(target_offset);
                    let start_line = line.saturating_sub(before_lines);
                    let end_line = line
                        .saturating_add(after_lines)
                        .min(index.line_count().saturating_sub(1));
                    let mut start = index.line_start(start_line).unwrap_or(0).min(input.len());
                    let mut end = index.line_end(input, end_line).min(input.len());
                    if end < start {
                        end = start;
                    }
                    let mut truncated_before = false;
                    let mut truncated_after = false;
                    if end - start > max_bytes {
                        let half = max_bytes / 2;
                        let mut window_start = target_offset.saturating_sub(half);
                        let mut window_end = (window_start + max_bytes).min(input.len());
                        if window_end == input.len() {
                            window_start = window_end.saturating_sub(max_bytes);
                        }
                        window_start = clamp_char_boundary(input, window_start);
                        window_end = clamp_char_boundary(input, window_end);
                        if window_end < window_start {
                            window_end = window_start;
                        }
                        truncated_before = window_start > start;
                        truncated_after = window_end < end;
                        start = window_start;
                        end = window_end;
                    }
                    (start, end, truncated_before, truncated_after)
                }
            };
            let start_pos = index.position_of(input, start, encoding);
            let end_pos = index.position_of(input, end, encoding);
            let target_pos = index.position_of(input, target_offset, encoding);
            let tree = build_cst(lexicon, language, &stream, input);
            let path = tree
                .as_ref()
                .map(|tree| cst_context_chain(tree, target_offset))
                .unwrap_or_default();
            let node = path.last().cloned().unwrap_or(Value::Null);
            let diagnostics: Vec<Value> = stream
                .diagnostics
                .iter()
                .filter(|diagnostic| {
                    diagnostic
                        .offset
                        .map(|offset| offset >= start && offset <= end)
                        .unwrap_or(false)
                })
                .map(Diagnostic::to_value)
                .collect();
            Ok(json!({
                "kind": "semalume.context",
                "schema_version": "1.0.0",
                "language": language,
                "entry": stream.entry,
                "uri": uri,
                "encoding": encoding.name(),
                "target": {
                    "offset": target_offset,
                    "line": target_pos.line,
                    "character": target_pos.character,
                },
                "window": {
                    "start": start,
                    "end": end,
                    "startLine": start_pos.line,
                    "startCharacter": start_pos.character,
                    "endLine": end_pos.line,
                    "endCharacter": end_pos.character,
                    "bytes": end - start,
                    "text": input.get(start..end).unwrap_or(""),
                    "truncatedBefore": truncated_before,
                    "truncatedAfter": truncated_after,
                },
                "node": node,
                "nodePath": path,
                "diagnostics": diagnostics,
            }))
        })
    }

    fn tool_diff(&self, args: &Value) -> ToolResult {
        let before = args.get("before").and_then(Value::as_str).ok_or_else(|| {
            (-32602, "missing required argument: `before`".to_string())
        })?;
        let after = args.get("after").and_then(Value::as_str).ok_or_else(|| {
            (-32602, "missing required argument: `after`".to_string())
        })?;
        let encoding = parse_encoding(args)?;
        let uri = params_str(args, "uri").unwrap_or("file:///document");
        self.with_lexicon(args, |lexicon, language, entry| {
            let old_stream = lexicon
                .tokenize(language, entry, before)
                .map_err(|error| (-32000, error.to_string()))?;
            let new_stream = lexicon
                .tokenize(language, entry, after)
                .map_err(|error| (-32000, error.to_string()))?;
            let (start, old_end, new_end) = crate::incremental::diff_span(before, after);
            let old_semantic = semtokens::encode_full(&old_stream.tokens, before, encoding);
            let new_semantic = semtokens::encode_full(&new_stream.tokens, after, encoding);
            let semantic_delta = semtokens::delta(&old_semantic, &new_semantic);
            Ok(json!({
                "kind": "semalume.diff",
                "schema_version": "1.0.0",
                "language": language,
                "entry": new_stream.entry,
                "uri": uri,
                "encoding": encoding.name(),
                "beforeHash": crate::cst::text_hash(before),
                "afterHash": crate::cst::text_hash(after),
                "span": {"start": start, "oldEnd": old_end, "newEnd": new_end},
                "textChanged": before != after,
                "tokenStreamChanged": old_stream.canonical_json() != new_stream.canonical_json(),
                "oldTokenCount": old_stream.tokens.len(),
                "newTokenCount": new_stream.tokens.len(),
                "semanticTokenEdits": semantic_delta,
            }))
        })
    }

    fn call_tool(&mut self, params: &Value) -> ToolResult {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32602, "missing tool name".to_string()))?;
        let empty = Value::Null;
        let args = params.get("arguments").unwrap_or(&empty);
        if !args.is_object() && !args.is_null() {
            return Err((-32602, "arguments must be an object".to_string()));
        }
        let value = match name {
            "tokenize" => self.tool_tokenize(args)?,
            "semantic_tokens" => self.tool_semantic_tokens(args)?,
            "diagnostics" => self.tool_diagnostics(args)?,
            "format" => self.tool_format(args)?,
            "cst" => self.tool_cst(args)?,
            "hover" => self.tool_hover(args)?,
            "symbols" => self.tool_symbols(args)?,
            "context" => self.tool_context(args)?,
            "diff" => self.tool_diff(args)?,
            "stream" => self.tool_stream(args)?,
            other => return Err((-32602, format!("unknown tool: {other}"))),
        };
        Ok(tool_content(value))
    }

    /// Handles one incoming message; returns messages to write back.
    pub fn handle(&mut self, message: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        if !message.is_object() {
            out.push(json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32600, "message": "invalid request"}
            }));
            return out;
        }
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if method.is_empty() {
            if let Some(id) = id {
                out.push(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32600, "message": "invalid request"}
                }));
            }
            return out;
        }
        // Notifications carry no id and never receive a response.
        if id.is_none() {
            return out;
        }
        let id = id.unwrap();
        let result = match method {
            "initialize" => Ok(self.initialize_result(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tool_definitions()})),
            "tools/call" => self.call_tool(&params),
            "notifications/initialized" | "notifications/cancelled" | "notifications/progress" => {
                Ok(Value::Null)
            }
            other => Err((-32601, format!("method not found: {other}"))),
        };
        match result {
            Ok(result) => out.push(json!({"jsonrpc": "2.0", "id": id, "result": result})),
            Err((code, message)) => out.push(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": code, "message": message}
            })),
        }
        out
    }
}

pub fn serve(
    lexicon: Lexicon,
    language: &str,
    entry: Option<&str>,
    format_model: Option<FormattingModel>,
) -> io::Result<()> {
    let mut server = McpServer::new(lexicon, language, entry, format_model);
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut writer = io::BufWriter::new(stdout.lock());
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                let response = json!({
                    "jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": format!("parse error: {error}")}
                });
                writeln!(writer, "{}", serde_json::to_string(&response).unwrap_or_default())?;
                writer.flush()?;
                continue;
            }
        };
        let responses = server.handle(&message);
        for response in responses {
            writeln!(writer, "{}", serde_json::to_string(&response).unwrap_or_default())?;
        }
        writer.flush()?;
    }
    Ok(())
}
