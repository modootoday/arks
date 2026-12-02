//! Unified embedded SQLite (`WAL`) storage and authenticated envelope-encrypted
//! Actions secrets for `arks serve` [`ForgeStore`](super::store::ForgeStore).
//!
//! Layout inside `<active_forge_dir>`:
//! - `store.db` (`WAL`, `synchronous = NORMAL`, `busy_timeout = 15000`, `foreign_keys = ON`)
//! - `secrets.kek` (32-byte CSPRNG KEK, `0600` on Unix, when `ARKS_SERVE_SECRETS_KEK` is unset)
//! - `store.json.bak` (lossless pre-migration backup snapshot when migrating legacy `store.json`)
//!
//! Plaintext secret values are never written to SQLite `forge_snapshot`, `store.json`, or logs.

use super::store::{
    CURRENT_SCHEMA_VERSION, FileLockGuard, ForgeStore, acquire_lockfile, acquire_store_lock,
    active_forge_dir, atomic_write_file, atomic_write_file_0600, invalidate_store_cache, now_unix,
    store_path,
};
use base64::Engine as _;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom as _, SystemRandom};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension as _, Transaction, TransactionBehavior,
    params,
};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering, compiler_fence};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SQLITE_MAGIC_HEADER: &[u8; 16] = b"SQLite format 3\0";
const ENV_SECRETS_KEK: &str = "ARKS_SERVE_SECRETS_KEK";
const SECRET_AAD_VERSION: i64 = 1;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const BUSY_TIMEOUT_MS: u64 = 15_000;
const BUSY_RETRY_BUDGET: Duration = Duration::from_secs(20);
const BUSY_MAX_ATTEMPTS: u32 = 256;
const EMPTY_DB_RETRY_BUDGET: Duration = Duration::from_millis(500);
const EMPTY_DB_MAX_ATTEMPTS: u32 = 24;

const SCHEMA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS forge_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS forge_snapshot (id INTEGER PRIMARY KEY CHECK (id = 1), schema_version INTEGER NOT NULL, payload_json TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS action_secrets (name TEXT PRIMARY KEY, wrapped_dek BLOB NOT NULL, dek_nonce BLOB NOT NULL, ciphertext BLOB NOT NULL, data_nonce BLOB NOT NULL, aad_version INTEGER NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);";

const WRITE_PRAGMAS_SQL: &str = "PRAGMA busy_timeout = 15000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;";
const READ_PRAGMAS_SQL: &str = "PRAGMA busy_timeout = 15000; PRAGMA foreign_keys = ON;";

static WRITE_EPOCHS: OnceLock<RwLock<HashMap<PathBuf, u64>>> = OnceLock::new();

pub(crate) fn db_write_epoch(db_path: &Path) -> u64 {
    WRITE_EPOCHS
        .get_or_init(|| RwLock::new(HashMap::new()))
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(db_path)
        .copied()
        .unwrap_or(0)
}

fn bump_db_write_epoch(db_path: &Path) -> u64 {
    let mut map = WRITE_EPOCHS
        .get_or_init(|| RwLock::new(HashMap::new()))
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(db_path.to_path_buf()).or_insert(0);
    *entry = entry.wrapping_add(1);
    *entry
}

/// Canonical SQLite WAL database path (`<active_forge_dir>/store.db`).
pub fn sqlite_db_path(git_dir: &Path) -> PathBuf {
    active_forge_dir(git_dir).join("store.db")
}

/// Operator auto-generated KEK path (`<active_forge_dir>/secrets.kek`).
pub fn secrets_kek_path(git_dir: &Path) -> PathBuf {
    active_forge_dir(git_dir).join("secrets.kek")
}

fn secrets_kek_lock_path(git_dir: &Path) -> PathBuf {
    active_forge_dir(git_dir).join("secrets.kek.lock")
}

fn acquire_kek_lock(git_dir: &Path) -> Result<FileLockGuard, String> {
    acquire_lockfile(&secrets_kek_lock_path(git_dir))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn zeroize(buf: &mut [u8]) {
    buf.fill(0);
    compiler_fence(Ordering::SeqCst);
    let _ = std::hint::black_box(buf);
}

fn zeroize_string(s: String) {
    let mut bytes = s.into_bytes();
    zeroize(&mut bytes);
}

struct ZeroizingKey([u8; KEY_LEN]);

impl ZeroizingKey {
    fn new(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    fn as_mut_bytes(&mut self) -> &mut [u8; KEY_LEN] {
        &mut self.0
    }
}

impl Drop for ZeroizingKey {
    fn drop(&mut self) {
        self.0.fill(0);
        compiler_fence(Ordering::SeqCst);
        let _ = std::hint::black_box(&mut self.0);
    }
}

fn ct_eq_32(a: &[u8; KEY_LEN], b: &[u8; KEY_LEN]) -> bool {
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

enum SqliteOpError {
    Sqlite(rusqlite::Error),
    Busy,
    Msg(String),
}
impl From<rusqlite::Error> for SqliteOpError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    ) || matches!(
        err,
        rusqlite::Error::SqliteFailure(f, _) if matches!(f.extended_code & 0xff, 5 | 6)
    )
}

fn busy_jitter_sleep(attempt: u32) {
    static JITTER_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = JITTER_SEQ.fetch_add(1, Ordering::Relaxed);
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let mut x = seq
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(ns ^ ((attempt as u64) << 17));
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    std::thread::sleep(Duration::from_millis(
        1 + ((x ^ (x >> 31)) % (2u64 << attempt.min(4))),
    ));
}

fn with_busy_retry_or_empty<T, F: FnMut() -> Result<T, SqliteOpError>>(
    mut op: F,
) -> Result<Option<T>, String> {
    let start = Instant::now();
    let deadline = start + BUSY_RETRY_BUDGET;
    let empty_deadline = start + EMPTY_DB_RETRY_BUDGET;
    let mut attempt = 0u32;
    let mut empty_attempts = 0u32;
    loop {
        match op() {
            Ok(val) => return Ok(Some(val)),
            Err(SqliteOpError::Busy) => {
                if empty_attempts < EMPTY_DB_MAX_ATTEMPTS && Instant::now() < empty_deadline {
                    busy_jitter_sleep(empty_attempts);
                    empty_attempts += 1;
                    continue;
                }
                return Ok(None);
            }
            Err(SqliteOpError::Sqlite(err))
                if is_sqlite_busy(&err)
                    && attempt < BUSY_MAX_ATTEMPTS
                    && Instant::now() < deadline =>
            {
                busy_jitter_sleep(attempt);
                attempt += 1;
            }
            Err(SqliteOpError::Sqlite(err)) => return Err(format!("sqlite error: {err}")),
            Err(SqliteOpError::Msg(msg)) => return Err(msg),
        }
    }
}

fn with_busy_retry<T, F: FnMut() -> Result<T, SqliteOpError>>(op: F) -> Result<T, String> {
    match with_busy_retry_or_empty(op)? {
        Some(val) => Ok(val),
        None => Err("sqlite database busy (uninitialized)".into()),
    }
}

fn open_conn(db_path: &Path, create: bool) -> Result<Connection, SqliteOpError> {
    if create && let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| SqliteOpError::Msg(format!("create forge dir: {e}")))?;
    }
    if db_path.exists() || !create {
        match fs::metadata(db_path) {
            Ok(meta) if meta.len() == 0 => {
                if !create {
                    return Err(SqliteOpError::Busy);
                }
                // Treat a 0-byte file on `create == true` as an uninitialized SQLite
                // database so concurrent creators let SQLite open/lock/initialize it.
            }
            Ok(_) => {
                let mut f = fs::File::open(db_path)
                    .map_err(|e| SqliteOpError::Msg(format!("open {}: {e}", db_path.display())))?;
                let mut hdr = [0u8; 16];
                if f.read_exact(&mut hdr).is_err() || &hdr != SQLITE_MAGIC_HEADER {
                    return Err(SqliteOpError::Msg(format!(
                        "corrupt sqlite forge store {}",
                        db_path.display()
                    )));
                }
            }
            Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(SqliteOpError::Msg(format!(
                    "open {}: {e}",
                    db_path.display()
                )));
            }
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | if create {
            OpenFlags::SQLITE_OPEN_CREATE
        } else {
            OpenFlags::empty()
        };
    let conn = Connection::open_with_flags(db_path, flags)?;
    conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
    if create {
        conn.execute_batch(WRITE_PRAGMAS_SQL)?;
    } else {
        conn.execute_batch(READ_PRAGMAS_SQL)?;
        let table_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table'",
            [],
            |r| r.get(0),
        )?;
        if table_count == 0 {
            return Err(SqliteOpError::Busy);
        }
    }
    Ok(conn)
}

