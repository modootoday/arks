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

/// Marker written when Kinetic Mode is explicitly disabled while preserving sidecar data.
pub const KINETIC_FORMAT_DISABLED_MARKER: &str = "arks-kinetic-v2-disabled\n";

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

/// Returns `true` only when `format_path(common_dir)` exists and its first trimmed
/// line equals `KINETIC_FORMAT_MARKER.trim()` (returns `false` when disabled or absent).
pub fn is_kinetic_enabled(common_dir: &Path) -> bool {
    let marker = format_path(common_dir);
    let Ok(existing) = fs::read_to_string(&marker) else {
        return false;
    };
    existing.lines().next().map(str::trim) == Some(KINETIC_FORMAT_MARKER.trim())
}

/// Ensure all `.git/arks/v2/` subdirectories and format marker exist.
///
/// If the marker currently contains `KINETIC_FORMAT_DISABLED_MARKER`, re-writes
/// `KINETIC_FORMAT_MARKER` cleanly to re-enable Kinetic Mode.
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
        let first_line = existing.lines().next().unwrap_or("").trim();
        if first_line == KINETIC_FORMAT_DISABLED_MARKER.trim() {
            write_atomic(&marker, KINETIC_FORMAT_MARKER.as_bytes())?;
        } else if first_line != KINETIC_FORMAT_MARKER.trim() {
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

/// Disable Kinetic Mode cleanly without deleting sidecar history.
///
/// If `.git/arks/v2` exists, atomically writes `KINETIC_FORMAT_DISABLED_MARKER`
/// to `.git/arks/v2/format`. Never creates any directory when Kinetic was not initialized.
pub fn disable_kinetic_marker(common_dir: &Path) -> Result<(), KineticError> {
    if kinetic_root(common_dir).exists() {
        write_atomic(
            &format_path(common_dir),
            KINETIC_FORMAT_DISABLED_MARKER.as_bytes(),
        )?;
    }
    Ok(())
}

/// Completely remove the Kinetic v2 sidecar directory (`.git/arks/v2`) and
/// semantic intent leases (`.git/arks/leases/intent_v2.json` + lockfile) if they exist.
pub fn purge_kinetic_sidecar(common_dir: &Path) -> Result<(), KineticError> {
    let root = kinetic_root(common_dir);
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    let leases_dir = common_dir.join("arks").join("leases");
    for file_name in ["intent_v2.json", "intent_v2.json.lock"] {
        let candidate = leases_dir.join(file_name);
        if candidate.is_file() {
            let _ = fs::remove_file(&candidate);
        }
    }
    let legacy_intents = leases_dir.join("intents");
    if legacy_intents.exists() {
        if legacy_intents.is_dir() {
            fs::remove_dir_all(&legacy_intents)?;
        } else {
            fs::remove_file(&legacy_intents)?;
        }
    }
    // Remove empty parent directories without disturbing durable v1 leases if present.
    let _ = fs::remove_dir(&leases_dir);
    let _ = fs::remove_dir(common_dir.join("arks"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn format_enable_disable_reenable_and_purge_lifecycle() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();

        assert!(!is_kinetic_enabled(common));
        // Disabling an uninitialized repo must not create any directory.
        disable_kinetic_marker(common).unwrap();
        assert!(!kinetic_root(common).exists());
        assert!(!is_kinetic_enabled(common));

        ensure_kinetic_layout(common).unwrap();
        assert!(is_kinetic_enabled(common));

        disable_kinetic_marker(common).unwrap();
        assert!(!is_kinetic_enabled(common));
        assert_eq!(
            fs::read_to_string(format_path(common)).unwrap(),
            KINETIC_FORMAT_DISABLED_MARKER
        );

        // Re-enabling overwrites the disabled marker cleanly.
        ensure_kinetic_layout(common).unwrap();
        assert!(is_kinetic_enabled(common));

        // Seed intents dir and unrelated v1 lease file, then purge.
        let intents = common.join("arks").join("leases").join("intents");
        fs::create_dir_all(&intents).unwrap();
        fs::write(intents.join("intent1.json"), b"{}").unwrap();
        let v1_lease = common.join("arks").join("leases").join("v1.json");
        fs::write(&v1_lease, b"{}").unwrap();

        purge_kinetic_sidecar(common).unwrap();
        assert!(!kinetic_root(common).exists());
        assert!(!intents.exists());
        assert!(v1_lease.is_file());
        assert!(!is_kinetic_enabled(common));
    }

    #[test]
    fn ensure_kinetic_layout_rejects_unknown_format_header() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        ensure_kinetic_layout(common).unwrap();
        fs::write(format_path(common), b"arks-kinetic-v99\n").unwrap();
        assert!(!is_kinetic_enabled(common));
        assert!(matches!(
            ensure_kinetic_layout(common),
            Err(KineticError::InvalidFormat(_))
        ));
    }
}
