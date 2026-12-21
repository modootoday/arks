//! On-disk `.git/arks/kinetic/` Kinetic Sidecar Plane layout helpers.
//!
//! Spec: `.spec/sot/arks-repository-layout-and-history-preservation.sot.md` §1,
//! `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.1.
//! Standard `.git/` layout remains 100% untouched and `git fsck --full --strict` pure.

use crate::atomic::write_atomic;
use crate::error::KineticError;
use std::collections::BTreeMap;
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

/// Returns `true` iff `name` is an exact 2-character lowercase ASCII hex directory bucket (`00`..=`ff`).
pub fn is_two_hex_dir_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 2 && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe_ext(ext: &str) -> bool {
    !ext.contains('/')
        && !ext.contains('\\')
        && !ext.contains("..")
        && !ext.contains('\0')
        && !ext.contains(':')
}

fn is_safe_flat_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && !id.contains('\0')
        && !id.contains(':')
}

fn path_exists_for_resolve(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        #[cfg(windows)]
        Err(err)
            if err.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(err.raw_os_error(), Some(5 | 32)) =>
        {
            true
        }
        Err(_) => false,
    }
}

fn is_vanishing_io_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(windows)]
    if err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5 | 32))
    {
        return true;
    }
    false
}

/// Compute the 2-hex sharded sidecar path `base_dir/<id[..2]>/<id[2..]>.<ext>`.
///
/// Validates that `id` has length `>= 3` and consists exclusively of lowercase ASCII
/// hexadecimal characters (`0-9`, `a-f`), guaranteeing that `&id[..2]` is always a
/// valid 2-hex shard directory accepted by `list_object_files` and `verify_integrity`,
/// and that `ext` is path-safe.
pub fn sharded_object_path(base_dir: &Path, id: &str, ext: &str) -> Result<PathBuf, KineticError> {
    if id.len() < 3
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid sharded object id `{id}`"
        )));
    }
    if !is_safe_ext(ext) {
        return Err(KineticError::InvalidFormat(format!(
            "invalid sharded object extension `{ext}`"
        )));
    }
    let bucket = base_dir.join(&id[..2]);
    if ext.is_empty() {
        Ok(bucket.join(&id[2..]))
    } else {
        Ok(bucket.join(format!("{}.{ext}", &id[2..])))
    }
}

/// Resolve an existing sidecar object path, probing the 2-hex sharded path first
/// (when `id` is valid for sharding) and falling back to the legacy flat path
/// `base_dir/<id>.<ext>` if present.
pub fn resolve_object_path(base_dir: &Path, id: &str, ext: &str) -> Option<PathBuf> {
    if !is_safe_ext(ext) {
        return None;
    }
    if let Ok(sharded) = sharded_object_path(base_dir, id, ext)
        && path_exists_for_resolve(&sharded)
    {
        return Some(sharded);
    }
    if is_safe_flat_id(id) {
        let flat = if ext.is_empty() {
            base_dir.join(id)
        } else {
            base_dir.join(format!("{id}.{ext}"))
        };
        if path_exists_for_resolve(&flat) {
            return Some(flat);
        }
    }
    None
}

