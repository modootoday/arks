//! `extensions.compatObjectFormat` loose-object mapping table & validation.
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout>,
//! <https://git-scm.com/docs/gitformat-loose>
//!
//! Provides:
//! - Strict fail-closed validation of `extensions.compatObjectFormat` against
//!   the repository's primary `extensions.objectFormat` (`sha1` vs `sha256`).
//! - [`CompatObjectMap`], an atomic temp-file-and-rename bidirectional
//!   SHA-1 <-> SHA-256 loose-object OID mapping table persisted under
//!   `$GIT_COMMON_DIR/objects/info/compat-object-map.tsv`.
//! - Canonical dual-format Git blob OID computation and verification using
//!   `arks-hash` (collision-detecting SHA-1 + SHA-256) and `arks-object`.

use crate::StoreError;
use arks_hash::{ObjectFormat, hash_object};
use arks_object::{ObjectError, ObjectKind};
use arks_oid::{Oid, OidKind};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Relative path under `$GIT_COMMON_DIR/objects` for the compatibility object map.
pub const COMPAT_OBJECT_MAP_REL_PATH: &str = "info/compat-object-map.tsv";

/// Mandatory version header line for `compat-object-map.tsv`.
pub const COMPAT_OBJECT_MAP_HEADER: &str = "# arks-compat-object-map v1";

static COMPAT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn format_name(format: ObjectFormat) -> &'static str {
    match format {
        ObjectFormat::Sha1 => "sha1",
        ObjectFormat::Sha256 => "sha256",
    }
}

/// Validate `extensions.compatObjectFormat` against the repository's primary
/// `ObjectFormat` per `gitrepository-layout(5)`.
///
/// Rules:
/// - `None` -> `Ok(None)` (compatibility format not configured).
/// - `Some(raw)` -> MUST parse as `sha1` or `sha256` (case-insensitive, trimmed)
///   and MUST strictly differ from `primary`; otherwise fails closed with
///   [`StoreError::CompatFormat`].
pub fn validate_compat_object_format(
    primary: ObjectFormat,
    compat_raw: Option<&str>,
) -> Result<Option<ObjectFormat>, StoreError> {
    let Some(raw) = compat_raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    let compat = if trimmed.eq_ignore_ascii_case("sha1") {
        ObjectFormat::Sha1
    } else if trimmed.eq_ignore_ascii_case("sha256") {
        ObjectFormat::Sha256
    } else {
        return Err(StoreError::CompatFormat(format!(
            "invalid extensions.compatObjectFormat value '{trimmed}' (expected 'sha1' or 'sha256')"
        )));
    };
    if compat == primary {
        return Err(StoreError::CompatFormat(format!(
            "extensions.compatObjectFormat '{}' must differ from primary object format '{}'",
            format_name(compat),
            format_name(primary)
        )));
    }
    Ok(Some(compat))
}

/// Compute both canonical Git SHA-1 (collision-detecting per OBJ-004) and
/// SHA-256 object IDs for `raw_blob_bytes`.
pub fn compute_blob_compat_pair(raw_blob_bytes: &[u8]) -> Result<(Oid, Oid), StoreError> {
    let kind_name = ObjectKind::Blob.as_str();
    let sha1_digest =
        hash_object(ObjectFormat::Sha1, kind_name, raw_blob_bytes).map_err(ObjectError::from)?;
    let sha256_digest =
        hash_object(ObjectFormat::Sha256, kind_name, raw_blob_bytes).map_err(ObjectError::from)?;
    let sha1 = Oid::from_bytes(OidKind::Sha1, sha1_digest.as_bytes()).map_err(ObjectError::from)?;
    let sha256 =
        Oid::from_bytes(OidKind::Sha256, sha256_digest.as_bytes()).map_err(ObjectError::from)?;
    Ok((sha1, sha256))
}

fn sha1_key(oid: &Oid) -> Result<[u8; 20], StoreError> {
    if oid.kind() != OidKind::Sha1 {
        return Err(StoreError::CompatFormat(format!(
            "expected SHA-1 OID, got {:?}",
            oid.kind()
        )));
    }
    oid.as_bytes()
        .try_into()
        .map_err(|_| StoreError::CompatFormat("invalid SHA-1 OID byte length".into()))
}

fn sha256_key(oid: &Oid) -> Result<[u8; 32], StoreError> {
    if oid.kind() != OidKind::Sha256 {
        return Err(StoreError::CompatFormat(format!(
            "expected SHA-256 OID, got {:?}",
            oid.kind()
        )));
    }
    oid.as_bytes()
        .try_into()
        .map_err(|_| StoreError::CompatFormat("invalid SHA-256 OID byte length".into()))
}

