//! On-disk `.git/arks/kinetic/` Kinetic Sidecar Plane layout helpers.
//!
//! Spec: `.spec/sot/arks-repository-layout-and-history-preservation.sot.md` §1,
//! `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.1.
//! Standard `.git/` layout remains 100% untouched and `git fsck --full --strict` pure.

use crate::atomic::write_atomic;
use crate::error::KineticError;
use std::fs;
use std::path::{Path, PathBuf};

/// Current Kinetic Sidecar Plane format header (enabled state).
pub const KINETIC_FORMAT_MARKER: &str = "arks-kinetic\nschema=2\nstate=enabled\n";

/// Marker written when Kinetic Mode is explicitly disabled while preserving sidecar data.
pub const KINETIC_FORMAT_DISABLED_MARKER: &str = "arks-kinetic\nschema=2\nstate=disabled\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatMarkerState {
    Enabled,
    Disabled,
}

fn parse_format_marker(content: &str) -> Option<FormatMarkerState> {
    let mut lines = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    if lines.next() != Some("arks-kinetic") {
        return None;
    }
    let mut schema_seen = false;
    let mut state: Option<FormatMarkerState> = None;
    for line in lines {
        if line == "schema=2" {
            if schema_seen {
                return None;
            }
            schema_seen = true;
        } else if line == "state=enabled" {
            if state.is_some() {
                return None;
            }
            state = Some(FormatMarkerState::Enabled);
        } else if line == "state=disabled" {
            if state.is_some() {
                return None;
            }
            state = Some(FormatMarkerState::Disabled);
        } else {
            return None;
        }
    }
    if schema_seen { state } else { None }
}

/// Root directory for Kinetic sidecar state under `$GIT_COMMON_DIR` (`.git/arks/kinetic/`).
pub fn kinetic_root(common_dir: &Path) -> PathBuf {
    common_dir.join("arks").join("kinetic")
}

/// Format marker file path (`.git/arks/kinetic/format`).
pub fn format_path(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("format")
}

/// Content-addressed Kinetic Commit Envelopes directory (`.git/arks/kinetic/meta/`).
pub fn meta_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("meta")
}

