use std::path::PathBuf;

use serde_json::Value;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn agent_config_examples_are_valid_json_with_semalume_commands() {
    let claude: Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("examples/agent-configs/claude-code.mcp.json"))
            .expect("claude config"),
    )
    .expect("claude JSON");
    assert_eq!(claude["mcpServers"]["semalume"]["command"], "semalume-rs");
    let args: Vec<&str> = claude["mcpServers"]["semalume"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(args.contains(&"mcp"));
    assert!(args.contains(&"--grammar"));
    assert!(args.contains(&"--classification"));

    let cursor: Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("examples/agent-configs/cursor.mcp.json"))
            .expect("cursor config"),
    )
    .expect("cursor JSON");
    assert_eq!(cursor["mcpServers"]["semalume"]["command"], "semalume-rs");

    let vscode: Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("examples/agent-configs/vscode-settings.json"))
            .expect("vscode config"),
    )
    .expect("vscode JSON");
    assert_eq!(vscode["semalume.lsp.command"], "semalume-rs");
    assert!(vscode["semalume.lsp.args"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "lsp"));
    let manifest = &vscode["semalume.workspaceManifest"];
    assert_eq!(manifest["kind"], "semalume.workspace");
    assert_eq!(manifest["schema_version"], "1.0.0");
    assert!(manifest["languages"].as_array().unwrap().len() >= 2);
}

#[test]
fn agent_docs_and_benchmark_corpus_are_present() {
    let docs = std::fs::read_to_string(root().join("docs/agent-integrations.md"))
        .expect("agent integration docs");
    for heading in [
        "## MCP",
        "## LSP",
        "## SMP",
        "## Token-budget-aware context recipes",
        "## Adoption pattern",
        "## Benchmark reproduction",
    ] {
        assert!(docs.contains(heading), "docs lack {heading}");
    }
    let script = root().join("scripts/reproduce_agent_bench.sh");
    assert!(script.is_file());
    let script_text = std::fs::read_to_string(&script).expect("script");
    assert!(script_text.contains("cargo run"));
    assert!(script_text.contains("agent_bench"));
    assert!(root().join("examples/agent_bench.rs").is_file());
    for file in ["a.json", "b.json", "util.js", "app.js", "notes.js"] {
        assert!(
            root().join("benchmarks/agent-corpus").join(file).is_file(),
            "missing corpus file {file}"
        );
    }
}

#[test]
fn mcp_and_lsp_protocol_surfaces_document_agent_tools() {
    let readme = std::fs::read_to_string(root().join("README.md")).expect("README");
    assert!(readme.contains("MCP"));
    assert!(readme.contains("LSP"));
    assert!(readme.contains("SMP"));
    assert!(readme.contains("agent-integrations.md") || readme.contains("Agent"));
}
