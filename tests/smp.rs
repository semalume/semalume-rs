use std::path::PathBuf;

use semalume::format::FormattingModel;
use semalume::smp::SmpServer;
use semalume::{IncrementalEngine, Lexicon, ThemeArtifact, Vocabulary};
use serde_json::{json, Value};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn server() -> SmpServer {
    let dir = root().join("build/artifacts/languages/json");
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language("json", &dir.join("json.parg.json"), &dir.join("json.smls.json"))
        .unwrap();
    let engine = IncrementalEngine::new(lexicon, "json", None);
    let vocabulary =
        Vocabulary::load(&root().join("grammars/vocabulary/semalume-vocabulary.json")).unwrap();
    let theme = ThemeArtifact::load(
        &root().join("build/artifacts/themes/example-flavor.smlt.json"),
    )
    .unwrap();
    let model = FormattingModel::load(
        &root().join("build/artifacts/formatting/json.smlf.json"),
    )
    .unwrap();
    SmpServer::new(
        engine,
        "json",
        Some(vocabulary),
        Some(theme),
        None,
        Some(model),
    )
}

fn call(server: &mut SmpServer, method: &str, params: Value) -> Vec<Value> {
    server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params
    }))
}

fn result(server: &mut SmpServer, method: &str, params: Value) -> Value {
    let responses = call(server, method, params);
    let response = responses
        .into_iter()
        .find(|message| message.get("id") == Some(&json!(1)))
        .expect("response for id 1");
    if let Some(error) = response.get("error") {
        panic!("{method} failed: {error}");
    }
    response.get("result").cloned().unwrap_or(Value::Null)
}

fn error_code(server: &mut SmpServer, method: &str, params: Value) -> i64 {
    let responses = call(server, method, params);
    responses
        .into_iter()
        .find(|message| message.get("id") == Some(&json!(1)))
        .and_then(|message| message.pointer("/error/code").and_then(Value::as_i64))
        .unwrap_or(0)
}

const DOC: &str = "{\n  \"k\": [1, 2],\n  \"m\": true\n}\n";

#[test]
fn initialize_and_model_graph() {
    let mut server = server();
    let init = result(&mut server, "smp/initialize", json!({}));
    assert_eq!(init["protocol"], "smp");
    assert_eq!(init["capabilities"]["transactions"], true);
    assert_eq!(init["capabilities"]["subscribe"], true);
    assert_eq!(init["capabilities"]["diff"], true);
    assert_eq!(init["capabilities"]["positionEncodings"][1], "utf-16");
    let model = result(&mut server, "smp/model", json!({}));
    assert_eq!(model["language"], "json");
    assert_eq!(model["artifact"]["language"], "json");
    assert!(model["dependencies"].as_array().unwrap().iter().any(|dep| dep["query"] == "tokens"));
    assert_eq!(model["theme"]["id"], "example-flavor");
    assert!(model["profile"].is_null());
    let queries = result(&mut server, "smp/queries", json!({}));
    assert!(queries["revision"].as_u64().unwrap() >= 1);
}

