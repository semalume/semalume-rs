use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

fn artifact_paths() -> Option<(PathBuf, PathBuf, Option<PathBuf>)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let dir = root.join("build/artifacts/languages/json");
    let grammar = dir.join("json.parg.json");
    let classification = dir.join("json.smls.json");
    if !grammar.is_file() || !classification.is_file() {
        eprintln!("skipping MCP test: json build artifacts are not present");
        return None;
    }
    let model = root.join("build/artifacts/formatting/json.smlf.json");
    Some((grammar, classification, model.is_file().then_some(model)))
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(grammar: &PathBuf, classification: &PathBuf, model: Option<&PathBuf>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_semalume-rs"));
        command
            .arg("mcp")
            .arg("--grammar")
            .arg(grammar)
            .arg("--classification")
            .arg(classification);
        if let Some(model) = model {
            command.arg("--model").arg(model);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn semalume-rs mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 0,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{}", serde_json::to_string(message).unwrap()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn send_raw(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn read_message(&mut self) -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            let read = self.stdout.read_line(&mut line).unwrap();
            assert!(read > 0, "mcp server closed stdout");
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            return serde_json::from_str(trimmed).unwrap();
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self.read_message();
        assert_eq!(response["jsonrpc"], json!("2.0"));
        assert_eq!(response["id"], json!(id), "unexpected response: {response}");
        response
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(
            response.get("error").is_none(),
            "tool {name} returned error: {response}"
        );
        let result = &response["result"];
        assert_eq!(result["content"][0]["type"], json!("text"));
        assert!(result["content"][0]["text"].as_str().is_some());
        result["structuredContent"].clone()
    }

    fn close(mut self) {
        drop(self.stdin);
        let status = self.child.wait().expect("wait for mcp server");
        assert!(status.success(), "mcp server exited with {status}");
    }
}

fn initialize(client: &mut McpClient) -> Value {
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "semalume-test", "version": "1.0.0"},
        }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], json!("semalume-rs"));
    assert_eq!(init["result"]["protocolVersion"], json!("2025-06-18"));
    assert!(init["result"]["capabilities"]["tools"].is_object());
    client.notify("notifications/initialized", json!({}));
    init
}