fn with_immediate_tx<T, F: FnMut(&Transaction<'_>) -> Result<T, SqliteOpError>>(
    db_path: &Path,
    mut f: F,
) -> Result<T, String> {
    with_busy_retry(|| {
        let mut conn = open_conn(db_path, true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA_SQL)?;
        let res = f(&tx)?;
        tx.commit()?;
        Ok(res)
    })
}

fn read_snapshot_row(conn: &Connection) -> Result<Option<(u32, String)>, SqliteOpError> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT schema_version,payload_json FROM forge_snapshot WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((ver, payload)) = row else {
        return Ok(None);
    };
    let ver_u32 = u32::try_from(ver)
        .map_err(|_| SqliteOpError::Msg(format!("invalid schema_version {ver}")))?;
    if ver_u32 > CURRENT_SCHEMA_VERSION {
        return Err(SqliteOpError::Msg(format!(
            "future sqlite schema_version {ver_u32}"
        )));
    }
    Ok(Some((ver_u32, payload)))
}

fn upsert_snapshot_in_tx(
    tx: &Transaction<'_>,
    w: &SnapshotWrite<'_>,
    now: i64,
) -> Result<(), SqliteOpError> {
    tx.execute(
        "INSERT INTO forge_snapshot (id,schema_version,payload_json,updated_at) VALUES (1,?1,?2,?3) \
         ON CONFLICT(id) DO UPDATE SET schema_version=excluded.schema_version,\
         payload_json=excluded.payload_json,updated_at=excluded.updated_at",
        params![i64::from(w.schema_version), w.sanitized_payload_json, now],
    )?;
    tx.execute(
        "INSERT INTO forge_meta (key,value) VALUES ('schema_version',?1),('mirror_json_sha256',?2) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![w.schema_version.to_string(), w.mirror_json_sha256],
    )?;
    Ok(())
}

pub(crate) struct LoadedSnapshot {
    pub snapshot: Option<(u32, String)>,
    pub mirror_json_sha256: Option<String>,
    pub utf8_secrets: BTreeMap<String, String>,
}

pub(crate) struct SavedSnapshotInfo {
    pub db_epoch: u64,
    pub synced_utf8_secrets: Option<BTreeMap<String, String>>,
}

pub(crate) struct SnapshotWrite<'a> {
    pub schema_version: u32,
    pub sanitized_payload_json: &'a str,
    pub mirror_json_sha256: &'a str,
    pub upsert_secrets: &'a [(&'a str, &'a [u8])],
    pub delete_secrets: &'a [&'a str],
}

fn decrypt_secret_rows(
    kek: &ZeroizingKey,
    rows: &[(String, EncryptedSecretRow)],
) -> Result<BTreeMap<String, String>, String> {
    let mut utf8_secrets = BTreeMap::new();
    for (name, row) in rows {
        let pt = open_secret(kek.as_bytes(), name, row)?;
        match String::from_utf8(pt) {
            Ok(val) => {
                utf8_secrets.insert(name.clone(), val);
            }
            Err(e) => {
                let mut bytes = e.into_bytes();
                zeroize(&mut bytes);
            }
        }
    }
    Ok(utf8_secrets)
}

fn decrypt_rows_with_rotation_retry(
    git_dir: &Path,
    db: &Path,
    rows: Vec<(String, EncryptedSecretRow)>,
) -> Result<BTreeMap<String, String>, String> {
    let _kek_lock = acquire_kek_lock(git_dir)?;
    let kek = load_or_create_kek_locked(git_dir)?;
    match decrypt_secret_rows(&kek, &rows) {
        Ok(map) => Ok(map),
        Err(first_err) => {
            let Some(fresh_rows) = with_busy_retry_or_empty(|| {
                let conn = open_conn(db, false)?;
                fetch_all_secret_rows(&conn)
            })?
            else {
                return Err(first_err);
            };
            decrypt_secret_rows(&kek, &fresh_rows)
        }
    }
}

/// Load authoritative state from `<active_forge_dir>/store.db` if it exists and is initialized.
pub(crate) fn load_snapshot(git_dir: &Path) -> Result<Option<LoadedSnapshot>, String> {
    let db = sqlite_db_path(git_dir);
    if !db.exists() {
        return Ok(None);
    }
    let Some((snapshot, mirror_json_sha256, rows)) = with_busy_retry_or_empty(|| {
        let conn = open_conn(&db, false)?;
        let snapshot = read_snapshot_row(&conn)?;
        let q = "SELECT value FROM forge_meta WHERE key='mirror_json_sha256'";
        let mirror_json_sha256: Option<String> = conn.query_row(q, [], |r| r.get(0)).optional()?;
        let rows = fetch_all_secret_rows(&conn)?;
        Ok((snapshot, mirror_json_sha256, rows))
    })?
    else {
        return Ok(None);
    };
    let utf8_secrets = if rows.is_empty() {
        BTreeMap::new()
    } else {
        decrypt_rows_with_rotation_retry(git_dir, &db, rows)?
    };
    Ok(Some(LoadedSnapshot {
        snapshot,
        mirror_json_sha256,
        utf8_secrets,
    }))
}

