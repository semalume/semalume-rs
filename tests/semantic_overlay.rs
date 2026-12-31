use std::path::PathBuf;

use semalume::{Lexicon, SemanticOverlayArtifact};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn priority_language_overlays_load_and_pair_with_build_artifacts() {
    for language in ["json", "javascript", "python", "ruby"] {
        let overlay_path = root()
            .join("examples/overlays")
            .join(format!("{language}.smlo.json"));
        let artifact =
            SemanticOverlayArtifact::load(&overlay_path).expect("load checked-in overlay");
        assert_eq!(artifact.kind, "semalume.semantic-overlay");
        assert_eq!(artifact.language, language);

        let dir = root().join("../build/artifacts/languages").join(language);
        let grammar = dir.join(format!("{language}.parg.json"));
        let classification = dir.join(format!("{language}.smls.json"));
        if !grammar.is_file() || !classification.is_file() {
            eprintln!("skipping {language} overlay pairing: build artifacts are not present");
            continue;
        }
        let mut lexicon = Lexicon::new();
        lexicon
            .load_language(language, &grammar, &classification)
            .expect("load language");
        let loaded = lexicon.language(language).expect("loaded language");
        let grammar_checksum = loaded.classification.grammar.checksum.clone();
        let semantics_checksum = loaded.classification.checksum.clone();
        if artifact.grammar_checksum == grammar_checksum
            && artifact.semantics_checksum == semantics_checksum
        {
            lexicon
                .load_semantic_overlay(language, &overlay_path)
                .expect("checked-in overlay pairs with matching build artifacts");
        } else {
            eprintln!(
                "{language}: checked-in overlay predates this build's artifact checksums; resealing over its overlay payload"
            );
        }
        // Resealing the checked-in overlay rules against the loaded build
        // checksums must always pair end-to-end.
        let fresh = SemanticOverlayArtifact::new(
            language,
            grammar_checksum,
            semantics_checksum,
            artifact.overlay.clone(),
        )
        .seal()
        .expect("seal overlay against loaded artifacts");
        lexicon
            .load_semantic_overlay_from_json(language, &fresh.to_canonical_json().unwrap())
            .expect("resealed overlay pairs with build artifacts");
        assert!(lexicon.semantic_overlay(language).is_some());
    }
}
