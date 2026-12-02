//! Unified embedded SQLite (`WAL`) local storage backend for `arks-hub`
//! [`HubStore`](crate::store::HubStore).
//!
//! Layout inside `<hub_data_dir>`:
//! - `db.sqlite` (`WAL`, `synchronous = NORMAL`, `busy_timeout = 15000`, `foreign_keys = ON`)
//! - `db.json.bak` (lossless pre-migration backup snapshot when migrating legacy `db.json`)
//! - `db.json` (atomic compatibility mirror updated alongside `db.sqlite`)

use crate::store::{HubDb, now_secs};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension as _, Transaction, TransactionBehavior,
    params,
};
use sha2::{Digest as _, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const HUB_SCHEMA_VERSION: u32 = 1;
const SQLITE_MAGIC_HEADER: &[u8; 16] = b"SQLite format 3\0";
const BUSY_TIMEOUT_MS: u64 = 15_000;
const BUSY_RETRY_BUDGET: Duration = Duration::from_secs(20);
const BUSY_MAX_ATTEMPTS: u32 = 256;
const EMPTY_DB_RETRY_BUDGET: Duration = Duration::from_millis(500);
const EMPTY_DB_MAX_ATTEMPTS: u32 = 24;

const SCHEMA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS hub_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS hub_snapshot (id INTEGER PRIMARY KEY CHECK (id = 1), schema_version INTEGER NOT NULL, payload_json TEXT NOT NULL, updated_at INTEGER NOT NULL);";

const WRITE_PRAGMAS_SQL: &str = "PRAGMA busy_timeout = 15000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;";
const READ_PRAGMAS_SQL: &str = "PRAGMA busy_timeout = 15000; PRAGMA foreign_keys = ON;";

/// Canonical SQLite WAL database path (`<dir>/db.sqlite`).
pub(crate) fn sqlite_db_path(dir: &Path) -> PathBuf {
    dir.join("db.sqlite")
}

/// Compute lowercase hexadecimal SHA-256 digest of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

enum SqliteOpError {
    Sqlite(rusqlite::Error),
    Busy,
    Msg(String),
}

impl From<rusqlite::Error> for SqliteOpError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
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
            Err(SqliteOpError::Sqlite(err)) => return Err(format!("corrupt hub store: {err}")),
            Err(SqliteOpError::Msg(msg)) => return Err(msg),
        }
    }
}

fn with_busy_retry<T, F: FnMut() -> Result<T, SqliteOpError>>(op: F) -> Result<T, String> {
    match with_busy_retry_or_empty(op)? {
        Some(val) => Ok(val),
        None => Err("hub sqlite database busy (uninitialized)".into()),
    }
}

fn open_conn(db_path: &Path, create: bool) -> Result<Connection, SqliteOpError> {
    if create && let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| SqliteOpError::Msg(format!("create hub dir: {e}")))?;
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
                let mut f = fs::File::open(db_path).map_err(|e| {
                    SqliteOpError::Msg(format!("corrupt hub store {}: {e}", db_path.display()))
                })?;
                let mut hdr = [0u8; 16];
                if f.read_exact(&mut hdr).is_err() || &hdr != SQLITE_MAGIC_HEADER {
                    return Err(SqliteOpError::Msg(format!(
                        "corrupt hub store {}: invalid SQLite header",
                        db_path.display()
                    )));
                }
            }
            Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(SqliteOpError::Msg(format!(
                    "corrupt hub store {}: {e}",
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

fn upsert_snapshot_in_tx(
    tx: &Transaction<'_>,
    payload_json: &str,
    mirror_sha: &str,
    now: i64,
) -> Result<(), SqliteOpError> {
    tx.execute(
        "INSERT INTO hub_snapshot (id,schema_version,payload_json,updated_at) VALUES (1,?1,?2,?3) \
         ON CONFLICT(id) DO UPDATE SET schema_version=excluded.schema_version,\
         payload_json=excluded.payload_json,updated_at=excluded.updated_at",
        params![i64::from(HUB_SCHEMA_VERSION), payload_json, now],
    )?;
    tx.execute(
        "INSERT INTO hub_meta (key,value) VALUES ('schema_version',?1),('mirror_json_sha256',?2) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![HUB_SCHEMA_VERSION.to_string(), mirror_sha],
    )?;
    Ok(())
}

#[cfg(unix)]
fn set_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_0600(_path: &Path) {}

fn atomic_write_backup(path: &Path, data: &[u8]) -> Result<(), String> {
    static BAK_SEQ: AtomicU64 = AtomicU64::new(1);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create hub dir: {e}"))?;
    }
    let seq = BAK_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".db.json.bak.{}.{seq}.tmp", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let write_res = opts
        .open(&tmp)
        .and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()));
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        if path.is_file() {
            return Ok(());
        }
        return Err(format!("write hub backup {}: {err}", path.display()));
    }
    set_0600(&tmp);
    if let Err(err) = crate::store::rename_file_retry(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        if path.is_file() {
            return Ok(());
        }
        return Err(format!("write hub backup {}: {err}", path.display()));
    }
    set_0600(path);
    Ok(())
}