fn seal_pairs_locked<'a>(
    git_dir: &Path,
    items: impl Iterator<Item = (&'a str, &'a [u8])>,
) -> Result<Vec<(String, SealedSecret)>, String> {
    let list: Vec<_> = items.collect();
    if list.is_empty() {
        return Ok(Vec::new());
    }
    for &(name, _) in &list {
        validate_secret_name(name)?;
    }
    let kek = load_or_create_kek_locked(git_dir)?;
    list.into_iter()
        .map(|(n, pt)| Ok((n.to_owned(), seal_secret(kek.as_bytes(), n, pt)?)))
        .collect()
}

/// Atomically persist a sanitized `ForgeStore` snapshot and encrypted secret delta.
pub(crate) fn save_snapshot(
    git_dir: &Path,
    write: &SnapshotWrite<'_>,
) -> Result<SavedSnapshotInfo, String> {
    let kek_lock = if write.upsert_secrets.is_empty() {
        None
    } else {
        Some(acquire_kek_lock(git_dir)?)
    };
    let sealed = if write.upsert_secrets.is_empty() {
        Vec::new()
    } else {
        seal_pairs_locked(git_dir, write.upsert_secrets.iter().copied())?
    };
    let (db, now) = (sqlite_db_path(git_dir), now_unix());
    let rows = with_immediate_tx(&db, |tx| {
        upsert_snapshot_in_tx(tx, write, now)?;
        for (name, item) in &sealed {
            insert_secret_in_tx(tx, name, item, now, true)?;
        }
        for name in write.delete_secrets {
            tx.execute("DELETE FROM action_secrets WHERE name=?1", params![name])?;
        }
        fetch_all_secret_rows(tx)
    })?;
    let db_epoch = bump_db_write_epoch(&db);
    let synced_utf8_secrets = if rows.is_empty() {
        Some(BTreeMap::new())
    } else if kek_lock.is_some() {
        load_or_create_kek_locked(git_dir)
            .ok()
            .and_then(|k| decrypt_secret_rows(&k, &rows).ok())
    } else {
        decrypt_rows_with_rotation_retry(git_dir, &db, rows).ok()
    };
    drop(kek_lock);
    Ok(SavedSnapshotInfo {
        db_epoch,
        synced_utf8_secrets,
    })
}

/// Atomically and idempotently migrate validated legacy `store.json` into `store.db`,
/// preserving a lossless `0600` backup at `store.json.bak`.
///
/// Returns `Ok(true)` if this call inserted the migrated snapshot row, or `Ok(false)` if
/// `store.db` already contained a snapshot row.
pub(crate) fn migrate_json_to_sqlite(
    git_dir: &Path,
    raw_legacy_json: &[u8],
    write: &SnapshotWrite<'_>,
) -> Result<bool, String> {
    let bak = active_forge_dir(git_dir).join("store.json.bak");
    if !bak.exists() {
        atomic_write_file_0600(&bak, raw_legacy_json)
            .map_err(|e| format!("write {}: {e}", bak.display()))?;
    }
    let _kek_lock = if write.upsert_secrets.is_empty() {
        None
    } else {
        Some(acquire_kek_lock(git_dir)?)
    };
    let sealed = if write.upsert_secrets.is_empty() {
        Vec::new()
    } else {
        seal_pairs_locked(git_dir, write.upsert_secrets.iter().copied())?
    };
    let (db, now) = (sqlite_db_path(git_dir), now_unix());
    let ts = now.to_string();
    let inserted = with_immediate_tx(&db, |tx| {
        if read_snapshot_row(tx)?.is_some() {
            return Ok(false);
        }
        upsert_snapshot_in_tx(tx, write, now)?;
        tx.execute(
            "INSERT OR IGNORE INTO forge_meta (key,value) VALUES ('migrated_from_json_at',?1)",
            params![&ts],
        )?;
        for (name, item) in &sealed {
            insert_secret_in_tx(tx, name, item, now, false)?;
        }
        Ok(true)
    })?;
    if inserted {
        let _ = bump_db_write_epoch(&db);
    }
    Ok(inserted)
}

/// Execute an atomic SQLite `BEGIN IMMEDIATE` read-modify-write update against `store.db`,
/// serialized with `ForgeStore` via the sibling store lockfile, updating the sanitized
/// `store.json` compatibility mirror and invalidating the in-process store cache.
pub fn transact_sqlite_snapshot<R, F: FnMut(&mut ForgeStore) -> R>(
    git_dir: &Path,
    mut mutator: F,
) -> Result<R, String> {
    let _store_lock = acquire_store_lock(git_dir)?;
    let json_path = store_path(git_dir);
    let (db, now) = (sqlite_db_path(git_dir), now_unix());
    let (out, payload) = with_immediate_tx(&db, |tx| {
        let mut store = match read_snapshot_row(tx)? {
            Some((_, raw)) => serde_json::from_str::<ForgeStore>(&raw)
                .map_err(|e| SqliteOpError::Msg(format!("corrupt forge_snapshot json: {e}")))?,
            None => ForgeStore::default(),
        };
        let res = mutator(&mut store);
        store.schema_version = CURRENT_SCHEMA_VERSION;
        store.action_secrets.clear();
        let payload = serde_json::to_string_pretty(&store)
            .map_err(|e| SqliteOpError::Msg(format!("serialize forge_snapshot: {e}")))?;
        let sha = sha256_hex(payload.as_bytes());
        let w = SnapshotWrite {
            schema_version: store.schema_version,
            sanitized_payload_json: &payload,
            mirror_json_sha256: &sha,
            upsert_secrets: &[],
            delete_secrets: &[],
        };
        upsert_snapshot_in_tx(tx, &w, now)?;
        Ok((res, payload))
    })?;
    let _ = bump_db_write_epoch(&db);
    let mirror_res = atomic_write_file(&json_path, payload.as_bytes()).map_err(|e| {
        format!(
            "write sanitized store.json mirror {}: {e}",
            json_path.display()
        )
    });
    invalidate_store_cache(&json_path);
    mirror_res?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Authenticated Envelope Encryption for `action_secrets`
// ---------------------------------------------------------------------------

struct SealedSecret {
    wrapped_dek: Vec<u8>,
    dek_nonce: [u8; NONCE_LEN],
    ciphertext: Vec<u8>,
    data_nonce: [u8; NONCE_LEN],
}

struct EncryptedSecretRow {
    wrapped_dek: Vec<u8>,
    dek_nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    data_nonce: Vec<u8>,
    aad_version: i64,
}

/// Validate strict secret identifier matching `[A-Za-z_][A-Za-z0-9_]{0,127}`.
pub fn validate_secret_name(name: &str) -> Result<(), String> {
    let b = name.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_');
    if ok {
        Ok(())
    } else {
        Err("invalid secret name (expected [A-Za-z_][A-Za-z0-9_]{0,127})".into())
    }
}

fn parse_kek_key(raw: &str) -> Result<ZeroizingKey, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("secrets KEK must not be empty".into());
    }
    if t.len() == KEY_LEN * 2 && t.is_ascii() {
        let mut out = ZeroizingKey::new([0u8; KEY_LEN]);
        if (0..KEY_LEN).all(|i| {
            u8::from_str_radix(&t[i * 2..i * 2 + 2], 16)
                .map(|v| out.as_mut_bytes()[i] = v)
                .is_ok()
        }) {
            return Ok(out);
        }
    }
    for eng in [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        if let Ok(mut d) = eng.decode(t) {
            let parsed = <[u8; KEY_LEN]>::try_from(d.as_slice()).map(ZeroizingKey::new);
            zeroize(&mut d);
            if let Ok(k) = parsed {
                return Ok(k);
            }
        }
    }
    Err("secrets KEK must decode to 32 bytes (64-char hex or base64)".into())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_kek_str(raw: &str) -> Result<[u8; KEY_LEN], String> {
    Ok(*parse_kek_key(raw)?.as_bytes())
}