#[test]
fn open_tokens_cst_hover_symbols_diagnostics() {
    let mut server = server();
    let opened = result(
        &mut server,
        "smp/open",
        json!({"uri": "file:///a.json", "text": DOC, "version": 1}),
    );
    assert_eq!(opened["version"], 1);
    assert_eq!(opened["mode"], "full");
    assert!(opened["tokens"].as_u64().unwrap() > 0);
    assert_eq!(opened["diagnostics"].as_array().unwrap().len(), 0);

    let tokens = result(&mut server, "smp/tokens", json!({"uri": "file:///a.json"}));
    assert!(!tokens["tokens"].as_array().unwrap().is_empty());
    assert_of_multiples_of_five(&tokens["semantic"]["data"]);
    assert!(tokens["semantic"]["resultId"].as_str().unwrap().contains(":utf-16"));

    let range = result(
        &mut server,
        "smp/tokens",
        json!({"uri": "file:///a.json", "range": {"start": 0, "end": 10}}),
    );
    assert!(range["tokens"].as_array().unwrap().len() < tokens["tokens"].as_array().unwrap().len());
    assert_of_multiples_of_five(&range["semantic"]["data"]);

    let cst = result(&mut server, "smp/cst", json!({"uri": "file:///a.json"}));
    assert_eq!(cst["complete"], true);
    assert_eq!(cst["reconstructs"], true);
    assert!(cst["nodeCount"].as_u64().unwrap() > 0);
    assert!(cst["nodeKinds"].as_array().unwrap().iter().any(|kind| kind == "key_string"));

    let key_offset = DOC.find("\"k\"").unwrap() as u64 + 1;
    let node_at = result(
        &mut server,
        "smp/cst",
        json!({"uri": "file:///a.json", "query": "nodeAt", "offset": key_offset}),
    );
    assert_eq!(node_at["text"], "\"k\"");
    assert!(node_at["node"]["path"].as_str().unwrap().contains("key_string"));

    let leaves = result(&mut server, "smp/cst", json!({"uri": "file:///a.json", "query": "leaves"}));
    let first = &leaves["leaves"][0];
    assert_eq!(first["start"], 0);
    assert!(first["end"].as_u64().unwrap() > 0);

    let hover = result(
        &mut server,
        "smp/hover",
        json!({"uri": "file:///a.json", "offset": key_offset}),
    );
    assert!(hover["markdown"].as_str().unwrap().contains("entity.name.label"));

    let symbols = result(&mut server, "smp/symbols", json!({"uri": "file:///a.json"}));
    assert!(symbols["symbols"].as_array().unwrap().iter().any(|symbol| symbol["name"] == "\"k\""));

    let diagnostics = result(&mut server, "smp/diagnostics", json!({"uri": "file:///a.json"}));
    assert_eq!(diagnostics["diagnostics"].as_array().unwrap().len(), 0);
}

fn assert_of_multiples_of_five(value: &Value) {
    let data = value.as_array().unwrap();
    assert!(!data.is_empty());
    assert_eq!(data.len() % 5, 0);
}

