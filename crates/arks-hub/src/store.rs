//! Embedded SQLite (`WAL`) local forge store (`db.sqlite`, with automatic lossless
//! migration from legacy `db.json` and compatibility mirror). Never spawns git/gh.
//!
//! Every field added after the first schema carries `#[serde(default…)]`, so older
//! `db.json` files keep loading. Feature logic lives in `crate::forge::*`; this
//! module owns the stored model, persistence, tokens and asset bytes.

use crate::forge::actions::WorkflowRun;
use crate::forge::artifacts::Artifact;
use crate::forge::autolink::Autolink;
use crate::forge::discussion::{Discussion, DiscussionComment};
use crate::forge::gist::Gist;
use crate::forge::keys::{DeployKey, GpgKey, SshKey};
use crate::forge::project::{Project, ProjectField, ProjectItem};
use crate::forge::rules::Ruleset;
use crate::forge::status::CommitStatus;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn yes() -> bool {
    true
}

fn main_branch() -> String {
    "main".into()
}

fn issue_kind() -> String {
    "issue".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HubDb {
    pub next_issue: u64,
    pub next_pr: u64,
    pub next_repo: u64,
    pub next_label: u64,
    #[serde(default)]
    pub next_release: u64,
    #[serde(default)]
    pub next_milestone: u64,
    #[serde(default)]
    pub next_gist: u64,
    #[serde(default)]
    pub next_project: u64,
    #[serde(default)]
    pub next_ssh_key: u64,
    #[serde(default)]
    pub next_gpg_key: u64,
    #[serde(default)]
    pub next_discussion: u64,
    #[serde(default)]
    pub next_comment: u64,
    #[serde(default)]
    pub next_review: u64,
    #[serde(default)]
    pub next_asset: u64,
    #[serde(default)]
    pub next_deploy_key: u64,
    #[serde(default)]
    pub next_autolink: u64,
    #[serde(default)]
    pub next_project_field: u64,
    #[serde(default)]
    pub next_project_item: u64,
    #[serde(default)]
    pub next_discussion_comment: u64,
    #[serde(default)]
    pub next_status: u64,
    #[serde(default)]
    pub next_ruleset: u64,
    #[serde(default)]
    pub next_artifact: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub next_workflow_run: u64,
    pub tokens: Vec<String>,
    pub user_login: String,
    /// Token → account login (multi-account `auth login|switch`); unknown tokens act
    /// as `user_login`.
    #[serde(default)]
    pub token_logins: BTreeMap<String, String>,
    pub repos: Vec<Repo>,
    pub issues: Vec<Issue>,
    pub pulls: Vec<Pull>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub releases: Vec<Release>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
    #[serde(default)]
    pub milestones: Vec<Milestone>,
    #[serde(default)]
    pub gists: Vec<Gist>,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub ssh_keys: Vec<SshKey>,
    #[serde(default)]
    pub gpg_keys: Vec<GpgKey>,
    #[serde(default)]
    pub discussions: Vec<Discussion>,
    #[serde(default)]
    pub comments: Vec<Comment>,
    #[serde(default)]
    pub reviews: Vec<Review>,
    #[serde(default)]
    pub discussion_comments: Vec<DiscussionComment>,
    #[serde(default)]
    pub project_fields: Vec<ProjectField>,
    #[serde(default)]
    pub project_items: Vec<ProjectItem>,
    #[serde(default)]
    pub deploy_keys: Vec<DeployKey>,
    #[serde(default)]
    pub autolinks: Vec<Autolink>,
    #[serde(default)]
    pub statuses: Vec<CommitStatus>,
    #[serde(default)]
    pub rulesets: Vec<Ruleset>,
    #[serde(default, rename = "issue_artifacts")]
    pub artifacts: Vec<Artifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflow_runs: Vec<WorkflowRun>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repo {
    pub id: u64,
    pub owner: String,
    pub name: String,
    pub description: String,
    pub private: bool,
    /// Local-forge metadata archive flag (≠ git gc; never spawn git).
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default = "main_branch")]
    pub default_branch: String,
    /// `internal` when set; otherwise visibility follows `private`.
    #[serde(default)]
    pub internal: bool,
    #[serde(default = "yes")]
    pub has_issues: bool,
    #[serde(default = "yes")]
    pub has_wiki: bool,
    #[serde(default = "yes")]
    pub has_projects: bool,
    #[serde(default)]
    pub has_discussions: bool,
    #[serde(default)]
    pub is_template: bool,
    #[serde(default)]
    pub delete_branch_on_merge: bool,
    #[serde(default = "yes")]
    pub allow_merge_commit: bool,
    #[serde(default = "yes")]
    pub allow_squash_merge: bool,
    #[serde(default = "yes")]
    pub allow_rebase_merge: bool,
    #[serde(default)]
    pub allow_auto_merge: bool,
    #[serde(default)]
    pub allow_update_branch: bool,
    #[serde(default = "yes")]
    pub allow_forking: bool,
    #[serde(default)]
    pub squash_merge_commit_message: String,
    /// `owner/name` of the fork parent.
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

impl Repo {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    pub fn visibility(&self) -> &'static str {
        if self.internal {
            "internal"
        } else if self.private {
            "private"
        } else {
            "public"
        }
    }
}