fn read_kek_file(path: &Path) -> Result<ZeroizingKey, String> {
    let mut raw = fs::read(path).map_err(|e| format!("read KEK {}: {e}", path.display()))?;
    let res = if let Ok(key) = <[u8; KEY_LEN]>::try_from(raw.as_slice()) {
        Ok(ZeroizingKey::new(key))
    } else {
        match std::str::from_utf8(&raw) {
            Ok(text) => parse_kek_key(text),
            Err(_) => Err(format!("invalid KEK {}", path.display())),
        }
    };
    zeroize(&mut raw);
    res
}

#[cfg(unix)]
fn set_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}
#[cfg(not(unix))]
fn set_0600(_path: &Path) {}

fn is_windows_rename_retryable(err: &std::io::Error) -> bool {
    cfg!(windows)
        && (err.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(err.raw_os_error(), Some(5) | Some(32)))
}

fn rename_with_windows_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(mut last_err) if is_windows_rename_retryable(&last_err) => {
            for attempt in 0..10u32 {
                std::thread::sleep(Duration::from_millis(5 + u64::from(attempt % 5) * 5));
                match fs::rename(from, to) {
                    Ok(()) => return Ok(()),
                    Err(e) if is_windows_rename_retryable(&e) => last_err = e,
                    Err(e) => return Err(e),
                }
            }
            Err(last_err)
        }
        Err(err) => Err(err),
    }
}

fn write_kek_file_atomic(
    path: &Path,
    kek: &[u8; KEY_LEN],
    overwrite: bool,
) -> Result<bool, String> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("create KEK dir: {e}"))?;
    }
    if !overwrite && path.exists() {
        return Ok(false);
    }

    let mut data = [0u8; KEY_LEN * 2 + 1];
    for (i, &b) in kek.iter().enumerate() {
        data[i * 2] = HEX_DIGITS[(b >> 4) as usize];
        data[i * 2 + 1] = HEX_DIGITS[(b & 0x0f) as usize];
    }
    data[KEY_LEN * 2] = b'\n';

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".secrets.kek.{}.{seq}.tmp", std::process::id()));
    let write_res = opts
        .open(&tmp)
        .and_then(|mut f| f.write_all(&data).and_then(|()| f.sync_all()));
    zeroize(&mut data);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write KEK temp: {e}"));
    }
    set_0600(&tmp);

    if !overwrite {
        match fs::hard_link(&tmp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                set_0600(path);
                return Ok(true);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                return Ok(false);
            }
            Err(_) => {
                if path.exists() {
                    let _ = fs::remove_file(&tmp);
                    return Ok(false);
                }
                if let Err(e) = rename_with_windows_retry(&tmp, path) {
                    let _ = fs::remove_file(&tmp);
                    return Err(format!("publish KEK: {e}"));
                }
                set_0600(path);
                return Ok(true);
            }
        }
    }

    if let Err(e) = rename_with_windows_retry(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("replace KEK: {e}"));
    }
    set_0600(path);
    Ok(true)
}

fn load_env_kek() -> Result<Option<ZeroizingKey>, String> {
    let Ok(raw) = std::env::var(ENV_SECRETS_KEK) else {
        return Ok(None);
    };
    let non_empty = !raw.trim().is_empty();
    let res = if non_empty {
        parse_kek_key(&raw).map(Some)
    } else {
        Ok(None)
    };
    zeroize_string(raw);
    res
}

fn load_or_create_kek_locked(git_dir: &Path) -> Result<ZeroizingKey, String> {
    if let Some(env_kek) = load_env_kek()? {
        return Ok(env_kek);
    }
    let path = secrets_kek_path(git_dir);
    if path.is_file() {
        return read_kek_file(&path);
    }
    let mut kek = ZeroizingKey::new([0u8; KEY_LEN]);
    SystemRandom::new()
        .fill(kek.as_mut_bytes())
        .map_err(|_| "CSPRNG failed generating KEK".to_string())?;
    if write_kek_file_atomic(&path, kek.as_bytes(), false)? {
        Ok(kek)
    } else {
        drop(kek);
        read_kek_file(&path)
    }
}

fn load_or_create_kek_zeroizing(git_dir: &Path) -> Result<ZeroizingKey, String> {
    if let Some(env_kek) = load_env_kek()? {
        return Ok(env_kek);
    }
    let _kek_lock = acquire_kek_lock(git_dir)?;
    load_or_create_kek_locked(git_dir)
}

/// Load the 32-byte operator KEK from `ARKS_SERVE_SECRETS_KEK` (64-char hex or base64),
/// or auto-generate and persist `<active_forge_dir>/secrets.kek` (`0600` on Unix).
pub fn load_or_create_kek(git_dir: &Path) -> Result<[u8; KEY_LEN], String> {
    Ok(*load_or_create_kek_zeroizing(git_dir)?.as_bytes())
}

fn aead_seal(
    key: &[u8; KEY_LEN],
    n: [u8; NONCE_LEN],
    aad: &str,
    pt: &[u8],
) -> Result<Vec<u8>, String> {
    let k = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, key).map_err(|_| "AEAD key")?);
    let mut out = pt.to_vec();
    let (nonce, aad) = (Nonce::assume_unique_for_key(n), Aad::from(aad.as_bytes()));
    k.seal_in_place_append_tag(nonce, aad, &mut out)
        .map_err(|_| "AEAD seal failed")?;
    Ok(out)
}