/// Load authoritative `HubDb` JSON snapshot and optional `mirror_json_sha256` from `db.sqlite`.
///
/// Returns `Ok(None)` when `db.sqlite` does not exist yet or remains uninitialized (0-byte).
/// Fails closed (`Err("corrupt hub store ...")`) if `db.sqlite` is corrupt or has a future schema.
pub(crate) fn load_hub_snapshot(dir: &Path) -> Result<Option<(String, Option<String>)>, String> {
    let db_path = sqlite_db_path(dir);
    if !db_path.is_file() {
        return Ok(None);
    }
    with_busy_retry_or_empty(|| {
        let conn = open_conn(&db_path, false)?;
        let row: Option<(i64, String)> = conn
            .query_row(
                "SELECT schema_version,payload_json FROM hub_snapshot WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((ver, payload)) = row else {
            return Err(SqliteOpError::Msg(format!(
                "corrupt hub store {}: missing hub_snapshot row",
                db_path.display()
            )));
        };
        let ver_u32 = u32::try_from(ver).map_err(|_| {
            SqliteOpError::Msg(format!(
                "corrupt hub store {}: invalid schema_version {ver}",
                db_path.display()
            ))
        })?;
        if ver_u32 > HUB_SCHEMA_VERSION {
            return Err(SqliteOpError::Msg(format!(
                "corrupt hub store {}: unsupported future schema_version {ver_u32}",
                db_path.display()
            )));
        }
        let mirror_sha: Option<String> = conn
            .query_row(
                "SELECT value FROM hub_meta WHERE key='mirror_json_sha256'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok((payload, mirror_sha))
    })
}

/// Atomically persist `payload_json` into `<dir>/db.sqlite` (`BEGIN IMMEDIATE` WAL transaction).
pub(crate) fn save_hub_snapshot(
    dir: &Path,
    payload_json: &str,
    mirror_json_sha256: &str,
) -> Result<(), String> {
    let db_path = sqlite_db_path(dir);
    let now = now_secs() as i64;
    with_immediate_tx(&db_path, |tx| {
        upsert_snapshot_in_tx(tx, payload_json, mirror_json_sha256, now)
    })
}

/// Atomically and idempotently migrate a validated legacy `db.json` into `db.sqlite`,
/// preserving a lossless `0600` backup snapshot at `db.json.bak`.
pub(crate) fn migrate_json_to_sqlite(
    dir: &Path,
    raw_legacy_json: &[u8],
    payload_json: &str,
) -> Result<(), String> {
    let bak_path = dir.join("db.json.bak");
    if !bak_path.exists() {
        atomic_write_backup(&bak_path, raw_legacy_json)?;
    }
    let db_path = sqlite_db_path(dir);
    let now = now_secs() as i64;
    let ts = now.to_string();
    let mirror_sha = sha256_hex(raw_legacy_json);
    with_immediate_tx(&db_path, |tx| {
        let exists: Option<i64> = tx
            .query_row("SELECT 1 FROM hub_snapshot WHERE id=1", [], |r| r.get(0))
            .optional()?;
        if exists.is_some() {
            return Ok(());
        }
        upsert_snapshot_in_tx(tx, payload_json, &mirror_sha, now)?;
        tx.execute(
            "INSERT OR IGNORE INTO hub_meta (key,value) VALUES ('migrated_from_json_at',?1)",
            params![&ts],
        )?;
        Ok(())
    })
}

/// Execute an atomic SQLite `BEGIN IMMEDIATE` read-modify-write update on `db.sqlite`,
/// serialized with `HubStore::save` via the sibling `db.json.lock` lockfile and updating
/// the `db.json` compatibility mirror cleanly.
#[allow(dead_code)]
pub(crate) fn transact_hub_snapshot<R, F: FnMut(&mut HubDb) -> R>(
    dir: &Path,
    mut mutator: F,
) -> Result<R, String> {
    fs::create_dir_all(dir).map_err(|e| format!("create hub dir: {e}"))?;
    let json_path = dir.join("db.json");
    let _lock = crate::store::acquire_hub_store_lock(&json_path)?;
    let db_path = sqlite_db_path(dir);
    let now = now_secs() as i64;
    let (out, payload) = with_immediate_tx(&db_path, |tx| {
        let existing: Option<String> = tx
            .query_row(
                "SELECT payload_json FROM hub_snapshot WHERE id=1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut db: HubDb = match existing {
            Some(raw) => serde_json::from_str(&raw)
                .map_err(|e| SqliteOpError::Msg(format!("corrupt hub store: {e}")))?,
            None => HubDb::default(),
        };
        let out = mutator(&mut db);
        let payload = serde_json::to_string_pretty(&db)
            .map_err(|e| SqliteOpError::Msg(format!("serialize hub db: {e}")))?;
        let sha = sha256_hex(payload.as_bytes());
        upsert_snapshot_in_tx(tx, &payload, &sha, now)?;
        Ok((out, payload))
    })?;
    crate::store::write_hub_json_mirror(&json_path, payload.as_bytes())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{HubStore, Issue};
    use std::sync::Barrier;

    fn test_temp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "arks-hub-sqlite-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test temp dir");
        dir
    }

    #[test]
    fn legacy_db_json_migrates_losslessly_to_sqlite_wal_with_backup_and_idempotency() {
        let dir = test_temp_dir("migrate");
        let legacy_raw = r#"{
            "next_issue": 2, "next_pr": 1, "next_repo": 2, "next_label": 1,
            "tokens": ["legacy-tok"], "user_login": "carol",
            "repos": [{"id": 1, "owner": "carol", "name": "app", "description": "demo", "private": false}],
            "issues": [{"number": 1, "owner": "carol", "repo": "app", "title": "Legacy Bug", "body": "keep", "state": "open", "user": "carol"}],
            "pulls": []
        }"#;
        fs::write(dir.join("db.json"), legacy_raw).unwrap();

        let opened = HubStore::open(&dir).expect("migrate legacy db.json");
        assert_eq!(opened.db.user_login, "carol");
        assert_eq!(opened.db.issues.len(), 1);
        assert_eq!(opened.db.issues[0].title, "Legacy Bug");
        assert!(opened.auth_ok(Some("legacy-tok")));

        let db_path = sqlite_db_path(&dir);
        let bak_path = dir.join("db.json.bak");
        assert!(db_path.is_file(), "db.sqlite must be created");
        assert_eq!(fs::read_to_string(&bak_path).unwrap(), legacy_raw);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&bak_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        let conn = Connection::open(&db_path).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        let q = "SELECT value FROM hub_meta WHERE key='migrated_from_json_at'";
        let ts: String = conn.query_row(q, [], |r| r.get(0)).unwrap();
        assert!(!ts.is_empty());

        // Second open and repeated migration call stay idempotent.
        let reopened = HubStore::open(&dir).expect("reopen sqlite store");
        assert_eq!(reopened.db.issues.len(), 1);
        migrate_json_to_sqlite(&dir, b"{}", "{}").unwrap();
        assert_eq!(fs::read_to_string(&bak_path).unwrap(), legacy_raw);
        let ts2: String = conn.query_row(q, [], |r| r.get(0)).unwrap();
        assert_eq!(ts, ts2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_sqlite_db_fails_closed_without_wiping() {
        let dir = test_temp_dir("corrupt");
        let db_path = sqlite_db_path(&dir);
        let garbage = b"not a sqlite database!!!";
        fs::write(&db_path, garbage).unwrap();

        let open_err = HubStore::open(&dir).err().expect("open must fail closed");
        assert!(open_err.contains("corrupt hub store"), "{open_err}");
        let load_err = HubStore::load_existing(&dir)
            .err()
            .expect("load_existing must fail closed");
        assert!(load_err.contains("corrupt hub store"), "{load_err}");
        assert_eq!(fs::read(&db_path).unwrap(), garbage);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_sqlite_wal_reads_and_writes_zero_busy_and_zero_lost_updates() {
        let dir = test_temp_dir("concurrent");
        let _seeded = HubStore::open(&dir).expect("seed fresh store");

        let (writers, iters, readers) = (32usize, 4usize, 8usize);
        let bar = Barrier::new(writers + readers);
        let busy = AtomicU64::new(0);
        let other = AtomicU64::new(0);

        std::thread::scope(|sc| {
            for wid in 0..writers {
                let (d, bar, busy, other) = (&dir, &bar, &busy, &other);
                sc.spawn(move || {
                    bar.wait();
                    for i in 0..iters {
                        let res = transact_hub_snapshot(d, |db| {
                            let n = db.next_issue.max(1);
                            db.next_issue = n + 1;
                            db.issues.push(Issue {
                                number: n,
                                owner: "local".into(),
                                repo: "playground".into(),
                                title: format!("w{wid}-{i}"),
                                body: String::new(),
                                state: "open".into(),
                                user: "local".into(),
                                locked: false,
                                pinned: false,
                                labels: Vec::new(),
                                assignees: Vec::new(),
                                milestone: None,
                                state_reason: None,
                                lock_reason: None,
                                projects: Vec::new(),
                                linked_branches: Vec::new(),
                                created_at: 0,
                                updated_at: 0,
                                closed_at: None,
                            });
                        });
                        if let Err(err) = res {
                            let l = err.to_ascii_lowercase();
                            let ctr = if l.contains("busy") || l.contains("locked") {
                                busy
                            } else {
                                other
                            };
                            ctr.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
            for _ in 0..readers {
                let (d, bar, other) = (&dir, &bar, &other);
                sc.spawn(move || {
                    bar.wait();
                    for _ in 0..iters {
                        if load_hub_snapshot(d).is_err() {
                            other.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });

        assert_eq!(busy.load(Ordering::Relaxed), 0);
        assert_eq!(other.load(Ordering::Relaxed), 0);
        let final_store = HubStore::open(&dir).expect("reopen after stress");
        assert_eq!(final_store.db.issues.len(), writers * iters);
        assert_eq!(final_store.db.next_issue, (writers * iters) as u64 + 1);
        let mirror: HubDb = serde_json::from_slice(&fs::read(dir.join("db.json")).unwrap())
            .expect("db.json mirror must remain valid JSON");
        assert_eq!(mirror.issues.len(), writers * iters);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_byte_hub_sqlite_recovers_and_concurrent_first_init_with_mirror_coherence() {
        // 1. Pre-seeded 0-byte db.sqlite is treated as uninitialized on reads (never wiped
        //    or falsely marked corrupt) and initialized cleanly on first write.
        let dir = test_temp_dir("zero-byte");
        let db_path = sqlite_db_path(&dir);
        fs::write(&db_path, b"").unwrap();

        assert!(load_hub_snapshot(&dir).unwrap().is_none());
        assert!(HubStore::load_existing(&dir).unwrap().is_none());
        assert!(db_path.is_file() && fs::metadata(&db_path).unwrap().len() == 0);

        let opened = HubStore::open(&dir).expect("open must initialize 0-byte db.sqlite");
        assert_eq!(opened.db.user_login, "local");
        assert!(fs::metadata(&db_path).unwrap().len() > 0);
        let _ = fs::remove_dir_all(&dir);

        // 2. Concurrent cold first-init from empty directory with writers + readers.
        let dir2 = test_temp_dir("cold-init");
        let (writers, iters, readers) = (16usize, 2usize, 8usize);
        let bar = Barrier::new(writers + readers);
        let errs = AtomicU64::new(0);
        std::thread::scope(|sc| {
            for wid in 0..writers {
                let (d, bar, errs) = (&dir2, &bar, &errs);
                sc.spawn(move || {
                    bar.wait();
                    for i in 0..iters {
                        let res = transact_hub_snapshot(d, |db| {
                            let n = db.next_issue.max(1);
                            db.next_issue = n + 1;
                            db.issues.push(Issue {
                                number: n,
                                owner: "local".into(),
                                repo: "playground".into(),
                                title: format!("cold-{wid}-{i}"),
                                body: String::new(),
                                state: "open".into(),
                                user: "local".into(),
                                locked: false,
                                pinned: false,
                                labels: Vec::new(),
                                assignees: Vec::new(),
                                milestone: None,
                                state_reason: None,
                                lock_reason: None,
                                projects: Vec::new(),
                                linked_branches: Vec::new(),
                                created_at: 0,
                                updated_at: 0,
                                closed_at: None,
                            });
                        });
                        if res.is_err() {
                            errs.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
            for _ in 0..readers {
                let (d, bar, errs) = (&dir2, &bar, &errs);
                sc.spawn(move || {
                    bar.wait();
                    for _ in 0..4usize {
                        if load_hub_snapshot(d).is_err() || HubStore::load_existing(d).is_err() {
                            errs.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });

        assert_eq!(errs.load(Ordering::Relaxed), 0);
        let final_store = HubStore::open(&dir2).expect("open after concurrent cold init");
        assert_eq!(final_store.db.issues.len(), writers * iters);
        let mirror: HubDb = serde_json::from_slice(&fs::read(dir2.join("db.json")).unwrap())
            .expect("db.json mirror must match db.sqlite");
        assert_eq!(mirror.issues.len(), writers * iters);
        assert!(!dir2.join("db.json.lock").exists());
        let _ = fs::remove_dir_all(&dir2);
    }
}
