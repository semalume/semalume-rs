//! Semalume core engine: sealed artifact loading, semantic tokenization,
//! theme resolution, and presentation serializers.

pub const VERSION: &str = env!("SEMALUME_VERSION");

pub mod artifact;
pub mod bundle;
pub mod cache;
pub mod canonical;
pub mod compiled;
pub mod cst;
pub mod error;
pub mod fastparse;
pub mod format;
pub mod incremental;
pub mod lsp;
pub mod lsp_bridge;
pub mod mcp;
pub mod memory;
mod path;
pub mod position;
pub mod present;
pub mod semantic_index;
pub mod semantic_lint;
pub mod semantic_overlay;
pub mod semstream;
pub mod semtokens;
pub mod serialize;
pub mod smp;
pub mod streaming;
pub mod tailor;
pub mod tokenize;
pub mod validate;
pub mod vocabulary;
pub mod workspace;

pub use artifact::{
    AppearanceProfile, ClassificationArtifact, LoadedGrammar, ResolvedStyle, ThemeArtifact,
};
pub use bundle::{
    ArtifactRef, Bundle, CollectionManifest, CollectionResolution, Lockfile, ResolvedCollection,
    RuntimeCompat, Version as SemverVersion, VersionConstraint,
};
pub use cache::{Cache, ResolvedArtifact};
pub use cst::Cst;
pub use error::{Result, SemalumeError, ERROR_SCHEMA_VERSION};
pub use incremental::{DocumentSnapshot, EngineStats, IncrementalEngine, TextChange};
pub use position::{LineIndex, Position, PositionEncoding, Range};
pub use semantic_index::{
    IndexStats, Location, OverlaySelector, ScopePair, SemanticIndex, SemanticOverlay, TextEdit, LSIF_SCHEMA_VERSION,
};
pub use memory::{
    check_cli_json_budget, snapshot, BudgetReport, CountingAllocator, MemoryStats,
    ARTIFACT_BUNDLE_BUDGET_BYTES, CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES,
    IN_PROCESS_PER_LANGUAGE_BUDGET_BYTES, WASM_LINEAR_MEMORY_BUDGET_BYTES,
};
pub use lsp_bridge::{
    legend_metadata, map_role, map_role_with_vocabulary, unmapped_modifiers, LegendMapping,
    LSP_STANDARD_TOKEN_MODIFIERS, LSP_STANDARD_TOKEN_TYPES,
};
pub use semantic_lint::{LintDiagnostic, SemanticLintArtifact};
pub use semantic_overlay::{
    SemanticOverlayArtifact, OVERLAY_CLASSIFICATIONS, OVERLAY_SYMBOL_KINDS,
    SEMANTIC_OVERLAY_KIND, SEMANTIC_OVERLAY_SCHEMA_VERSION,
};
pub use streaming::{
    StreamUpdate, StreamerCheckpoint, StreamingTokenizer, STREAMING_CHECKPOINT_KIND,
    STREAMING_SCHEMA_VERSION, STREAMING_UPDATE_KIND,
};
pub use tokenize::{Diagnostic, Lexicon, LoadedLanguage, Token, TokenStream, TokenizeBackend};
pub use vocabulary::Vocabulary;
pub use workspace::{WorkspaceLanguage, WorkspaceManifest};