#[test]
fn change_delta_diff_and_semantic_tokens() {
    let mut server = server();
    result(
        &mut server,
        "smp/open",
        json!({"uri": "file:///a.json", "text": DOC, "version": 1}),
    );
    let before = result(
        &mut server,
        "smp/semanticTokens",
        json!({"uri": "file:///a.json", "mode": "full"}),
    );
    let previous: Vec<u64> = before["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_u64().unwrap())
        .collect();
    let insert_at = DOC.find(']').unwrap() as u64;
    let changed = result(
        &mut server,
        "smp/change",
        json!({
            "uri": "file:///a.json",
            "version": 2,
            "changes": [{"start": insert_at, "end": insert_at, "text": ", 3"}]
        }),
    );
    assert_eq!(changed["version"], 2);
    assert_eq!(changed["diagnostics"].as_array().unwrap().len(), 0);
    assert!(changed["semanticTokens"]["resultId"].as_str().unwrap() != before["resultId"].as_str().unwrap());
    assert!(!changed["semanticTokens"]["edits"].as_array().unwrap().is_empty());

    let delta = result(
        &mut server,
        "smp/semanticTokens",
        json!({"uri": "file:///a.json", "mode": "delta", "previous": previous}),
    );
    assert!(!delta["edits"].as_array().unwrap().is_empty());
    let range = result(
        &mut server,
        "smp/semanticTokens",
        json!({"uri": "file:///a.json", "mode": "range", "range": {"start": 0, "end": 8}}),
    );
    assert_of_multiples_of_five(&range["data"]);

    let diff = result(
        &mut server,
        "smp/diff",
        json!({"uri": "file:///a.json", "fromVersion": 1}),
    );
    assert_eq!(diff["textChanged"], true);
    assert_eq!(diff["span"]["start"], insert_at);
    assert!(!diff["semanticTokenEdits"].as_array().unwrap().is_empty());

    let cst = result(&mut server, "smp/cst", json!({"uri": "file:///a.json"}));
    assert_eq!(cst["reconstructs"], true);

    let closed = result(&mut server, "smp/close", json!({"uri": "file:///a.json"}));
    assert_eq!(closed["closed"], true);
    assert_eq!(error_code(&mut server, "smp/tokens", json!({"uri": "file:///a.json"})), -32001);
}

#[test]
fn format_modes_batch_transactions_and_events() {
    let mut server = server();
    let ugly = "{\"a\":[1,2]}";
    result(
        &mut server,
        "smp/open",
        json!({"uri": "file:///ugly.json", "text": ugly, "version": 1}),
    );
    let full = result(
        &mut server,
        "smp/format",
        json!({"uri": "file:///ugly.json", "mode": "full"}),
    );
    assert!(!full["edits"].as_array().unwrap().is_empty());
    assert_eq!(full["formatted"], "{\"a\": [1, 2]}\n");
    let on_type = result(
        &mut server,
        "smp/format",
        json!({"uri": "file:///ugly.json", "mode": "on-type", "offset": ugly.len(), "typed": "}"}),
    );
    assert!(!on_type["edits"].as_array().unwrap().is_empty());
    let no_trigger = result(
        &mut server,
        "smp/format",
        json!({"uri": "file:///ugly.json", "mode": "on-type", "offset": ugly.len(), "typed": "x"}),
    );
    assert!(no_trigger["edits"].as_array().unwrap().is_empty());
    let range_start = ugly.find('[').unwrap();
    let range_end = ugly.find(']').unwrap() + 1;
    let range = result(
        &mut server,
        "smp/format",
        json!({"uri": "file:///ugly.json", "mode": "range", "start": range_start, "end": range_end}),
    );
    assert!(!range["edits"].as_array().unwrap().is_empty());

    // Subscribe and observe a change event pushed alongside the response.
    let subscription = result(&mut server, "smp/subscribe", json!({"events": ["change"]}));
    assert_eq!(subscription["subscription"], "sub-1");
    let responses = call(
        &mut server,
        "smp/change",
        json!({
            "uri": "file:///ugly.json",
            "version": 2,
            "changes": [{"start": 0, "end": 0, "text": " "}]
        }),
    );
    let event = responses
        .iter()
        .find(|message| message.get("method") == Some(&json!("smp/event")))
        .expect("push event");
    assert_eq!(event["params"]["subscription"], "sub-1");
    assert_eq!(event["params"]["data"]["version"], 2);
    result(&mut server, "smp/unsubscribe", json!({"subscription": "sub-1"}));

    // Transactional batch: a failing request rolls back document state.
    let batch = result(
        &mut server,
        "smp/batch",
        json!({
            "transaction": true,
            "requests": [
                {"id": "a", "method": "smp/change", "params": {
                    "uri": "file:///ugly.json", "version": 3,
                    "changes": [{"start": 0, "end": 1, "text": "[]"}]
                }},
                {"id": "b", "method": "smp/doesNotExist", "params": {}}
            ]
        }),
    );
    assert_eq!(batch["transaction"], true);
    assert_eq!(batch["committed"], false);
    assert_eq!(batch["results"][1]["ok"], false);
    let tokens = result(&mut server, "smp/tokens", json!({"uri": "file:///ugly.json"}));
    assert_eq!(tokens["textHash"], result(&mut server, "smp/cst", json!({"uri": "file:///ugly.json"}))["textHash"]);

    // Invalidation bumps the revision and clears memo entries.
    let before = result(&mut server, "smp/queries", json!({}));
    let invalidated = result(&mut server, "smp/invalidate", json!({"reason": "artifact update"}));
    assert_eq!(invalidated["revision"].as_u64().unwrap(), before["revision"].as_u64().unwrap() + 1);
    assert_eq!(invalidated["invalidated"], true);
    let after = result(&mut server, "smp/queries", json!({}));
    assert_eq!(after["entries"], 0);
    assert_eq!(error_code(&mut server, "smp/nonexistent", json!({})), -32601);
    assert_eq!(result(&mut server, "smp/cancel", json!({"id": 7}))["cancelled"], true);
}