/// A branch linked to an issue (`issue develop`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LinkedBranch {
    pub name: String,
    /// `owner/name` of the repository holding the branch.
    pub repo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub owner: String,
    pub repo: String,
    pub title: String,
    pub body: String,
    pub state: String,
    pub user: String,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub assignees: Vec<String>,
    /// Milestone number.
    #[serde(default)]
    pub milestone: Option<u64>,
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub lock_reason: Option<String>,
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub linked_branches: Vec<LinkedBranch>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub closed_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pull {
    pub number: u64,
    pub owner: String,
    pub repo: String,
    pub title: String,
    pub body: String,
    pub state: String,
    pub head: String,
    pub base: String,
    pub user: String,
    /// Merged flag; with forge Git content the base branch really moves.
    #[serde(default)]
    pub merged: bool,
    /// Draft PR metadata (gh `pr ready` clears this).
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub assignees: Vec<String>,
    /// Requested reviewers (logins).
    #[serde(default)]
    pub reviewers: Vec<String>,
    #[serde(default)]
    pub milestone: Option<u64>,
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default = "yes")]
    pub maintainer_can_modify: bool,
    #[serde(default)]
    pub lock_reason: Option<String>,
    /// Auto-merge method (`merge` / `squash` / `rebase`) while enabled.
    #[serde(default)]
    pub auto_merge: Option<String>,
    #[serde(default)]
    pub merge_commit_sha: Option<String>,
    #[serde(default)]
    pub merged_by: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub closed_at: Option<u64>,
    #[serde(default)]
    pub merged_at: Option<u64>,
}

