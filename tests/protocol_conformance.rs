//! Protocol-level conformance tests for the LSP and SMP adapters: stale
//! versions, malformed transport frames, invalid ranges/params, pipelined
//! requests, deterministic fuzz invariants, and embedded/delegate/literate
//! language routing.
//!
//! Artifacts are read from `SEMALUME_ARTIFACTS_DIR` when set, otherwise
//! `../build/artifacts` (the layout used by CI); tests skip when the JSON
//! artifacts are not present.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

fn artifacts_dir() -> PathBuf {
    std::env::var_os("SEMALUME_ARTIFACTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("build")
                .join("artifacts")
        })
}

fn language_paths(id: &str) -> Option<(PathBuf, PathBuf)> {
    let dir = artifacts_dir().join("languages").join(id);
    let grammar = dir.join(format!("{id}.parg.json"));
    let classification = dir.join(format!("{id}.smls.json"));
    (grammar.is_file() && classification.is_file()).then_some((grammar, classification))
}

struct LspProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    notifications: Vec<Value>,
}

impl LspProcess {
    fn spawn(language: &str, grammar: &PathBuf, classification: &PathBuf) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
            .arg("lsp")
            .arg("--grammar")
            .arg(grammar)
            .arg("--classification")
            .arg(classification)
            .arg("--language")
            .arg(language)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lsp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut process = Self {
            child,
            stdin,
            stdout,
            next_id: 0,
            notifications: Vec::new(),
        };
        let init = process.request(
            "initialize",
            json!({"capabilities": {"general": {"positionEncodings": ["utf-16"]}}}),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "semalume-rs");
        process.notify("initialized", json!({}));
        process
    }

    fn write_frame(&mut self, body: &[u8]) {
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len()).expect("write header");
        self.stdin.write_all(body).expect("write body");
        self.stdin.flush().expect("flush");
    }

    fn send(&mut self, message: &Value) {
        let body = serde_json::to_vec(message).expect("serialize message");
        self.write_frame(&body);
    }

    fn read(&mut self) -> Value {
        let mut length = None;
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).expect("read header");
            assert!(read > 0, "lsp server closed unexpectedly");
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                length = Some(rest.trim().parse::<usize>().expect("content length"));
            }
        }
        let length = length.expect("Content-Length header");
        let mut buffer = vec![0u8; length];
        self.stdout.read_exact(&mut buffer).expect("read body");
        serde_json::from_slice(&buffer).expect("parse lsp message")
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn send_request(&mut self, id: Value, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn read_until_id(&mut self, id: &Value) -> Value {
        loop {
            let message = self.read();
            if message.get("id") == Some(id) {
                return message;
            }
            self.notifications.push(message);
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send_request(id.clone(), method, params);
        self.read_until_id(&id)
    }

    fn wait_diagnostics(&mut self, uri: &str) -> Vec<Value> {
        loop {
            if let Some(index) = self.notifications.iter().position(|message| {
                message.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                    && message.pointer("/params/uri") == Some(&json!(uri))
            }) {
                let message = self.notifications.remove(index);
                return message
                    .pointer("/params/diagnostics")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
            }
            let message = self.read();
            self.notifications.push(message);
        }
    }

    fn open(&mut self, uri: &str, language: &str, version: i64, text: &str) -> Vec<Value> {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": language, "version": version, "text": text}}),
        );
        self.wait_diagnostics(uri)
    }

    fn close(mut self) {
        drop(self.stdin);
        let status = self.child.wait().expect("wait lsp");
        assert!(status.success(), "lsp server exited with {status}");
    }
}

struct SmpProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    notifications: Vec<Value>,
}

