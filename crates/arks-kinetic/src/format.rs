//! On-disk `.git/arks/v2/` Kinetic Sidecar Plane layout helpers.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.1.
//! Standard `.git/` layout remains 100% untouched and `git fsck --full --strict` pure.

use crate::atomic::write_atomic;
use crate::error::KineticError;
use std::fs;
use std::path::{Path, PathBuf};

/// Current Kinetic Sidecar Plane format header.
pub const KINETIC_FORMAT_MARKER: &str = "arks-kinetic-v2\n";

/// Root directory for Kinetic sidecar state under `$GIT_COMMON_DIR`.
pub fn kinetic_root(common_dir: &Path) -> PathBuf {
    common_dir.join("arks").join("v2")
}

/// Format marker file path (`.git/arks/v2/format`).
pub fn format_path(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("format")
}

/// Content-addressed Kinetic Commit Envelopes directory.
pub fn kmeta_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("kmeta")
}

/// Content-addressed Algebraic Conflict Manifests directory.
pub fn conflicts_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("conflicts")
}

/// Lock-free MVCC Operation Journal root directory.
pub fn journal_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("journal")
}

/// Immutable Operation objects directory.
pub fn journal_ops_dir(common_dir: &Path) -> PathBuf {
    journal_dir(common_dir).join("ops")
}

/// Immutable RepoView snapshots directory.
pub fn journal_views_dir(common_dir: &Path) -> PathBuf {
    journal_dir(common_dir).join("views")
}

/// Lock-free multi-head pointer directory.
pub fn journal_heads_dir(common_dir: &Path) -> PathBuf {
    journal_dir(common_dir).join("heads")
}

/// K-DAG segmented topological interval index directory.
pub fn dag_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("dag")
}

/// Per-workspace metadata & dirstate-v2 directory.
pub fn workspaces_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("workspaces")
}

/// Content-addressed Verification Attestations directory.
pub fn attestations_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("attestations")
}

/// Returns `true` if Kinetic v2 sidecar layout is initialized for `common_dir`.
pub fn is_kinetic_enabled(common_dir: &Path) -> bool {
    format_path(common_dir).is_file()
}

/// Ensure all `.git/arks/v2/` subdirectories and format marker exist.
pub fn ensure_kinetic_layout(common_dir: &Path) -> Result<PathBuf, KineticError> {
    let root = kinetic_root(common_dir);
    for dir in [
        kmeta_dir(common_dir),
        conflicts_dir(common_dir),
        journal_ops_dir(common_dir),
        journal_views_dir(common_dir),
        journal_heads_dir(common_dir),
        dag_dir(common_dir),
        workspaces_dir(common_dir),
        attestations_dir(common_dir),
    ] {
        if !dir.is_dir() {
            fs::create_dir_all(&dir)?;
        }
    }
    let marker = format_path(common_dir);
    if marker.is_file() {
        let existing = fs::read_to_string(&marker)?;
        let first_line = existing.lines().next().unwrap_or("");
        if first_line != KINETIC_FORMAT_MARKER.trim() {
            return Err(KineticError::InvalidFormat(format!(
                "unsupported kinetic format header `{first_line}` in {}",
                marker.display()
            )));
        }
    } else {
        write_atomic(&marker, KINETIC_FORMAT_MARKER.as_bytes())?;
    }
    Ok(root)
}
