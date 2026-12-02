//! Speculative Merge Queue: SQLite WAL state (`<active_forge_dir>/merge_queue.db`),
//! pure in-process algebraic 3-way rolling merge, and atomic `RefUpdateGate` landing (G68).

#![forbid(unsafe_code)]

use super::auth_api::{
    corrupt_store_json_response, enforce_read_visibility, enforce_write_rbac, json_response,
    pusher_from_http,
};
use super::sqlite_compat::{
    self, Connection, ErrorCode, OpenFlags, Row, TransactionBehavior, params,
};
use super::store::{ForgeStore, active_forge_dir, now_unix, parse_form_urlencoded};
use crate::http::{HttpRequest, HttpResponse};
use crate::push_policy::Pusher;
use crate::ref_gate::{GatedRefUpdate, acquire_repo_ref_lock, apply_gated_ref_update_locked};
use arks_kinetic::conflict::{ConflictExpr, SameChangePolicy, merge_trees_algebraic};
use arks_kinetic::resolvers::ResolverRegistry;
use arks_object::{Commit, ObjectKind, RawObject, Signature};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque, hash_map::Entry};
use std::fmt::Display;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_ANCESTOR_WALK: usize = 100_000;
const INIT_SQL: &str = "\
PRAGMA busy_timeout = 10000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; \
CREATE TABLE IF NOT EXISTS merge_queue_entries (\
id INTEGER PRIMARY KEY AUTOINCREMENT, pr_number INTEGER NOT NULL, head_branch TEXT NOT NULL, \
head_oid TEXT NOT NULL, target_branch TEXT NOT NULL, stack_id TEXT, position INTEGER NOT NULL, \
status TEXT NOT NULL, speculative_tree_oid TEXT, speculative_commit_oid TEXT, \
required_checks_json TEXT NOT NULL, ci_passed INTEGER NOT NULL DEFAULT 0, reason TEXT, \
created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL); \
CREATE INDEX IF NOT EXISTS idx_mq_target_pos ON merge_queue_entries(target_branch, position, id); \
CREATE INDEX IF NOT EXISTS idx_mq_pr_status ON merge_queue_entries(pr_number, status);";
const COLS: &str = "id,pr_number,head_branch,head_oid,target_branch,stack_id,position,status,\
speculative_tree_oid,speculative_commit_oid,required_checks_json,ci_passed,reason,created_at,updated_at";

