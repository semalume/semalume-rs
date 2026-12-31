use semalume::lsp_bridge::{
    legend_metadata, map_role, map_role_with_vocabulary, unmapped_modifiers,
    LSP_STANDARD_TOKEN_TYPES,
};
use semalume::semtokens::{TOKEN_MODIFIERS, TOKEN_TYPES};
use semalume::Vocabulary;
use serde_json::json;

fn root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

#[test]
fn role_to_legend_mapping_matches_encoder_and_is_deterministic() {
    let roles = [
        "text",
        "keyword",
        "keyword.declaration",
        "comment.line",
        "string.quoted.double",
        "number.integer",
        "operator",
        "punctuation",
        "entity.name.function",
        "entity.name.class",
        "entity.name.label",
        "variable.parameter",
        "property",
        "invalid",
        "unparsed",
        "custom.mystery",
    ];
    let modifiers: Vec<String> = TOKEN_MODIFIERS.iter().map(|s| s.to_string()).collect();
    for role in roles {
        let mapping = map_role(role, &modifiers);
        assert_eq!(mapping.role, role);
        assert_eq!(mapping.token_type, semalume::semtokens::token_type_name(role));
        assert_eq!(mapping.token_type_index, semalume::semtokens::token_type_index(role));
        assert_eq!(
            TOKEN_TYPES[mapping.token_type_index as usize],
            mapping.token_type
        );
        assert_eq!(mapping.modifier_mask, semalume::semtokens::modifier_mask(&modifiers));
        assert_eq!(mapping.modifier_mask.count_ones() as usize, modifiers.len());
        assert_eq!(mapping, map_role(role, &modifiers), "deterministic");
        assert_eq!(mapping.fallback, role == "custom.mystery");
    }
    assert_eq!(map_role("custom.mystery", &[]).token_type, "text");
}

#[test]
fn vocabulary_aware_bridge_resolves_declared_lsp_type_and_publishes_metadata() {
    let vocab_path = root().join("grammars/vocabulary/semalume-vocabulary.json");
    if !vocab_path.is_file() {
        eprintln!("skipping vocabulary bridge test: vocabulary fixture missing");
        return;
    }
    let vocabulary = Vocabulary::load(&vocab_path).expect("load vocabulary");
    let standard: Vec<&str> = LSP_STANDARD_TOKEN_TYPES.to_vec();
    let mut declared_count = 0usize;
    let mut resolved_fallbacks = 0usize;
    for role in vocabulary.role_names() {
        let mapping = map_role_with_vocabulary(&vocabulary, &role, &[]);
        let base = map_role(&role, &[]);
        let declared = vocabulary.role_chain(&role).into_iter().rev().find_map(|name| {
            vocabulary.role(&name).and_then(|info| info.lsp_type.clone())
        });
        if declared.is_some() {
            declared_count += 1;
        }
        let resolvable = declared
            .as_deref()
            .map(|token_type| standard.contains(&token_type))
            .unwrap_or(false);
        let expected_fallback = base.fallback && !resolvable;
        assert_eq!(mapping.fallback, expected_fallback, "role {role}: {mapping:?}");
        assert_eq!(mapping.lsp_type, declared);
        if base.fallback && resolvable {
            resolved_fallbacks += 1;
            assert_ne!(mapping.token_type, "text", "role {role} resolves via lsp_type");
        } else {
            assert_eq!(mapping.token_type, semalume::semtokens::token_type_name(&role));
            assert_eq!(mapping.token_type_index, semalume::semtokens::token_type_index(&role));
        }
        assert_eq!(
            TOKEN_TYPES[mapping.token_type_index as usize],
            mapping.token_type
        );
    }
    assert!(declared_count > 0, "vocabulary declares lsp_type mappings");
    assert!(resolved_fallbacks > 0, "vocabulary lsp_type resolves heuristic fallbacks");

    let metadata = legend_metadata(&vocabulary);
    assert_eq!(metadata["kind"], "semalume.lsp-legend-bridge");
    assert_eq!(metadata["schema_version"], "1.0.0");
    assert_eq!(metadata["legend"]["tokenTypes"], json!(TOKEN_TYPES));
    assert_eq!(
        metadata["standard"]["tokenTypes"],
        json!(LSP_STANDARD_TOKEN_TYPES)
    );
    assert_eq!(
        metadata["roles"].as_array().unwrap().len(),
        vocabulary.role_names().len()
    );
    assert_eq!(metadata, legend_metadata(&vocabulary), "metadata is deterministic");

    // A custom unknown role resolves through its declared lsp_type.
    let custom = Vocabulary::from_json(&json!({
        "version": "1.0.0",
        "roles": [
            {"name": "acme.widget", "parent": null, "lsp_type": "struct"},
            {"name": "acme.mystery", "parent": null, "lsp_type": null},
        ],
        "modifiers": [{"name": "readonly"}],
    })
    .to_string())
    .expect("custom vocabulary");
    let mapped = map_role_with_vocabulary(&custom, "acme.widget", &[]);
    assert!(!mapped.fallback);
    assert_eq!(mapped.token_type, "type");
    assert_eq!(mapped.lsp_type.as_deref(), Some("struct"));
    let fallback = map_role_with_vocabulary(&custom, "acme.mystery", &[]);
    assert!(fallback.fallback);
    assert_eq!(fallback.token_type, "text");
}

#[test]
fn unknown_modifiers_are_reported_without_changing_mask() {
    let modifiers = vec!["declaration".to_string(), "customModifier".to_string()];
    let mapping = map_role("function", &modifiers);
    assert_eq!(mapping.modifier_mask, 1);
    assert_eq!(unmapped_modifiers(&modifiers), vec!["customModifier".to_string()]);
    assert!(unmapped_modifiers(&["declaration".to_string()]).is_empty());
}
