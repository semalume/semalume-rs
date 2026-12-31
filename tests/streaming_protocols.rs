use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use semalume::smp::SmpServer;
use semalume::{IncrementalEngine, Lexicon};
use serde_json::{json, Value};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn json_artifacts() -> Option<(PathBuf, PathBuf)> {
    let dir = root().join("build/artifacts/languages/json");
    let grammar = dir.join("json.parg.json");
    let classification = dir.join("json.smls.json");
    if grammar.is_file() && classification.is_file() {
        Some((grammar, classification))
    } else {
        eprintln!("skipping streaming protocol test: json artifacts not present");
        None
    }
}

fn lexicon() -> Option<Lexicon> {
    let (grammar, classification) = json_artifacts()?;
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language("json", &grammar, &classification)
        .expect("load json");
    Some(lexicon)
}

fn run_cli(args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
        .args(args)
        .output()
        .expect("run semalume-rs");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[test]
fn cli_stream_replays_chunks_to_the_full_token_stream() {
    let Some((grammar, classification)) = json_artifacts() else {
        return;
    };
    let input = std::env::temp_dir().join(format!(
        "semalume-stream-{}.json",
        std::process::id()
    ));
    let text = "{\n  \"alpha\": [1, 2, 3],\n  \"flag\": true,\n  \"s\": \"café 😀\"\n}\n";
    std::fs::write(&input, text).expect("write input");
    let grammar = grammar.to_str().unwrap();
    let classification = classification.to_str().unwrap();
    let input_path = input.to_str().unwrap();
    let (ok, stdout, stderr) = run_cli(&[
        "stream",
        "--grammar",
        grammar,
        "--classification",
        classification,
        "--input",
        input_path,
        "--chunk-size",
        "7",
    ]);
    assert!(ok, "stream failed: {stderr}");
    let result: Value = serde_json::from_str(&stdout).expect("stream JSON");
    assert_eq!(result["kind"], "semalume.stream-result");
    assert_eq!(result["schema_version"], "1.0.0");
    assert_eq!(result["language"], "json");
    assert!(result["chunks"].as_u64().unwrap() > 1);
    assert_eq!(
        result["updates"].as_array().unwrap().len() as u64,
        result["chunks"].as_u64().unwrap()
    );
    assert_eq!(result["state"]["started"], true);
    assert_eq!(result["checkpoint"]["text"], text);
    assert_eq!(result["state"]["byte_length"], text.len());

    let (ok, full_stdout, full_stderr) = run_cli(&[
        "tokenize",
        "--grammar",
        grammar,
        "--classification",
        classification,
        "--input",
        input_path,
    ]);
    assert!(ok, "tokenize failed: {full_stderr}");
    let full: Value = serde_json::from_str(&full_stdout).expect("tokenize JSON");
    assert_eq!(result["tokens"], full);
    let _ = std::fs::remove_file(&input);
}

struct McpChild {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpChild {
    fn spawn(grammar: &PathBuf, classification: &PathBuf) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
            .arg("mcp")
            .arg("--grammar")
            .arg(grammar)
            .arg("--classification")
            .arg(classification)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 0,
        }
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        });
        writeln!(self.stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(line.trim()).expect("mcp response");
        assert_eq!(response["id"], json!(id), "unexpected response: {response}");
        assert!(
            response.get("error").is_none(),
            "tool {name} returned error: {response}"
        );
        response["result"]["structuredContent"].clone()
    }

    fn close(mut self) {
        drop(self.stdin);
        let status = self.child.wait().expect("wait mcp");
        assert!(status.success());
    }
}

#[test]
fn mcp_stream_tool_matches_full_tokenize() {
    let Some((grammar, classification)) = json_artifacts() else {
        return;
    };
    let mut client = McpChild::spawn(&grammar, &classification);
    let chunks = ["{\"alpha", "\": [1,", " \"x\": \"é😀\"]", ", \"ok\": true}", "\n"];
    let stream = client.call_tool(
        "stream",
        json!({"chunks": chunks}),
    );
    assert_eq!(stream["kind"], "semalume.stream-result");
    assert_eq!(stream["updates"].as_array().unwrap().len(), 5);
    assert_eq!(stream["state"]["started"], true);
    assert!(stream["semanticTokens"]["data"].as_array().unwrap().len() >= 5);
    let text = chunks.concat();
    let full = client.call_tool("tokenize", json!({"input": text}));
    assert_eq!(stream["tokens"], full);
    client.close();
}