/// Pull-request review (≠ CI checks; never spawn git/gh).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub id: u64,
    pub owner: String,
    pub repo: String,
    pub pull_number: u64,
    pub body: String,
    pub event: String,
    pub user: String,
    pub state: String,
    #[serde(default)]
    pub submitted_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    pub owner: String,
    pub repo: String,
    /// Issue or pull-request number (see `kind`: arks numbers them separately).
    pub number: u64,
    pub body: String,
    pub user: String,
    /// `issue` or `pull`.
    #[serde(default = "issue_kind")]
    pub kind: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Label {
    pub id: u64,
    pub owner: String,
    pub repo: String,
    pub name: String,
    pub color: String,
    pub description: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Release {
    pub id: u64,
    pub owner: String,
    pub repo: String,
    pub tag_name: String,
    pub name: String,
    pub body: String,
    pub draft: bool,
    pub prerelease: bool,
    #[serde(default)]
    pub target_commitish: String,
    /// Explicit `make_latest` choice; `None` = automatic (newest published).
    #[serde(default)]
    pub make_latest: Option<bool>,
    #[serde(default)]
    pub discussion_category: Option<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub published_at: Option<u64>,
}

/// Release asset metadata; bytes live under `data_dir/assets/{id}.bin`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub id: u64,
    pub release_id: u64,
    pub owner: String,
    pub repo: String,
    pub name: String,
    pub content_type: String,
    pub size: u64,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Milestone {
    pub number: u64,
    pub owner: String,
    pub repo: String,
    pub title: String,
    pub description: String,
    pub state: String,
}

pub struct HubStore {
    path: PathBuf,
    pub db: HubDb,
    /// Root holding forge repositories' Git directories (`<data>/git` by default).
    pub git_root: PathBuf,
    /// Optional clone URL base (`<base>/<owner>/<name>.git`).
    pub git_url: Option<String>,
    /// Login of the account behind the current request's token.
    pub actor: String,
    /// External base URL of this forge (`http://127.0.0.1:3920`) for `html_url`s.
    pub public_base: String,
}

impl HubStore {
    pub fn data_dir() -> PathBuf {
        if let Ok(p) = std::env::var("ARKS_HUB_DATA") {
            return PathBuf::from(p);
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".config").join("arks").join("hub-data")
    }

    /// Canonical SQLite WAL database path (`<dir>/db.sqlite`).
    #[allow(dead_code)]
    pub fn sqlite_db_path(dir: &Path) -> PathBuf {
        crate::sqlite_store::sqlite_db_path(dir)
    }

    fn from_loaded(path: PathBuf, dir: &Path, db: HubDb) -> Self {
        let actor = db.user_login.clone();
        Self {
            path,
            db,
            git_root: dir.join("git"),
            git_url: None,
            actor,
            public_base: "http://127.0.0.1:3920".into(),
        }
    }

    fn load_db_from_sqlite_with_guard(
        dir: &Path,
        json_path: &Path,
        sync_to_sqlite: bool,
        lock_held: bool,
    ) -> Result<Option<HubDb>, String> {
        let Some((payload, mirror_sha)) = crate::sqlite_store::load_hub_snapshot(dir)? else {
            return Ok(None);
        };
        if json_path.is_file() {
            let bytes = fs::read(json_path)
                .map_err(|e| format!("corrupt hub store {}: {e}", json_path.display()))?;
            let matches_mirror = mirror_sha
                .as_deref()
                .is_some_and(|exp| exp == crate::sqlite_store::sha256_hex(&bytes));
            if !matches_mirror {
                let edited: HubDb = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("corrupt hub store {}: {e}", json_path.display()))?;
                if sync_to_sqlite {
                    let _guard = if lock_held {
                        None
                    } else {
                        Some(acquire_hub_store_lock(json_path)?)
                    };
                    if let Ok(fresh_bytes) = fs::read(json_path) {
                        let fresh_sha = crate::sqlite_store::sha256_hex(&fresh_bytes);
                        let latest_snap = crate::sqlite_store::load_hub_snapshot(dir)?;
                        let latest_mirror_sha =
                            latest_snap.as_ref().and_then(|(_, m)| m.as_deref());
                        if latest_mirror_sha != Some(fresh_sha.as_str()) {
                            let fresh_db: HubDb =
                                serde_json::from_slice(&fresh_bytes).map_err(|e| {
                                    format!("corrupt hub store {}: {e}", json_path.display())
                                })?;
                            let normalized = serde_json::to_string_pretty(&fresh_db)
                                .map_err(|e| e.to_string())?;
                            crate::sqlite_store::save_hub_snapshot(dir, &normalized, &fresh_sha)?;
                            return Ok(Some(fresh_db));
                        }
                        if let Some((latest_payload, _)) = latest_snap {
                            let latest_db: HubDb =
                                serde_json::from_str(&latest_payload).map_err(|e| {
                                    format!(
                                        "corrupt hub store {}: {e}",
                                        crate::sqlite_store::sqlite_db_path(dir).display()
                                    )
                                })?;
                            return Ok(Some(latest_db));
                        }
                    }
                }
                return Ok(Some(edited));
            }
        }
        let db: HubDb = serde_json::from_str(&payload).map_err(|e| {
            format!(
                "corrupt hub store {}: {e}",
                crate::sqlite_store::sqlite_db_path(dir).display()
            )
        })?;
        Ok(Some(db))
    }

    pub fn open(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let path = dir.join("db.json");
        if let Some(db) = Self::load_db_from_sqlite_with_guard(dir, &path, true, false)? {
            return Ok(Self::from_loaded(path, dir, db));
        }
        if path.is_file() {
            let _lock = acquire_hub_store_lock(&path)?;
            if let Some(db) = Self::load_db_from_sqlite_with_guard(dir, &path, true, true)? {
                return Ok(Self::from_loaded(path, dir, db));
            }
            let raw = fs::read(&path).map_err(|e| e.to_string())?;
            let db: HubDb = serde_json::from_slice(&raw)
                .map_err(|e| format!("corrupt hub store {}: {e}", path.display()))?;
            let normalized = serde_json::to_string_pretty(&db).map_err(|e| e.to_string())?;
            crate::sqlite_store::migrate_json_to_sqlite(dir, &raw, &normalized)?;
            return Ok(Self::from_loaded(path, dir, db));
        }
        let mut db = HubDb {
            next_issue: 1,
            next_pr: 1,
            next_repo: 1,
            next_label: 1,
            next_release: 1,
            next_milestone: 1,
            next_gist: 1,
            next_project: 1,
            next_ssh_key: 1,
            next_gpg_key: 1,
            next_discussion: 1,
            tokens: vec!["local-dev-token".into()],
            user_login: "local".into(),
            ..HubDb::default()
        };
        // Seed a default repo for local smoke.
        let now = now_secs();
        db.repos.push(Repo {
            id: 1,
            owner: "local".into(),
            name: "playground".into(),
            description: "local hub seed repo".into(),
            private: false,
            archived: false,
            homepage: String::new(),
            topics: Vec::new(),
            default_branch: main_branch(),
            internal: false,
            has_issues: true,
            has_wiki: true,
            has_projects: true,
            has_discussions: false,
            is_template: false,
            delete_branch_on_merge: false,
            allow_merge_commit: true,
            allow_squash_merge: true,
            allow_rebase_merge: true,
            allow_auto_merge: false,
            allow_update_branch: false,
            allow_forking: true,
            squash_merge_commit_message: String::new(),
            parent: None,
            license: None,
            created_at: now,
            updated_at: now,
        });
        db.next_repo = 2;
        let store = Self::from_loaded(path, dir, db);
        store.save()?;
        Ok(store)
    }

    /// Read an existing forge store without creating, seeding or saving it
    /// (`Ok(None)` when `dir` holds neither `db.sqlite` nor `db.json`; a parse error is an error).
    pub fn load_existing(dir: &Path) -> Result<Option<Self>, String> {
        let path = dir.join("db.json");
        if let Some(db) = Self::load_db_from_sqlite_with_guard(dir, &path, false, false)? {
            return Ok(Some(Self::from_loaded(path, dir, db)));
        }
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let db: HubDb = serde_json::from_str(&raw)
            .map_err(|e| format!("corrupt hub store {}: {e}", path.display()))?;
        Ok(Some(Self::from_loaded(path, dir, db)))
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let raw = serde_json::to_string_pretty(&self.db).map_err(|e| e.to_string())?;
        let _lock = acquire_hub_store_lock(&self.path)?;

        let mirror_sha = crate::sqlite_store::sha256_hex(raw.as_bytes());
        crate::sqlite_store::save_hub_snapshot(&self.data_root(), &raw, &mirror_sha)?;

        write_hub_json_mirror(&self.path, raw.as_bytes())?;
        Ok(())
    }

    pub fn auth_ok(&self, token: Option<&str>) -> bool {
        let Some(t) = token.filter(|s| !s.is_empty()) else {
            return false;
        };
        let mut matched = false;
        for stored in &self.db.tokens {
            if constant_time_eq(stored.as_bytes(), t.as_bytes()) {
                matched = true;
            }
        }
        matched
    }

    /// Account login for a token (falls back to the forge's default user).
    pub fn login_for(&self, token: Option<&str>) -> String {
        token
            .and_then(|t| self.db.token_logins.get(t))
            .cloned()
            .unwrap_or_else(|| self.db.user_login.clone())
    }

    pub fn ensure_token(&mut self, token: &str) {
        if !self.db.tokens.iter().any(|t| t == token) {
            self.db.tokens.push(token.to_string());
        }
    }

    pub fn data_root(&self) -> PathBuf {
        self.path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.data_root().join("assets")
    }

    pub fn read_asset_bytes(&self, id: u64) -> Option<Vec<u8>> {
        fs::read(self.assets_dir().join(format!("{id}.bin"))).ok()
    }

    pub fn find_repo(&self, owner: &str, name: &str) -> Option<&Repo> {
        self.db
            .repos
            .iter()
            .find(|r| r.owner == owner && r.name == name)
    }

    pub fn find_repo_mut(&mut self, owner: &str, name: &str) -> Option<&mut Repo> {
        self.db
            .repos
            .iter_mut()
            .find(|r| r.owner == owner && r.name == name)
    }

    /// Git directory for a forge repository, when it has content.
    pub fn git_dir(&self, owner: &str, name: &str) -> Option<PathBuf> {
        crate::forge::git::repo_dir(&self.git_root, owner, name)
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

static SAVE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const STORE_LOCK_STALE_SECS: u64 = 30;
const STORE_LOCK_WAIT_SECS: u64 = 10;

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_windows_retryable(err: &std::io::Error) -> bool {
    cfg!(windows)
        && (err.kind() == ErrorKind::PermissionDenied
            || matches!(err.raw_os_error(), Some(5) | Some(32)))
}

fn remove_file_retry(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(mut last_err) if is_windows_retryable(&last_err) => {
            for attempt in 0..20u64 {
                std::thread::sleep(Duration::from_millis(1 + (attempt % 5)));
                match fs::remove_file(path) {
                    Ok(()) => return Ok(()),
                    Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                    Err(e) if is_windows_retryable(&e) => last_err = e,
                    Err(e) => return Err(e),
                }
            }
            Err(last_err)
        }
        Err(err) => Err(err),
    }
}

pub(crate) fn rename_file_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(mut last_err) if is_windows_retryable(&last_err) => {
            for attempt in 0..20u64 {
                std::thread::sleep(Duration::from_millis(1 + (attempt % 5)));
                match fs::rename(from, to) {
                    Ok(()) => return Ok(()),
                    Err(e) if is_windows_retryable(&e) => last_err = e,
                    Err(e) => return Err(e),
                }
            }
            Err(last_err)
        }
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Ok(dir) = fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) {}