#[test]
fn mcp_initialize_tools_list_and_tool_calls() {
    let Some((grammar, classification, model)) = artifact_paths() else {
        return;
    };
    let mut client = McpClient::spawn(&grammar, &classification, model.as_ref());
    initialize(&mut client);

    // Notifications produce no response; ping is answered next.
    let ping = client.request("ping", json!({}));
    assert_eq!(ping["result"], json!({}));

    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "tokenize",
        "semantic_tokens",
        "diagnostics",
        "format",
        "cst",
        "hover",
        "stream",
        "symbols",
        "context",
        "diff",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], json!("object"));
        assert!(tool["description"].is_string());
    }
    let tokenize_schema = tools
        .iter()
        .find(|tool| tool["name"] == "tokenize")
        .unwrap();
    assert_eq!(
        tokenize_schema["inputSchema"]["properties"]["input"]["type"],
        json!("string")
    );
    assert!(tokenize_schema["inputSchema"]["required"]
        .as_array()
        .unwrap()
        .contains(&json!("input")));

    // tokenize
    let input = "{\"a\": [1, true]}";
    let tokenized = client.call_tool("tokenize", json!({"input": input}));
    assert_eq!(tokenized["language"], json!("json"));
    let tokens = tokenized["tokens"].as_array().expect("tokens array");
    assert!(!tokens.is_empty());
    assert!(tokens
        .iter()
        .any(|token| token["role"] == json!("entity.name.label")));
    let mut cursor = 0usize;
    for token in tokens {
        assert_eq!(token["offset"].as_u64().unwrap() as usize, cursor);
        cursor += token["length"].as_u64().unwrap() as usize;
    }
    assert_eq!(cursor, input.len(), "token stream is total coverage");

    // semantic_tokens
    let semantic = client.call_tool(
        "semantic_tokens",
        json!({"input": "{\"a\": 1}", "encoding": "utf-16"}),
    );
    assert_eq!(semantic["encoding"], json!("utf-16"));
    let data = semantic["data"].as_array().expect("data array");
    assert!(!data.is_empty());
    assert_eq!(data.len() % 5, 0);
    assert!(semantic["resultId"]
        .as_str()
        .unwrap()
        .ends_with(":utf-16"));
    assert!(semantic["legend"]["tokenTypes"]
        .as_array()
        .unwrap()
        .contains(&json!("punctuation")));
    // Astral characters yield different encodings under utf-16 vs utf-32.
    let utf16 = client.call_tool(
        "semantic_tokens",
        json!({"input": "{\"😀\": 1}", "encoding": "utf-16"}),
    );
    let utf32 = client.call_tool(
        "semantic_tokens",
        json!({"input": "{\"😀\": 1}", "encoding": "utf-32"}),
    );
    assert_ne!(utf16["data"], utf32["data"]);

    // diagnostics
    let valid = client.call_tool("diagnostics", json!({"input": input}));
    assert!(valid["diagnostics"].as_array().unwrap().is_empty());
    let invalid = client.call_tool("diagnostics", json!({"input": "{\"a\": [1, 2, }"}));
    assert!(!invalid["diagnostics"].as_array().unwrap().is_empty());

    // format (full / range / on-type)
    let formatted = client.call_tool("format", json!({"input": "{\"a\":[1,2]}"}));
    assert_eq!(formatted["mode"], json!("full"));
    assert!(!formatted["edits"].as_array().unwrap().is_empty());
    assert_eq!(formatted["formatted"], json!("{\"a\": [1, 2]}\n"));
    let range_formatted = client.call_tool(
        "format",
        json!({"input": "{\"a\":[1,2]}", "mode": "range", "range": {"start": 0, "end": 11}}),
    );
    assert_eq!(range_formatted["mode"], json!("range"));
    assert!(!range_formatted["edits"].as_array().unwrap().is_empty());
    let on_type = client.call_tool(
        "format",
        json!({"input": "{\"a\":[1,2]}", "mode": "on-type", "offset": 11, "typed": "}"}),
    );
    assert_eq!(on_type["mode"], json!("on-type"));
    assert!(!on_type["edits"].as_array().unwrap().is_empty());
    let on_type_ignored = client.call_tool(
        "format",
        json!({"input": "{\"a\":[1,2]}", "mode": "on-type", "offset": 11, "typed": "x"}),
    );
    assert!(on_type_ignored["edits"].as_array().unwrap().is_empty());

    // cst
    let cst = client.call_tool("cst", json!({"input": "{\"a\": 1}"}));
    assert_eq!(cst["kind"], json!("semalume.cst-info"));
    assert_eq!(cst["reconstructs"], json!(true));
    assert!(cst["nodeCount"].as_u64().unwrap() > 0);
    let leaves = client.call_tool("cst", json!({"input": "{\"a\": 1}", "query": "leaves"}));
    assert!(!leaves["leaves"].as_array().unwrap().is_empty());
    let node = client.call_tool(
        "cst",
        json!({"input": "{\"a\": 1}", "query": "nodeAt", "offset": 1}),
    );
    assert!(node["node"].is_object());
    assert_eq!(node["node"]["role"], json!("entity.name.label"));

    // hover (offset and position encodings)
    let hover = client.call_tool("hover", json!({"input": "{\"a\": 1}", "offset": 2}));
    assert_eq!(hover["token"]["role"], json!("entity.name.label"));
    assert!(hover["contents"]["value"]
        .as_str()
        .unwrap()
        .contains("entity.name.label"));
    let hover_position = client.call_tool(
        "hover",
        json!({
            "input": "{\"a\": 1}",
            "position": {"line": 0, "character": 2},
            "encoding": "utf-16",
        }),
    );
    assert_eq!(
        hover_position["token"]["role"],
        json!("entity.name.label")
    );
    let hover_none = client.call_tool("hover", json!({"input": "{}", "offset": 2}));
    assert!(hover_none["token"].is_null());

    // symbols (definition spans, query filter)
    let symbols = client.call_tool(
        "symbols",
        json!({"input": "{\"alpha\": 1, \"beta\": 2}"}),
    );
    assert_eq!(symbols["kind"], json!("semalume.symbols"));
    let symbol_list = symbols["symbols"].as_array().expect("symbols array");
    assert!(symbol_list.iter().any(|symbol| {
        symbol["name"] == json!("alpha")
            && symbol["kind"] == json!("label")
            && symbol["definition"] == json!(true)
    }));
    let filtered_symbols = client.call_tool(
        "symbols",
        json!({"input": "{\"alpha\": 1, \"beta\": 2}", "query": "bet"}),
    );
    let filtered_list = filtered_symbols["symbols"].as_array().unwrap();
    assert_eq!(filtered_list.len(), 1);
    assert_eq!(filtered_list[0]["name"], json!("beta"));

    // context (byte-exact window, line bounds, CST path)
    let context_input = "{\n  \"alpha\": 1,\n  \"beta\": 2\n}";
    let alpha_offset = context_input.find("alpha").unwrap();
    let context = client.call_tool(
        "context",
        json!({
            "input": context_input,
            "offset": alpha_offset,
            "before_lines": 1,
            "after_lines": 1,
        }),
    );
    assert_eq!(context["kind"], json!("semalume.context"));
    assert!(context["window"]["text"]
        .as_str()
        .unwrap()
        .contains("alpha"));
    assert!(context["node"].is_object());
    assert!(!context["nodePath"].as_array().unwrap().is_empty());
    let range_context = client.call_tool(
        "context",
        json!({"input": context_input, "range": {"start": 0, "end": 7}}),
    );
    assert_eq!(range_context["window"]["text"], json!("{\n  \"al"));
    assert_eq!(range_context["window"]["start"], json!(0));
    let bounded_context = client.call_tool(
        "context",
        json!({
            "input": context_input,
            "offset": alpha_offset,
            "before_lines": 10,
            "after_lines": 10,
            "max_bytes": 8,
        }),
    );
    assert!(bounded_context["window"]["bytes"].as_u64().unwrap() <= 8);
    assert!(bounded_context["window"]["text"].as_str().unwrap().len() <= 8);

    // diff (minimal span and semantic-token delta)
    let diff = client.call_tool(
        "diff",
        json!({"before": "{\"alpha\": 1}", "after": "{\"alpha\": \"two\"}"}),
    );
    assert_eq!(diff["kind"], json!("semalume.diff"));
    assert_eq!(diff["textChanged"], json!(true));
    assert_eq!(diff["tokenStreamChanged"], json!(true));
    assert!(diff["span"].is_object());
    assert!(diff["semanticTokenEdits"].is_array());

    client.close();
}