impl SmpProcess {
    fn spawn(language: &str, grammar: &PathBuf, classification: &PathBuf) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
            .arg("smp")
            .arg("--grammar")
            .arg(grammar)
            .arg("--classification")
            .arg(classification)
            .arg("--language")
            .arg(language)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn smp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 0,
            notifications: Vec::new(),
        }
    }

    fn send_line(&mut self, line: &[u8]) {
        self.stdin.write_all(line).expect("write line");
        self.stdin.write_all(b"\n").expect("write newline");
        self.stdin.flush().expect("flush");
    }

    fn send(&mut self, message: &Value) {
        let line = serde_json::to_string(message).expect("serialize");
        self.send_line(line.as_bytes());
    }

    fn read(&mut self) -> Value {
        let mut raw = Vec::new();
        let read = self.stdout.read_until(b'\n', &mut raw).expect("read line");
        assert!(read > 0, "smp server closed unexpectedly");
        serde_json::from_slice(&raw).expect("parse smp message")
    }

    fn send_request(&mut self, id: Value, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn read_until_id(&mut self, id: &Value) -> Value {
        loop {
            let message = self.read();
            if message.get("id") == Some(id) {
                return message;
            }
            self.notifications.push(message);
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send_request(id.clone(), method, params);
        self.read_until_id(&id)
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let response = self.request(method, params);
        assert!(
            response.get("error").is_none(),
            "{method} failed: {response}"
        );
        response.get("result").cloned().unwrap_or(Value::Null)
    }

    fn error_code(&mut self, method: &str, params: Value) -> i64 {
        let response = self.request(method, params);
        response
            .pointer("/error/code")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| panic!("{method} should fail: {response}"))
    }

    fn close(mut self) {
        drop(self.stdin);
        let status = self.child.wait().expect("wait smp");
        assert!(status.success(), "smp server exited with {status}");
    }
}

fn assert_reply_envelope(message: &Value, response: &Value, allowed_codes: &[i64]) {
    assert_eq!(
        response["jsonrpc"],
        json!("2.0"),
        "response envelope: {response}"
    );
    assert_eq!(
        response.get("id"),
        message.get("id"),
        "reply id must match request: {message} => {response}"
    );
    assert!(
        response.get("result").is_some() ^ response.get("error").is_some(),
        "reply must carry exactly one of result/error: {response}"
    );
    if let Some(error) = response.get("error") {
        let code = error["code"].as_i64().expect("integer error code");
        assert!(
            allowed_codes.contains(&code),
            "unexpected error code {code}: {response}"
        );
        assert!(
            error["message"].is_string(),
            "error message must be a string: {response}"
        );
    }
}

fn fuzz_lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

fn fuzz_position(rng: &mut u64) -> Value {
    match fuzz_lcg(rng) % 6 {
        0 => json!({"line": -1, "character": -1}),
        1 => json!({"line": 0, "character": 0}),
        2 => json!({"line": 10_000, "character": 10_000}),
        3 => json!({"line": 0.5, "character": "x"}),
        4 => json!({"line": 0}),
        _ => Value::Null,
    }
}

fn fuzz_range(rng: &mut u64) -> Value {
    match fuzz_lcg(rng) % 6 {
        0 => json!({"start": fuzz_position(rng), "end": fuzz_position(rng)}),
        1 => json!({"start": {"line": 1, "character": 4}, "end": {"line": 0, "character": 0}}),
        2 => {
            json!({"start": {"line": 0, "character": 0}, "end": {"line": 99_999, "character": 99_999}})
        }
        3 => json!({"start": {"line": 0, "character": 0}}),
        4 => Value::Null,
        _ => json!({"start": "x", "end": []}),
    }
}

#[test]
fn lsp_stale_version_change_is_ignored_and_newer_change_applies() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping stale version test: json artifacts missing");
        return;
    };
    let mut lsp = LspProcess::spawn("json", &grammar, &classification);
    let uri = "file:///stale.json";
    let original = "{\"a\": 1}\n";
    assert!(lsp.open(uri, "json", 5, original).is_empty());
    let before = lsp.request(
        "textDocument/semanticTokens/full",
        json!({"textDocument": {"uri": uri}}),
    );
    let result_id = before["result"]["resultId"].clone();
    assert!(result_id.is_string());

    // A stale change (version 3 <= 5) must not roll the document backwards.
    lsp.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": 3},
            "contentChanges": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "text": " "}]
        }),
    );
    assert!(lsp.wait_diagnostics(uri).is_empty());
    let content = lsp.request("workspace/textDocumentContent", json!({"uri": uri}));
    assert_eq!(
        content["result"]["text"],
        json!(original),
        "stale change must not alter the document"
    );
    let after = lsp.request(
        "textDocument/semanticTokens/full",
        json!({"textDocument": {"uri": uri}}),
    );
    assert_eq!(
        after["result"]["resultId"], result_id,
        "stale change must not change the token stream"
    );

    // A newer version applies normally.
    lsp.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": 6},
            "contentChanges": [{"range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 1}}, "text": "\"z\": 0, "}]
        }),
    );
    assert!(lsp.wait_diagnostics(uri).is_empty());
    let updated = lsp.request("workspace/textDocumentContent", json!({"uri": uri}));
    assert_eq!(updated["result"]["text"], json!("{\"z\": 0, \"a\": 1}\n"));
    lsp.close();
}