#[derive(Default)]
struct HubStoreSlot {
    locked: Mutex<bool>,
    cvar: Condvar,
}

struct OwnedHubSlotGuard {
    slot: Arc<HubStoreSlot>,
}

impl OwnedHubSlotGuard {
    fn lock(slot: Arc<HubStoreSlot>) -> Self {
        let mut locked = slot.locked.lock().unwrap_or_else(|e| e.into_inner());
        while *locked {
            locked = slot.cvar.wait(locked).unwrap_or_else(|e| e.into_inner());
        }
        *locked = true;
        drop(locked);
        Self { slot }
    }
}

impl Drop for OwnedHubSlotGuard {
    fn drop(&mut self) {
        let mut locked = self.slot.locked.lock().unwrap_or_else(|e| e.into_inner());
        *locked = false;
        self.slot.cvar.notify_one();
    }
}

fn acquire_in_process_hub_lock(key: PathBuf) -> OwnedHubSlotGuard {
    type HubLockMap = HashMap<PathBuf, Weak<HubStoreSlot>>;
    static HUB_LOCKS: OnceLock<Mutex<HubLockMap>> = OnceLock::new();
    let map_lock = HUB_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let slot = {
        let mut map = map_lock.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key).and_then(Weak::upgrade) {
            Some(existing) => existing,
            None => {
                if map.len() > 64 {
                    map.retain(|_, w| w.strong_count() > 0);
                }
                let fresh = Arc::new(HubStoreSlot::default());
                map.insert(key, Arc::downgrade(&fresh));
                fresh
            }
        }
    };
    OwnedHubSlotGuard::lock(slot)
}

