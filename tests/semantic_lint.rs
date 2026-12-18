use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use semalume::semantic_lint::path_matches;
use semalume::smp::SmpServer;
use semalume::{IncrementalEngine, Lexicon, SemanticLintArtifact, TextChange};
use serde_json::{json, Value};

fn languages_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("build")
        .join("artifacts")
        .join("languages")
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn lint_json() -> String {
    std::fs::read_to_string(fixture("express.smll.json")).expect("read lint fixture")
}

fn cases() -> Vec<Value> {
    let parsed: Value = serde_json::from_str(
        &std::fs::read_to_string(fixture("express-semantic-cases.json"))
            .expect("read semantic cases"),
    )
    .expect("parse semantic cases");
    parsed["cases"].as_array().cloned().unwrap_or_default()
}

fn express_lexicon(with_lint: bool) -> Lexicon {
    let dir = languages_dir().join("express");
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language(
            "express",
            &dir.join("express.parg.json"),
            &dir.join("express.smls.json"),
        )
        .expect("load express language");
    if with_lint {
        lexicon
            .load_semantic_lint_from_json("express", &lint_json())
            .expect("load semantic lint");
    }
    lexicon
}

fn expected_pairs(case: &Value) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = case["expect"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            (
                entry["code"].as_str().unwrap_or("").to_string(),
                entry["severity"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    pairs.sort();
    pairs
}

fn pairs_from_json(items: &[Value]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = items
        .iter()
        .map(|item| {
            (
                item["code"].as_str().unwrap_or("").to_string(),
                item["severity"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    pairs.sort();
    pairs
}

fn pairs_from_lsp(items: &[Value]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = items
        .iter()
        .map(|item| {
            let severity = match item["severity"].as_u64().unwrap_or(2) {
                1 => "error",
                3 => "info",
                _ => "warning",
            };
            (
                item["code"].as_str().unwrap_or("").to_string(),
                severity.to_string(),
            )
        })
        .collect();
    pairs.sort();
    pairs
}

fn pairs_from_lint(items: &[semalume::LintDiagnostic]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = items
        .iter()
        .map(|item| (item.code.clone(), item.severity.clone()))
        .collect();
    pairs.sort();
    pairs
}

#[test]
fn evaluator_matches_documented_codes_for_all_cases() {
    let artifact = SemanticLintArtifact::from_json(&lint_json()).expect("load lint artifact");
    let mut engine = IncrementalEngine::new(express_lexicon(true), "express", None);
    let mut saw_clean = false;
    for (index, case) in cases().iter().enumerate() {
        let name = case["name"].as_str().unwrap_or("");
        let input = case["input"].as_str().unwrap_or("");
        let uri = format!("file:///case-{index}.exp");
        engine.open(&uri, 1, input).expect("open case");
        let expected = expected_pairs(case);
        if name == "clean_document" {
            saw_clean = true;
            assert!(expected.is_empty());
        }

        let semantic = engine.semantic_diagnostics(&uri);
        assert_eq!(
            pairs_from_lint(&semantic),
            expected,
            "semantic diagnostics mismatch for {name}: {semantic:?}"
        );
        for diagnostic in &semantic {
            assert_eq!(diagnostic.rule, diagnostic.code);
            assert!(diagnostic.end > diagnostic.start, "{name}: empty range");
            assert!(!diagnostic.message.is_empty());
            assert!(!diagnostic.severity.is_empty());
        }

        let merged = engine.diagnostics(&uri);
        assert_eq!(
            pairs_from_json(&merged.iter().map(|item| item.to_value()).collect::<Vec<_>>()),
            expected,
            "merged diagnostics mismatch for {name}"
        );
        for diagnostic in &merged {
            if diagnostic.rule.is_some() {
                assert!(diagnostic.end_offset.is_some());
                assert!(diagnostic.line.is_some());
                assert!(diagnostic.end_line.is_some());
            }
        }

        let snapshot = engine.document(&uri).unwrap().clone();
        let cst = engine.ensure_cst(&uri).expect("cst");
        let direct = artifact.evaluate(&cst, &snapshot.text);
        assert_eq!(pairs_from_lint(&direct), expected, "direct evaluator mismatch for {name}");
    }
    assert!(saw_clean, "fixture must include a clean document");
}

#[test]
fn clean_document_without_lint_profile_has_no_semantic_diagnostics() {
    let mut engine = IncrementalEngine::new(express_lexicon(false), "express", None);
    let clean = cases()
        .into_iter()
        .find(|case| case["name"] == "clean_document")
        .expect("clean case");
    let input = clean["input"].as_str().unwrap();
    engine.open("file:///clean.exp", 1, input).expect("open clean");
    assert!(engine.semantic_diagnostics("file:///clean.exp").is_empty());
    assert!(engine.diagnostics("file:///clean.exp").is_empty());
}

#[test]
fn incremental_edits_recompute_semantic_diagnostics() {
    let mut engine = IncrementalEngine::new(express_lexicon(true), "express", None);
    let base = "SCHEMA s;\nENTITY dup;\nEND_ENTITY;\nEND_SCHEMA;\n";
    let uri = "file:///edit.exp";
    engine.open(uri, 1, base).expect("open");
    assert!(engine.semantic_diagnostics(uri).is_empty());

    let insert_at = base.find("END_SCHEMA").unwrap();
    engine
        .change(
            uri,
            2,
            &[TextChange {
                start: insert_at,
                end: insert_at,
                text: "ENTITY DUP;\nEND_ENTITY;\n".to_string(),
            }],
        )
        .expect("change add duplicate");
    let codes: Vec<String> = engine
        .semantic_diagnostics(uri)
        .into_iter()
        .map(|item| item.code)
        .collect();
    assert_eq!(codes, vec!["check_duplicate_declaration".to_string()]);

    engine
        .change(
            uri,
            3,
            &[TextChange {
                start: insert_at,
                end: insert_at + "ENTITY DUP;\nEND_ENTITY;\n".len(),
                text: String::new(),
            }],
        )
        .expect("change remove duplicate");
    assert!(engine.semantic_diagnostics(uri).is_empty());
    assert!(engine.diagnostics(uri).is_empty());
}

#[test]
fn smp_surface_reports_declarative_semantic_diagnostics() {
    let lexicon = express_lexicon(true);
    let engine = IncrementalEngine::new(lexicon, "express", None);
    let mut server = SmpServer::new(engine, "express", None, None, None, None);
    fn call(server: &mut SmpServer, method: &str, params: Value) -> Value {
        let responses = server.handle(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params
        }));
        responses
            .into_iter()
            .find(|message| message.get("id") == Some(&json!(1)))
            .expect("response")
            .get("result")
            .cloned()
            .unwrap_or(Value::Null)
    }
    let init = call(&mut server, "smp/initialize", json!({}));
    assert_eq!(init["capabilities"]["semanticLint"], true);

    for (index, case) in cases().iter().enumerate() {
        let name = case["name"].as_str().unwrap_or("");
        let input = case["input"].as_str().unwrap_or("");
        let uri = format!("file:///smp-{index}.exp");
        let opened = call(&mut server, "smp/open", json!({"uri": uri, "text": input, "version": 1}));
        let diagnostics = opened["diagnostics"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            pairs_from_json(&diagnostics),
            expected_pairs(case),
            "smp/open mismatch for {name}: {opened}"
        );
        for diagnostic in &diagnostics {
            assert_eq!(diagnostic["rule"], diagnostic["code"]);
            assert_eq!(diagnostic["start"], diagnostic["offset"]);
            assert_eq!(diagnostic["end"], diagnostic["endOffset"]);
            assert!(diagnostic["endOffset"].as_u64().unwrap() > diagnostic["offset"].as_u64().unwrap());
        }
        let fetched = call(&mut server, "smp/diagnostics", json!({"uri": uri}));
        assert_eq!(
            pairs_from_json(fetched["diagnostics"].as_array().unwrap()),
            expected_pairs(case),
            "smp/diagnostics mismatch for {name}"
        );
    }
    let model = call(&mut server, "smp/model", json!({}));
    assert_eq!(model["semanticLint"]["language"], "express");
    assert!(model["semanticLint"]["rules"].as_u64().unwrap() >= 10);
    assert!(model["semanticLint"]["checksum"].as_str().unwrap().starts_with("sha256:"));
}

struct LspProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl LspProcess {
    fn new() -> Self {
        let dir = languages_dir().join("express");
        let mut child = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
            .arg("lsp")
            .arg("--grammar")
            .arg(dir.join("express.parg.json"))
            .arg("--classification")
            .arg(dir.join("express.smls.json"))
            .arg("--lint")
            .arg(fixture("express.smll.json"))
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
        };
        let init = process.request(
            "initialize",
            json!({"capabilities": {"general": {"positionEncodings": ["utf-16"]}}}),
        );
        assert_eq!(init["serverInfo"]["name"], "semalume-rs");
        process.notify("initialized", json!({}));
        process
    }

    fn send(&mut self, message: Value) {
        let body = serde_json::to_string(&message).unwrap();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let mut length = None;
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).expect("read header");
            assert!(read > 0, "lsp server closed");
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                length = Some(rest.trim().parse::<usize>().expect("length"));
            }
        }
        let length = length.expect("Content-Length");
        let mut buffer = vec![0u8; length];
        self.stdout.read_exact(&mut buffer).expect("read body");
        serde_json::from_slice(&buffer).expect("parse lsp message")
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.read();
            if message.get("id") == Some(&json!(id)) {
                return message.get("result").cloned().unwrap_or(Value::Null);
            }
        }
    }

    fn wait_diagnostics(&mut self, uri: &str) -> Vec<Value> {
        loop {
            let message = self.read();
            if message.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                && message.pointer("/params/uri") == Some(&json!(uri))
            {
                return message
                    .pointer("/params/diagnostics")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
            }
        }
    }
}