/// Bidirectional SHA-1 <-> SHA-256 object mapping table backed by
/// `$GIT_COMMON_DIR/objects/info/compat-object-map.tsv`.
///
/// Format:
/// ```text
/// # arks-compat-object-map v1
/// <40-hex-sha1>\t<64-hex-sha256>
/// ```
/// Entries are persisted in deterministic ascending SHA-1 order via atomic
/// temp-file write + sync + rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatObjectMap {
    path: PathBuf,
    sha1_to_sha256: BTreeMap<[u8; 20], Oid>,
    sha256_to_sha1: BTreeMap<[u8; 32], Oid>,
}

impl CompatObjectMap {
    /// Open `$objects_dir/info/compat-object-map.tsv`, or return an empty map
    /// if the file does not yet exist.
    ///
    /// Fails closed on corrupt headers, malformed rows, invalid OIDs, or
    /// conflicting SHA-1 <-> SHA-256 pairs.
    pub fn open_or_empty(objects_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = objects_dir.as_ref().join(COMPAT_OBJECT_MAP_REL_PATH);
        let mut map = Self {
            path: path.clone(),
            sha1_to_sha256: BTreeMap::new(),
            sha256_to_sha1: BTreeMap::new(),
        };
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(map),
            Err(e) => return Err(StoreError::Io(e.to_string())),
        };
        let mut lines = text.lines();
        match lines.next() {
            Some(header) if header == COMPAT_OBJECT_MAP_HEADER => {}
            Some(other) => {
                return Err(StoreError::CompatFormat(format!(
                    "invalid compat-object-map header in {}: expected '{}', got '{}'",
                    path.display(),
                    COMPAT_OBJECT_MAP_HEADER,
                    other
                )));
            }
            None => {
                return Err(StoreError::CompatFormat(format!(
                    "empty compat-object-map file {} (missing version header)",
                    path.display()
                )));
            }
        }
        for (idx, line) in lines.enumerate() {
            let line_no = idx + 2;
            if line.is_empty() {
                continue;
            }
            let Some((sha1_hex, sha256_hex)) = line.split_once('\t') else {
                return Err(StoreError::CompatFormat(format!(
                    "malformed compat-object-map entry at line {line_no}: missing tab delimiter"
                )));
            };
            if sha256_hex.contains('\t') {
                return Err(StoreError::CompatFormat(format!(
                    "malformed compat-object-map entry at line {line_no}: extra tab delimiter"
                )));
            }
            let sha1 = Oid::from_hex(sha1_hex).map_err(|e| {
                StoreError::CompatFormat(format!(
                    "invalid SHA-1 OID at line {line_no} in {}: {e}",
                    path.display()
                ))
            })?;
            let sha256 = Oid::from_hex(sha256_hex).map_err(|e| {
                StoreError::CompatFormat(format!(
                    "invalid SHA-256 OID at line {line_no} in {}: {e}",
                    path.display()
                ))
            })?;
            map.insert_pair(sha1, sha256)?;
        }
        Ok(map)
    }

    /// Backing file path (`$objects_dir/info/compat-object-map.tsv`).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Number of recorded SHA-1 <-> SHA-256 pairs.
    pub fn len(&self) -> usize {
        self.sha1_to_sha256.len()
    }

    /// True when the mapping table contains no entries.
    pub fn is_empty(&self) -> bool {
        self.sha1_to_sha256.is_empty()
    }

    /// Record a bidirectional `(sha1, sha256)` pair.
    ///
    /// Strictly validates `sha1.kind() == OidKind::Sha1` and
    /// `sha256.kind() == OidKind::Sha256`. Re-inserting an identical pair is
    /// idempotent (`Ok(())`); attempting to remap either OID to a different
    /// counterpart fails closed with [`StoreError::CompatFormat`].
    pub fn insert_pair(&mut self, sha1: Oid, sha256: Oid) -> Result<(), StoreError> {
        let k1 = sha1_key(&sha1)?;
        let k2 = sha256_key(&sha256)?;
        if let Some(&existing) = self.sha1_to_sha256.get(&k1) {
            if existing != sha256 {
                return Err(StoreError::CompatFormat(format!(
                    "conflicting SHA-1 -> SHA-256 mapping for {}: existing {}, attempted {}",
                    sha1.to_hex(),
                    existing.to_hex(),
                    sha256.to_hex()
                )));
            }
        }
        if let Some(&existing) = self.sha256_to_sha1.get(&k2) {
            if existing != sha1 {
                return Err(StoreError::CompatFormat(format!(
                    "conflicting SHA-256 -> SHA-1 mapping for {}: existing {}, attempted {}",
                    sha256.to_hex(),
                    existing.to_hex(),
                    sha1.to_hex()
                )));
            }
        }
        self.sha1_to_sha256.insert(k1, sha256);
        self.sha256_to_sha1.insert(k2, sha1);
        Ok(())
    }

    /// Look up the SHA-256 counterpart of a SHA-1 OID.
    pub fn lookup_sha256(&self, sha1: &Oid) -> Option<Oid> {
        let k1 = sha1_key(sha1).ok()?;
        self.sha1_to_sha256.get(&k1).copied()
    }

    /// Look up the SHA-1 counterpart of a SHA-256 OID.
    pub fn lookup_sha1(&self, sha256: &Oid) -> Option<Oid> {
        let k2 = sha256_key(sha256).ok()?;
        self.sha256_to_sha1.get(&k2).copied()
    }

    /// Translate `oid` to `target_format`.
    ///
    /// Returns `Some(*oid)` when `oid` is already in `target_format`, or looks
    /// up the cross-format counterpart otherwise.
    pub fn translate(&self, oid: &Oid, target_format: ObjectFormat) -> Option<Oid> {
        match (oid.kind(), target_format) {
            (OidKind::Sha1, ObjectFormat::Sha1) | (OidKind::Sha256, ObjectFormat::Sha256) => {
                Some(*oid)
            }
            (OidKind::Sha1, ObjectFormat::Sha256) => self.lookup_sha256(oid),
            (OidKind::Sha256, ObjectFormat::Sha1) => self.lookup_sha1(oid),
        }
    }

    /// Compute canonical Git SHA-1 and SHA-256 OIDs for `raw_blob_bytes`, verify
    /// against any pre-existing entry, and record the pair in memory.
    pub fn index_blob_compat_pair(
        &mut self,
        raw_blob_bytes: &[u8],
    ) -> Result<(Oid, Oid), StoreError> {
        let (sha1, sha256) = compute_blob_compat_pair(raw_blob_bytes)?;
        self.insert_pair(sha1, sha256)?;
        Ok((sha1, sha256))
    }

    /// Return all recorded `(sha1, sha256)` pairs in deterministic sorted SHA-1 order.
    pub fn pairs(&self) -> Result<Vec<(Oid, Oid)>, StoreError> {
        let mut out = Vec::with_capacity(self.sha1_to_sha256.len());
        for (k1, &sha256) in &self.sha1_to_sha256 {
            let sha1 = Oid::from_bytes(OidKind::Sha1, k1).map_err(ObjectError::from)?;
            out.push((sha1, sha256));
        }
        Ok(out)
    }

    /// Persist the mapping table atomically via temp-file + `sync_all` + rename.
    pub fn save_atomic(&self) -> Result<(), StoreError> {
        let Some(parent) = self.path.parent() else {
            return Err(StoreError::Io(format!(
                "compat-object-map path has no parent directory: {}",
                self.path.display()
            )));
        };
        if !parent.is_dir() {
            fs::create_dir_all(parent).map_err(|e| StoreError::Io(e.to_string()))?;
        }
        let mut buf = String::with_capacity(
            COMPAT_OBJECT_MAP_HEADER.len() + 1 + self.sha1_to_sha256.len() * (40 + 1 + 64 + 1),
        );
        buf.push_str(COMPAT_OBJECT_MAP_HEADER);
        buf.push('\n');
        for (k1, sha256) in &self.sha1_to_sha256 {
            let sha1 = Oid::from_bytes(OidKind::Sha1, k1).map_err(ObjectError::from)?;
            buf.push_str(&sha1.to_hex());
            buf.push('\t');
            buf.push_str(&sha256.to_hex());
            buf.push('\n');
        }
        let seq = COMPAT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(
            ".compat-object-map.{}.{seq}.tmp",
            std::process::id()
        ));
        let write_result = (|| -> Result<(), std::io::Error> {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(buf.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = fs::remove_file(&tmp);
            return Err(StoreError::Io(e.to_string()));
        }
        if let Err(e) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(StoreError::Io(e.to_string()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const EMPTY_BLOB_SHA1: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    const EMPTY_BLOB_SHA256: &str =
        "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813";
    const HELLO_BLOB_SHA1: &str = "b6fc4c620b67d95f953a5c1c1230aaab5db5a1b0";

    #[test]
    fn validate_compat_object_format_accepts_distinct_and_none() {
        assert_eq!(
            validate_compat_object_format(ObjectFormat::Sha1, None).unwrap(),
            None
        );
        assert_eq!(
            validate_compat_object_format(ObjectFormat::Sha256, None).unwrap(),
            None
        );
        assert_eq!(
            validate_compat_object_format(ObjectFormat::Sha1, Some("sha256")).unwrap(),
            Some(ObjectFormat::Sha256)
        );
        assert_eq!(
            validate_compat_object_format(ObjectFormat::Sha1, Some(" SHA256 ")).unwrap(),
            Some(ObjectFormat::Sha256)
        );
        assert_eq!(
            validate_compat_object_format(ObjectFormat::Sha256, Some("sha1")).unwrap(),
            Some(ObjectFormat::Sha1)
        );
        assert_eq!(
            validate_compat_object_format(ObjectFormat::Sha256, Some("SHA1")).unwrap(),
            Some(ObjectFormat::Sha1)
        );
    }

    #[test]
    fn validate_compat_object_format_rejects_identical_and_unknown() {
        let same_sha1 =
            validate_compat_object_format(ObjectFormat::Sha1, Some("sha1")).unwrap_err();
        assert!(matches!(same_sha1, StoreError::CompatFormat(_)));
        assert!(same_sha1.to_string().contains("must differ"));

        let same_sha256 =
            validate_compat_object_format(ObjectFormat::Sha256, Some("sha256")).unwrap_err();
        assert!(matches!(same_sha256, StoreError::CompatFormat(_)));
        assert!(same_sha256.to_string().contains("must differ"));

        for bad in ["", "   ", "sha512", "md5", "blake3"] {
            let err = validate_compat_object_format(ObjectFormat::Sha1, Some(bad)).unwrap_err();
            assert!(
                matches!(err, StoreError::CompatFormat(_)),
                "expected CompatFormat for '{bad}', got {err:?}"
            );
        }
    }

    #[test]
    fn compat_object_map_atomic_roundtrip_and_sorted_format() {
        let tmp = TempDir::new().unwrap();
        let objects = tmp.path().join("objects");
        fs::create_dir_all(&objects).unwrap();

        let mut map = CompatObjectMap::open_or_empty(&objects).unwrap();
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);

        // Insert out of SHA-1 sort order (`e69d...` before `b6fc...`).
        let (s1_empty, s2_empty) = map.index_blob_compat_pair(b"").unwrap();
        let (s1_hello, s2_hello) = map.index_blob_compat_pair(b"hello").unwrap();
        assert_eq!(s1_empty.to_hex(), EMPTY_BLOB_SHA1);
        assert_eq!(s2_empty.to_hex(), EMPTY_BLOB_SHA256);
        assert_eq!(s1_hello.to_hex(), HELLO_BLOB_SHA1);
        assert_eq!(map.len(), 2);

        map.save_atomic().unwrap();

        // Verify deterministic sorted TSV on disk and no leftover temp files.
        let disk = fs::read_to_string(objects.join(COMPAT_OBJECT_MAP_REL_PATH)).unwrap();
        let expected = format!(
            "{COMPAT_OBJECT_MAP_HEADER}\n{}\t{}\n{}\t{}\n",
            s1_hello.to_hex(),
            s2_hello.to_hex(),
            s1_empty.to_hex(),
            s2_empty.to_hex(),
        );
        assert_eq!(disk, expected);

        let info_dir = objects.join("info");
        let leftovers: Vec<_> = fs::read_dir(&info_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        // Re-open and verify bidirectional lookup & translate.
        let reloaded = CompatObjectMap::open_or_empty(&objects).unwrap();
        assert_eq!(reloaded, map);
        assert_eq!(reloaded.lookup_sha256(&s1_empty), Some(s2_empty));
        assert_eq!(reloaded.lookup_sha1(&s2_empty), Some(s1_empty));
        assert_eq!(reloaded.lookup_sha256(&s2_empty), None);
        assert_eq!(reloaded.lookup_sha1(&s1_empty), None);
        assert_eq!(
            reloaded.translate(&s1_hello, ObjectFormat::Sha256),
            Some(s2_hello)
        );
        assert_eq!(
            reloaded.translate(&s2_hello, ObjectFormat::Sha1),
            Some(s1_hello)
        );
        assert_eq!(
            reloaded.translate(&s1_hello, ObjectFormat::Sha1),
            Some(s1_hello)
        );
        assert_eq!(
            reloaded.translate(&s2_hello, ObjectFormat::Sha256),
            Some(s2_hello)
        );
        assert_eq!(
            reloaded.pairs().unwrap(),
            vec![(s1_hello, s2_hello), (s1_empty, s2_empty)]
        );
    }

    #[test]
    fn compat_object_map_rejects_conflicting_remapping_and_wrong_kinds() {
        let tmp = TempDir::new().unwrap();
        let mut map = CompatObjectMap::open_or_empty(tmp.path().join("objects")).unwrap();

        let s1_a = Oid::from_hex(EMPTY_BLOB_SHA1).unwrap();
        let s2_a = Oid::from_hex(EMPTY_BLOB_SHA256).unwrap();
        let s1_b = Oid::from_hex(HELLO_BLOB_SHA1).unwrap();
        let s2_b =
            Oid::from_hex("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
                .unwrap();

        // Wrong OID kinds rejected fail-closed.
        assert!(matches!(
            map.insert_pair(s2_a, s1_a),
            Err(StoreError::CompatFormat(_))
        ));
        assert!(matches!(
            map.insert_pair(s1_a, s1_b),
            Err(StoreError::CompatFormat(_))
        ));
        assert!(matches!(
            map.insert_pair(s2_a, s2_b),
            Err(StoreError::CompatFormat(_))
        ));

        // First insert succeeds; identical re-insert is idempotent.
        map.insert_pair(s1_a, s2_a).unwrap();
        map.insert_pair(s1_a, s2_a).unwrap();

        // Conflicting SHA-1 -> SHA-256 remap fails closed without mutating map.
        let err1 = map.insert_pair(s1_a, s2_b).unwrap_err();
        assert!(matches!(err1, StoreError::CompatFormat(_)));
        assert_eq!(map.lookup_sha256(&s1_a), Some(s2_a));
        assert_eq!(map.lookup_sha1(&s2_b), None);

        // Conflicting SHA-256 -> SHA-1 remap fails closed without mutating map.
        let err2 = map.insert_pair(s1_b, s2_a).unwrap_err();
        assert!(matches!(err2, StoreError::CompatFormat(_)));
        assert_eq!(map.lookup_sha1(&s2_a), Some(s1_a));
        assert_eq!(map.lookup_sha256(&s1_b), None);
    }

    #[test]
    fn index_blob_compat_pair_detects_tampered_existing_entry() {
        let tmp = TempDir::new().unwrap();
        let mut map = CompatObjectMap::open_or_empty(tmp.path().join("objects")).unwrap();
        let s1_empty = Oid::from_hex(EMPTY_BLOB_SHA1).unwrap();
        let wrong_s2 =
            Oid::from_hex("1111111111111111111111111111111111111111111111111111111111111111")
                .unwrap();
        map.insert_pair(s1_empty, wrong_s2).unwrap();

        let err = map.index_blob_compat_pair(b"").unwrap_err();
        assert!(matches!(err, StoreError::CompatFormat(_)));
    }

    #[test]
    fn open_or_empty_rejects_corrupt_header_and_malformed_lines() {
        let tmp = TempDir::new().unwrap();
        let objects = tmp.path().join("objects");
        let map_path = objects.join(COMPAT_OBJECT_MAP_REL_PATH);
        fs::create_dir_all(map_path.parent().unwrap()).unwrap();

        // Empty file.
        fs::write(&map_path, "").unwrap();
        assert!(matches!(
            CompatObjectMap::open_or_empty(&objects),
            Err(StoreError::CompatFormat(_))
        ));

        // Wrong version header.
        fs::write(&map_path, "# arks-compat-object-map v99\n").unwrap();
        assert!(matches!(
            CompatObjectMap::open_or_empty(&objects),
            Err(StoreError::CompatFormat(_))
        ));

        // Missing tab delimiter.
        fs::write(
            &map_path,
            format!("{COMPAT_OBJECT_MAP_HEADER}\n{EMPTY_BLOB_SHA1} {EMPTY_BLOB_SHA256}\n"),
        )
        .unwrap();
        assert!(matches!(
            CompatObjectMap::open_or_empty(&objects),
            Err(StoreError::CompatFormat(_))
        ));

        // Conflicting duplicate lines inside persisted file.
        fs::write(
            &map_path,
            format!(
                "{COMPAT_OBJECT_MAP_HEADER}\n\
                 {EMPTY_BLOB_SHA1}\t{EMPTY_BLOB_SHA256}\n\
                 {EMPTY_BLOB_SHA1}\t2222222222222222222222222222222222222222222222222222222222222222\n"
            ),
        )
        .unwrap();
        assert!(matches!(
            CompatObjectMap::open_or_empty(&objects),
            Err(StoreError::CompatFormat(_))
        ));
    }
}