#[test]
fn lsp_malformed_framing_returns_parse_errors_and_keeps_serving() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping malformed framing test: json artifacts missing");
        return;
    };
    let mut lsp = LspProcess::spawn("json", &grammar, &classification);

    lsp.write_frame(b"{not json");
    let parse_error = lsp.read();
    assert_eq!(parse_error["id"], Value::Null);
    assert_eq!(parse_error["error"]["code"], json!(-32700));

    lsp.write_frame(&[0xff, 0xfe, b'{', b'}']);
    let utf8_error = lsp.read();
    assert_eq!(utf8_error["id"], Value::Null);
    assert_eq!(utf8_error["error"]["code"], json!(-32700));

    // Headers terminated without a Content-Length are a framing error, not EOF.
    write!(lsp.stdin, "Content-Type: application/json\r\n\r\n").unwrap();
    lsp.stdin.flush().unwrap();
    let header_error = lsp.read();
    assert_eq!(header_error["id"], Value::Null);
    assert_eq!(header_error["error"]["code"], json!(-32700));

    // The connection is still usable after every malformed frame.
    let response = lsp.request("workspace/symbol", json!({"query": ""}));
    assert!(
        response["result"].is_array(),
        "server must keep serving: {response}"
    );
    lsp.close();
}

#[test]
fn lsp_invalid_requests_ranges_and_params_are_well_formed() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping invalid request test: json artifacts missing");
        return;
    };
    let mut lsp = LspProcess::spawn("json", &grammar, &classification);
    let uri = "file:///invalid.json";
    let text = "{\"alpha\": [1, 2]}\n";
    assert!(lsp.open(uri, "json", 1, text).is_empty());

    // Non-object and method-less JSON-RPC messages are Invalid Request.
    lsp.send(&json!([1, 2]));
    let array_reply = lsp.read();
    assert_eq!(array_reply["id"], Value::Null);
    assert_eq!(array_reply["error"]["code"], json!(-32600));
    lsp.send(&json!({}));
    let empty_reply = lsp.read();
    assert_eq!(empty_reply["id"], Value::Null);
    assert_eq!(empty_reply["error"]["code"], json!(-32600));
    lsp.send(&json!({"jsonrpc": "2.0", "id": 77}));
    let missing_method = lsp.read();
    assert_eq!(missing_method["id"], json!(77));
    assert_eq!(missing_method["error"]["code"], json!(-32600));

    let unknown = lsp.request("workspace/doesNotExist", json!({}));
    assert_eq!(unknown["error"]["code"], json!(-32601));

    let missing_document = lsp.request("textDocument/semanticTokens/full", json!({}));
    assert_eq!(missing_document["error"]["code"], json!(-32602));

    let null_params = lsp.request("textDocument/hover", Value::Null);
    assert_reply_envelope(
        &json!({"id": null_params["id"]}),
        &null_params,
        &[-32602, -32601],
    );

    let inverted_range = json!({
        "textDocument": {"uri": uri},
        "range": {"start": {"line": 0, "character": 8}, "end": {"line": 0, "character": 1}}
    });
    let inverted = lsp.request("textDocument/semanticTokens/range", inverted_range.clone());
    assert!(
        inverted.get("error").is_none(),
        "inverted range must clamp: {inverted}"
    );
    assert_eq!(inverted["result"]["data"], json!([]));

    let huge_range = json!({
        "textDocument": {"uri": uri},
        "range": {"start": {"line": 999, "character": 999}, "end": {"line": 1000, "character": 0}}
    });
    let huge = lsp.request("textDocument/semanticTokens/range", huge_range);
    assert!(huge.get("error").is_none());
    assert_eq!(huge["result"]["data"].as_array().unwrap().len() % 5, 0);

    let selection = lsp.request(
        "textDocument/selectionRange",
        json!({"textDocument": {"uri": uri}, "positions": [{"line": -1, "character": -1}, {"line": 999, "character": 999}, "junk"]}),
    );
    assert!(selection["result"].is_array());
    let first_selection = &selection["result"][0];
    assert!(first_selection["range"]["start"]["line"].as_u64().is_some());
    assert!(first_selection["parent"].is_object());

    let range_format = lsp.request(
        "textDocument/rangeFormatting",
        json!({
            "textDocument": {"uri": uri},
            "range": {"start": {"line": 5, "character": 5}, "end": {"line": 0, "character": 0}},
            "options": {"tabSize": 2, "insertSpaces": true}
        }),
    );
    assert!(range_format["result"].is_array());

    for position in [
        json!({"line": 999, "character": 999}),
        json!({"line": -1, "character": -1}),
        json!("junk"),
        Value::Null,
    ] {
        let hover = lsp.request(
            "textDocument/hover",
            json!({"textDocument": {"uri": uri}, "position": position}),
        );
        assert!(
            hover.get("error").is_none(),
            "hover with invalid position must not error: {hover}"
        );
    }

    // Malformed content changes must not corrupt the document.
    lsp.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [
                {"range": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 1}}, "text": "y"},
                {"text": 42},
                "not-an-object"
            ]
        }),
    );
    lsp.wait_diagnostics(uri);
    let content = lsp.request("workspace/textDocumentContent", json!({"uri": uri}));
    assert_eq!(content["result"]["text"], json!(text));

    // The server still answers valid requests afterwards.
    let hover = lsp.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 2}}),
    );
    assert!(hover["result"]["contents"]["value"].is_string());
    lsp.close();
}