#[test]
fn lsp_surface_pushes_and_pulls_semantic_diagnostics() {
    let mut lsp = LspProcess::new();
    let cases = cases();
    let bad = cases
        .iter()
        .find(|case| case["name"] == "duplicate_declaration")
        .expect("duplicate case");
    let clean = cases
        .iter()
        .find(|case| case["name"] == "clean_document")
        .expect("clean case");

    let bad_uri = "file:///lsp-bad.exp";
    lsp.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": bad_uri, "languageId": "express", "version": 1, "text": bad["input"]}}),
    );
    let diagnostics = lsp.wait_diagnostics(bad_uri);
    assert_eq!(pairs_from_lsp(&diagnostics), expected_pairs(bad));
    for item in &diagnostics {
        assert_eq!(item["source"], "semalume");
        assert_eq!(item["data"]["rule"], item["code"]);
        assert!(item["range"]["start"]["line"].is_u64());
        assert!(item["range"]["end"]["line"].is_u64());
    }

    let pulled = lsp.request(
        "textDocument/diagnostic",
        json!({"textDocument": {"uri": bad_uri}}),
    );
    let pulled_items = pulled["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(pairs_from_lsp(&pulled_items), expected_pairs(bad));

    let clean_uri = "file:///lsp-clean.exp";
    lsp.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": clean_uri, "languageId": "express", "version": 1, "text": clean["input"]}}),
    );
    assert!(lsp.wait_diagnostics(clean_uri).is_empty());
    let pulled_clean = lsp.request(
        "textDocument/diagnostic",
        json!({"textDocument": {"uri": clean_uri}}),
    );
    assert_eq!(pulled_clean["items"].as_array().map(|items| items.len()), Some(0));

    drop(lsp.stdin);
    let _ = lsp.child.wait();
}