#[test]
fn mcp_reports_jsonrpc_errors_and_supports_per_call_artifacts() {
    let Some((grammar, classification, model)) = artifact_paths() else {
        return;
    };
    let mut client = McpClient::spawn(&grammar, &classification, model.as_ref());
    initialize(&mut client);

    let unknown_tool = client.request(
        "tools/call",
        json!({"name": "definitely-not-a-tool", "arguments": {}}),
    );
    assert_eq!(unknown_tool["error"]["code"], json!(-32602));

    let missing_input = client.request(
        "tools/call",
        json!({"name": "tokenize", "arguments": {}}),
    );
    assert_eq!(missing_input["error"]["code"], json!(-32602));

    let bad_encoding = client.request(
        "tools/call",
        json!({"name": "semantic_tokens", "arguments": {"input": "{}", "encoding": "latin-1"}}),
    );
    assert_eq!(bad_encoding["error"]["code"], json!(-32602));

    let unknown_method = client.request("resources/list", json!({}));
    assert_eq!(unknown_method["error"]["code"], json!(-32601));

    let missing_name = client.request("tools/call", json!({"arguments": {}}));
    assert_eq!(missing_name["error"]["code"], json!(-32602));

    // Per-call grammar/classification override loads its own lexicon.
    let override_call = client.request(
        "tools/call",
        json!({
            "name": "tokenize",
            "arguments": {
                "input": "{\"z\": 2}",
                "grammar": grammar.to_str().unwrap(),
                "classification": classification.to_str().unwrap(),
                "language": "json",
            }
        }),
    );
    assert!(
        override_call.get("error").is_none(),
        "override call failed: {override_call}"
    );
    assert_eq!(
        override_call["result"]["structuredContent"]["language"],
        json!("json")
    );
    assert!(!override_call["result"]["structuredContent"]["tokens"]
        .as_array()
        .unwrap()
        .is_empty());

    // Malformed JSON gets a -32700 parse error with id null.
    client.send_raw("{not json");
    let parse_error = client.read_message();
    assert_eq!(parse_error["error"]["code"], json!(-32700));
    assert!(parse_error["id"].is_null());

    // Server is still responsive after a parse error.
    let ping = client.request("ping", json!({}));
    assert_eq!(ping["result"], json!({}));

    client.close();
}
