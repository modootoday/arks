//! On-disk validation, canonical containment, and atomic persistence for
//! `.git/arks/kinetic/lanes/<lane>.json` and lane operation snapshots.

use crate::atomic::{read_file_if_exists_retrying, remove_file_if_exists, write_atomic};
use crate::envelope::ChangeUid;
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, is_kinetic_enabled, lanes_dir};
use crate::lanes::{LANE_SCHEMA_VERSION, LaneOpSnapshot, LaneRecord};
use arks_oid::Oid;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

thread_local! {
    static HELD_LANE_LOCKS: RefCell<HashMap<PathBuf, usize>> = RefCell::new(HashMap::new());
}

const LANE_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
const LANE_LOCK_STALE_MS: u128 = 120_000;

/// Reentrant per-repository exclusive lock guard over `.git/arks/kinetic/lanes/.lanes.lock`.
///
/// Serializes mutating virtual-lane operations across concurrent processes and threads
/// while permitting reentrant acquisitions on the same thread (e.g. `cmd_lane_commit`
/// spanning auto-attribution, commit, and amend).
#[derive(Debug)]
pub struct LaneLockGuard {
    key: PathBuf,
    released: bool,
}

impl Drop for LaneLockGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        HELD_LANE_LOCKS.with(|map| {
            let mut m = map.borrow_mut();
            if let Some(depth) = m.get_mut(&self.key) {
                if *depth > 1 {
                    *depth -= 1;
                    return;
                }
                m.remove(&self.key);
            }
            let _ = remove_file_if_exists(&self.key);
        });
    }
}

fn is_lane_lock_stale(lock_path: &Path) -> bool {
    let now = crate::atomic::now_ms() as u128;
    if let Ok(text) = fs::read_to_string(lock_path) {
        for line in text.lines() {
            if let Some(raw_ts) = line.strip_prefix("ts_ms=")
                && let Ok(ts) = raw_ts.trim().parse::<u128>()
            {
                return now.saturating_sub(ts) > LANE_LOCK_STALE_MS;
            }
        }
    }
    if let Ok(meta) = fs::metadata(lock_path)
        && let Ok(mtime) = meta.modified()
        && let Ok(elapsed) = SystemTime::now().duration_since(mtime)
    {
        return elapsed.as_millis() > LANE_LOCK_STALE_MS;
    }
    false
}