fn aead_open(key: &[u8; KEY_LEN], n: &[u8], aad: &str, ct: &[u8]) -> Result<Vec<u8>, String> {
    let n: [u8; NONCE_LEN] = n.try_into().map_err(|_| "corrupt AEAD nonce length")?;
    let k = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, key).map_err(|_| "AEAD key")?);
    let mut buf = ct.to_vec();
    let (nonce, aad) = (Nonce::assume_unique_for_key(n), Aad::from(aad.as_bytes()));
    let len = k
        .open_in_place(nonce, aad, &mut buf)
        .map_err(|_| "AEAD auth failed")?
        .len();
    buf.truncate(len);
    Ok(buf)
}

fn seal_secret(kek: &[u8; KEY_LEN], name: &str, pt: &[u8]) -> Result<SealedSecret, String> {
    let rng = SystemRandom::new();
    let mut dek = ZeroizingKey::new([0u8; KEY_LEN]);
    let (mut dn, mut kn) = ([0u8; NONCE_LEN], [0u8; NONCE_LEN]);
    rng.fill(dek.as_mut_bytes())
        .and_then(|()| rng.fill(&mut dn))
        .and_then(|()| rng.fill(&mut kn))
        .map_err(|_| "CSPRNG failed sealing secret".to_string())?;
    let ct = aead_seal(
        dek.as_bytes(),
        dn,
        &format!("arks-secret-v{SECRET_AAD_VERSION}:{name}"),
        pt,
    )?;
    let wd = aead_seal(
        kek,
        kn,
        &format!("arks-dek-v{SECRET_AAD_VERSION}:{name}"),
        dek.as_bytes(),
    )?;
    Ok(SealedSecret {
        wrapped_dek: wd,
        dek_nonce: kn,
        ciphertext: ct,
        data_nonce: dn,
    })
}

fn unwrap_dek(
    kek: &[u8; KEY_LEN],
    name: &str,
    r: &EncryptedSecretRow,
) -> Result<ZeroizingKey, String> {
    if r.aad_version != SECRET_AAD_VERSION {
        return Err(format!("unsupported secret aad_version {}", r.aad_version));
    }
    let aad = format!("arks-dek-v{}:{name}", r.aad_version);
    let mut open = aead_open(kek, &r.dek_nonce, &aad, &r.wrapped_dek)
        .map_err(|_| format!("secret DEK auth failed for '{name}'"))?;
    let res = <[u8; KEY_LEN]>::try_from(open.as_slice())
        .map(ZeroizingKey::new)
        .map_err(|_| format!("corrupt DEK length for '{name}'"));
    zeroize(&mut open);
    res
}

fn open_secret(kek: &[u8; KEY_LEN], name: &str, r: &EncryptedSecretRow) -> Result<Vec<u8>, String> {
    let dek = unwrap_dek(kek, name, r)?;
    let aad = format!("arks-secret-v{}:{name}", r.aad_version);
    aead_open(dek.as_bytes(), &r.data_nonce, &aad, &r.ciphertext)
        .map_err(|_| format!("secret ciphertext auth failed for '{name}'"))
}

fn insert_secret_in_tx(
    tx: &Transaction<'_>,
    name: &str,
    s: &SealedSecret,
    now: i64,
    overwrite: bool,
) -> Result<(), SqliteOpError> {
    let tail = if overwrite {
        "UPDATE SET wrapped_dek=excluded.wrapped_dek,dek_nonce=excluded.dek_nonce,\
         ciphertext=excluded.ciphertext,data_nonce=excluded.data_nonce,\
         aad_version=excluded.aad_version,updated_at=excluded.updated_at"
    } else {
        "NOTHING"
    };
    let sql = format!(
        "INSERT INTO action_secrets (name,wrapped_dek,dek_nonce,ciphertext,data_nonce,\
         aad_version,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8) \
         ON CONFLICT(name) DO {tail}"
    );
    let (wd, dn, ct, kn) = (
        &s.wrapped_dek,
        &s.data_nonce[..],
        &s.ciphertext,
        &s.dek_nonce[..],
    );
    tx.execute(
        &sql,
        params![name, wd, kn, ct, dn, SECRET_AAD_VERSION, now, now],
    )?;
    Ok(())
}

impl EncryptedSecretRow {
    fn from_row(r: &rusqlite::Row<'_>, off: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            wrapped_dek: r.get(off)?,
            dek_nonce: r.get(off + 1)?,
            ciphertext: r.get(off + 2)?,
            data_nonce: r.get(off + 3)?,
            aad_version: r.get(off + 4)?,
        })
    }
}