/// Combined in-process mutex and cross-process sibling `db.json.lock` guard for `HubStore`.
pub(crate) struct HubStoreLock {
    // Field order matters: remove lockfile BEFORE releasing in-process guard.
    _file_lock: StoreLockGuard,
    _in_proc: OwnedHubSlotGuard,
}

/// Acquire both the per-path in-process mutex and sibling `<name>.lock` file for `json_path`.
pub(crate) fn acquire_hub_store_lock(json_path: &Path) -> Result<HubStoreLock, String> {
    if let Some(parent) = json_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let name = json_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("db.json");
    let lock_path = json_path.with_file_name(format!("{name}.lock"));
    let in_proc = acquire_in_process_hub_lock(lock_path.clone());
    let file_lock =
        StoreLockGuard::acquire(&lock_path, Duration::from_secs(STORE_LOCK_STALE_SECS))?;
    Ok(HubStoreLock {
        _file_lock: file_lock,
        _in_proc: in_proc,
    })
}

/// Atomically write the `db.json` compatibility mirror via temp file, `sync_all`, and rename.
pub(crate) fn write_hub_json_mirror(json_path: &Path, raw: &[u8]) -> Result<(), String> {
    if let Some(parent) = json_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let name = json_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("db.json");
    let seq = SAVE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = json_path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(raw)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = remove_file_retry(&tmp_path);
        return Err(format!(
            "write hub store temp {}: {err}",
            tmp_path.display()
        ));
    }

    if let Err(err) = rename_file_retry(&tmp_path, json_path) {
        let _ = remove_file_retry(&tmp_path);
        return Err(format!(
            "atomic rename hub store {} -> {}: {err}",
            tmp_path.display(),
            json_path.display()
        ));
    }
    sync_parent_dir(json_path);
    Ok(())
}