#[test]
fn lsp_pipelined_requests_are_all_answered() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping pipelined request test: json artifacts missing");
        return;
    };
    let mut lsp = LspProcess::spawn("json", &grammar, &classification);
    let first = "file:///pipe-a.json";
    let second = "file:///pipe-b.json";
    assert!(lsp.open(first, "json", 1, "{\"alpha\": 1}\n").is_empty());
    assert!(lsp
        .open(second, "json", 1, "{\"beta\": [1, 2, 3]}\n")
        .is_empty());

    lsp.send_request(
        json!(100),
        "textDocument/hover",
        json!({"textDocument": {"uri": first}, "position": {"line": 0, "character": 2}}),
    );
    lsp.send_request(
        json!(101),
        "textDocument/semanticTokens/full",
        json!({"textDocument": {"uri": second}}),
    );
    let hover = lsp.read_until_id(&json!(100));
    let tokens = lsp.read_until_id(&json!(101));
    assert!(hover["result"]["contents"]["value"]
        .as_str()
        .unwrap()
        .contains("entity.name.label"));
    assert!(tokens["result"]["data"].as_array().unwrap().len() % 5 == 0);
    assert!(!tokens["result"]["data"].as_array().unwrap().is_empty());
    lsp.close();
}

#[test]
fn smp_stale_change_is_rejected_and_newer_change_applies() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping SMP stale version test: json artifacts missing");
        return;
    };
    let mut smp = SmpProcess::spawn("json", &grammar, &classification);
    smp.result("smp/initialize", json!({}));
    let uri = "file:///stale.json";
    smp.result(
        "smp/open",
        json!({"uri": uri, "text": "{\"a\": 1}\n", "version": 5}),
    );
    let before = smp.result("smp/tokens", json!({"uri": uri}))["textHash"].clone();

    let stale = smp.request(
        "smp/change",
        json!({"uri": uri, "version": 3, "changes": [{"start": 0, "end": 0, "text": " "}]}),
    );
    assert_eq!(
        stale["error"]["code"],
        json!(-32002),
        "stale change must be rejected: {stale}"
    );
    assert!(stale["error"]["message"]
        .as_str()
        .unwrap()
        .contains("stale version"));
    let after_stale = smp.result("smp/tokens", json!({"uri": uri}))["textHash"].clone();
    assert_eq!(
        before, after_stale,
        "stale change must not alter the document"
    );

    // Equal versions are stale too.
    let equal = smp.error_code(
        "smp/change",
        json!({"uri": uri, "version": 5, "changes": [{"start": 0, "end": 0, "text": " "}]}),
    );
    assert_eq!(equal, -32002);

    let changed = smp.result(
        "smp/change",
        json!({"uri": uri, "version": 6, "changes": [{"start": 1, "end": 1, "text": "\"z\": 0, "}]}),
    );
    assert_eq!(changed["version"], 6);
    let after = smp.result("smp/tokens", json!({"uri": uri}));
    let tokens = after["tokens"].as_array().unwrap();
    let reconstructed: String = tokens
        .iter()
        .map(|token| token["text"].as_str().unwrap())
        .collect();
    assert_eq!(reconstructed, "{\"z\": 0, \"a\": 1}\n");
    smp.close();
}

