//! Lexical path containment for artifact manifests.
//!
//! Artifact paths declared by cache indexes and bundles are relative to the
//! manifest root. A manifest must not be able to address files outside that
//! root, so absolute paths, platform prefixes, and `..` components are
//! rejected before a path is joined or read.

use std::path::{Component, Path, PathBuf};

use crate::error::{Result, SemalumeError};

/// Joins `relative` beneath `root`, rejecting any path that is absolute or
/// contains a platform prefix, root, or parent-directory component.
pub(crate) fn contained_join(root: &Path, relative: &str, kind: &str) -> Result<PathBuf> {
    let relative_path = Path::new(relative);
    let escapes = relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir));
    if escapes {
        return Err(SemalumeError::InvalidManifest {
            kind: kind.to_string(),
            detail: format!("path `{relative}` escapes the {kind} root"),
        });
    }
    Ok(root.join(relative_path))
}
