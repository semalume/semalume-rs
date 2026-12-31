//! Workspace manifest: multi-language LSP configuration resolved from one
//! JSON file. The manifest names the languages a workspace serves, their
//! compiled artifacts, optional file-selection rules, and an optional
//! semantic-index cache base path.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Result, SemalumeError};

pub const WORKSPACE_KIND: &str = "semalume.workspace";
pub const WORKSPACE_SCHEMA_VERSION: &str = "1.0.0";

#[derive(Debug, Clone, Deserialize)]
struct RawWorkspaceLanguage {
    id: String,
    grammar: PathBuf,
    classification: PathBuf,
    #[serde(default)]
    compiled: Option<PathBuf>,
    #[serde(default)]
    entry: Option<String>,
    #[serde(default)]
    lint: Option<PathBuf>,
    #[serde(default)]
    overlay: Option<PathBuf>,
    #[serde(default)]
    extensions: Vec<String>,
    #[serde(default)]
    filenames: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawWorkspaceManifest {
    kind: String,
    schema_version: String,
    languages: Vec<RawWorkspaceLanguage>,
    #[serde(default)]
    index_cache: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceLanguage {
    pub id: String,
    pub grammar: PathBuf,
    pub classification: PathBuf,
    pub compiled: Option<PathBuf>,
    pub entry: Option<String>,
    pub lint: Option<PathBuf>,
    pub overlay: Option<PathBuf>,
    pub extensions: Vec<String>,
    pub filenames: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceManifest {
    pub root: PathBuf,
    pub languages: Vec<WorkspaceLanguage>,
    pub index_cache: Option<PathBuf>,
}

impl WorkspaceManifest {
    pub fn load(path: &Path) -> Result<Self> {
        let path = path.to_path_buf();
        let text = std::fs::read_to_string(&path)
            .map_err(|error| SemalumeError::Io(error.to_string()))?;
        let raw: RawWorkspaceManifest = serde_json::from_str(&text)
            .map_err(|error| SemalumeError::InvalidManifest {
                kind: "workspace".to_string(),
                detail: error.to_string(),
            })?;
        if raw.kind != WORKSPACE_KIND {
            return Err(SemalumeError::InvalidManifest {
                kind: "workspace".to_string(),
                detail: format!("unexpected kind {}", raw.kind),
            });
        }
        if raw.schema_version != WORKSPACE_SCHEMA_VERSION {
            return Err(SemalumeError::UnsupportedManifestSchema {
                kind: "workspace".to_string(),
                got: raw.schema_version,
                supported: WORKSPACE_SCHEMA_VERSION.to_string(),
            });
        }
        if raw.languages.is_empty() {
            return Err(SemalumeError::InvalidManifest {
                kind: "workspace".to_string(),
                detail: "languages must not be empty".to_string(),
            });
        }

        let root = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut seen = std::collections::HashSet::new();
        let mut languages = Vec::with_capacity(raw.languages.len());
        for language in raw.languages {
            if language.id.trim().is_empty() {
                return Err(SemalumeError::InvalidManifest {
                    kind: "workspace".to_string(),
                    detail: "language id must not be empty".to_string(),
                });
            }
            if !seen.insert(language.id.clone()) {
                return Err(SemalumeError::InvalidManifest {
                    kind: "workspace".to_string(),
                    detail: format!("duplicate language {}", language.id),
                });
            }
            languages.push(WorkspaceLanguage {
                id: language.id,
                grammar: resolve_from(&root, &language.grammar),
                classification: resolve_from(&root, &language.classification),
                compiled: language.compiled.map(|path| resolve_from(&root, &path)),
                entry: language.entry,
                lint: language.lint.map(|path| resolve_from(&root, &path)),
                overlay: language.overlay.map(|path| resolve_from(&root, &path)),
                extensions: language
                    .extensions
                    .into_iter()
                    .map(|extension| normalize_extension(&extension))
                    .collect(),
                filenames: language
                    .filenames
                    .into_iter()
                    .map(|filename| filename.to_ascii_lowercase())
                    .collect(),
            });
        }

        let index_cache = raw.index_cache.map(|path| resolve_from(&root, &path));
        Ok(Self {
            root,
            languages,
            index_cache,
        })
    }

    pub fn language(&self, id: &str) -> Option<&WorkspaceLanguage> {
        self.languages.iter().find(|language| language.id == id)
    }

    /// Resolves the language for a document URI from its explicit language id
    /// first, then from configured filenames/extensions.
    pub fn language_for(&self, language_id: Option<&str>, uri: &str) -> Option<&WorkspaceLanguage> {
        if let Some(id) = language_id {
            if let Some(language) = self.language(id) {
                return Some(language);
            }
        }
        let filename = uri_filename(uri)?.to_ascii_lowercase();
        if let Some(language) = self
            .languages
            .iter()
            .find(|language| language.filenames.iter().any(|pattern| filename_matches(pattern, &filename)))
        {
            return Some(language);
        }
        let extension = Path::new(&filename)
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| format!(".{}", value.to_ascii_lowercase()));
        extension.as_ref().and_then(|extension| {
            self.languages
                .iter()
                .find(|language| language.extensions.contains(extension))
        })
    }

    /// Per-language semantic-index cache path derived from the manifest's
    /// base cache path, so multi-language workspaces do not overwrite each
    /// other's snapshots.
    pub fn index_cache_for(&self, language: &str) -> Option<PathBuf> {
        self.index_cache.as_ref().map(|base| {
            let mut path = base.as_os_str().to_os_string();
            path.push(format!(".{language}.json"));
            PathBuf::from(path)
        })
    }
}

fn resolve_from(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn normalize_extension(extension: &str) -> String {
    let trimmed = extension.trim();
    if trimmed.starts_with('.') {
        trimmed.to_ascii_lowercase()
    } else {
        format!(".{}", trimmed.to_ascii_lowercase())
    }
}

fn uri_filename(uri: &str) -> Option<&str> {
    let without_query = uri.split(['?', '#']).next()?;
    let without_scheme = without_query
        .strip_prefix("file://")
        .unwrap_or(without_query);
    without_scheme.rsplit('/').find(|part| !part.is_empty())
}

fn filename_matches(pattern: &str, filename: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("*.") {
        return filename.ends_with(&format!(".{suffix}"));
    }
    pattern == filename
}