#[test]
fn smp_malformed_transport_and_params_are_well_formed() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping SMP malformed transport test: json artifacts missing");
        return;
    };
    let mut smp = SmpProcess::spawn("json", &grammar, &classification);

    smp.send_line(b"{not json");
    let parse_error = smp.read();
    assert_eq!(parse_error["id"], Value::Null);
    assert_eq!(parse_error["error"]["code"], json!(-32700));

    smp.send_line(&[0xff, 0xfe]);
    let utf8_error = smp.read();
    assert_eq!(utf8_error["id"], Value::Null);
    assert_eq!(utf8_error["error"]["code"], json!(-32700));

    smp.send(&json!([1, 2]));
    let array_reply = smp.read();
    assert_eq!(array_reply["id"], Value::Null);
    assert_eq!(array_reply["error"]["code"], json!(-32600));
    smp.send(&json!({}));
    let empty_reply = smp.read();
    assert_eq!(empty_reply["id"], Value::Null);
    assert_eq!(empty_reply["error"]["code"], json!(-32600));
    smp.send(&json!({"jsonrpc": "2.0", "id": 77}));
    let missing_method = smp.read();
    assert_eq!(missing_method["id"], json!(77));
    assert_eq!(missing_method["error"]["code"], json!(-32600));

    assert_eq!(smp.error_code("smp/doesNotExist", json!({})), -32601);
    assert_eq!(smp.error_code("smp/open", json!({})), -32602);
    let uri = "file:///utf8.json";
    let text = "{\"é\": 1}\n";
    smp.result("smp/open", json!({"uri": uri, "text": text, "version": 1}));
    let before = smp.result("smp/tokens", json!({"uri": uri}))["textHash"].clone();
    assert_eq!(
        smp.error_code("smp/change", json!({"uri": uri, "version": 2})),
        -32602
    );
    assert_eq!(
        smp.error_code(
            "smp/change",
            json!({"uri": uri, "version": 2, "changes": [{"start": 5, "end": 1, "text": "x"}]})
        ),
        -32000
    );
    // Byte range inside the multi-byte character is rejected (invalid edit).
    assert_eq!(
        smp.error_code(
            "smp/change",
            json!({"uri": uri, "version": 2, "changes": [{"start": 2, "end": 3, "text": "x"}]})
        ),
        -32000
    );
    assert_eq!(smp.error_code("smp/batch", json!({})), -32602);
    let after = smp.result("smp/tokens", json!({"uri": uri}))["textHash"].clone();
    assert_eq!(before, after, "rejected edits must not alter the document");

    // Transactional batch rolls back on failure.
    let batch = smp.result(
        "smp/batch",
        json!({
            "transaction": true,
            "requests": [
                {"id": "a", "method": "smp/change", "params": {"uri": uri, "version": 2, "changes": [{"start": 0, "end": 1, "text": "[]"}]}},
                {"id": "b", "method": "smp/nonexistent", "params": {}}
            ]
        }),
    );
    assert_eq!(batch["transaction"], true);
    assert_eq!(batch["committed"], false);
    assert_eq!(batch["results"][1]["ok"], false);
    let after_batch = smp.result("smp/tokens", json!({"uri": uri}))["textHash"].clone();
    assert_eq!(
        before, after_batch,
        "rolled back transaction must not alter the document"
    );
    smp.close();
}