/// Alias for [`meta_dir`] (`.git/arks/kinetic/meta/`).
pub fn kmeta_dir(common_dir: &Path) -> PathBuf {
    meta_dir(common_dir)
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

/// Returns `true` only when `format_path(common_dir)` exists and parses as
/// `arks-kinetic` with `schema=2` and `state=enabled` (returns `false` when
/// disabled, absent, or unknown).
pub fn is_kinetic_enabled(common_dir: &Path) -> bool {
    let marker = format_path(common_dir);
    let Ok(existing) = fs::read_to_string(&marker) else {
        return false;
    };
    parse_format_marker(&existing) == Some(FormatMarkerState::Enabled)
}

/// Ensure all `.git/arks/kinetic/` subdirectories and format marker exist.
///
/// If the marker currently contains `KINETIC_FORMAT_DISABLED_MARKER`, re-writes
/// `KINETIC_FORMAT_MARKER` cleanly to re-enable Kinetic Mode.
pub fn ensure_kinetic_layout(common_dir: &Path) -> Result<PathBuf, KineticError> {
    let root = kinetic_root(common_dir);
    for dir in [
        meta_dir(common_dir),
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
        match parse_format_marker(&existing) {
            Some(FormatMarkerState::Enabled) => {}
            Some(FormatMarkerState::Disabled) => {
                write_atomic(&marker, KINETIC_FORMAT_MARKER.as_bytes())?;
            }
            None => {
                let first_line = existing.lines().next().unwrap_or("").trim();
                return Err(KineticError::InvalidFormat(format!(
                    "unsupported kinetic format header `{first_line}` in {}",
                    marker.display()
                )));
            }
        }
    } else {
        write_atomic(&marker, KINETIC_FORMAT_MARKER.as_bytes())?;
    }
    Ok(root)
}

/// Disable Kinetic Mode cleanly without deleting sidecar history.
///
/// If `.git/arks/kinetic` exists, atomically writes `KINETIC_FORMAT_DISABLED_MARKER`
/// to `.git/arks/kinetic/format`. Never creates any directory when Kinetic was not initialized.
pub fn disable_kinetic_marker(common_dir: &Path) -> Result<(), KineticError> {
    if kinetic_root(common_dir).exists() {
        write_atomic(
            &format_path(common_dir),
            KINETIC_FORMAT_DISABLED_MARKER.as_bytes(),
        )?;
    }
    Ok(())
}

/// Completely remove the Kinetic sidecar directory (`.git/arks/kinetic`) and
/// semantic intent leases (`.git/arks/leases/intent.json` + lockfile) if they exist.
pub fn purge_kinetic_sidecar(common_dir: &Path) -> Result<(), KineticError> {
    let root = kinetic_root(common_dir);
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    let leases_dir = common_dir.join("arks").join("leases");
    for file_name in ["intent.json", "intent.json.lock"] {
        let candidate = leases_dir.join(file_name);
        if candidate.is_file() {
            let _ = fs::remove_file(&candidate);
        }
    }
    // Remove empty parent directories without disturbing durable leases if present.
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

        assert_eq!(kinetic_root(common), common.join("arks").join("kinetic"));
        assert_eq!(
            meta_dir(common),
            common.join("arks").join("kinetic").join("meta")
        );
        assert_eq!(kmeta_dir(common), meta_dir(common));

        assert!(!is_kinetic_enabled(common));
        // Disabling an uninitialized repo must not create any directory.
        disable_kinetic_marker(common).unwrap();
        assert!(!kinetic_root(common).exists());
        assert!(!is_kinetic_enabled(common));

        ensure_kinetic_layout(common).unwrap();
        assert!(is_kinetic_enabled(common));
        assert!(meta_dir(common).is_dir());
        assert!(!common.join("arks").join("v2").exists());
        assert_eq!(
            fs::read_to_string(format_path(common)).unwrap(),
            KINETIC_FORMAT_MARKER
        );

        disable_kinetic_marker(common).unwrap();
        assert!(!is_kinetic_enabled(common));
        assert_eq!(
            fs::read_to_string(format_path(common)).unwrap(),
            KINETIC_FORMAT_DISABLED_MARKER
        );

        // Re-enabling overwrites the disabled marker cleanly.
        ensure_kinetic_layout(common).unwrap();
        assert!(is_kinetic_enabled(common));

        // Seed intent lease + lockfile + unrelated durable lease, then purge.
        let leases_dir = common.join("arks").join("leases");
        fs::create_dir_all(&leases_dir).unwrap();
        let intent_file = leases_dir.join("intent.json");
        let intent_lock = leases_dir.join("intent.json.lock");
        fs::write(&intent_file, b"[]").unwrap();
        fs::write(&intent_lock, b"pid=1\n").unwrap();
        let durable_lease = leases_dir.join("durable.json");
        fs::write(&durable_lease, b"[]").unwrap();

        purge_kinetic_sidecar(common).unwrap();
        assert!(!kinetic_root(common).exists());
        assert!(!intent_file.exists());
        assert!(!intent_lock.exists());
        assert!(durable_lease.is_file());
        assert!(!is_kinetic_enabled(common));
    }

    #[test]
    fn ensure_kinetic_layout_rejects_unknown_and_legacy_format_headers() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        ensure_kinetic_layout(common).unwrap();

        for bad in [
            "arks-kinetic-v2\n",
            "arks-kinetic-v99\n",
            "arks-kinetic\nschema=99\nstate=enabled\n",
            "arks-kinetic\nschema=2\n",
            "arks-kinetic\nschema=2\nstate=unknown\n",
        ] {
            fs::write(format_path(common), bad.as_bytes()).unwrap();
            assert!(
                !is_kinetic_enabled(common),
                "bad marker must not report enabled: {bad:?}"
            );
            assert!(
                matches!(
                    ensure_kinetic_layout(common),
                    Err(KineticError::InvalidFormat(_))
                ),
                "bad marker must fail closed: {bad:?}"
            );
        }
    }
}