#[test]
fn smp_stream_appends_chunks_and_exposes_semantic_tokens() {
    let Some(lexicon) = lexicon() else {
        return;
    };
    let engine = IncrementalEngine::new(lexicon, "json", None);
    let mut server = SmpServer::new(engine, "json", None, None, None, None);
    let responses = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "smp/stream",
        "params": {
            "uri": "file:///stream.json",
            "chunks": ["{\"a\":", " [1,", " 2]}", "\n"],
        },
    }));
    let response = responses
        .into_iter()
        .find(|message| message.get("id") == Some(&json!(1)))
        .expect("smp response");
    let result = response.get("result").expect("smp result");
    assert_eq!(result["kind"], "semalume.stream-result");
    assert_eq!(result["updates"].as_array().unwrap().len(), 4);
    assert_eq!(result["state"]["started"], true);
    assert!(result["semanticTokens"]["data"].as_array().unwrap().len() >= 5);
    assert!(result["mode"].is_string());

    let token_responses = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "smp/semanticTokens",
        "params": {"uri": "file:///stream.json"},
    }));
    let token_result = token_responses
        .into_iter()
        .find(|message| message.get("id") == Some(&json!(2)))
        .and_then(|message| message.get("result").cloned())
        .expect("semantic tokens response");
    assert_eq!(
        token_result["data"],
        result["semanticTokens"]["data"]
    );
    assert_eq!(token_result["resultId"], result["semanticTokens"]["resultId"]);
}

struct LspChild {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl LspChild {
    fn spawn(grammar: &PathBuf, classification: &PathBuf) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
            .arg("lsp")
            .arg("--grammar")
            .arg(grammar)
            .arg("--classification")
            .arg(classification)
            .arg("--language")
            .arg("json")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lsp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, message: &Value) {
        let body = serde_json::to_string(message).unwrap();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let mut length = None;
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).unwrap();
            assert!(read > 0, "lsp closed stdout");
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                length = Some(rest.trim().parse::<usize>().unwrap());
            }
        }
        let length = length.expect("Content-Length header");
        let mut buffer = vec![0u8; length];
        self.stdout.read_exact(&mut buffer).unwrap();
        serde_json::from_slice(&buffer).expect("parse lsp message")
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        loop {
            let message = self.read();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    fn close(mut self) {
        drop(self.stdin);
        let status = self.child.wait().expect("wait lsp");
        assert!(status.success());
    }
}

#[test]
fn lsp_stream_request_updates_document_and_returns_semantic_tokens() {
    let Some((grammar, classification)) = json_artifacts() else {
        return;
    };
    let mut lsp = LspChild::spawn(&grammar, &classification);
    let init = lsp.request(
        1,
        "initialize",
        json!({"capabilities": {"experimental": {"semalume": {"lsp319": true}}}}),
    );
    assert_eq!(
        init["result"]["capabilities"]["experimental"]["semalume"]["streamingSemanticTokens"]
            ["chunks"],
        true
    );
    let stream = lsp.request(
        2,
        "semalume/stream",
        json!({
            "textDocument": {"uri": "file:///stream.json"},
            "chunks": ["{\"a\":", " [1,", " 2]}", "\n"],
        }),
    );
    assert!(stream.get("error").is_none(), "stream failed: {stream}");
    let result = &stream["result"];
    assert_eq!(result["kind"], "semalume.stream-result");
    assert_eq!(result["updates"].as_array().unwrap().len(), 4);
    assert_eq!(result["state"]["started"], true);
    assert_eq!(result["checkpoint"]["text"], "{\"a\": [1, 2]}\n");
    assert!(result["semanticTokens"]["data"].as_array().unwrap().len() >= 5);

    let full = lsp.request(
        3,
        "textDocument/semanticTokens/full",
        json!({"textDocument": {"uri": "file:///stream.json"}}),
    );
    assert_eq!(full["result"]["data"], result["semanticTokens"]["data"]);
    lsp.close();
}
