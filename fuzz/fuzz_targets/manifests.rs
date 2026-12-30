#![no_main]

use libfuzzer_sys::fuzz_target;
use semalume::artifact::{AppearanceProfile, ClassificationArtifact, LoadedGrammar, ThemeArtifact};
use semalume::bundle::{CollectionManifest, Lockfile, Version, VersionConstraint};
use semalume::compiled::CompiledPlan;
use semalume::format::FormattingModel;
use semalume::{SemanticLintArtifact, Vocabulary};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = CollectionManifest::from_json(text);
    let _ = Lockfile::from_json(text);
    let _ = Version::parse(text);
    let _ = VersionConstraint::parse(text);
    let _ = Vocabulary::from_json(text);
    let _ = ThemeArtifact::from_json(text);
    let _ = AppearanceProfile::from_json(text);
    let _ = FormattingModel::from_json(text);
    let _ = ClassificationArtifact::from_json(text);
    let _ = LoadedGrammar::from_text(text, std::path::PathBuf::from("<fuzz>"));
    let _ = SemanticLintArtifact::from_json(text);
    let _ = CompiledPlan::from_json(text);
});