/// Deterministically collect `(full_id, path)` entries from both valid 2-hex subdirectories
/// (`<xx>/<rest>.<ext>` -> `format!("{xx}{rest}")`) and legacy flat files (`<id>.<ext>`).
///
/// Results are sorted by `(full_id, path)` and deduplicated by `full_id`, preferring the
/// sharded layout whenever both sharded and legacy flat copies exist.
pub fn list_object_files(
    base_dir: &Path,
    ext: &str,
) -> Result<Vec<(String, PathBuf)>, KineticError> {
    if !is_safe_ext(ext) {
        return Err(KineticError::InvalidFormat(format!(
            "invalid object extension `{ext}`"
        )));
    }
    if !base_dir.is_dir() {
        return Ok(Vec::new());
    }
    let read_dir = match fs::read_dir(base_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };

    let suffix = if ext.is_empty() {
        String::new()
    } else {
        format!(".{ext}")
    };

    let mut flat_map: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut sharded_map: BTreeMap<String, PathBuf> = BTreeMap::new();

    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if is_vanishing_io_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") {
            continue;
        }
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) if is_vanishing_io_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        if ft.is_dir() && is_two_hex_dir_name(&name) {
            let bucket_rd = match fs::read_dir(entry.path()) {
                Ok(rd) => rd,
                Err(err) if is_vanishing_io_error(&err) => continue,
                Err(err) => return Err(err.into()),
            };
            for child in bucket_rd {
                let child = match child {
                    Ok(c) => c,
                    Err(err) if is_vanishing_io_error(&err) => continue,
                    Err(err) => return Err(err.into()),
                };
                let child_name = child.file_name().to_string_lossy().into_owned();
                if child_name.starts_with('.') || child_name.ends_with(".tmp") {
                    continue;
                }
                let child_ft = match child.file_type() {
                    Ok(cft) => cft,
                    Err(err) if is_vanishing_io_error(&err) => continue,
                    Err(err) => return Err(err.into()),
                };
                if !child_ft.is_file() {
                    continue;
                }
                let rest = if suffix.is_empty() {
                    Some(child_name.as_str())
                } else {
                    child_name.strip_suffix(suffix.as_str())
                };
                if let Some(rest) = rest
                    && !rest.is_empty()
                {
                    let full_id = format!("{name}{rest}");
                    sharded_map.insert(full_id, child.path());
                }
            }
        } else if ft.is_file() {
            let stem = if suffix.is_empty() {
                Some(name.as_str())
            } else {
                name.strip_suffix(suffix.as_str())
            };
            if let Some(stem) = stem
                && !stem.is_empty()
            {
                flat_map.insert(stem.to_string(), entry.path());
            }
        }
    }

    for (id, path) in sharded_map {
        flat_map.insert(id, path);
    }
    let mut out: Vec<(String, PathBuf)> = flat_map.into_iter().collect();
    out.sort();
    Ok(out)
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

