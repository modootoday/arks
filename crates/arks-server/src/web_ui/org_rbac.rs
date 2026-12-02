//! Hierarchical Organization & Nested Team RBAC for `arks serve` (Wave 7B).
//!
//! SQLite WAL persistence in `<active_forge_dir>/enterprise_id.db` for organizations,
//! org members (`member` | `owner`), nested cycle-free teams (max depth 16), team
//! memberships, and per-repo permission grants (`none < read < triage < write < maintain < admin`).

#![forbid(unsafe_code)]

use super::admin_2fa::record_audit;
use super::auth_api::{
    corrupt_store_json_response, enforce_admin_rbac, enforce_pat_scope, enforce_read_visibility,
    json_response, resolve_actor, verify_csrf_if_mutating,
};
use super::sqlite_compat::{
    self, Connection, ErrorCode, OpenFlags, OptionalExtension as _, Params, Row, Transaction,
    TransactionBehavior, params,
};
use super::store::{ForgeStore, active_forge_dir, now_unix, parse_form_urlencoded};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Display,
    fs,
    path::Path,
    time::{Duration, Instant},
};

const MAX_SLUG: usize = 64;
const MAX_DEPTH: usize = 16;
const INIT_SQL: &str = "PRAGMA busy_timeout=10000;PRAGMA journal_mode=WAL;\
PRAGMA synchronous=NORMAL;PRAGMA foreign_keys=ON;\
CREATE TABLE IF NOT EXISTS organizations(slug TEXT PRIMARY KEY,display_name TEXT NOT NULL,\
description TEXT NOT NULL DEFAULT '',created_at INTEGER NOT NULL);\
CREATE TABLE IF NOT EXISTS org_members(org_slug TEXT NOT NULL,username TEXT NOT NULL,\
role TEXT NOT NULL,added_at INTEGER NOT NULL,PRIMARY KEY(org_slug,username),\
FOREIGN KEY(org_slug) REFERENCES organizations(slug) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS org_teams(org_slug TEXT NOT NULL,team_slug TEXT NOT NULL,\
name TEXT NOT NULL,parent_team_slug TEXT,created_at INTEGER NOT NULL,\
PRIMARY KEY(org_slug,team_slug),\
FOREIGN KEY(org_slug) REFERENCES organizations(slug) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS org_team_members(org_slug TEXT NOT NULL,team_slug TEXT NOT NULL,\
username TEXT NOT NULL,added_at INTEGER NOT NULL,PRIMARY KEY(org_slug,team_slug,username),\
FOREIGN KEY(org_slug,team_slug) REFERENCES org_teams(org_slug,team_slug) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS org_team_repos(org_slug TEXT NOT NULL,team_slug TEXT NOT NULL,\
repo_slug TEXT NOT NULL,permission TEXT NOT NULL,updated_at INTEGER NOT NULL,\
PRIMARY KEY(org_slug,team_slug,repo_slug),\
FOREIGN KEY(org_slug,team_slug) REFERENCES org_teams(org_slug,team_slug) ON DELETE CASCADE);";

/// Six-level repository permission hierarchy (`none < read < triage < write < maintain < admin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrgRepoRole {
    None = 0,
    Read = 1,
    Triage = 2,
    Write = 3,
    Maintain = 4,
    Admin = 5,
}

impl OrgRepoRole {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "read" => Some(Self::Read),
            "triage" => Some(Self::Triage),
            "write" => Some(Self::Write),
            "maintain" => Some(Self::Maintain),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Triage => "triage",
            Self::Write => "write",
            Self::Maintain => "maintain",
            Self::Admin => "admin",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgRecord {
    pub slug: String,
    pub display_name: String,
    pub description: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgMemberRecord {
    pub org_slug: String,
    pub username: String,
    pub role: String,
    pub added_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgTeamRecord {
    pub org_slug: String,
    pub team_slug: String,
    pub name: String,
    pub parent_team_slug: Option<String>,
    pub created_at: i64,
}

enum DbErr {
    Sql(sqlite_compat::Error),
    Msg(String),
}
impl From<sqlite_compat::Error> for DbErr {
    fn from(e: sqlite_compat::Error) -> Self {
        Self::Sql(e)
    }
}

fn err_json(status: u16, msg: impl Display) -> HttpResponse {
    json_response(status, &json!({"ok": false, "error": msg.to_string()}))
}

fn map_err(e: String) -> HttpResponse {
    let code = if e.contains("not found") {
        404
    } else if e.contains("already exists") {
        409
    } else {
        400
    };
    err_json(code, e)
}

fn with_busy_retry<T>(mut op: impl FnMut() -> Result<T, DbErr>) -> Result<T, String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut attempt = 0u32;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(DbErr::Sql(e)) if attempt < 128 && Instant::now() < deadline => {
                let busy = matches!(
                    e.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                ) || matches!(e, sqlite_compat::Error::SqliteFailure(f, _) if matches!(f.extended_code & 0xff, 5 | 6));
                if !busy {
                    return Err(format!("org rbac db: {e}"));
                }
                std::thread::sleep(Duration::from_millis(2u64 << attempt.min(5)));
                attempt += 1;
            }
            Err(DbErr::Sql(e)) => return Err(format!("org rbac db: {e}")),
            Err(DbErr::Msg(m)) => return Err(m),
        }
    }
}