static TICK_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn repo_tick_lock(dir: &Path) -> Arc<Mutex<()>> {
    let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let map_lock = TICK_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_lock.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

/// One FIFO entry persisted in `<active_forge_dir>/merge_queue.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeQueueEntry {
    pub id: i64,
    pub pr_number: u64,
    pub head_branch: String,
    pub head_oid: String,
    pub target_branch: String,
    pub stack_id: Option<String>,
    pub position: i64,
    pub status: String,
    pub speculative_tree_oid: Option<String>,
    pub speculative_commit_oid: Option<String>,
    pub required_checks: Vec<String>,
    pub ci_passed: bool,
    pub reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Evaluation verdict for a speculative merge commit during [`tick_merge_queue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeCheckStatus {
    Passed,
    Pending,
    Failed(String),
}

/// Summary of one speculative rolling-merge tick against a target branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeQueueTickOutcome {
    pub target_branch: String,
    pub initial_tip_oid: String,
    pub final_tip_oid: String,
    pub rolling_tip_oid: String,
    pub merged_prs: Vec<u64>,
    pub testing_prs: Vec<u64>,
    pub conflicted_prs: Vec<u64>,
    pub ci_failed_prs: Vec<u64>,
    pub entries: Vec<MergeQueueEntry>,
}

/// Canonical SQLite WAL database path (`<active_forge_dir>/merge_queue.db`).
pub fn merge_queue_db_path(common_dir: &Path) -> PathBuf {
    active_forge_dir(common_dir).join("merge_queue.db")
}

fn db_err(e: impl Display) -> String {
    format!("merge queue db: {e}")
}

enum DbOpErr {
    Sqlite(sqlite_compat::Error),
    Msg(String),
}

impl From<sqlite_compat::Error> for DbOpErr {
    fn from(e: sqlite_compat::Error) -> Self {
        Self::Sqlite(e)
    }
}

fn is_sqlite_busy(err: &sqlite_compat::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    ) || matches!(
        err,
        sqlite_compat::Error::SqliteFailure(f, _) if matches!(f.extended_code & 0xff, 5 | 6)
    )
}

fn with_busy_retry<T, F: FnMut() -> Result<T, DbOpErr>>(mut op: F) -> Result<T, String> {
    static JITTER: AtomicU64 = AtomicU64::new(1);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut attempt = 0u32;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(DbOpErr::Sqlite(err))
                if is_sqlite_busy(&err) && attempt < 128 && Instant::now() < deadline =>
            {
                let seq = JITTER.fetch_add(1, Ordering::Relaxed);
                let ns = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| u64::from(d.subsec_nanos()));
                let mut x = seq
                    .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    .wrapping_add(ns ^ (u64::from(attempt) << 17));
                x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                std::thread::sleep(Duration::from_millis(
                    1 + ((x ^ (x >> 31)) % (2u64 << attempt.min(4))),
                ));
                attempt += 1;
            }
            Err(DbOpErr::Sqlite(err)) => return Err(db_err(err)),
            Err(DbOpErr::Msg(msg)) => return Err(msg),
        }
    }
}

fn open_db_raw(dir: &Path) -> Result<Connection, DbOpErr> {
    let path = merge_queue_db_path(dir);
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| DbOpErr::Msg(db_err(e)))?;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(&path, flags)?;
    conn.busy_timeout(Duration::from_millis(10_000))?;
    conn.execute_batch(INIT_SQL)?;
    Ok(conn)
}

fn open_db(dir: &Path) -> Result<Connection, String> {
    with_busy_retry(|| open_db_raw(dir))
}

fn row_to_entry(r: &Row<'_>) -> sqlite_compat::Result<MergeQueueEntry> {
    let (pr_raw, checks, ci): (i64, String, i64) = (r.get(1)?, r.get(10)?, r.get(11)?);
    Ok(MergeQueueEntry {
        id: r.get(0)?,
        pr_number: u64::try_from(pr_raw).unwrap_or(0),
        head_branch: r.get(2)?,
        head_oid: r.get(3)?,
        target_branch: r.get(4)?,
        stack_id: r.get(5)?,
        position: r.get(6)?,
        status: r.get(7)?,
        speculative_tree_oid: r.get(8)?,
        speculative_commit_oid: r.get(9)?,
        required_checks: serde_json::from_str(&checks).unwrap_or_default(),
        ci_passed: ci != 0,
        reason: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

fn query_entries(
    dir: &Path,
    clause: &str,
    branch: Option<&str>,
) -> Result<Vec<MergeQueueEntry>, String> {
    if !merge_queue_db_path(dir).exists() {
        return Ok(Vec::new());
    }
    let conn = open_db(dir)?;
    let sql =
        format!("SELECT {COLS} FROM merge_queue_entries {clause} ORDER BY position ASC, id ASC");
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let rows = match branch {
        Some(b) => stmt.query_map(params![b], row_to_entry),
        None => stmt.query_map([], row_to_entry),
    }
    .map_err(db_err)?;
    rows.collect::<sqlite_compat::Result<Vec<_>>>()
        .map_err(db_err)
}

fn is_entry_active(dir: &Path, id: i64) -> Result<bool, String> {
    with_busy_retry(|| {
        let conn = open_db_raw(dir)?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM merge_queue_entries WHERE id=?1 AND status IN ('queued','testing')",
            params![id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    })
}

fn persist_status(
    dir: &Path,
    e: &mut MergeQueueEntry,
    st: &str,
    ci: bool,
    rsn: Option<String>,
) -> Result<bool, String> {
    let now = now_unix();
    let sql = "UPDATE merge_queue_entries SET status=?1,speculative_tree_oid=?2,\
               speculative_commit_oid=?3,ci_passed=?4,reason=?5,updated_at=?6 \
               WHERE id=?7 AND status IN ('queued','testing')";
    let (t, c) = (&e.speculative_tree_oid, &e.speculative_commit_oid);
    let updated = with_busy_retry(|| {
        let conn = open_db_raw(dir)?;
        let n = conn.execute(sql, params![st, t, c, i64::from(ci), rsn, now, e.id])?;
        Ok(n > 0)
    })?;
    if updated {
        (e.status, e.ci_passed, e.reason, e.updated_at) = (st.into(), ci, rsn, now);
    }
    Ok(updated)
}

fn normalize_branch(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let b = t.strip_prefix("refs/heads/").unwrap_or(t);
    let bad = b.is_empty()
        || b.starts_with('/')
        || b.ends_with('/')
        || b.starts_with("refs/")
        || ["..", "\\", "@{"].iter().any(|s| b.contains(s))
        || b.bytes().any(|c| c <= 0x20 || c == 0x7f);
    if bad {
        Err(format!("invalid branch name '{raw}'"))
    } else {
        Ok(b.into())
    }
}

fn load_commit(repo: &Repository, oid: &Oid) -> Result<Commit, String> {
    let hex = oid.to_hex();
    let obj = repo
        .get_object(oid)
        .map_err(|e| format!("missing {hex}: {e}"))?;
    if obj.kind != ObjectKind::Commit {
        return Err(format!("object {hex} is {:?}, expected commit", obj.kind));
    }
    Commit::decode(&obj.payload).map_err(|e| format!("bad commit {hex}: {e}"))
}

fn resolve_branch(repo: &Repository, branch: &str) -> Result<Oid, String> {
    let r = format!("refs/heads/{branch}");
    let oid = repo
        .refs()
        .resolve(&r)
        .map_err(|e| format!("branch '{branch}' not found: {e}"))?;
    load_commit(repo, &oid)?;
    Ok(oid)
}

fn writable_store(dir: &Path) -> Result<Arc<ForgeStore>, String> {
    let s = ForgeStore::load_shared(dir);
    if s.corrupt {
        return Err("forge store is corrupted (fail-closed)".into());
    }
    if s.archived {
        return Err("repository is archived (read-only)".into());
    }
    Ok(s)
}

fn insert_queued_tx(
    conn: &mut Connection,
    pr: i64,
    refs: (&str, &str, &str),
    meta: (Option<&str>, &str),
) -> sqlite_compat::Result<Option<MergeQueueEntry>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let dq = "SELECT COUNT(*) FROM merge_queue_entries WHERE pr_number=?1 AND status IN ('queued','testing')";
    if tx.query_row(dq, params![pr], |r| r.get::<_, i64>(0))? > 0 {
        return Ok(None);
    }
    let pq = "SELECT COALESCE(MAX(position),0)+1 FROM merge_queue_entries WHERE target_branch=?1";
    let pos: i64 = tx.query_row(pq, params![refs.2], |r| r.get(0))?;
    let now = now_unix();
    let ins = "INSERT INTO merge_queue_entries (pr_number,head_branch,head_oid,target_branch,\
               stack_id,position,status,speculative_tree_oid,speculative_commit_oid,\
               required_checks_json,ci_passed,reason,created_at,updated_at) \
               VALUES (?1,?2,?3,?4,?5,?6,'queued',NULL,NULL,?7,0,NULL,?8,?9)";
    let p = params![pr, refs.0, refs.1, refs.2, meta.0, pos, meta.1, now, now];
    tx.execute(ins, p)?;
    let sel = format!("SELECT {COLS} FROM merge_queue_entries WHERE id=?1");
    let row = tx.query_row(&sel, params![tx.last_insert_rowid()], row_to_entry)?;
    tx.commit()?;
    Ok(Some(row))
}

/// Enqueue an open pull request into the FIFO speculative merge queue.
pub fn enqueue_pr(
    repo: &Repository,
    pr_number: u64,
    stack_id: Option<&str>,
    required_checks: &[String],
) -> Result<MergeQueueEntry, String> {
    let pr_i64 = i64::try_from(pr_number).map_err(|_| format!("PR #{pr_number} out of range"))?;
    let store = writable_store(repo.common_dir())?;
    let pr = store.pull_requests.iter().find(|p| p.number == pr_number);
    let Some(pr) = pr else {
        return Err(format!("pull request #{pr_number} not found"));
    };
    let st = &pr.state;
    if st != "open" {
        return Err(format!("PR #{pr_number} is not open (state: {st})"));
    }
    let head = normalize_branch(&pr.head_branch)?;
    let target = normalize_branch(&pr.base_branch)?;
    if head == target {
        return Err(format!("head branch '{head}' cannot equal target branch"));
    }
    resolve_branch(repo, &target)?;
    let oid = resolve_branch(repo, &head)?.to_hex();
    let stack = stack_id.map(str::trim).filter(|s| !s.is_empty());
    let checks = serde_json::to_string(required_checks).map_err(db_err)?;
    let dir = repo.common_dir();
    let res = with_busy_retry(|| {
        let mut conn = open_db_raw(dir)?;
        Ok(insert_queued_tx(
            &mut conn,
            pr_i64,
            (&head, &oid, &target),
            (stack, &checks),
        )?)
    })?;
    let Some(entry) = res else {
        return Err(format!("PR #{pr_number} is already active in merge queue"));
    };
    Ok(entry)
}

/// Mark any active (`queued` | `testing`) entry for `pr_number` as `dequeued`.
pub fn dequeue_pr(repo: &Repository, pr_number: u64) -> Result<bool, String> {
    let dir = repo.common_dir();
    let _ = writable_store(dir)?;
    if !merge_queue_db_path(dir).exists() {
        return Ok(false);
    }
    let pr_i64 = i64::try_from(pr_number).map_err(|_| format!("PR #{pr_number} out of range"))?;
    let sql = "UPDATE merge_queue_entries SET status='dequeued', reason=COALESCE(reason,'dequeued'), \
               updated_at=?1 WHERE pr_number=?2 AND status IN ('queued','testing')";
    with_busy_retry(|| {
        let conn = open_db_raw(dir)?;
        Ok(conn.execute(sql, params![now_unix(), pr_i64])? > 0)
    })
}

/// List merge queue entries in FIFO `(position, id)` order, optionally filtered by `target_branch`.
pub fn list_merge_queue(
    repo: &Repository,
    target_branch: Option<&str>,
) -> Result<Vec<MergeQueueEntry>, String> {
    let dir = repo.common_dir();
    if let Some(raw) = target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        query_entries(dir, "WHERE target_branch=?1", Some(&normalize_branch(raw)?))
    } else {
        query_entries(dir, "", None)
    }
}

/// Pure in-process minimal Lowest Common Ancestor (`merge_base`) via ancestor BFS over ODB.
fn find_merge_base(repo: &Repository, a: &Oid, b: &Oid) -> Result<Option<Oid>, String> {
    if a == b {
        return Ok(Some(*a));
    }
    let mut cache: HashMap<Oid, Vec<Oid>> = HashMap::new();
    let mut bfs = |start: Oid| -> Result<HashSet<Oid>, String> {
        let (mut seen, mut q) = (HashSet::from([start]), VecDeque::from([start]));
        while let Some(cur) = q.pop_front() {
            if seen.len() >= MAX_ANCESTOR_WALK {
                break;
            }
            if let Entry::Vacant(slot) = cache.entry(cur) {
                let ps = if repo.is_shallow_commit(&cur) {
                    Vec::new()
                } else {
                    let c = load_commit(repo, &cur)?;
                    c.parents
                        .into_iter()
                        .filter(|p| repo.get_object(p).is_ok())
                        .collect()
                };
                slot.insert(ps);
            }
            for &p in cache.get(&cur).into_iter().flatten() {
                if seen.insert(p) {
                    q.push_back(p);
                }
            }
        }
        Ok(seen)
    };
    let (aa, ab) = (bfs(*a)?, bfs(*b)?);
    let mut common: Vec<Oid> = aa.intersection(&ab).copied().collect();
    common.sort_by_key(Oid::to_hex);
    if common.len() <= 1 {
        return Ok(common.into_iter().next());
    }
    let mut strict = HashSet::new();
    let mut q: VecDeque<Oid> = common.iter().copied().collect();
    while let Some(cur) = q.pop_front() {
        for &p in cache.get(&cur).into_iter().flatten() {
            if strict.insert(p) {
                q.push_back(p);
            }
        }
    }
    let lca = common.iter().copied().find(|o| !strict.contains(o));
    Ok(lca.or_else(|| common.first().copied()))
}

fn prepare_speculative_merge(
    repo: &mut Repository,
    entry: &MergeQueueEntry,
    rolling: Oid,
) -> Result<Result<(Oid, Oid), String>, String> {
    let head = Oid::from_hex(&entry.head_oid)
        .map_err(|e| format!("invalid head_oid: {e}"))
        .and_then(|o| load_commit(repo, &o).map(|c| (o, c)));
    let (head_oid, head_c) = match head {
        Ok(pair) => pair,
        Err(reason) => return Ok(Err(reason)),
    };
    let roll_c = load_commit(repo, &rolling)?;
    let base_tree = match find_merge_base(repo, &rolling, &head_oid)? {
        Some(lca) => Some(load_commit(repo, &lca)?.tree),
        None => None,
    };
    let fmt = repo.object_format();
    let expr = ConflictExpr::three_way(base_tree, Some(roll_c.tree), Some(head_c.tree));
    let reg = ResolverRegistry::default();
    let merged =
        merge_trees_algebraic(repo.store_mut(), fmt, &expr, SameChangePolicy::Accept, &reg)
            .map_err(|e| format!("3-way tree merge failed: {e}"))?;
    if let Some(m) = merged.conflict_manifest
        && !m.paths.is_empty()
    {
        let mut names = Vec::with_capacity(m.paths.len());
        for c in &m.paths {
            names.push(format!("{} ({})", c.path, c.kind));
        }
        return Ok(Err(format!("merge conflict: {}", names.join(", "))));
    }

    let mut parents = vec![rolling];
    if rolling != head_oid {
        parents.push(head_oid);
    }
    if let Some(hex) = entry.speculative_commit_oid.as_deref()
        && let Ok(oid) = Oid::from_hex(hex)
        && let Ok(c) = load_commit(repo, &oid)
        && c.tree == merged.git_tree_oid
        && c.parents == parents
    {
        return Ok(Ok((merged.git_tree_oid, oid)));
    }
    let committer = Signature {
        name: "arks-merge-queue".into(),
        email: "arks-merge-queue".into(),
        timestamp: now_unix(),
        timezone: "+0000".into(),
    };
    let message = format!(
        "Merge PR #{} ({}) into {}\n",
        entry.pr_number, entry.head_branch, entry.target_branch
    );
    let c = Commit {
        tree: merged.git_tree_oid,
        parents,
        author: head_c.author,
        committer,
        gpgsig: None,
        message,
    };
    let bytes = c.encode().map_err(|e| format!("encode: {e}"))?;
    let raw = RawObject::new(ObjectKind::Commit, bytes);
    let spec = repo
        .store_mut()
        .put(fmt, &raw)
        .map_err(|e| format!("write: {e}"))?;
    Ok(Ok((merged.git_tree_oid, spec)))
}

fn mark_pr_merged(repo: &Repository, pr_num: u64) -> Result<(), String> {
    ForgeStore::update(repo.common_dir(), |s| {
        if let Some(p) = s.pull_requests.iter_mut().find(|p| p.number == pr_num) {
            p.state = "merged".into();
        }
    })
    .map_err(|e| format!("mark PR #{pr_num} merged: {e}"))
}

/// Evaluate active entries for `target_branch` in FIFO `(position, id)` order using
/// speculative rolling 3-way merges and atomic `RefUpdateGate` ref advances.
pub fn tick_merge_queue<F>(
    repo: &mut Repository,
    target_branch: &str,
    check_evaluator: F,
) -> Result<MergeQueueTickOutcome, String>
where
    F: Fn(&MergeQueueEntry, &Oid) -> MergeCheckStatus,
{
    tick_merge_queue_as(repo, target_branch, &Pusher::local(), check_evaluator)
}

fn tick_merge_queue_as(
    repo: &mut Repository,
    target_branch: &str,
    pusher: &Pusher,
    check_evaluator: impl Fn(&MergeQueueEntry, &Oid) -> MergeCheckStatus,
) -> Result<MergeQueueTickOutcome, String> {
    let branch = normalize_branch(target_branch)?;
    let dir = repo.common_dir().to_path_buf();
    let tick_mutex = repo_tick_lock(&dir);
    let _tick_guard = tick_mutex.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writable_store(&dir)?;
    let target_ref = format!("refs/heads/{branch}");
    let base_oid = resolve_branch(repo, &branch)?;
    let clause = "WHERE target_branch=?1 AND status IN ('queued','testing')";
    let active = query_entries(&dir, clause, Some(&branch))?;

    let (mut rolling, mut landed, mut all_prev_merged) = (base_oid, base_oid, true);
    let (mut merged_prs, mut testing_prs, mut conflicted_prs, mut ci_failed_prs) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut entries = Vec::with_capacity(active.len());

    for mut e in active {
        if !is_entry_active(&dir, e.id)? {
            continue;
        }
        let (tree_oid, spec_oid) = match prepare_speculative_merge(repo, &e, rolling)? {
            Ok(pair) => pair,
            Err(reason) => {
                (e.speculative_tree_oid, e.speculative_commit_oid) = (None, None);
                if persist_status(&dir, &mut e, "conflicted", false, Some(reason))? {
                    conflicted_prs.push(e.pr_number);
                    entries.push(e);
                }
                continue;
            }
        };
        e.speculative_tree_oid = Some(tree_oid.to_hex());
        e.speculative_commit_oid = Some(spec_oid.to_hex());

        match check_evaluator(&e, &spec_oid) {
            MergeCheckStatus::Passed if all_prev_merged => {
                if !is_entry_active(&dir, e.id)? {
                    continue;
                }
                let guard = acquire_repo_ref_lock(&dir)?;
                if !is_entry_active(&dir, e.id)? {
                    drop(guard);
                    continue;
                }
                let upd = GatedRefUpdate {
                    refname: target_ref.clone(),
                    old_oid: Some(rolling),
                    new_oid: Some(spec_oid),
                    allow_non_ff: false,
                    pusher: pusher.clone(),
                    allow_internal_arks_ref: false,
                    trigger_ci: false,
                };
                let ref_res = apply_gated_ref_update_locked(repo, &upd, &guard);
                drop(guard);
                ref_res.map_err(|err| format!("ref gate rejected PR #{}: {err}", e.pr_number))?;
                if !persist_status(&dir, &mut e, "merged", true, None)? {
                    continue;
                }
                mark_pr_merged(repo, e.pr_number)?;
                (rolling, landed) = (spec_oid, spec_oid);
                merged_prs.push(e.pr_number);
            }
            verdict @ (MergeCheckStatus::Passed | MergeCheckStatus::Pending) => {
                let passed = matches!(verdict, MergeCheckStatus::Passed);
                if !persist_status(&dir, &mut e, "testing", passed, None)? {
                    continue;
                }
                all_prev_merged &= passed;
                rolling = spec_oid;
                testing_prs.push(e.pr_number);
            }
            MergeCheckStatus::Failed(r) => {
                let msg = if r.trim().is_empty() {
                    "required checks failed".into()
                } else {
                    r
                };
                if !persist_status(&dir, &mut e, "ci_failed", false, Some(msg))? {
                    continue;
                }
                ci_failed_prs.push(e.pr_number);
            }
        }
        entries.push(e);
    }

    Ok(MergeQueueTickOutcome {
        target_branch: branch,
        initial_tip_oid: base_oid.to_hex(),
        final_tip_oid: landed.to_hex(),
        rolling_tip_oid: rolling.to_hex(),
        merged_prs,
        testing_prs,
        conflicted_prs,
        ci_failed_prs,
        entries,
    })
}

#[derive(Deserialize)]
struct PrReq {
    pr_number: u64,
    #[serde(default)]
    stack_id: Option<String>,
    #[serde(default)]
    required_checks: Vec<String>,
}

#[derive(Default, Deserialize)]
struct TickReq {
    #[serde(default)]
    target_branch: Option<String>,
    #[serde(default)]
    check_mode: Option<String>,
    #[serde(default)]
    check_outcomes: BTreeMap<String, String>,
}

fn parse_check_outcome(raw: &str) -> MergeCheckStatus {
    let t = raw.trim();
    match t.to_ascii_lowercase().as_str() {
        "passed" | "pass" | "success" => MergeCheckStatus::Passed,
        "pending" | "running" | "queued" => MergeCheckStatus::Pending,
        "failed" | "fail" | "error" => MergeCheckStatus::Failed("required checks failed".into()),
        _ => match t.split_once(':') {
            Some((h, d)) if h.trim().eq_ignore_ascii_case("failed") && !d.trim().is_empty() => {
                MergeCheckStatus::Failed(d.trim().into())
            }
            _ => MergeCheckStatus::Failed(format!("check outcome rejected: {t}")),
        },
    }
}

fn err_pair(msg: String) -> (u16, String) {
    let conflict =
        msg.contains("already active") || msg.contains("not open") || msg.contains("rejected");
    let code = match msg.as_str() {
        m if m.contains("not found") => 404,
        m if m.contains("archived") => 403,
        _ if conflict => 409,
        m if m.contains("invalid") || m.contains("cannot equal") => 400,
        _ => 500,
    };
    (code, msg)
}

fn bad_json(e: serde_json::Error) -> (u16, String) {
    (400, format!("invalid JSON: {e}"))
}

fn dispatch_api(
    repo: &mut Repository,
    method: &str,
    sub: &str,
    req: &HttpRequest,
    pusher: &Pusher,
) -> Result<HttpResponse, (u16, String)> {
    match (method, sub) {
        ("GET", "") => {
            let q = parse_form_urlencoded(req.query.as_bytes());
            let target = q
                .get("target_branch")
                .map(String::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let entries = list_merge_queue(repo, target).map_err(err_pair)?;
            let body = json!({"ok": true, "count": entries.len(), "entries": entries});
            Ok(json_response(200, &body))
        }
        ("POST", "enqueue") => {
            let p: PrReq = serde_json::from_slice(&req.body).map_err(bad_json)?;
            let e = enqueue_pr(repo, p.pr_number, p.stack_id.as_deref(), &p.required_checks)
                .map_err(err_pair)?;
            Ok(json_response(201, &json!({"ok": true, "entry": e})))
        }
        ("POST", "dequeue") => {
            let p: PrReq = serde_json::from_slice(&req.body).map_err(bad_json)?;
            let deq = dequeue_pr(repo, p.pr_number).map_err(err_pair)?;
            let body = json!({"ok": true, "pr_number": p.pr_number, "dequeued": deq});
            Ok(json_response(200, &body))
        }
        ("POST", "tick") => {
            let p: TickReq = if req.body.iter().all(u8::is_ascii_whitespace) {
                TickReq::default()
            } else {
                serde_json::from_slice(&req.body).map_err(bad_json)?
            };
            let head = match repo.head_target() {
                Ok(RefTarget::Symbolic(s)) => {
                    s.strip_prefix("refs/heads/").unwrap_or("main").into()
                }
                _ => String::from("main"),
            };
            let raw_t = p
                .target_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let target = raw_t.map_or(head, str::to_string);
            let mode = p
                .check_mode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let eval = |e: &MergeQueueEntry, _: &Oid| {
                let k = e.pr_number.to_string();
                if let Some(v) = p
                    .check_outcomes
                    .get(&k)
                    .or_else(|| p.check_outcomes.get("*"))
                {
                    return parse_check_outcome(v);
                }
                match mode {
                    Some(m) if m.eq_ignore_ascii_case("passed") => MergeCheckStatus::Passed,
                    Some(m) if m.eq_ignore_ascii_case("pending") => MergeCheckStatus::Pending,
                    Some(m) if m.eq_ignore_ascii_case("failed") => {
                        MergeCheckStatus::Failed("required checks failed".into())
                    }
                    Some(m) => MergeCheckStatus::Failed(format!("check mode rejected: {m}")),
                    None if e.required_checks.is_empty() => MergeCheckStatus::Passed,
                    None => MergeCheckStatus::Pending,
                }
            };
            let out = tick_merge_queue_as(repo, &target, pusher, eval).map_err(err_pair)?;
            let mut body = serde_json::to_value(&out).unwrap_or_default();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("ok".into(), Value::Bool(true));
            }
            Ok(json_response(200, &body))
        }
        (_, "" | "enqueue" | "dequeue" | "tick") => Err((405, "method not allowed".into())),
        _ => Err((404, "unknown merge-queue endpoint".into())),
    }
}

/// Dispatch `/api/v1/merge-queue` JSON REST endpoints with visibility and RBAC enforcement.
pub fn handle_merge_queue_api(repo: &mut Repository, req: &HttpRequest) -> Option<HttpResponse> {
    let sub = if let Some(s) = req.path.strip_prefix("/api/v1/merge-queue") {
        match s {
            "" | "/" => "",
            rest => rest.strip_prefix('/')?,
        }
    } else {
        let mut p = req.path.strip_prefix("/api/v1/repos/")?.splitn(4, '/');
        let (_, _, "merge-queue") = (p.next()?, p.next()?, p.next()?) else {
            return None;
        };
        p.next().unwrap_or("")
    };
    let store = ForgeStore::load_shared(repo.common_dir());
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }
    if let Err(denied) = enforce_read_visibility(&store, req) {
        return Some(denied);
    }
    let method = req.method.as_str();
    if method != "GET" {
        if let Err(denied) = enforce_write_rbac(&store, req) {
            return Some(denied);
        }
        if store.archived {
            let err = json!({"ok": false, "error": "Repository is archived (read-only)"});
            return Some(json_response(403, &err));
        }
    }
    let pusher = pusher_from_http(&store, req);
    drop(store);
    Some(match dispatch_api(repo, method, sub, req, &pusher) {
        Ok(resp) => resp,
        Err((st, msg)) => json_response(st, &json!({"ok": false, "error": msg})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::store::PullRequestRecord;
    use arks_object::{Tree, TreeEntry, TreeMode};
    use arks_repo::commit_tree_map;
    use tempfile::TempDir;

    fn mk(repo: &mut Repository, base: Option<Oid>, name: &str, text: &str) -> Oid {
        let fmt = repo.object_format();
        let mut map = base.map_or_else(HashMap::new, |b| commit_tree_map(repo, &b).unwrap());
        let mut put = |k, b| repo.store_mut().put(fmt, &RawObject::new(k, b)).unwrap();
        map.insert(name.into(), put(ObjectKind::Blob, text.as_bytes().to_vec()));
        let mut es = Vec::new();
        for (name, oid) in map {
            es.push(TreeEntry {
                mode: TreeMode::File,
                name,
                oid,
            });
        }
        let tree = put(ObjectKind::Tree, Tree::new(es).unwrap().encode().unwrap());
        let sig = Signature {
            name: "dev".into(),
            email: "dev".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let c = Commit {
            tree,
            parents: base.into_iter().collect(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "c\n".into(),
        };
        put(ObjectKind::Commit, c.encode().unwrap())
    }

    fn init_repo(k: &str, v: &str) -> (TempDir, Repository, Oid) {
        let d = TempDir::new().unwrap();
        let p = d.path();
        fs::create_dir_all(p.join("objects")).unwrap();
        fs::create_dir_all(p.join("refs/heads")).unwrap();
        fs::write(p.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(p.join("config"), b"[core]\n\tbare = true\n").unwrap();
        let mut r = Repository::open(p).unwrap();
        let b = mk(&mut r, None, k, v);
        r.refs_mut().update("refs/heads/main", &b, None).unwrap();
        (d, r, b)
    }

    fn add_pr(r: &mut Repository, b: Oid, n: u64, h: &str, st: &str, f: (&str, &str)) -> Oid {
        let oid = mk(r, Some(b), f.0, f.1);
        let rf = format!("refs/heads/{h}");
        r.refs_mut().update(&rf, &oid, None).unwrap();
        ForgeStore::update(r.common_dir(), |s| {
            s.next_pr_number = s.next_pr_number.max(n + 1);
            s.pull_requests.push(PullRequestRecord {
                number: n,
                title: format!("PR #{n}"),
                body: String::new(),
                head_branch: h.into(),
                base_branch: "main".into(),
                draft: false,
                state: st.into(),
                author: "alice".into(),
                created_at: now_unix(),
                inline_comments: Vec::new(),
                reviewers: Vec::new(),
            });
        })
        .unwrap();
        oid
    }

    fn enq(r: &Repository, ns: &[u64]) {
        for &n in ns {
            enqueue_pr(r, n, None, &[]).unwrap();
        }
    }

    fn tip(r: &Repository) -> Oid {
        r.refs().resolve("refs/heads/main").unwrap()
    }

    fn blob(r: &Repository, oid: Oid, path: &str) -> Option<String> {
        let map = commit_tree_map(r, &oid).ok()?;
        String::from_utf8(r.get_object(map.get(path)?).ok()?.payload).ok()
    }

    fn has(r: &Repository, oid: Oid, path: &str, expected: &str) -> bool {
        blob(r, oid, path).as_deref() == Some(expected)
    }

    fn api(r: &mut Repository, m: &str, sub: &str, body: Option<Value>) -> (u16, Value) {
        let full = format!("/api/v1/merge-queue{sub}");
        let (path, q) = full.split_once('?').unwrap_or((&full, ""));
        let b = body.map_or_else(Vec::new, |v| v.to_string().into_bytes());
        let resp = handle_merge_queue_api(r, &HttpRequest::new(m, path, q, b)).unwrap();
        (resp.status, serde_json::from_slice(&resp.body).unwrap())
    }

    #[test]
    fn enqueue_dequeue_and_validation() {
        let (_d, mut r, b) = init_repo("base.txt", "0\n");
        add_pr(&mut r, b, 1, "f1", "open", ("a.txt", "a\n"));
        add_pr(&mut r, b, 2, "f2", "closed", ("b.txt", "b\n"));
        let e = enqueue_pr(&r, 1, Some("s1"), &["unit".into()]).unwrap();
        assert_eq!((e.pr_number, e.position), (1, 1));
        assert!(e.status == "queued" && e.stack_id.as_deref() == Some("s1"));
        assert!(enqueue_pr(&r, 1, None, &[]).is_err() && enqueue_pr(&r, 2, None, &[]).is_err());
        assert!(enqueue_pr(&r, 999, None, &[]).is_err());
        assert!(dequeue_pr(&r, 1).unwrap() && !dequeue_pr(&r, 1).unwrap());
        assert_eq!(enqueue_pr(&r, 1, None, &[]).unwrap().position, 2);
        assert_eq!(list_merge_queue(&r, Some("main")).unwrap().len(), 2);
    }

    #[test]
    fn multi_pr_rolling_merge_and_atomic_ref_landing() {
        let (_d, mut r, b) = init_repo("base.txt", "0\n");
        let c1 = add_pr(&mut r, b, 1, "fa", "open", ("a.txt", "a\n"));
        let c2 = add_pr(&mut r, b, 2, "fb", "open", ("b.txt", "b\n"));
        enq(&r, &[1, 2]);
        let out = tick_merge_queue(&mut r, "main", |_, _| MergeCheckStatus::Passed).unwrap();
        assert_eq!(out.merged_prs, [1, 2]);
        assert_eq!(out.final_tip_oid, out.rolling_tip_oid);
        let head = tip(&r);
        let tc = load_commit(&r, &head).unwrap();
        let p0 = load_commit(&r, &tc.parents[0]).unwrap();
        assert_eq!((tc.parents[1], p0.parents), (c2, vec![b, c1]));
        assert!(has(&r, head, "a.txt", "a\n") && has(&r, head, "b.txt", "b\n"));
        let st = ForgeStore::load_shared(r.common_dir());
        assert!(st.pull_requests.iter().all(|p| p.state == "merged"));
    }

    #[test]
    fn conflict_ejection_allows_independent_downstream_pr() {
        let (_d, mut r, b) = init_repo("shared.txt", "v0\n");
        add_pr(&mut r, b, 1, "p1", "open", ("shared.txt", "pr1\n"));
        add_pr(&mut r, b, 2, "p2", "open", ("shared.txt", "pr2\n"));
        add_pr(&mut r, b, 3, "p3", "open", ("solo.txt", "ok\n"));
        enq(&r, &[1, 2, 3]);
        let out = tick_merge_queue(&mut r, "main", |_, _| MergeCheckStatus::Passed).unwrap();
        assert_eq!((out.merged_prs, out.conflicted_prs), (vec![1, 3], vec![2]));
        let why = out.entries[1].reason.as_deref().unwrap();
        assert!(why.contains("shared.txt"));
        let head = tip(&r);
        assert!(has(&r, head, "shared.txt", "pr1\n") && has(&r, head, "solo.txt", "ok\n"));
    }

    #[test]
    fn ci_failure_ejection_isolates_downstream_pr() {
        let (_d, mut r, b) = init_repo("base.txt", "0\n");
        add_pr(&mut r, b, 1, "bad", "open", ("bad.txt", "x\n"));
        add_pr(&mut r, b, 2, "good", "open", ("good.txt", "y\n"));
        enq(&r, &[1, 2]);
        let eval = |e: &MergeQueueEntry, _: &Oid| match e.pr_number {
            1 => MergeCheckStatus::Failed("tests failed".into()),
            _ => MergeCheckStatus::Passed,
        };
        let out = tick_merge_queue(&mut r, "main", eval).unwrap();
        assert_eq!((out.ci_failed_prs, out.merged_prs), (vec![1], vec![2]));
        let head = tip(&r);
        assert!(has(&r, head, "good.txt", "y\n") && blob(&r, head, "bad.txt").is_none());
    }

    #[test]
    fn speculative_pipelining_pending_and_http_api() {
        let (_d, mut r, b) = init_repo("base.txt", "0\n");
        add_pr(&mut r, b, 1, "p1", "open", ("p1.txt", "1\n"));
        add_pr(&mut r, b, 2, "p2", "open", ("p2.txt", "2\n"));
        add_pr(&mut r, b, 3, "p3", "open", ("p3.txt", "3\n"));
        for n in 1u64..=3 {
            let (s, _) = api(&mut r, "POST", "/enqueue", Some(json!({"pr_number": n})));
            assert_eq!(s, 201);
        }
        let (sd, dq) = api(&mut r, "POST", "/dequeue", Some(json!({"pr_number": 3})));
        assert_eq!((sd, dq["dequeued"].as_bool()), (200, Some(true)));
        let (sl, ls) = api(&mut r, "GET", "?target_branch=main", None);
        assert_eq!((sl, ls["count"].as_u64()), (200, Some(3)));

        let b1 =
            json!({"target_branch": "main", "check_outcomes": {"1": "pending", "2": "passed"}});
        let (st1, t1) = api(&mut r, "POST", "/tick", Some(b1));
        assert_eq!((st1, &t1["merged_prs"]), (200, &json!([])));
        assert_eq!((&t1["testing_prs"], tip(&r)), (&json!([1, 2]), b));

        let rows = list_merge_queue(&r, Some("main")).unwrap();
        assert!(rows[0].status == "testing" && !rows[0].ci_passed);
        assert!(rows[1].status == "testing" && rows[1].ci_passed);
        let spec2 = Oid::from_hex(rows[1].speculative_commit_oid.as_deref().unwrap()).unwrap();
        let p0 = load_commit(&r, &spec2).unwrap().parents[0].to_hex();
        assert_eq!(p0, rows[0].speculative_commit_oid.as_deref().unwrap());
        assert!(has(&r, spec2, "p1.txt", "1\n") && has(&r, spec2, "p2.txt", "2\n"));

        let b2 = json!({"target_branch": "main", "check_outcomes": {"1": "passed", "2": "passed"}});
        let (st2, t2) = api(&mut r, "POST", "/tick", Some(b2));
        assert_eq!(
            (st2, &t2["merged_prs"], tip(&r)),
            (200, &json!([1, 2]), spec2)
        );
    }

    #[test]
    fn fail_closed_required_checks_and_urlencoded_target_branch() {
        let (_d, mut r, b) = init_repo("base.txt", "0\n");
        add_pr(&mut r, b, 1, "req1", "open", ("r1.txt", "1\n"));
        add_pr(&mut r, b, 2, "req2", "open", ("r2.txt", "2\n"));
        add_pr(&mut r, b, 3, "noreq", "open", ("r3.txt", "3\n"));
        let (s1, _) = api(
            &mut r,
            "POST",
            "/enqueue",
            Some(json!({"pr_number": 1, "required_checks": ["ci"]})),
        );
        let (s2, _) = api(
            &mut r,
            "POST",
            "/enqueue",
            Some(json!({"pr_number": 2, "required_checks": ["ci"]})),
        );
        assert_eq!((s1, s2), (201, 201));

        // P0-8: Empty `{}` tick MUST fail closed (Pending) when required_checks is non-empty.
        let (st_empty, t_empty) = api(&mut r, "POST", "/tick", Some(json!({})));
        assert_eq!(
            (st_empty, &t_empty["merged_prs"], &t_empty["testing_prs"]),
            (200, &json!([]), &json!([1, 2]))
        );
        assert_eq!(tip(&r), b);

        // Partial check_outcomes merges PR #1 while PR #2 remains Pending (fail-closed).
        let (st_part, t_part) = api(
            &mut r,
            "POST",
            "/tick",
            Some(json!({"target_branch": "main", "check_outcomes": {"1": "passed"}})),
        );
        assert_eq!(
            (st_part, &t_part["merged_prs"], &t_part["testing_prs"]),
            (200, &json!([1]), &json!([2]))
        );

        // Explicit check_mode: "passed" lands PR #2.
        let (st_mode, t_mode) = api(
            &mut r,
            "POST",
            "/tick",
            Some(json!({"target_branch": "main", "check_mode": "passed"})),
        );
        assert_eq!((st_mode, &t_mode["merged_prs"]), (200, &json!([2])));

        // PR with empty required_checks still merges on empty `{}` tick.
        let (s3, _) = api(&mut r, "POST", "/enqueue", Some(json!({"pr_number": 3})));
        assert_eq!(s3, 201);
        let (st3, t3) = api(&mut r, "POST", "/tick", Some(json!({})));
        assert_eq!((st3, &t3["merged_prs"]), (200, &json!([3])));

        // P1-6: GET /api/v1/merge-queue decodes full percent-encoded target_branch.
        r.refs_mut()
            .update("refs/heads/release/v1+rc1", &b, None)
            .unwrap();
        let c4 = mk(&mut r, Some(b), "r4.txt", "4\n");
        r.refs_mut()
            .update("refs/heads/feat-rel", &c4, None)
            .unwrap();
        ForgeStore::update(r.common_dir(), |s| {
            s.pull_requests.push(PullRequestRecord {
                number: 4,
                title: "PR #4".into(),
                body: String::new(),
                head_branch: "feat-rel".into(),
                base_branch: "release/v1+rc1".into(),
                draft: false,
                state: "open".into(),
                author: "alice".into(),
                created_at: now_unix(),
                inline_comments: Vec::new(),
                reviewers: Vec::new(),
            });
        })
        .unwrap();
        enqueue_pr(&r, 4, None, &[]).unwrap();
        let (sq, lq) = api(&mut r, "GET", "?target_branch=release%2Fv1%2Brc1", None);
        assert_eq!((sq, lq["count"].as_u64()), (200, Some(1)));
    }

    #[test]
    fn concurrent_dequeue_tick_serialization_and_archived_guard() {
        let (_d, mut r, b) = init_repo("base.txt", "0\n");
        add_pr(&mut r, b, 1, "d1", "open", ("d1.txt", "1\n"));
        add_pr(&mut r, b, 2, "d2", "open", ("d2.txt", "2\n"));
        add_pr(&mut r, b, 3, "d3", "open", ("d3.txt", "3\n"));
        enq(&r, &[1, 2]);

        // Mid-tick dequeue of PR #1 prevents landing and cannot be resurrected as merged.
        let r_dir = r.common_dir().to_path_buf();
        let out = tick_merge_queue(&mut r, "main", |e, _| {
            if e.pr_number == 1 {
                let side = Repository::open(&r_dir).unwrap();
                assert!(dequeue_pr(&side, 1).unwrap());
            }
            MergeCheckStatus::Passed
        })
        .unwrap();
        assert_eq!(out.merged_prs, vec![2]);
        let head = tip(&r);
        assert!(has(&r, head, "d2.txt", "2\n") && blob(&r, head, "d1.txt").is_none());
        let rows = list_merge_queue(&r, Some("main")).unwrap();
        let mut r1 = rows.iter().find(|x| x.pr_number == 1).unwrap().clone();
        assert_eq!(r1.status, "dequeued");
        assert!(!persist_status(&r_dir, &mut r1, "merged", true, None).unwrap());
        assert_eq!(r1.status, "dequeued");

        // Concurrent ticks on the same repo serialize cleanly via per-repo lock.
        enqueue_pr(&r, 3, None, &[]).unwrap();
        let d1 = r_dir.clone();
        let d2 = r_dir.clone();
        let t1 = std::thread::spawn(move || {
            let mut repo = Repository::open(&d1).unwrap();
            tick_merge_queue(&mut repo, "main", |_, _| MergeCheckStatus::Passed)
        });
        let t2 = std::thread::spawn(move || {
            let mut repo = Repository::open(&d2).unwrap();
            tick_merge_queue(&mut repo, "main", |_, _| MergeCheckStatus::Passed)
        });
        let o1 = t1.join().unwrap().unwrap();
        let o2 = t2.join().unwrap().unwrap();
        let total_merged = o1.merged_prs.len() + o2.merged_prs.len();
        assert_eq!(total_merged, 1);

        // Public Rust API dequeue_pr enforces archived fail-closed via writable_store.
        ForgeStore::update(&r_dir, |s| s.archived = true).unwrap();
        assert!(dequeue_pr(&r, 3).is_err());
    }
}