#[test]
fn smp_pipelined_requests_are_all_answered() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping SMP pipelined request test: json artifacts missing");
        return;
    };
    let mut smp = SmpProcess::spawn("json", &grammar, &classification);
    smp.result("smp/initialize", json!({}));
    let first = "file:///pipe-a.json";
    let second = "file:///pipe-b.json";
    smp.result(
        "smp/open",
        json!({"uri": first, "text": "{\"alpha\": 1}\n", "version": 1}),
    );
    smp.result(
        "smp/open",
        json!({"uri": second, "text": "{\"beta\": [1, 2, 3]}\n", "version": 1}),
    );

    smp.send_request(json!(200), "smp/tokens", json!({"uri": first}));
    smp.send_request(
        json!(201),
        "smp/semanticTokens",
        json!({"uri": second, "mode": "full"}),
    );
    let tokens = smp.read_until_id(&json!(200));
    let semantic = smp.read_until_id(&json!(201));
    assert_eq!(tokens["result"]["uri"], json!(first));
    assert_eq!(semantic["result"]["mode"], json!("full"));
    assert_eq!(semantic["result"]["encoding"], json!("utf-16"));
    assert!(semantic["result"]["data"].as_array().unwrap().len() % 5 == 0);
    assert!(!semantic["result"]["data"].as_array().unwrap().is_empty());
    smp.close();
}

#[test]
fn protocol_fuzz_requests_hold_envelopes_and_keep_serving() {
    let Some((grammar, classification)) = language_paths("json") else {
        eprintln!("skipping protocol fuzz test: json artifacts missing");
        return;
    };
    let mut rng = 0x7e57_1234_5678_9abcu64;
    let mut lsp = LspProcess::spawn("json", &grammar, &classification);
    lsp.open("file:///fuzz.json", "json", 1, "{\"alpha\": [1, true]}\n");
    let request_methods = [
        "textDocument/hover",
        "textDocument/completion",
        "textDocument/semanticTokens/full",
        "textDocument/semanticTokens/range",
        "textDocument/semanticTokens/full/delta",
        "textDocument/documentSymbol",
        "textDocument/selectionRange",
        "textDocument/rangeFormatting",
        "textDocument/onTypeFormatting",
        "textDocument/diagnostic",
        "workspace/symbol",
        "workspace/textDocumentContent",
        "workspace/doesNotExist",
    ];
    for index in 1..=80u64 {
        let method = request_methods[(fuzz_lcg(&mut rng) as usize) % request_methods.len()];
        let uri = ["file:///fuzz.json", "file:///missing.json"][(fuzz_lcg(&mut rng) as usize) % 2];
        let params = match fuzz_lcg(&mut rng) % 6 {
            0 => Value::Null,
            1 => json!(42),
            2 => json!({"textDocument": {"uri": uri}, "position": fuzz_position(&mut rng)}),
            3 => json!({"textDocument": {"uri": uri}, "range": fuzz_range(&mut rng)}),
            4 => json!({"textDocument": {"uri": uri}, "positions": [fuzz_position(&mut rng)]}),
            _ => {
                json!({"uri": uri, "query": "a", "ch": "}", "options": {"tabSize": 2, "insertSpaces": true}})
            }
        };
        lsp.send_request(json!(index), method, params);
        let reply = lsp.read_until_id(&json!(index));
        assert_reply_envelope(&json!({"id": index}), &reply, &[-32601, -32602]);
    }
    let alive = lsp.request("workspace/symbol", json!({"query": "alpha"}));
    assert!(alive["result"].is_array());
    lsp.close();

    let mut smp = SmpProcess::spawn("json", &grammar, &classification);
    smp.result("smp/initialize", json!({}));
    smp.result(
        "smp/open",
        json!({"uri": "file:///fuzz.json", "text": "{\"alpha\": [1, true]}\n", "version": 1}),
    );
    let dispatch_methods = [
        "smp/model",
        "smp/queries",
        "smp/tokens",
        "smp/semanticTokens",
        "smp/cst",
        "smp/diagnostics",
        "smp/hover",
        "smp/symbols",
        "smp/workspaceSymbols",
        "smp/references",
        "smp/rename",
        "smp/format",
        "smp/diff",
        "smp/doesNotExist",
    ];
    let mut rng = 0xfeed_face_dead_beefu64;
    for index in 1..=80u64 {
        let method = dispatch_methods[(fuzz_lcg(&mut rng) as usize) % dispatch_methods.len()];
        let uri = ["file:///fuzz.json", "file:///missing.json"][(fuzz_lcg(&mut rng) as usize) % 2];
        let params = match fuzz_lcg(&mut rng) % 6 {
            0 => Value::Null,
            1 => json!(42),
            2 => json!({"uri": uri, "offset": 99_999}),
            3 => json!({"uri": uri, "range": {"start": 999, "end": 0}}),
            4 => {
                json!({"uri": uri, "mode": "range", "range": {"start": 99, "end": 0}, "encoding": "utf-7"})
            }
            _ => json!({"uri": uri, "mode": "delta", "previous": [1, "x", null]}),
        };
        smp.send_request(json!(index), method, params);
        let reply = smp.read_until_id(&json!(index));
        assert_reply_envelope(
            &json!({"id": index}),
            &reply,
            &[-32601, -32602, -32000, -32001, -32002],
        );
    }
    let alive = smp.result("smp/queries", json!({}));
    assert!(alive.is_object());
    smp.close();
}