/// Acquire the repository-scoped virtual-lane mutation lock (`.git/arks/kinetic/lanes/.lanes.lock`).
pub fn acquire_lane_lock(common_dir: &Path) -> Result<LaneLockGuard, KineticError> {
    let dir = lanes_dir(common_dir);
    if !is_kinetic_enabled(common_dir) || !dir.is_dir() {
        ensure_kinetic_layout(common_dir)?;
    }
    let canon_dir = fs::canonicalize(&dir).unwrap_or(dir);
    let lock_path = canon_dir.join(".lanes.lock");

    let already_held = HELD_LANE_LOCKS.with(|map| {
        let mut m = map.borrow_mut();
        if let Some(depth) = m.get_mut(&lock_path) {
            *depth += 1;
            true
        } else {
            false
        }
    });
    if already_held {
        return Ok(LaneLockGuard {
            key: lock_path,
            released: false,
        });
    }

    let started = Instant::now();
    let pid = std::process::id();
    let mut attempt = 0u64;
    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let ts = crate::atomic::now_ms();
                let body = format!("pid={pid}\nts_ms={ts}\n");
                let _ = file.write_all(body.as_bytes());
                drop(file);
                HELD_LANE_LOCKS.with(|map| {
                    map.borrow_mut().insert(lock_path.clone(), 1);
                });
                return Ok(LaneLockGuard {
                    key: lock_path,
                    released: false,
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_lane_lock_stale(&lock_path) {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                if started.elapsed() >= LANE_LOCK_TIMEOUT {
                    return Err(KineticError::Io(format!(
                        "timed out waiting for virtual lane lock `{}`",
                        lock_path.display()
                    )));
                }
                attempt = attempt.saturating_add(1);
                let jitter = (attempt.wrapping_mul(17).wrapping_add(u64::from(pid))) % 40;
                let sleep_ms = (10 + jitter).min(80);
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
            Err(err) => return Err(err.into()),
        }
    }
}

const MAX_LANE_NAME_LEN: usize = 64;

/// Validate a virtual lane identifier per SoT §2.2.
///
/// Enforces:
/// - Length `1..=64` ASCII bytes.
/// - Allowed characters `[A-Za-z0-9._-]`, starting with `[A-Za-z0-9]`.
/// - Rejects `.`, `..`, any `..` substring, `/`, `\`, `:`, `\0`, whitespace,
///   control characters, leading `-`, and trailing `.` or `.lock`.
pub fn validate_lane_name(name: &str) -> Result<(), KineticError> {
    if name.is_empty() || name.len() > MAX_LANE_NAME_LEN {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: length must be 1..={MAX_LANE_NAME_LEN} ASCII bytes"
        )));
    }
    if !name.is_ascii() {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: must be ASCII"
        )));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: `.` and `..` are forbidden"
        )));
    }
    if name.starts_with('-') {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: leading `-` is forbidden"
        )));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: must start with [A-Za-z0-9]"
        )));
    }
    for &b in bytes {
        if !(b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-') {
            return Err(KineticError::InvalidFormat(format!(
                "invalid lane name `{name}`: disallowed character `{}`",
                b as char
            )));
        }
    }
    if name.ends_with('.') || name.to_ascii_lowercase().ends_with(".lock") {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: trailing `.` or `.lock` is forbidden"
        )));
    }
    Ok(())
}

/// Validate and normalize a repo-relative POSIX path without `..`, root prefixes, or NUL bytes.
pub fn validate_repo_rel_path(path: &str) -> Result<String, KineticError> {
    if path.is_empty()
        || path.contains('\0')
        || path.contains('\\')
        || path.contains(':')
        || path.starts_with('/')
        || path.ends_with('/')
        || path.chars().any(char::is_control)
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid repo-relative path `{path}`"
        )));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(KineticError::InvalidFormat(format!(
                "invalid repo-relative path `{path}`: disallowed segment `{seg}`"
            )));
        }
    }
    Ok(path.to_string())
}

/// Resolve `.git/arks/kinetic/lanes/<lane>.json` with strict name validation
/// and canonical containment inside `lanes_dir(common_dir)`.
pub fn lane_manifest_path(common_dir: &Path, name: &str) -> Result<PathBuf, KineticError> {
    validate_lane_name(name)?;
    let dir = lanes_dir(common_dir);
    let candidate = dir.join(format!("{name}.json"));
    verify_contained_path(&dir, &candidate)?;
    Ok(candidate)
}

