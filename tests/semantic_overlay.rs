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
        lexicon
            .load_semantic_overlay(language, &overlay_path)
            .expect("overlay pairs with build artifacts");
        assert!(lexicon.semantic_overlay(language).is_some());
    }
}