fn open_db(dir: &Path) -> Result<Connection, DbErr> {
    let path = active_forge_dir(dir).join("enterprise_id.db");
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| DbErr::Msg(format!("create forge dir: {e}")))?;
    }
    let c = Connection::open(&path)?;
    let mut c = c;
    c.busy_timeout(Duration::from_millis(10_000))?;
    c.execute_batch(INIT_SQL)?;
    Ok(c)
}

fn with_readonly_conn<T>(
    dir: &Path,
    mut default: impl FnMut() -> T,
    mut f: impl FnMut(&Connection) -> Result<T, DbErr>,
) -> Result<T, String> {
    let path = active_forge_dir(dir).join("enterprise_id.db");
    if !path.is_file() {
        return Ok(default());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    with_busy_retry(|| {
        let mut c = Connection::open_with_flags(&path, flags)?;
        c.busy_timeout(Duration::from_millis(10_000))?;
        match f(&c) {
            Ok(v) => Ok(v),
            Err(DbErr::Sql(e)) if e.to_string().contains("no such table") => Ok(default()),
            Err(e) => Err(e),
        }
    })
}

fn with_tx<T>(
    dir: &Path,
    mut f: impl FnMut(&Transaction<'_>) -> Result<T, DbErr>,
) -> Result<T, String> {
    with_busy_retry(|| {
        let mut c = open_db(dir)?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    })
}

/// Validate strict ASCII slug syntax (`[a-zA-Z0-9_-]`, 1..=64 chars).
pub fn is_valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_SLUG
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_valid_user(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_SLUG
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn row_org(r: &Row<'_>) -> sqlite_compat::Result<OrgRecord> {
    Ok(OrgRecord {
        slug: r.get(0)?,
        display_name: r.get(1)?,
        description: r.get(2)?,
        created_at: r.get(3)?,
    })
}

fn ensure_exists(c: &Connection, sql: &str, p: impl Params, msg: String) -> Result<(), DbErr> {
    let n: i64 = c.query_row(sql, p, |r| r.get(0))?;
    if n == 0 { Err(DbErr::Msg(msg)) } else { Ok(()) }
}

fn ensure_org(c: &Connection, org: &str) -> Result<(), DbErr> {
    let q = "SELECT COUNT(*) FROM organizations WHERE slug=?1";
    ensure_exists(
        c,
        q,
        params![org],
        format!("organization `{org}` not found"),
    )
}

fn ensure_team(c: &Connection, org: &str, team: &str) -> Result<(), DbErr> {
    let q = "SELECT COUNT(*) FROM org_teams WHERE org_slug=?1 AND team_slug=?2";
    ensure_exists(
        c,
        q,
        params![org, team],
        format!("team `{team}` not found in `{org}`"),
    )
}

fn load_team_parents(c: &Connection, org: &str) -> Result<HashMap<String, Option<String>>, DbErr> {
    let mut s = c.prepare("SELECT team_slug,parent_team_slug FROM org_teams WHERE org_slug=?1")?;
    let mut map = HashMap::new();
    for item in s.query_map(params![org], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (k, v) = item?;
        map.insert(k, v);
    }
    Ok(map)
}

fn check_acyclic(c: &Connection, org: &str, team: &str, parent: &str) -> Result<(), DbErr> {
    if parent == team {
        return Err(DbErr::Msg("team cannot be its own parent (cycle)".into()));
    }
    let parents = load_team_parents(c, org)?;
    if !parents.contains_key(parent) {
        return Err(DbErr::Msg(format!(
            "parent team `{parent}` not found in `{org}`"
        )));
    }
    let mut seen = HashSet::from([team]);
    let (mut cur, mut parent_depth) = (Some(parent), 0usize);
    while let Some(node) = cur {
        if !seen.insert(node) {
            return Err(DbErr::Msg("cyclic team hierarchy rejected".into()));
        }
        parent_depth += 1;
        if parent_depth >= MAX_DEPTH {
            return Err(DbErr::Msg(format!(
                "team hierarchy exceeds max depth {MAX_DEPTH}"
            )));
        }
        cur = parents.get(node).and_then(Option::as_deref);
    }
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for (child, par) in &parents {
        if let Some(p) = par.as_deref() {
            children.entry(p).or_default().push(child.as_str());
        }
    }
    let mut descendant_height = 0usize;
    let mut visited = HashSet::from([team]);
    let mut queue = VecDeque::from([(team, 0usize)]);
    while let Some((node, dist)) = queue.pop_front() {
        if dist > descendant_height {
            descendant_height = dist;
        }
        if parent_depth + 1 + descendant_height > MAX_DEPTH {
            return Err(DbErr::Msg(format!(
                "team hierarchy exceeds max depth {MAX_DEPTH}"
            )));
        }
        if let Some(kids) = children.get(node) {
            for &kid in kids {
                if visited.insert(kid) {
                    queue.push_back((kid, dist + 1));
                }
            }
        }
    }
    if parent_depth + 1 + descendant_height > MAX_DEPTH {
        return Err(DbErr::Msg(format!(
            "team hierarchy exceeds max depth {MAX_DEPTH}"
        )));
    }
    Ok(())
}

/// Resolve the highest effective repository permission (`none..=admin`) for `username`
/// within `org` on `repo_slug` via cycle-safe parent -> child inheritance (max depth 16).
pub fn resolve_effective_org_repo_role(
    common_dir: &Path,
    org: &str,
    username: &str,
    repo_slug: &str,
) -> Result<String, String> {
    if !is_valid_slug(org) || !is_valid_user(username) || !is_valid_slug(repo_slug) {
        return Err("invalid org, username, or repo slug".into());
    }
    with_readonly_conn(
        common_dir,
        || OrgRepoRole::None.as_str().to_string(),
        |c| {
            ensure_org(c, org)?;
            let qm = "SELECT role FROM org_members WHERE org_slug=?1 AND username=?2";
            let mr: Option<String> = c
                .query_row(qm, params![org, username], |r| r.get(0))
                .optional()?;
            if mr.as_deref() == Some("owner") {
                return Ok(OrgRepoRole::Admin.as_str().into());
            }
            let qd = "SELECT team_slug FROM org_team_members WHERE org_slug=?1 AND username=?2";
            let mut st = c.prepare(qd)?;
            let direct: Vec<String> = st
                .query_map(params![org, username], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            if direct.is_empty() {
                return Ok(OrgRepoRole::None.as_str().into());
            }
            let parents = load_team_parents(c, org)?;
            let qg = "SELECT team_slug,permission FROM org_team_repos WHERE org_slug=?1 AND repo_slug=?2";
            let mut sg = c.prepare(qg)?;
            let mut grants = HashMap::new();
            for r in sg.query_map(params![org, repo_slug], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                let (t, p) = r?;
                if let Some(role) = OrgRepoRole::parse(&p) {
                    grants.insert(t, role);
                }
            }
            let mut best = OrgRepoRole::None;
            for start in &direct {
                let (mut seen, mut cur, mut depth) = (HashSet::new(), Some(start.as_str()), 0usize);
                while let Some(team) = cur {
                    if depth >= MAX_DEPTH || !seen.insert(team) {
                        break;
                    }
                    if let Some(&role) = grants.get(team) {
                        best = best.max(role);
                    }
                    depth += 1;
                    cur = parents.get(team).and_then(Option::as_deref);
                }
            }
            Ok(best.as_str().into())
        },
    )
}

fn manage_auth(
    dir: &Path,
    store: &ForgeStore,
    req: &HttpRequest,
    org: &str,
) -> Result<String, HttpResponse> {
    if store.archived {
        return Err(err_json(403, "repository is archived (read-only)"));
    }
    verify_csrf_if_mutating(store, req)?;
    if store.users.is_empty() {
        return Ok("operator".into());
    }
    let (actor, role) =
        resolve_actor(store, req).ok_or_else(|| err_json(401, "authentication required"))?;
    if req.authorization.is_some() {
        enforce_pat_scope(store, req, "admin")?;
    }
    if role == "admin" {
        return Ok(actor);
    }
    let owner = with_readonly_conn(
        dir,
        || false,
        |c| {
            let q = "SELECT role FROM org_members WHERE org_slug=?1 AND username=?2";
            let r: Option<String> = c
                .query_row(q, params![org, actor], |r| r.get(0))
                .optional()?;
            Ok(r.as_deref() == Some("owner"))
        },
    )
    .map_err(|e| err_json(500, e))?;
    if owner {
        Ok(actor)
    } else {
        Err(err_json(403, "forbidden: admin or org owner required"))
    }
}

fn jbody(req: &HttpRequest) -> Result<Value, HttpResponse> {
    serde_json::from_slice(&req.body).map_err(|e| err_json(400, format!("invalid JSON: {e}")))
}
fn jstr<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}
fn chk_slug(s: &str, lbl: &str) -> Result<(), HttpResponse> {
    if is_valid_slug(s) {
        Ok(())
    } else {
        Err(err_json(400, format!("invalid {lbl} slug")))
    }
}
fn chk_user(s: &str) -> Result<(), HttpResponse> {
    if is_valid_user(s) {
        Ok(())
    } else {
        Err(err_json(400, "invalid username"))
    }
}

fn dispatch(
    dir: &Path,
    store: &ForgeStore,
    req: &HttpRequest,
    segs: &[&str],
) -> Result<Option<HttpResponse>, HttpResponse> {
    let now = now_unix();
    Ok(Some(match (req.method.as_str(), segs) {
        ("GET", []) => {
            let orgs = with_readonly_conn(dir, Vec::new, |c| {
                let q = "SELECT slug,display_name,description,created_at FROM organizations ORDER BY slug ASC";
                let mut s = c.prepare(q)?;
                let rows = s.query_map([], row_org)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(DbErr::from)
            })
            .map_err(|e| err_json(500, e))?;
            json_response(200, &json!({"orgs": orgs}))
        }
        ("POST", []) => {
            enforce_admin_rbac(store, req)?;
            if store.archived {
                return Err(err_json(403, "repository is archived (read-only)"));
            }
            let actor = resolve_actor(store, req).map(|(u, _)| u);
            let b = jbody(req)?;
            let slug = jstr(&b, "slug");
            chk_slug(slug, "org")?;
            let dn = jstr(&b, "display_name").trim();
            let name = if dn.is_empty() { slug } else { dn };
            let desc = jstr(&b, "description").trim();
            let org = with_tx(dir, |tx| {
                let qd = "SELECT COUNT(*) FROM organizations WHERE slug=?1";
                let dup: i64 = tx.query_row(qd, params![slug], |r| r.get(0))?;
                if dup > 0 {
                    return Err(DbErr::Msg(format!("organization `{slug}` already exists")));
                }
                let qi = "INSERT INTO organizations(slug,display_name,description,created_at) VALUES(?1,?2,?3,?4)";
                tx.execute(qi, params![slug, name, desc, now])?;
                if let Some(o) = actor.as_deref()
                    && is_valid_user(o)
                {
                    let qm = "INSERT INTO org_members(org_slug,username,role,added_at) VALUES(?1,?2,'owner',?3)";
                    tx.execute(qm, params![slug, o, now])?;
                }
                Ok(OrgRecord {
                    slug: slug.into(),
                    display_name: name.into(),
                    description: desc.into(),
                    created_at: now,
                })
            })
            .map_err(map_err)?;
            record_audit(
                dir,
                actor.as_deref().unwrap_or("operator"),
                "org.create",
                &org.slug,
            );
            json_response(201, &json!({"ok": true, "org": org}))
        }
        ("GET", [org]) => {
            chk_slug(org, "org")?;
            let (rec, mc, tc) = with_readonly_conn(
                dir,
                || (None, 0i64, 0i64),
                |c| {
                    let q = "SELECT slug,display_name,description,created_at FROM organizations WHERE slug=?1";
                    let rec = c.query_row(q, params![org], row_org).optional()?;
                    let mc: i64 = c.query_row(
                        "SELECT COUNT(*) FROM org_members WHERE org_slug=?1",
                        params![org],
                        |r| r.get(0),
                    )?;
                    let tc: i64 = c.query_row(
                        "SELECT COUNT(*) FROM org_teams WHERE org_slug=?1",
                        params![org],
                        |r| r.get(0),
                    )?;
                    Ok((rec, mc, tc))
                },
            )
            .map_err(|e| err_json(500, e))?;
            let rec =
                rec.ok_or_else(|| err_json(404, format!("organization `{org}` not found")))?;
            let body = json!({"org": rec, "member_count": mc, "team_count": tc});
            json_response(200, &body)
        }
        ("DELETE", [org]) => {
            chk_slug(org, "org")?;
            let a = manage_auth(dir, store, req, org)?;
            let del = with_tx(dir, |tx| {
                Ok(tx.execute("DELETE FROM organizations WHERE slug=?1", params![org])? > 0)
            })
            .map_err(map_err)?;
            if !del {
                return Err(err_json(404, format!("organization `{org}` not found")));
            }
            record_audit(dir, &a, "org.delete", org);
            json_response(200, &json!({"ok": true, "deleted": org}))
        }
        ("GET", [org, "members"]) => {
            chk_slug(org, "org")?;
            let members = with_readonly_conn(
                dir,
                || None,
                |c| {
                    ensure_org(c, org)?;
                    let q = "SELECT org_slug,username,role,added_at FROM org_members WHERE org_slug=?1 ORDER BY username ASC";
                    let mut s = c.prepare(q)?;
                    let rows = s.query_map(params![org], |r| {
                        Ok(OrgMemberRecord {
                            org_slug: r.get(0)?,
                            username: r.get(1)?,
                            role: r.get(2)?,
                            added_at: r.get(3)?,
                        })
                    })?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map(Some)
                        .map_err(DbErr::from)
                },
            )
            .map_err(map_err)?
            .ok_or_else(|| err_json(404, format!("organization `{org}` not found")))?;
            json_response(200, &json!({"members": members}))
        }
        ("POST", [org, "members"]) => {
            chk_slug(org, "org")?;
            let (a, b) = (manage_auth(dir, store, req, org)?, jbody(req)?);
            let u = jstr(&b, "username");
            chk_user(u)?;
            let role = match jstr(&b, "role").trim().to_ascii_lowercase().as_str() {
                "" | "member" => "member",
                "owner" => "owner",
                _ => return Err(err_json(400, "role must be `owner` or `member`")),
            };
            let m = with_tx(dir, |tx| {
                ensure_org(tx, org)?;
                let q = "INSERT INTO org_members(org_slug,username,role,added_at) VALUES(?1,?2,?3,?4) \
                         ON CONFLICT(org_slug,username) DO UPDATE SET role=excluded.role";
                tx.execute(q, params![org, u, role, now])?;
                Ok(OrgMemberRecord {
                    org_slug: (*org).into(),
                    username: u.into(),
                    role: role.into(),
                    added_at: now,
                })
            })
            .map_err(map_err)?;
            record_audit(dir, &a, "org.member.upsert", &format!("{org}:{u}:{role}"));
            json_response(200, &json!({"ok": true, "member": m}))
        }
        ("DELETE", [org, "members", u]) => {
            chk_slug(org, "org")?;
            chk_user(u)?;
            let a = manage_auth(dir, store, req, org)?;
            let del = with_tx(dir, |tx| {
                ensure_org(tx, org)?;
                let qt = "DELETE FROM org_team_members WHERE org_slug=?1 AND username=?2";
                let qm = "DELETE FROM org_members WHERE org_slug=?1 AND username=?2";
                tx.execute(qt, params![org, u])?;
                Ok(tx.execute(qm, params![org, u])? > 0)
            })
            .map_err(map_err)?;
            if !del {
                return Err(err_json(404, "member not found"));
            }
            record_audit(dir, &a, "org.member.remove", &format!("{org}:{u}"));
            json_response(200, &json!({"ok": true, "removed": u}))
        }
        ("GET", [org, "teams"]) => {
            chk_slug(org, "org")?;
            let teams = with_readonly_conn(
                dir,
                || None,
                |c| {
                    ensure_org(c, org)?;
                    let q = "SELECT org_slug,team_slug,name,parent_team_slug,created_at FROM org_teams WHERE org_slug=?1 ORDER BY team_slug ASC";
                    let mut s = c.prepare(q)?;
                    let rows = s.query_map(params![org], |r| {
                        Ok(OrgTeamRecord {
                            org_slug: r.get(0)?,
                            team_slug: r.get(1)?,
                            name: r.get(2)?,
                            parent_team_slug: r.get(3)?,
                            created_at: r.get(4)?,
                        })
                    })?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map(Some)
                        .map_err(DbErr::from)
                },
            )
            .map_err(map_err)?
            .ok_or_else(|| err_json(404, format!("organization `{org}` not found")))?;
            json_response(200, &json!({"teams": teams}))
        }
        ("POST", [org, "teams"]) => {
            chk_slug(org, "org")?;
            let (a, b) = (manage_auth(dir, store, req, org)?, jbody(req)?);
            let slug = if !jstr(&b, "slug").is_empty() {
                jstr(&b, "slug")
            } else {
                jstr(&b, "team_slug")
            };
            chk_slug(slug, "team")?;
            let par = b
                .get("parent_team_slug")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(p) = par {
                chk_slug(p, "parent_team")?;
            }
            let tn = jstr(&b, "name").trim();
            let display = if tn.is_empty() { slug } else { tn };
            let t = with_tx(dir, |tx| {
                ensure_org(tx, org)?;
                if let Some(p) = par {
                    check_acyclic(tx, org, slug, p)?;
                }
                let q = "INSERT INTO org_teams(org_slug,team_slug,name,parent_team_slug,created_at) VALUES(?1,?2,?3,?4,?5) \
                         ON CONFLICT(org_slug,team_slug) DO UPDATE SET name=excluded.name,parent_team_slug=excluded.parent_team_slug";
                tx.execute(q, params![org, slug, display, par, now])?;
                Ok(OrgTeamRecord {
                    org_slug: (*org).into(),
                    team_slug: slug.into(),
                    name: display.into(),
                    parent_team_slug: par.map(String::from),
                    created_at: now,
                })
            })
            .map_err(map_err)?;
            record_audit(dir, &a, "org.team.upsert", &format!("{org}/{slug}"));
            json_response(201, &json!({"ok": true, "team": t}))
        }
        ("POST", [org, "teams", team, "members"]) => {
            chk_slug(org, "org")?;
            chk_slug(team, "team")?;
            let (a, b) = (manage_auth(dir, store, req, org)?, jbody(req)?);
            let u = jstr(&b, "username");
            chk_user(u)?;
            with_tx(dir, |tx| {
                ensure_team(tx, org, team)?;
                let q = "INSERT OR IGNORE INTO org_team_members(org_slug,team_slug,username,added_at) VALUES(?1,?2,?3,?4)";
                tx.execute(q, params![org, team, u, now])?;
                Ok(())
            })
            .map_err(map_err)?;
            record_audit(dir, &a, "org.team.member.add", &format!("{org}/{team}:{u}"));
            json_response(200, &json!({"ok": true, "team": team, "username": u}))
        }
        ("DELETE", [org, "teams", team, "members", u]) => {
            chk_slug(org, "org")?;
            chk_slug(team, "team")?;
            chk_user(u)?;
            let a = manage_auth(dir, store, req, org)?;
            let del = with_tx(dir, |tx| {
                ensure_team(tx, org, team)?;
                let q = "DELETE FROM org_team_members WHERE org_slug=?1 AND team_slug=?2 AND username=?3";
                Ok(tx.execute(q, params![org, team, u])? > 0)
            })
            .map_err(map_err)?;
            if !del {
                return Err(err_json(404, "team member not found"));
            }
            let tgt = format!("{org}/{team}:{u}");
            record_audit(dir, &a, "org.team.member.remove", &tgt);
            json_response(200, &json!({"ok": true, "removed": u}))
        }
        ("POST", [org, "teams", team, "repos"]) => {
            chk_slug(org, "org")?;
            chk_slug(team, "team")?;
            let (a, b) = (manage_auth(dir, store, req, org)?, jbody(req)?);
            let rs = if !jstr(&b, "repo").is_empty() {
                jstr(&b, "repo")
            } else {
                jstr(&b, "repo_slug")
            };
            chk_slug(rs, "repo")?;
            let role = OrgRepoRole::parse(jstr(&b, "permission"))
                .ok_or_else(|| err_json(400, "invalid permission"))?;
            with_tx(dir, |tx| {
                ensure_team(tx, org, team)?;
                let q = "INSERT INTO org_team_repos(org_slug,team_slug,repo_slug,permission,updated_at) VALUES(?1,?2,?3,?4,?5) \
                         ON CONFLICT(org_slug,team_slug,repo_slug) DO UPDATE SET permission=excluded.permission,updated_at=excluded.updated_at";
                tx.execute(q, params![org, team, rs, role.as_str(), now])?;
                Ok(())
            })
            .map_err(map_err)?;
            let tgt = format!("{org}/{team}:{rs}={}", role.as_str());
            record_audit(dir, &a, "org.team.repo.grant", &tgt);
            let body = json!({"ok": true, "repo": rs, "permission": role.as_str()});
            json_response(200, &body)
        }
        ("GET", [org, "effective-role"]) => {
            let q = parse_form_urlencoded(req.query.as_bytes());
            let (u, rs) = (
                q.get("user").map_or("", String::as_str),
                q.get("repo").map_or("", String::as_str),
            );
            let role = resolve_effective_org_repo_role(dir, org, u, rs).map_err(map_err)?;
            let body = json!({"org": org, "user": u, "repo": rs, "role": role});
            json_response(200, &body)
        }
        _ => return Ok(None),
    }))
}

/// Dispatch hierarchical organization & team RBAC routes under `/api/v1/orgs/*`.
pub fn handle_org_rbac_api(repo: &Repository, req: &HttpRequest) -> Option<HttpResponse> {
    let rest = if req.path == "/api/v1/orgs" {
        ""
    } else {
        req.path.strip_prefix("/api/v1/orgs/")?
    };
    let segs: Vec<&str> = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split('/').collect()
    };
    let dir = repo.common_dir();
    let store = ForgeStore::load_shared(dir);
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }
    if req.method == "GET" {
        if let Err(d) = enforce_read_visibility(&store, req) {
            return Some(d);
        }
        if !store.users.is_empty() && resolve_actor(&store, req).is_none() {
            return Some(err_json(401, "authentication required"));
        }
    }
    match dispatch(dir, &store, req, &segs) {
        Ok(opt) => opt,
        Err(resp) => Some(resp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::auth_api::{SESSION_ABS_SECS, generate_token, hash_session_token};
    use crate::web_ui::store::{PatRecord, SessionRecord, UserAccount};
    use sha2::{Digest as _, Sha256};

    fn sha256_hex_t(s: &str) -> String {
        Sha256::digest(s.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn org_rbac_three_level_inheritance_cycles_crud_rbac_and_archived() {
        let dir = tempfile::TempDir::new().unwrap();
        for p in ["objects", "refs/heads"] {
            fs::create_dir_all(dir.path().join(p)).unwrap();
        }
        fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let now = now_unix();
        let (at, ac) = (generate_token("arks_sess_"), generate_token("csrf_"));
        let (mt, mc) = (generate_token("arks_sess_"), generate_token("csrf_"));
        let (rt, rc) = (generate_token("arks_sess_"), generate_token("csrf_"));
        let rw_pat = "arks_pat_org_rw_only";
        ForgeStore::update(dir.path(), |s| {
            for (u, r, t, cf) in [
                ("alice", "admin", &at, &ac),
                ("maint", "maintainer", &mt, &mc),
                ("dave", "reader", &rt, &rc),
            ] {
                s.users.push(UserAccount {
                    username: u.into(),
                    password_hash: String::new(),
                    role: r.into(),
                    ssh_keys: vec![],
                    created_at: now,
                    totp_secret_b32: None,
                    recovery_codes: vec![],
                    external_ids: vec![],
                });
                s.sessions.push(SessionRecord {
                    token: hash_session_token(t),
                    username: u.into(),
                    csrf_token: cf.clone(),
                    expires_at: now + SESSION_ABS_SECS,
                    last_seen_at: now,
                });
            }
            s.pats.push(PatRecord {
                id: 1,
                username: "alice".into(),
                name: "rw".into(),
                token_hash: sha256_hex_t(rw_pat),
                prefix: "arks_pat_or".into(),
                created_at: now,
                scopes: vec!["repo:write".into()],
                expires_at: None,
                last_used_at: None,
            });
        })
        .unwrap();
        let repo = Repository::open(dir.path()).unwrap();
        let call = |m: &str, p: &str, q: &str, mut b: Value, t: &str, cf: &str| {
            if let Some(o) = b.as_object_mut() {
                o.insert("_csrf".into(), json!(cf));
            }
            let mut r = HttpRequest::new(m, p, q, b.to_string().into_bytes());
            r.cookie = Some(format!("arks_session={t}"));
            handle_org_rbac_api(&repo, &r).unwrap()
        };
        let post = |p: &str, b: Value| call("POST", p, "", b, &at, &ac).status;

        // P1-4: Anonymous GET returns 401 when users exist.
        let anon_get = HttpRequest::new("GET", "/api/v1/orgs", "", vec![]);
        assert_eq!(handle_org_rbac_api(&repo, &anon_get).unwrap().status, 401);

        // P1-5: Read-only GET and effective-role must not create enterprise_id.db.
        let c = repo.common_dir();
        let db_path = active_forge_dir(c).join("enterprise_id.db");
        let empty_list = call("GET", "/api/v1/orgs", "", json!({}), &at, &ac);
        assert_eq!(empty_list.status, 200);
        assert_eq!(
            call("GET", "/api/v1/orgs/acme", "", json!({}), &at, &ac).status,
            404
        );
        assert_eq!(
            resolve_effective_org_repo_role(c, "acme", "dave", "core").unwrap(),
            "none"
        );
        assert!(!db_path.exists());

        // P0-6: Reader, maintainer, and non-admin-scoped PAT cannot POST /api/v1/orgs (403).
        assert_eq!(
            call("POST", "/api/v1/orgs", "", json!({"slug": "no"}), &rt, &rc).status,
            403
        );
        assert_eq!(
            call("POST", "/api/v1/orgs", "", json!({"slug": "no2"}), &mt, &mc).status,
            403
        );
        let mut pat_org = HttpRequest::new(
            "POST",
            "/api/v1/orgs",
            "",
            json!({"slug": "no3"}).to_string().into_bytes(),
        );
        pat_org.authorization = Some(format!("Bearer {rw_pat}"));
        assert_eq!(handle_org_rbac_api(&repo, &pat_org).unwrap().status, 403);

        // Admin CRUD + 3-level nested teams (`eng -> platform -> storage`) + cycle checks.
        let (mem, tm) = ("/api/v1/orgs/acme/members", "/api/v1/orgs/acme/teams");
        assert_eq!(post("/api/v1/orgs", json!({"slug": "acme"})), 201);
        // P0-6: Non-admin-scoped PAT also rejected in manage_auth (403).
        let mut pat_mem = HttpRequest::new(
            "POST",
            mem,
            "",
            json!({"username": "boss", "role": "owner"})
                .to_string()
                .into_bytes(),
        );
        pat_mem.authorization = Some(format!("Bearer {rw_pat}"));
        assert_eq!(handle_org_rbac_api(&repo, &pat_mem).unwrap().status, 403);
        assert_eq!(post(mem, json!({"username": "boss", "role": "owner"})), 200);
        for (body, code) in [
            (json!({"slug": "eng"}), 201),
            (json!({"slug": "platform", "parent_team_slug": "eng"}), 201),
            (
                json!({"slug": "storage", "parent_team_slug": "platform"}),
                201,
            ),
            (json!({"slug": "sec"}), 201),
            (json!({"slug": "eng", "parent_team_slug": "eng"}), 400),
            (json!({"slug": "eng", "parent_team_slug": "storage"}), 400),
        ] {
            assert_eq!(post(tm, body), code);
        }

        // P1-4: Re-parenting a deep subtree that would exceed MAX_DEPTH (16) is rejected (400).
        for i in 1..=9 {
            let body = if i == 1 {
                json!({"slug": format!("a{i}")})
            } else {
                json!({"slug": format!("a{i}"), "parent_team_slug": format!("a{}", i - 1)})
            };
            assert_eq!(post(tm, body), 201);
        }
        for i in 1..=8 {
            let body = if i == 1 {
                json!({"slug": format!("b{i}")})
            } else {
                json!({"slug": format!("b{i}"), "parent_team_slug": format!("b{}", i - 1)})
            };
            assert_eq!(post(tm, body), 201);
        }
        // 9 ancestors (a1..a9) + b1 + 7 descendants (b2..b8) = 17 > 16 -> 400.
        assert_eq!(
            post(tm, json!({"slug": "b1", "parent_team_slug": "a9"})),
            400
        );
        // 8 ancestors (a1..a8) + b1 + 7 descendants (b2..b8) = 16 <= 16 -> 201.
        assert_eq!(
            post(tm, json!({"slug": "b1", "parent_team_slug": "a8"})),
            201
        );

        for (t, r, p) in [
            ("eng", "core", "read"),
            ("eng", "docs", "write"),
            ("platform", "core", "maintain"),
            ("sec", "core", "admin"),
        ] {
            assert_eq!(
                post(
                    &format!("{tm}/{t}/repos"),
                    json!({"repo": r, "permission": p})
                ),
                200
            );
        }
        for (t, u) in [("storage", "dave"), ("eng", "bob")] {
            assert_eq!(
                post(&format!("{tm}/{t}/members"), json!({"username": u})),
                200
            );
        }
        let eff = |u: &str, r: &str| resolve_effective_org_repo_role(c, "acme", u, r).unwrap();
        assert_eq!(
            (eff("dave", "core"), eff("dave", "docs")),
            ("maintain".into(), "write".into())
        );
        assert_eq!(
            (eff("bob", "core"), eff("boss", "any")),
            ("read".into(), "admin".into())
        );
        assert_eq!(
            post(&format!("{tm}/sec/members"), json!({"username": "dave"})),
            200
        );
        let ep = "/api/v1/orgs/acme/effective-role";
        let res = call("GET", ep, "user=dave&repo=core", json!({}), &at, &ac);
        let got: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(got["role"], "admin");

        // Archived repo fails closed (403); unarchive and delete org.
        ForgeStore::update(c, |s| s.archived = true).unwrap();
        assert_eq!(post(mem, json!({"username": "bob"})), 403);
        ForgeStore::update(c, |s| s.archived = false).unwrap();
        let del_r = call("DELETE", "/api/v1/orgs/acme", "", json!({}), &at, &ac);
        let get_r = call("GET", "/api/v1/orgs/acme", "", json!({}), &at, &ac);
        assert_eq!((del_r.status, get_r.status), (200, 404));
    }
}