fn verify_contained_path(dir: &Path, candidate: &Path) -> Result<(), KineticError> {
    if dir.exists() {
        let dir_meta = fs::symlink_metadata(dir)?;
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            return Err(KineticError::InvalidFormat(format!(
                "lanes directory `{}` must be a real directory",
                dir.display()
            )));
        }
        let canon_dir = fs::canonicalize(dir)?;
        match fs::symlink_metadata(candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(KineticError::InvalidFormat(format!(
                        "lane path `{}` must not be a symlink",
                        candidate.display()
                    )));
                }
                let canon_path = fs::canonicalize(candidate)?;
                if canon_path.parent() != Some(canon_dir.as_path())
                    || !canon_path.starts_with(&canon_dir)
                {
                    return Err(KineticError::InvalidFormat(format!(
                        "lane path `{}` escapes lanes directory `{}`",
                        canon_path.display(),
                        canon_dir.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(parent) = candidate.parent() else {
                    return Err(KineticError::InvalidFormat(
                        "lane path missing parent directory".into(),
                    ));
                };
                let canon_parent = fs::canonicalize(parent)?;
                if canon_parent != canon_dir {
                    return Err(KineticError::InvalidFormat(format!(
                        "lane path `{}` escapes lanes directory `{}`",
                        candidate.display(),
                        canon_dir.display()
                    )));
                }
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn validate_lane_record(record: &LaneRecord) -> Result<(), KineticError> {
    if record.schema != LANE_SCHEMA_VERSION {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported lane schema version {} (expected {LANE_SCHEMA_VERSION})",
            record.schema
        )));
    }
    validate_lane_name(&record.name)?;
    Oid::from_hex(&record.base_commit_oid).map_err(|err| {
        KineticError::InvalidFormat(format!(
            "invalid lane `{}` base_commit_oid `{}`: {err}",
            record.name, record.base_commit_oid
        ))
    })?;
    Oid::from_hex(&record.head_commit_oid).map_err(|err| {
        KineticError::InvalidFormat(format!(
            "invalid lane `{}` head_commit_oid `{}`: {err}",
            record.name, record.head_commit_oid
        ))
    })?;
    if let Some(ref tree_hex) = record.unapplied_tree_oid {
        Oid::from_hex(tree_hex).map_err(|err| {
            KineticError::InvalidFormat(format!(
                "invalid lane `{}` unapplied_tree_oid `{tree_hex}`: {err}",
                record.name
            ))
        })?;
    }
    ChangeUid::parse_flexible(&record.change_uid).map_err(|err| {
        KineticError::InvalidFormat(format!(
            "invalid lane `{}` change_uid `{}`: {err}",
            record.name, record.change_uid
        ))
    })?;
    for file in &record.owned_files {
        validate_repo_rel_path(file)?;
    }
    for hunk in &record.owned_hunks {
        validate_repo_rel_path(&hunk.path)?;
    }
    Ok(())
}

/// Atomically persist `record` at `.git/arks/kinetic/lanes/<lane>.json`.
pub fn save_lane(common_dir: &Path, record: &LaneRecord) -> Result<(), KineticError> {
    validate_lane_record(record)?;
    if !is_kinetic_enabled(common_dir) || !lanes_dir(common_dir).is_dir() {
        ensure_kinetic_layout(common_dir)?;
    }
    let path = lane_manifest_path(common_dir, &record.name)?;
    let bytes = serde_json::to_vec_pretty(record)?;
    write_atomic(&path, &bytes)
}

/// Load a lane manifest by name without mutating `.git/arks/kinetic/`.
pub fn load_lane(common_dir: &Path, name: &str) -> Result<LaneRecord, KineticError> {
    validate_lane_name(name)?;
    let dir = lanes_dir(common_dir);
    if !dir.is_dir() {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    }
    let path = lane_manifest_path(common_dir, name)?;
    let Some(bytes) = read_file_if_exists_retrying(&path)? else {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    };
    let rec: LaneRecord = serde_json::from_slice(&bytes)?;
    if rec.name != name {
        return Err(KineticError::InvalidFormat(format!(
            "corrupt lane manifest `{}`: payload name `{}` does not match `{name}`",
            path.display(),
            rec.name
        )));
    }
    validate_lane_record(&rec)?;
    Ok(rec)
}

/// List all virtual lanes sorted by `name` strictly read-only.
///
/// Returns an empty vector without creating any directories if `lanes/` does not exist.
pub fn list_lanes(common_dir: &Path) -> Result<Vec<LaneRecord>, KineticError> {
    let dir = lanes_dir(common_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if file_name.starts_with('.') || file_name.ends_with(".tmp") {
            continue;
        }
        let ft = entry.file_type()?;
        if !ft.is_file() {
            continue;
        }
        let Some(stem) = file_name.strip_suffix(".json") else {
            continue;
        };
        validate_lane_name(stem)?;
        let Some(bytes) = read_file_if_exists_retrying(&entry.path())? else {
            continue;
        };
        let rec: LaneRecord = serde_json::from_slice(&bytes)?;
        if rec.name != stem {
            return Err(KineticError::InvalidFormat(format!(
                "corrupt lane manifest `{}`: name mismatch `{}`",
                entry.path().display(),
                rec.name
            )));
        }
        validate_lane_record(&rec)?;
        out.push(rec);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Load all lanes into a `BTreeMap<name, LaneRecord>` (read-only).
pub(crate) fn load_lanes_map(
    common_dir: &Path,
) -> Result<BTreeMap<String, LaneRecord>, KineticError> {
    let mut map = BTreeMap::new();
    for lane in list_lanes(common_dir)? {
        map.insert(lane.name.clone(), lane);
    }
    Ok(map)
}

/// Delete a virtual lane manifest file from `.git/arks/kinetic/lanes/`.
pub fn delete_lane(common_dir: &Path, name: &str) -> Result<(), KineticError> {
    let path = lane_manifest_path(common_dir, name)?;
    if !path.is_file() {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    }
    remove_file_if_exists(&path)?;
    Ok(())
}

fn lane_snapshots_dir(common_dir: &Path) -> PathBuf {
    lanes_dir(common_dir).join("snapshots")
}

fn validate_op_id(op_id: &str) -> Result<&str, KineticError> {
    let norm = op_id.trim();
    if norm.len() < 3
        || !norm
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(KineticError::InvalidOp(format!(
            "invalid lane snapshot op_id `{op_id}`"
        )));
    }
    Ok(norm)
}

/// Persist a pre/post lane operation snapshot keyed by `op_id` under
/// `.git/arks/kinetic/lanes/snapshots/<op_id>.json`.
pub fn save_lane_op_snapshot(
    common_dir: &Path,
    snapshot: &LaneOpSnapshot,
) -> Result<(), KineticError> {
    let id = validate_op_id(&snapshot.op_id)?;
    let dir = lane_snapshots_dir(common_dir);
    if !dir.is_dir() {
        fs::create_dir_all(&dir)?;
    }
    let path = dir.join(format!("{id}.json"));
    verify_contained_path(&dir, &path)?;
    let bytes = serde_json::to_vec_pretty(snapshot)?;
    write_atomic(&path, &bytes)
}

/// Load a persisted lane operation snapshot by `op_id`.
pub fn load_lane_op_snapshot(
    common_dir: &Path,
    op_id: &str,
) -> Result<Option<LaneOpSnapshot>, KineticError> {
    let id = validate_op_id(op_id)?;
    let dir = lane_snapshots_dir(common_dir);
    if !dir.is_dir() {
        return Ok(None);
    }
    let path = dir.join(format!("{id}.json"));
    verify_contained_path(&dir, &path)?;
    let Some(bytes) = read_file_if_exists_retrying(&path)? else {
        return Ok(None);
    };
    let snap: LaneOpSnapshot = serde_json::from_slice(&bytes)?;
    if snap.op_id != id {
        return Err(KineticError::InvalidOp(format!(
            "corrupt lane snapshot `{}`: op_id mismatch `{}`",
            path.display(),
            snap.op_id
        )));
    }
    Ok(Some(snap))
}

/// Replace all `.git/arks/kinetic/lanes/<lane>.json` files on disk to match `target`.
pub(crate) fn restore_lanes_map(
    common_dir: &Path,
    target: &BTreeMap<String, LaneRecord>,
) -> Result<Vec<String>, KineticError> {
    let current = load_lanes_map(common_dir)?;
    for existing_name in current.keys() {
        if !target.contains_key(existing_name) {
            let path = lane_manifest_path(common_dir, existing_name)?;
            remove_file_if_exists(&path)?;
        }
    }
    let mut restored = Vec::with_capacity(target.len());
    for (name, rec) in target {
        save_lane(common_dir, rec)?;
        restored.push(name.clone());
    }
    Ok(restored)
}