fn assert_smp_language_workload(
    language: &str,
    grammar: &PathBuf,
    classification: &PathBuf,
    text: &str,
    roles: &[&str],
    embedded: &[&str],
) {
    let mut smp = SmpProcess::spawn(language, grammar, classification);
    smp.result("smp/initialize", json!({}));
    let uri = format!("file:///sample.{language}");
    let opened = smp.result("smp/open", json!({"uri": uri, "text": text, "version": 1}));
    assert_eq!(
        opened["diagnostics"],
        json!([]),
        "{language}: valid sample must not produce diagnostics"
    );
    let tokens = smp.result("smp/tokens", json!({"uri": uri}));
    let items = tokens["tokens"].as_array().unwrap();
    assert!(
        !items.is_empty(),
        "{language}: token stream must not be empty"
    );
    let reconstructed: String = items
        .iter()
        .map(|token| token["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        reconstructed, text,
        "{language}: token stream must be lossless"
    );
    for role in roles {
        assert!(
            items.iter().any(|token| token["role"] == json!(role)),
            "{language}: expected role {role} in token stream"
        );
    }
    for embedded_language in embedded {
        assert!(
            items
                .iter()
                .any(|token| token["language"] == json!(embedded_language)),
            "{language}: expected embedded language {embedded_language}"
        );
    }
    let cst = smp.result("smp/cst", json!({"uri": uri}));
    assert_eq!(
        cst["complete"],
        json!(true),
        "{language}: CST must be complete"
    );
    assert_eq!(
        cst["reconstructs"],
        json!(true),
        "{language}: CST must reconstruct input"
    );

    // Stale change rejection holds for every language kind.
    smp.send_request(
        json!(900),
        "smp/change",
        json!({"uri": uri, "version": 0, "changes": [{"start": 0, "end": 0, "text": " "}]}),
    );
    let stale = smp.read_until_id(&json!(900));
    assert_eq!(
        stale["error"]["code"],
        json!(-32002),
        "{language}: stale change: {stale}"
    );
    smp.result("smp/shutdown", json!({}));
    smp.close();
}

#[test]
fn embedded_delegate_and_literate_languages_support_smp_workloads() {
    // (language, kind, sample, required roles, embedded languages)
    let cases = [
        (
            "markdown",
            "embedded",
            "```json\r\n{\"a\": \"x\"}\r\n```\r\n\r\n# Title\r\n\r\nA paragraph.\r\n",
            vec!["markup.heading", "string.quoted.double"],
            vec!["json"],
        ),
        (
            "html_mako",
            "delegate",
            "<div>${x}</div>\r\n% y = 1\r\n",
            vec!["entity.name.tag", "comment.preprocessor"],
            vec![],
        ),
        (
            "literate_agda",
            "literate",
            "\\section{Intro}\r\n\\begin{code}\r\nmodule Foo where\r\nf : Nat -> Nat\r\nf n = n\r\n\\end{code}\r\n",
            vec!["keyword", "keyword.reserved"],
            vec![],
        ),
    ];
    let mut exercised = 0;
    for (language, kind, sample, roles, embedded) in cases {
        let Some((grammar, classification)) = language_paths(language) else {
            eprintln!("skipping {kind} language {language}: artifacts missing");
            continue;
        };
        assert_smp_language_workload(
            language,
            &grammar,
            &classification,
            sample,
            &roles,
            &embedded,
        );
        exercised += 1;
    }
    assert!(
        exercised > 0,
        "at least one embedded/delegate/literate language must be exercised"
    );
}