struct StoreLockGuard {
    path: PathBuf,
}

impl StoreLockGuard {
    fn acquire(lock_path: &Path, stale_after: Duration) -> Result<Self, String> {
        let deadline = Instant::now() + Duration::from_secs(STORE_LOCK_WAIT_SECS);
        let mut attempt = 0u64;
        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(lock_path)
            {
                Ok(mut f) => {
                    let _ = writeln!(f, "pid={} ts={}", std::process::id(), now_secs());
                    let _ = f.flush();
                    return Ok(Self {
                        path: lock_path.to_path_buf(),
                    });
                }
                Err(err)
                    if err.kind() == ErrorKind::AlreadyExists || is_windows_retryable(&err) =>
                {
                    let is_stale = fs::metadata(lock_path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age >= stale_after);
                    if is_stale {
                        let _ = remove_file_retry(lock_path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting for hub store lock {}: {err}",
                            lock_path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(5 + (attempt % 15)));
                    attempt = attempt.saturating_add(1);
                }
                Err(err) => {
                    return Err(format!(
                        "acquire hub store lock {}: {err}",
                        lock_path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for StoreLockGuard {
    fn drop(&mut self) {
        let _ = remove_file_retry(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_temp_dir(label: &str) -> PathBuf {
        static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "arks-hub-store-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test temp dir");
        dir
    }

    /// DB files written before ADR 20261119230000 carry Actions keys; they must still load.
    #[test]
    fn legacy_db_with_actions_keys_loads() {
        let raw = r#"{
            "next_issue": 3, "next_pr": 1, "next_repo": 2, "next_label": 1,
            "next_run": 4, "next_workflow": 2, "next_secret": 2, "next_variable": 2,
            "next_artifact": 3,
            "tokens": ["t"], "user_login": "local",
            "repos": [], "issues": [], "pulls": [],
            "runs": [{"id": 1, "owner": "o", "repo": "r", "name": "ci", "status": "completed",
                      "conclusion": "success", "workflow_id": 1, "head_branch": "main"}],
            "artifacts": [{"id": 1, "run_id": 1, "owner": "o", "repo": "r", "name": "l", "size": 1}],
            "workflows": [{"id": 1, "owner": "o", "repo": "r", "name": "ci",
                           "path": ".arks/workflows/ci.yml", "state": "active"}],
            "secrets": [{"id": 1, "owner": "o", "repo": "r", "name": "S"}],
            "variables": [{"id": 1, "owner": "o", "repo": "r", "name": "V", "value": "x"}]
        }"#;
        let db: HubDb = serde_json::from_str(raw).expect("legacy db loads");
        assert_eq!(db.next_issue, 3);
        assert_eq!(db.user_login, "local");
        assert!(
            db.artifacts.is_empty(),
            "old Actions artifacts are not issue artifacts"
        );
        let out = serde_json::to_string(&db).unwrap();
        assert!(!out.contains("workflows"));
        assert!(!out.contains("next_run"));
    }

    /// DB files written before the arks-owned forge groups landed must still load,
    /// including legacy list-only gists/projects/keys/discussions snapshots.
    #[test]
    fn legacy_db_with_old_group_records_loads() {
        let raw = r#"{
            "next_issue": 1, "next_pr": 1, "next_repo": 2, "next_label": 1,
            "next_gist": 2, "next_project": 2, "next_ssh_key": 2, "next_gpg_key": 2,
            "next_discussion": 2,
            "tokens": ["t"], "user_login": "local",
            "repos": [], "issues": [], "pulls": [],
            "gists": [{"id": "gist1", "description": "d", "public": true, "files": ["a.txt"]}],
            "projects": [{"id": 1, "owner": "local", "repo": "x", "title": "p", "body": "", "state": "open"}],
            "ssh_keys": [{"id": 1, "title": "k", "key": "ssh-ed25519 AAAA legacy"}],
            "gpg_keys": [{"id": 1, "name": "g", "key_id": "00000000"}],
            "discussions": [{"number": 1, "owner": "local", "repo": "x", "title": "t",
                             "body": "b", "category": "General"}]
        }"#;
        let db: HubDb = serde_json::from_str(raw).expect("legacy group records load");
        assert_eq!(db.gists[0].files.len(), 1);
        assert_eq!(db.projects[0].owner, "local");
        assert!(db.ssh_keys[0].key_type.is_empty());
        assert_eq!(db.gpg_keys[0].key_id, "00000000");
        assert_eq!(db.discussions[0].state, "open");
        assert!(db.deploy_keys.is_empty() && db.autolinks.is_empty());
    }

    /// Core records written before the gh-argv wave (no labels, timestamps, repo
    /// settings) load with gh-like defaults.
    #[test]
    fn legacy_core_records_load_with_defaults() {
        let raw = r#"{
            "next_issue": 2, "next_pr": 2, "next_repo": 2, "next_label": 1,
            "tokens": ["t"], "user_login": "local",
            "repos": [{"id": 1, "owner": "o", "name": "r", "description": "", "private": false}],
            "issues": [{"number": 1, "owner": "o", "repo": "r", "title": "t", "body": "",
                        "state": "open", "user": "local"}],
            "pulls": [{"number": 1, "owner": "o", "repo": "r", "title": "p", "body": "",
                       "state": "open", "head": "f", "base": "main", "user": "local"}],
            "comments": [{"id": 1, "owner": "o", "repo": "r", "number": 1, "body": "c",
                          "user": "local"}]
        }"#;
        let db: HubDb = serde_json::from_str(raw).expect("legacy core loads");
        let r = &db.repos[0];
        assert_eq!(r.default_branch, "main");
        assert!(r.has_issues && r.allow_merge_commit && !r.is_template);
        assert!(db.issues[0].labels.is_empty());
        assert!(db.pulls[0].maintainer_can_modify);
        assert_eq!(db.comments[0].kind, "issue");
        assert!(db.statuses.is_empty() && db.rulesets.is_empty());
    }

    /// SEC-01: Removing/rotating `local-dev-token` from `db.tokens` MUST revoke it
    /// (no hardcoded bypass in `auth_ok`).
    #[test]
    fn sec01_revoked_local_dev_token_is_rejected() {
        let dir = test_temp_dir("sec01");
        let mut store = HubStore::open(&dir).expect("fresh store opens");
        assert!(
            store.auth_ok(Some("local-dev-token")),
            "fresh local store seeds local-dev-token in db.tokens"
        );
        assert!(!store.auth_ok(None));
        assert!(!store.auth_ok(Some("")));
        assert!(!store.auth_ok(Some("wrong-token")));

        // Rotate token and revoke local-dev-token.
        store.db.tokens = vec!["rotated-secret-token".into()];
        store.save().expect("save rotated tokens");

        let reopened = HubStore::open(&dir).expect("reopen store");
        assert!(
            !reopened.auth_ok(Some("local-dev-token")),
            "revoked local-dev-token MUST be rejected"
        );
        assert!(reopened.auth_ok(Some("rotated-secret-token")));
        let _ = fs::remove_dir_all(&dir);
    }

    /// SEC-05: A corrupt existing `db.json` MUST fail closed on `HubStore::open`
    /// without wiping or overwriting the file on disk.
    #[test]
    fn sec05_corrupt_db_json_fails_closed_without_wiping() {
        let dir = test_temp_dir("sec05");
        let db_path = dir.join("db.json");
        let corrupt = "{ not valid json !!!";
        fs::write(&db_path, corrupt).expect("write corrupt db.json");

        let err = match HubStore::open(&dir) {
            Ok(_) => panic!("corrupt db.json must fail closed"),
            Err(e) => e,
        };
        assert!(
            err.contains("corrupt hub store"),
            "error must clearly report corrupt hub store: {err}"
        );
        let on_disk = fs::read_to_string(&db_path).expect("corrupt file preserved");
        assert_eq!(
            on_disk, corrupt,
            "corrupt db.json must not be silently wiped or overwritten"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// INT-S09: Atomic locked `save()` writes clean JSON, leaves zero `.tmp`/`.lock`
    /// files behind, and reclaims stale lockfiles.
    #[test]
    fn int_s09_atomic_locked_save_leaves_no_tmp_or_lock_files() {
        let dir = test_temp_dir("ints09");
        let mut store = HubStore::open(&dir).expect("open store");
        store.db.user_login = "alice".into();
        store.save().expect("atomic save");

        let entries: Vec<String> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(entries.iter().any(|n| n == "db.json"));
        assert!(
            !entries.iter().any(|n| n.ends_with(".tmp")),
            "no .tmp residue allowed: {entries:?}"
        );
        assert!(
            !entries.iter().any(|n| n.ends_with(".lock")),
            "no .lock residue allowed: {entries:?}"
        );

        let reloaded = HubStore::open(&dir).expect("reload store");
        assert_eq!(reloaded.db.user_login, "alice");

        // Verify stale lock reclaim via RAII guard (0s stale threshold in unit test).
        let lock_path = dir.join("db.json.lock");
        fs::write(&lock_path, "pid=999999 ts=1\n").expect("seed stale lock");
        {
            let _guard = StoreLockGuard::acquire(&lock_path, Duration::from_secs(0))
                .expect("stale lock reclaimed");
            assert!(lock_path.is_file());
        }
        assert!(
            !lock_path.exists(),
            "RAII drop must remove lockfile on scope exit"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