/// Kinetic Virtual Lanes manifests directory (`.git/arks/kinetic/lanes/`).
pub fn lanes_dir(common_dir: &Path) -> PathBuf {
    kinetic_root(common_dir).join("lanes")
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
        lanes_dir(common_dir),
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
///
/// Refuses while a view exists or may be in progress
/// ([`crate::views::refuse_purge_while_views_exist`]): the lanes lock directory
/// inside the sidecar holds the view locks, and from step (b) `arks view discard`
/// owns everything under `arks/views/` (views ADR `20261221071212`, Decision 10 (4)).
pub fn purge_kinetic_sidecar(common_dir: &Path) -> Result<(), KineticError> {
    crate::views::refuse_purge_while_views_exist(common_dir)?;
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
    fn purge_refuses_while_a_view_record_exists_and_never_touches_views() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        ensure_kinetic_layout(common).unwrap();
        let views = crate::views::views_root(common);
        // Non-record directories alone do not block the purge, and survive it.
        let blobs = views.join(".blobs");
        fs::create_dir_all(&blobs).unwrap();
        fs::write(blobs.join("x"), b"x").unwrap();
        purge_kinetic_sidecar(common).unwrap();
        assert!(!kinetic_root(common).exists());
        assert!(blobs.join("x").is_file());

        ensure_kinetic_layout(common).unwrap();
        let record = views.join("0190a1b2c3d4e5f60718293a4b5c");
        fs::create_dir_all(&record).unwrap();
        fs::write(record.join("view.json"), b"{}").unwrap();
        let err = purge_kinetic_sidecar(common).unwrap_err().to_string();
        assert!(err.contains("remove `") && err.contains("by hand"), "{err}");
        assert!(err.contains("0190a1b2c3d4e5f60718293a4b5c"), "{err}");
        assert!(kinetic_root(common).is_dir(), "refusal must not purge");
        assert!(is_kinetic_enabled(common));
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

    #[test]
    fn two_hex_dir_name_and_sharded_object_path_validation() {
        for valid in ["00", "09", "ab", "ff", "a0", "9f"] {
            assert!(is_two_hex_dir_name(valid), "expected valid 2-hex: {valid}");
        }
        for invalid in ["", "a", "abc", "AB", "aB", "gg", "zz", "..", "a/", "0 "] {
            assert!(
                !is_two_hex_dir_name(invalid),
                "expected invalid 2-hex: {invalid:?}"
            );
        }

        let base = Path::new("/tmp/sidecar");
        assert_eq!(
            sharded_object_path(base, "abcdef1234", "json").unwrap(),
            base.join("ab").join("cdef1234.json")
        );
        assert_eq!(
            sharded_object_path(base, "abc", "").unwrap(),
            base.join("ab").join("c")
        );

        for bad_id in [
            "",
            "a",
            "ab",
            "ABCdef",
            "ab/cd",
            "ab\\cd",
            "ab..cd",
            "ab\0cd",
            "ab:cd",
            "ab-cd",
            "../etc/passwd",
        ] {
            assert!(
                matches!(
                    sharded_object_path(base, bad_id, "json"),
                    Err(KineticError::InvalidFormat(_))
                ),
                "expected InvalidFormat for bad id {bad_id:?}"
            );
        }
    }

    #[test]
    fn resolve_and_list_object_files_prefer_sharded_and_support_legacy_flat() {
        let dir = TempDir::new().unwrap();
        let base = dir.path();

        let id_both = "abcdef0123456789";
        let id_flat_only = "1234567890abcdef";
        let id_sharded_only = "ff00112233445566";

        // Seed legacy flat files, sharded files, tmp files, dot files, and non-2-hex dir.
        let flat_both = base.join(format!("{id_both}.json"));
        let sharded_both = sharded_object_path(base, id_both, "json").unwrap();
        fs::create_dir_all(sharded_both.parent().unwrap()).unwrap();
        fs::write(&flat_both, b"flat").unwrap();
        fs::write(&sharded_both, b"sharded").unwrap();

        let flat_only = base.join(format!("{id_flat_only}.json"));
        fs::write(&flat_only, b"legacy").unwrap();

        let sharded_only = sharded_object_path(base, id_sharded_only, "json").unwrap();
        fs::create_dir_all(sharded_only.parent().unwrap()).unwrap();
        fs::write(&sharded_only, b"new").unwrap();

        // Noise that must be ignored by `list_object_files`.
        fs::write(base.join(".hidden.json"), b"{}").unwrap();
        fs::write(base.join(".orphan.tmp"), b"{}").unwrap();
        fs::write(sharded_only.parent().unwrap().join(".sub.tmp"), b"{}").unwrap();
        fs::write(sharded_only.parent().unwrap().join("note.txt"), b"x").unwrap();
        fs::create_dir_all(base.join("zz")).unwrap();
        fs::write(base.join("zz").join("ignored.json"), b"{}").unwrap();

        assert_eq!(
            resolve_object_path(base, id_both, "json"),
            Some(sharded_both.clone())
        );
        assert_eq!(
            resolve_object_path(base, id_flat_only, "json"),
            Some(flat_only.clone())
        );
        assert_eq!(
            resolve_object_path(base, id_sharded_only, "json"),
            Some(sharded_only.clone())
        );
        assert_eq!(resolve_object_path(base, "00000000", "json"), None);
        assert_eq!(resolve_object_path(base, "../escape", "json"), None);

        let listed = list_object_files(base, "json").unwrap();
        assert_eq!(
            listed,
            vec![
                (id_flat_only.to_string(), flat_only),
                (id_both.to_string(), sharded_both),
                (id_sharded_only.to_string(), sharded_only),
            ]
        );
    }
}
