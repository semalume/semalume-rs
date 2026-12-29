use std::path::PathBuf;
use std::process::Command;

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
        eprintln!("skipping CLI parity tests: json build artifacts are not present");
        None
    }
}

fn run(args: &[&str]) -> (bool, String, String) {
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
fn unknown_options_are_rejected() {
    let (ok, _stdout, stderr) = run(&["tokenize", "--bogus", "value"]);
    assert!(!ok, "unknown option must fail");
    assert!(stderr.contains("unknown option: --bogus"), "{stderr}");
}

#[test]
fn options_must_not_swallow_the_next_flag() {
    let (ok, _stdout, stderr) = run(&["tokenize", "--grammar"]);
    assert!(!ok, "missing option value must fail");
    assert!(stderr.contains("missing value for --grammar"), "{stderr}");

    let (ok, _stdout, stderr) = run(&["tokenize", "--grammar", "--input", "file"]);
    assert!(!ok, "a flag must not be consumed as an option value");
    assert!(stderr.contains("missing value for --grammar"), "{stderr}");
}

#[test]
fn unexpected_positional_arguments_are_rejected() {
    let (ok, _stdout, stderr) = run(&["tokenize", "stray", "--grammar", "g"]);
    assert!(!ok, "positional argument must fail");
    assert!(stderr.contains("unexpected argument: stray"), "{stderr}");
}

#[test]
fn usage_lists_binding_parity_commands() {
    let (_ok, _stdout, stderr) = run(&["bogus-command"]);
    assert!(stderr.contains("semantic-tokens"), "{stderr}");
    assert!(stderr.contains("cst"), "{stderr}");
}

#[test]
fn semantic_tokens_and_cst_match_the_binding_payloads() {
    let Some((grammar, classification)) = json_artifacts() else {
        return;
    };
    let input = std::env::temp_dir().join(format!("semalume-cli-{}.json", std::process::id()));
    std::fs::write(&input, "{\"a\": 1}").expect("write input");

    let (ok, stdout, stderr) = run(&[
        "semantic-tokens",
        "--grammar",
        grammar.to_str().unwrap(),
        "--classification",
        classification.to_str().unwrap(),
        "--input",
        input.to_str().unwrap(),
        "--encoding",
        "utf-8",
    ]);
    assert!(ok, "semantic-tokens failed: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("semantic tokens JSON");
    assert_eq!(value["kind"], "semalume.semantic-tokens");
    assert_eq!(value["encoding"], "utf-8");
    assert!(value["legend"]["tokenTypes"].is_array());
    assert!(value["data"].is_array());

    let (ok, stdout, stderr) = run(&[
        "cst",
        "--grammar",
        grammar.to_str().unwrap(),
        "--classification",
        classification.to_str().unwrap(),
        "--input",
        input.to_str().unwrap(),
    ]);
    assert!(ok, "cst failed: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("cst JSON");
    assert_eq!(value["kind"], "semalume.cst");
    assert_eq!(value["complete"], true);
    assert!(value["nodes"].is_array());
    let _ = std::fs::remove_file(input);
}

#[test]
fn explain_reports_capture_binding_and_style() {
    let Some((grammar, classification)) = json_artifacts() else {
        return;
    };
    let input = std::env::temp_dir().join(format!("semalume-explain-{}.json", std::process::id()));
    std::fs::write(&input, "{\"a\": 1}").expect("write input");
    let mut args = vec![
        "explain",
        "--grammar",
        grammar.to_str().unwrap(),
        "--classification",
        classification.to_str().unwrap(),
        "--input",
        input.to_str().unwrap(),
        "--offset",
        "2",
    ];
    let theme = root().join("build/artifacts/themes/example-flavor.smlt.json");
    let vocabulary = root().join("grammars/vocabulary/semalume-vocabulary.json");
    let with_style = theme.is_file() && vocabulary.is_file();
    if with_style {
        args.extend([
            "--theme",
            theme.to_str().unwrap(),
            "--vocabulary",
            vocabulary.to_str().unwrap(),
        ]);
    }
    let (ok, stdout, stderr) = run(&args);
    assert!(ok, "explain failed: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("explain JSON");
    assert_eq!(value["kind"], "semalume.explain");
    assert_eq!(value["text"], "\"a\"");
    assert_eq!(value["capture"], "key_string");
    assert_eq!(value["binding"]["selector"], "key_string");
    assert_eq!(value["binding"]["role"], "entity.name.label");
    assert_eq!(value["token"]["role"], value["binding"]["role"]);
    assert_eq!(value["defaulted"], false);
    if with_style {
        assert!(value["style"]["foreground"].is_string(), "style resolved: {value}");
    }
    let _ = std::fs::remove_file(input);
}

#[test]
fn validate_emits_machine_readable_json_and_sarif() {
    let Some((grammar, classification)) = json_artifacts() else {
        return;
    };
    let (ok, stdout, stderr) = run(&[
        "validate",
        "--classification",
        classification.to_str().unwrap(),
        "--grammar",
        grammar.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert!(ok, "validate --format json failed: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("validation report JSON");
    assert_eq!(value["kind"], "semalume.validation-report");
    assert_eq!(value["schema_version"], "1.0.0");
    assert_eq!(value["ok"], true);
    assert!(value["diagnostics"].is_array());

    let (ok, stdout, stderr) = run(&[
        "validate",
        "--classification",
        classification.to_str().unwrap(),
        "--grammar",
        grammar.to_str().unwrap(),
        "--format",
        "sarif",
    ]);
    assert!(ok, "validate --format sarif failed: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("SARIF JSON");
    assert_eq!(value["version"], "2.1.0");
    assert_eq!(value["runs"][0]["tool"]["driver"]["name"], "semalume");
    assert!(value["runs"][0]["results"].is_array());

    let (ok, _stdout, stderr) = run(&[
        "validate",
        "--classification",
        classification.to_str().unwrap(),
        "--grammar",
        grammar.to_str().unwrap(),
        "--format",
        "bogus",
    ]);
    assert!(!ok, "unsupported format must fail");
    assert!(stderr.contains("unsupported validate format"), "{stderr}");
}

#[test]
fn compiled_plan_option_loads_plan_and_rejects_invalid_plan() {
    let Some((grammar, classification)) = json_artifacts() else {
        return;
    };
    let temp = std::env::temp_dir().join(format!("semalume-cli-plan-{}", std::process::id()));
    std::fs::create_dir_all(&temp).expect("create temp dir");
    let input = temp.join("input.json");
    std::fs::write(&input, "{\"a\": 1}\n").expect("write input");
    let plan = temp.join("json.compiled.json");
    std::fs::write(&plan, include_str!("../src/compiled/plans/json.json"))
        .expect("write compiled plan");

    let (ok, stdout, stderr) = run(&[
        "tokenize",
        "--grammar",
        grammar.to_str().unwrap(),
        "--classification",
        classification.to_str().unwrap(),
        "--input",
        input.to_str().unwrap(),
        "--compiled-plan",
        plan.to_str().unwrap(),
    ]);
    assert!(ok, "tokenize with --compiled-plan failed: {stderr}");
    let stream: serde_json::Value = serde_json::from_str(&stdout).expect("token stream JSON");
    assert_eq!(stream["language"], "json");
    assert!(
        stream["tokens"].as_array().is_some_and(|tokens| !tokens.is_empty()),
        "expected tokens from compiled plan: {stdout}"
    );

    std::fs::write(&plan, "{\"kind\":\"not-a-plan\"}").expect("write bad plan");
    let (ok, _stdout, stderr) = run(&[
        "tokenize",
        "--grammar",
        grammar.to_str().unwrap(),
        "--classification",
        classification.to_str().unwrap(),
        "--input",
        input.to_str().unwrap(),
        "--compiled-plan",
        plan.to_str().unwrap(),
    ]);
    assert!(!ok, "invalid compiled plan must fail");
    assert!(
        stderr.contains("semalume.compiled-plan"),
        "unexpected error: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&temp);
}