fn fetch_all_secret_rows(
    conn: &Connection,
) -> Result<Vec<(String, EncryptedSecretRow)>, SqliteOpError> {
    let mut stmt = conn.prepare(
        "SELECT name,wrapped_dek,dek_nonce,ciphertext,data_nonce,aad_version FROM action_secrets ORDER BY name ASC",
    )?;
    Ok(stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, EncryptedSecretRow::from_row(r, 1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn get_secret_inner(
    git_dir: &Path,
    name: &str,
    kek: Option<&[u8; KEY_LEN]>,
) -> Result<Option<Vec<u8>>, String> {
    let db = sqlite_db_path(git_dir);
    if !db.exists() {
        return Ok(None);
    }
    let read_row = || -> Result<Option<EncryptedSecretRow>, String> {
        Ok(with_busy_retry_or_empty(|| {
            let conn = open_conn(&db, false)?;
            let q = "SELECT wrapped_dek,dek_nonce,ciphertext,data_nonce,aad_version FROM action_secrets WHERE name=?1";
            Ok(conn
                .query_row(q, params![name], |r| EncryptedSecretRow::from_row(r, 0))
                .optional()?)
        })?
        .flatten())
    };
    if let Some(explicit_kek) = kek {
        let Some(row) = read_row()? else {
            return Ok(None);
        };
        return open_secret(explicit_kek, name, &row).map(Some);
    }
    let _kek_lock = acquire_kek_lock(git_dir)?;
    let Some(row) = read_row()? else {
        return Ok(None);
    };
    let active_kek = load_or_create_kek_locked(git_dir)?;
    open_secret(active_kek.as_bytes(), name, &row).map(Some)
}

/// Store an envelope-encrypted Actions secret in `<active_forge_dir>/store.db`.
pub fn put_encrypted_secret(git_dir: &Path, name: &str, plaintext: &[u8]) -> Result<(), String> {
    validate_secret_name(name)?;
    let _kek_lock = acquire_kek_lock(git_dir)?;
    let kek = load_or_create_kek_locked(git_dir)?;
    let sealed = seal_secret(kek.as_bytes(), name, plaintext)?;
    let (db, now) = (sqlite_db_path(git_dir), now_unix());
    with_immediate_tx(&db, |tx| insert_secret_in_tx(tx, name, &sealed, now, true))?;
    let _ = bump_db_write_epoch(&db);
    invalidate_store_cache(&store_path(git_dir));
    Ok(())
}

/// Decrypt an Actions secret from `<active_forge_dir>/store.db` using the active operator KEK.
pub fn get_decrypted_secret(git_dir: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    get_secret_inner(git_dir, name, None)
}

/// Decrypt an Actions secret from `<active_forge_dir>/store.db` using an explicit 32-byte KEK.
pub fn get_decrypted_secret_with_kek(
    git_dir: &Path,
    name: &str,
    kek: &[u8; KEY_LEN],
) -> Result<Option<Vec<u8>>, String> {
    get_secret_inner(git_dir, name, Some(kek))
}

/// List configured encrypted secret names and their `updated_at` Unix timestamps (never values).
pub fn list_encrypted_secret_names(git_dir: &Path) -> Result<Vec<(String, i64)>, String> {
    let db = sqlite_db_path(git_dir);
    if !db.exists() {
        return Ok(Vec::new());
    }
    Ok(with_busy_retry_or_empty(|| {
        let conn = open_conn(&db, false)?;
        let mut stmt =
            conn.prepare("SELECT name,updated_at FROM action_secrets ORDER BY name ASC")?;
        Ok(stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?
    .unwrap_or_default())
}

/// Delete an encrypted secret from `<active_forge_dir>/store.db`.
pub fn delete_encrypted_secret(git_dir: &Path, name: &str) -> Result<bool, String> {
    let db = sqlite_db_path(git_dir);
    if !db.exists() {
        return Ok(false);
    }
    let deleted = with_immediate_tx(&db, |tx| {
        Ok(tx.execute("DELETE FROM action_secrets WHERE name=?1", params![name])? > 0)
    })?;
    if deleted {
        let _ = bump_db_write_epoch(&db);
        invalidate_store_cache(&store_path(git_dir));
    }
    Ok(deleted)
}

/// Atomically re-wrap every per-secret DEK in `action_secrets` from `old_kek` to `new_kek`.
pub fn rotate_secrets_kek(
    git_dir: &Path,
    old_kek: &[u8; KEY_LEN],
    new_kek: &[u8; KEY_LEN],
) -> Result<usize, String> {
    let db = sqlite_db_path(git_dir);
    if !db.exists() {
        return Ok(0);
    }
    let _kek_lock = acquire_kek_lock(git_dir)?;

    let env_kek_active = match std::env::var(ENV_SECRETS_KEK) {
        Ok(v) => {
            let active = !v.trim().is_empty();
            zeroize_string(v);
            active
        }
        Err(_) => false,
    };
    let kp = secrets_kek_path(git_dir);
    let should_swap_kek_file = !env_kek_active
        && kp.is_file()
        && read_kek_file(&kp)
            .ok()
            .is_some_and(|cur| ct_eq_32(cur.as_bytes(), old_kek));

    let staged_new_path = kp.with_file_name("secrets.kek.new");
    if should_swap_kek_file {
        write_kek_file_atomic(&staged_new_path, new_kek, true)?;
    }

    let (now, rng) = (now_unix(), SystemRandom::new());
    let rotate_res = with_immediate_tx(&db, |tx| {
        let mut rotated = 0usize;
        for (name, row) in fetch_all_secret_rows(tx)? {
            let dek = unwrap_dek(old_kek, &name, &row).map_err(SqliteOpError::Msg)?;
            let mut nonce = [0u8; NONCE_LEN];
            rng.fill(&mut nonce)
                .map_err(|_| SqliteOpError::Msg("CSPRNG failed during KEK rotation".into()))?;
            let aad = format!("arks-dek-v{}:{name}", row.aad_version);
            let wrapped =
                aead_seal(new_kek, nonce, &aad, dek.as_bytes()).map_err(SqliteOpError::Msg)?;
            let u =
                "UPDATE action_secrets SET wrapped_dek=?1,dek_nonce=?2,updated_at=?3 WHERE name=?4";
            tx.execute(u, params![&wrapped, &nonce[..], now, &name])?;
            rotated += 1;
        }
        Ok(rotated)
    });

    let count = match rotate_res {
        Ok(c) => c,
        Err(e) => {
            if should_swap_kek_file {
                let _ = fs::remove_file(&staged_new_path);
            }
            return Err(e);
        }
    };
    let _ = bump_db_write_epoch(&db);
    invalidate_store_cache(&store_path(git_dir));

    if should_swap_kek_file {
        if let Err(e) = rename_with_windows_retry(&staged_new_path, &kp) {
            return Err(format!(
                "finalize rotated KEK {} -> {} (new KEK preserved at {}): {e}",
                staged_new_path.display(),
                kp.display(),
                staged_new_path.display()
            ));
        }
        set_0600(&kp);
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use tempfile::TempDir;

    fn has(hay: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
    }
    fn q_str(conn: &Connection, sql: &str) -> String {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn legacy_json_migrates_losslessly_to_sqlite_wal_with_backup_and_idempotency() {
        let dir = TempDir::new().unwrap();
        let (p, legacy) = (dir.path(), dir.path().join("arks-forge"));
        fs::create_dir_all(&legacy).unwrap();
        let mut seed = ForgeStore {
            schema_version: CURRENT_SCHEMA_VERSION,
            ..ForgeStore::default()
        };
        seed.create_issue(
            "Legacy".into(),
            "b".into(),
            "a".into(),
            vec!["bug".into()],
            None,
        );
        let secret = "legacy-secret-12345";
        seed.action_secrets
            .insert("LEGACY_TOKEN".into(), secret.into());
        let raw_seed = serde_json::to_vec_pretty(&seed).unwrap();
        fs::write(legacy.join("store.json"), &raw_seed).unwrap();

        let first = ForgeStore::load_shared(p);
        assert!(!first.corrupt && first.issues.len() == 1 && first.issues[0].title == "Legacy");
        assert_eq!(
            first.action_secrets.get("LEGACY_TOKEN").map(String::as_str),
            Some(secret)
        );
        let (db, bak) = (sqlite_db_path(p), legacy.join("store.json.bak"));
        assert!(
            db == legacy.join("store.db") && db.is_file() && fs::read(&bak).unwrap() == raw_seed
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        let conn = Connection::open(&db).unwrap();
        assert_eq!(
            q_str(&conn, "PRAGMA journal_mode").to_ascii_lowercase(),
            "wal"
        );
        let q = "SELECT value FROM forge_meta WHERE key='migrated_from_json_at'";
        let ts = q_str(&conn, q);
        assert!(!ts.is_empty() && !has(&fs::read(&db).unwrap(), secret.as_bytes()));
        assert!(!has(
            &fs::read(legacy.join("store.json")).unwrap(),
            secret.as_bytes()
        ));

        assert_eq!(ForgeStore::load_shared(p).issues.len(), 1);
        let dummy = SnapshotWrite {
            schema_version: 1,
            sanitized_payload_json: "{}",
            mirror_json_sha256: "x",
            upsert_secrets: &[],
            delete_secrets: &[],
        };
        assert!(!migrate_json_to_sqlite(p, b"{}", &dummy).unwrap());
        assert!(fs::read(&bak).unwrap() == raw_seed && ts == q_str(&conn, q));
    }

    #[test]
    fn sqlite_wal_64_thread_concurrent_writes_zero_busy_and_zero_lost_updates() {
        let dir = TempDir::new().unwrap();
        let p = dir.path();
        transact_sqlite_snapshot(p, |_| {}).unwrap();
        let (threads, iters) = (64usize, 4usize);
        let bar = Barrier::new(threads);
        let (busy, other) = (AtomicU64::new(0), AtomicU64::new(0));
        std::thread::scope(|sc| {
            for tid in 0..threads {
                let (bar, busy, other) = (&bar, &busy, &other);
                sc.spawn(move || {
                    bar.wait();
                    for i in 0..iters {
                        let t = format!("t{tid}-{i}");
                        let res = transact_sqlite_snapshot(p, |s| {
                            s.create_issue(t.clone(), String::new(), "w".into(), vec![], None);
                        });
                        if let Err(err) = res {
                            let l = err.to_ascii_lowercase();
                            let c = if l.contains("busy") || l.contains("locked") {
                                busy
                            } else {
                                other
                            };
                            c.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert_eq!(
            (busy.load(Ordering::Relaxed), other.load(Ordering::Relaxed)),
            (0, 0)
        );
        let loaded = ForgeStore::load_shared(p);
        assert!(!loaded.corrupt && loaded.issues.len() == threads * iters);
        assert_eq!(loaded.next_id, (threads * iters) as u64 + 1);
    }

    #[test]
    fn envelope_encrypted_secrets_roundtrip_zero_plaintext_tamper_and_rotate() {
        let dir = TempDir::new().unwrap();
        let (p, pt) = (dir.path(), b"ARKS_SUPER_SECRET_VALUE_9f8e7d6c5b4a3210");
        for bad in ["", "1BAD", "BAD-DASH", "HAS SPACE", "../TRAV"] {
            assert!(put_encrypted_secret(p, bad, pt).is_err());
        }
        assert!(put_encrypted_secret(p, &"A".repeat(129), pt).is_err());
        put_encrypted_secret(p, "DEPLOY_TOKEN", pt).unwrap();
        put_encrypted_secret(p, "_SECONDARY_2", b"second-secret-payload").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(secrets_kek_path(p))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert_eq!(
            get_decrypted_secret(p, "DEPLOY_TOKEN").unwrap(),
            Some(pt.to_vec())
        );
        assert_eq!(get_decrypted_secret(p, "MISSING").unwrap(), None);
        let names: Vec<_> = list_encrypted_secret_names(p)
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, vec!["DEPLOY_TOKEN", "_SECONDARY_2"]);
        for e in fs::read_dir(active_forge_dir(p)).unwrap().flatten() {
            if e.path().is_file() {
                let raw = fs::read(e.path()).unwrap();
                assert!(!has(&raw, pt) && !has(&raw, b"second-secret-payload"));
            }
        }
        let (old_k, new_k) = (load_or_create_kek(p).unwrap(), [0x5Au8; KEY_LEN]);
        assert_eq!(rotate_secrets_kek(p, &old_k, &new_k).unwrap(), 2);
        assert!(get_decrypted_secret_with_kek(p, "DEPLOY_TOKEN", &old_k).is_err());
        assert_eq!(
            get_decrypted_secret_with_kek(p, "DEPLOY_TOKEN", &new_k).unwrap(),
            Some(pt.to_vec())
        );
        assert_eq!(
            get_decrypted_secret(p, "DEPLOY_TOKEN").unwrap(),
            Some(pt.to_vec())
        );
        assert!(rotate_secrets_kek(p, &old_k, &[0x11u8; KEY_LEN]).is_err());

        let conn = Connection::open(sqlite_db_path(p)).unwrap();
        let q = "SELECT ciphertext FROM action_secrets WHERE name='DEPLOY_TOKEN'";
        let mut ct: Vec<u8> = conn.query_row(q, [], |r| r.get(0)).unwrap();
        ct[0] ^= 0xFF;
        conn.execute(
            "UPDATE action_secrets SET ciphertext=?1 WHERE name='DEPLOY_TOKEN'",
            params![&ct],
        )
        .unwrap();
        conn.execute(
            "UPDATE action_secrets SET name='SWAPPED' WHERE name='_SECONDARY_2'",
            [],
        )
        .unwrap();
        drop(conn);
        assert!(get_decrypted_secret(p, "DEPLOY_TOKEN").is_err());
        assert!(get_decrypted_secret(p, "SWAPPED").is_err());
        assert!(delete_encrypted_secret(p, "DEPLOY_TOKEN").unwrap());
        assert!(!delete_encrypted_secret(p, "DEPLOY_TOKEN").unwrap());
        assert_eq!(get_decrypted_secret(p, "DEPLOY_TOKEN").unwrap(), None);
    }

    #[test]
    fn kek_parser_and_corrupt_sqlite_fail_closed() {
        let k = [0xABu8; KEY_LEN];
        let hex: String = k.iter().map(|b| format!("{b:02x}")).collect();
        let b64 = base64::engine::general_purpose::STANDARD.encode(k);
        let np = base64::engine::general_purpose::STANDARD_NO_PAD.encode(k);
        assert!(
            parse_kek_str(&hex).unwrap() == k
                && parse_kek_str(&b64).unwrap() == k
                && parse_kek_str(&np).unwrap() == k
        );
        assert!(parse_kek_str("").is_err() && parse_kek_str("bad").is_err());

        let dir = TempDir::new().unwrap();
        let db = sqlite_db_path(dir.path());
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let garbage = b"not a valid sqlite3 database file!!";
        fs::write(&db, garbage).unwrap();
        assert!(ForgeStore::load_shared(dir.path()).corrupt);
        let err = ForgeStore::update(dir.path(), |s| {
            s.create_issue("no".into(), "".into(), "a".into(), Vec::new(), None);
        })
        .unwrap_err();
        assert!(err.kind() == std::io::ErrorKind::InvalidData && fs::read(&db).unwrap() == garbage);
    }

    #[test]
    fn zero_byte_db_recovers_on_write_and_handles_concurrent_first_init() {
        // 1. Pre-seeded 0-byte store.db is treated as uninitialized on reads (no false
        //    corruption, no wipe) and initialized cleanly on first write.
        let dir = TempDir::new().unwrap();
        let p = dir.path();
        let db = sqlite_db_path(p);
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        fs::write(&db, b"").unwrap();

        assert!(load_snapshot(p).unwrap().is_none());
        assert!(!ForgeStore::load_shared(p).corrupt);
        assert!(get_decrypted_secret(p, "NONE").unwrap().is_none());
        assert!(list_encrypted_secret_names(p).unwrap().is_empty());
        assert!(db.is_file() && fs::metadata(&db).unwrap().len() == 0);

        transact_sqlite_snapshot(p, |s| {
            s.create_issue(
                "recovered".into(),
                String::new(),
                "alice".into(),
                vec![],
                None,
            );
        })
        .unwrap();
        let loaded = ForgeStore::load_shared(p);
        assert!(!loaded.corrupt && loaded.issues.len() == 1);
        let mirror: ForgeStore = serde_json::from_slice(&fs::read(store_path(p)).unwrap()).unwrap();
        assert_eq!(mirror.issues.len(), 1);
        assert_eq!(mirror.issues[0].title, "recovered");

        // 2. Concurrent cold first-init mixing transact_sqlite_snapshot, ForgeStore::update,
        //    and ForgeStore::load_shared produces zero errors, zero lost updates, and a
        //    coherent store.json compatibility mirror.
        let dir2 = TempDir::new().unwrap();
        let p2 = dir2.path();
        let bar = Barrier::new(24);
        let errs = AtomicU64::new(0);
        std::thread::scope(|sc| {
            for wid in 0..8usize {
                let (bar, errs) = (&bar, &errs);
                sc.spawn(move || {
                    bar.wait();
                    for i in 0..2usize {
                        if transact_sqlite_snapshot(p2, |s| {
                            s.create_issue(
                                format!("tx-{wid}-{i}"),
                                String::new(),
                                "w".into(),
                                vec![],
                                None,
                            );
                        })
                        .is_err()
                        {
                            errs.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
            for wid in 0..8usize {
                let (bar, errs) = (&bar, &errs);
                sc.spawn(move || {
                    bar.wait();
                    for i in 0..2usize {
                        if ForgeStore::update(p2, |s| {
                            s.create_issue(
                                format!("up-{wid}-{i}"),
                                String::new(),
                                "w".into(),
                                vec![],
                                None,
                            );
                        })
                        .is_err()
                        {
                            errs.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
            for _ in 0..8usize {
                let (bar, errs) = (&bar, &errs);
                sc.spawn(move || {
                    bar.wait();
                    for _ in 0..4usize {
                        if ForgeStore::load_shared(p2).corrupt {
                            errs.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert_eq!(errs.load(Ordering::Relaxed), 0);
        let final_store = ForgeStore::load_shared(p2);
        assert!(!final_store.corrupt);
        assert_eq!(final_store.issues.len(), 32);
        let mirror2: ForgeStore =
            serde_json::from_slice(&fs::read(store_path(p2)).unwrap()).unwrap();
        assert_eq!(mirror2.issues.len(), 32);
    }

    #[test]
    fn kek_creation_and_rotation_are_serialized_and_atomic() {
        let dir = TempDir::new().unwrap();
        let p = dir.path();

        // 1. Concurrent cold KEK creation across 16 threads yields the exact same 32-byte key.
        let bar = Barrier::new(16);
        let keys: Vec<[u8; KEY_LEN]> = std::thread::scope(|sc| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    let bar = &bar;
                    sc.spawn(move || {
                        bar.wait();
                        load_or_create_kek(p).unwrap()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let first_key = keys[0];
        assert!(keys.iter().all(|k| *k == first_key));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(secrets_kek_path(p))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }

        // 2. Concurrent secret writes and KEK rotation never strand a secret on the old KEK.
        put_encrypted_secret(p, "SEED_SECRET", b"seed-val").unwrap();
        let new_k = [0x42u8; KEY_LEN];
        let bar2 = Barrier::new(5);
        std::thread::scope(|sc| {
            let b = &bar2;
            sc.spawn(move || {
                b.wait();
                rotate_secrets_kek(p, &first_key, &new_k).unwrap();
            });
            for wid in 0..4usize {
                let b = &bar2;
                sc.spawn(move || {
                    b.wait();
                    for i in 0..3usize {
                        let name = format!("CONC_{wid}_{i}");
                        let val = format!("val-{wid}-{i}");
                        put_encrypted_secret(p, &name, val.as_bytes()).unwrap();
                    }
                });
            }
        });

        assert_eq!(
            get_decrypted_secret(p, "SEED_SECRET").unwrap(),
            Some(b"seed-val".to_vec())
        );
        assert_eq!(
            get_decrypted_secret_with_kek(p, "SEED_SECRET", &new_k).unwrap(),
            Some(b"seed-val".to_vec())
        );
        for wid in 0..4usize {
            for i in 0..3usize {
                let name = format!("CONC_{wid}_{i}");
                let val = format!("val-{wid}-{i}");
                assert_eq!(
                    get_decrypted_secret(p, &name).unwrap(),
                    Some(val.clone().into_bytes())
                );
                assert_eq!(
                    get_decrypted_secret_with_kek(p, &name, &new_k).unwrap(),
                    Some(val.into_bytes())
                );
            }
        }
        assert!(
            !secrets_kek_path(p)
                .with_file_name("secrets.kek.new")
                .exists()
        );
        assert!(!secrets_kek_lock_path(p).exists());
    }

    #[test]
    fn save_owned_unlocked_does_not_cache_stale_secrets_after_direct_mutation() {
        let dir = TempDir::new().unwrap();
        let p = dir.path();
        ForgeStore::update(p, |s| {
            s.create_issue("seed".into(), String::new(), "a".into(), vec![], None);
        })
        .unwrap();

        let mut tx = ForgeStore::lock_mut(p);
        put_encrypted_secret(p, "DIRECT_SECRET", b"fresh-value").unwrap();
        tx.create_issue("after-put".into(), String::new(), "a".into(), vec![], None);
        tx.commit().unwrap();
        assert_eq!(
            ForgeStore::load_shared(p)
                .action_secrets
                .get("DIRECT_SECRET")
                .map(String::as_str),
            Some("fresh-value")
        );

        let mut tx2 = ForgeStore::lock_mut(p);
        assert!(delete_encrypted_secret(p, "DIRECT_SECRET").unwrap());
        tx2.create_issue("after-del".into(), String::new(), "a".into(), vec![], None);
        tx2.commit().unwrap();
        assert!(
            !ForgeStore::load_shared(p)
                .action_secrets
                .contains_key("DIRECT_SECRET")
        );
    }
}