#[test]
fn cli_lint_command_emits_structured_diagnostics() {
    let dir = languages_dir().join("express");
    let cases = cases();
    let bad = cases
        .iter()
        .find(|case| case["name"] == "subtype_cycle")
        .expect("cycle case");
    let clean = cases
        .iter()
        .find(|case| case["name"] == "clean_document")
        .expect("clean case");
    for (label, case) in [("bad", bad), ("clean", clean)] {
        let input_path = std::env::temp_dir().join(format!(
            "semalume-lint-test-{}-{}.exp",
            std::process::id(),
            label
        ));
        std::fs::write(&input_path, case["input"].as_str().unwrap()).expect("write input");
        let output = Command::new(env!("CARGO_BIN_EXE_semalume-rs"))
            .arg("lint")
            .arg("--grammar")
            .arg(dir.join("express.parg.json"))
            .arg("--classification")
            .arg(dir.join("express.smls.json"))
            .arg("--lint")
            .arg(fixture("express.smll.json"))
            .arg("--input")
            .arg(&input_path)
            .output()
            .expect("run lint");
        let _ = std::fs::remove_file(&input_path);
        assert!(output.status.success(), "lint failed: {}", String::from_utf8_lossy(&output.stderr));
        let payload: Value = serde_json::from_slice(&output.stdout).expect("parse lint json");
        assert_eq!(payload["kind"], "semalume.lint-result");
        assert_eq!(payload["language"], "express");
        let diagnostics = payload["diagnostics"].as_array().cloned().unwrap_or_default();
        assert_eq!(pairs_from_json(&diagnostics), expected_pairs(case), "{label}");
        for diagnostic in &diagnostics {
            assert_eq!(diagnostic["rule"], diagnostic["code"]);
            assert_eq!(diagnostic["start"], diagnostic["offset"]);
            assert_eq!(diagnostic["end"], diagnostic["endOffset"]);
            assert!(!diagnostic["message"].as_str().unwrap_or("").is_empty());
        }
    }
}

#[test]
fn path_glob_matching_and_artifact_validation() {
    assert!(path_matches(
        "**.entityDecl.entityHead.entityId.**",
        "syntax.schemaDecl.schemaDecl.schemaBody.schemaBodyDeclaration.schemaBodyDeclaration.declaration.entityDecl.entityHead.entityId.simpleId_entityId.entityId_str"
    ));
    assert!(path_matches("a.*.c", "a.b.c"));
    assert!(!path_matches("a.*.c", "a.b.d.c"));
    assert!(path_matches("**.c", "c"));
    assert!(path_matches("a.**", "a"));
    assert!(!path_matches("**.entityDecl.entityHead.entityId.**", "syntax.entityDecl.entityHead.subsuper.entityId.x"));

    let mut value: Value = serde_json::from_str(&lint_json()).unwrap();
    value["kind"] = json!("semalume.semantics");
    assert!(SemanticLintArtifact::from_json(&value.to_string()).is_err());
    let mut value: Value = serde_json::from_str(&lint_json()).unwrap();
    value["checksum"] = json!("sha256:0000000000000000000000000000000000000000000000000000000000000000");
    assert!(SemanticLintArtifact::from_json(&value.to_string()).is_err());
    let mut value: Value = serde_json::from_str(&lint_json()).unwrap();
    value["rules"][0]["severity"] = json!("fatal");
    let repaired = semalume::canonical::checksum(&value, &["checksum"]);
    value["checksum"] = json!(repaired);
    assert!(SemanticLintArtifact::from_json(&value.to_string()).is_err());
}
