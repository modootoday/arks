//! Sandboxed CI/Actions runner, multi-job workflow DAG & matrix planner,
//! SQLite-backed pull-runner/artifact/cache state, and ES256 job OIDC (G68).

use super::actions::{redact_secrets, substitute_secrets};
use super::auth_api::{
    corrupt_store_json_response, ct_str_eq, enforce_read_visibility, enforce_write_rbac,
    generate_token, json_response,
};
use super::oauth_oidc::{
    b64url_encode, build_jwks_json, load_or_init_keyring, verify_es256_jwt_with_jwks,
};
use super::sqlite_compat::{
    self, Connection, ErrorCode, OptionalExtension as _, Params, Row, TransactionBehavior, params,
};
use super::store::{
    ForgeStore, active_forge_dir, atomic_write_file, now_unix, parse_form_urlencoded,
};
use super::{head_branch_label, load_blob, resolve_rev_oid};
use crate::http::{HttpRequest, HttpResponse};
use arks_refs::RefTarget;
use arks_repo::{Repository, commit_tree_map};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_MATRIX_EXPANSION: usize = 64;
pub const DEFAULT_RUNNER_STALE_SECS: i64 = 60;
const RUNNER_PREF: &str = "arks_run_";
const MAX_STEP_OUTPUT_BYTES: u64 = 2 * 1024 * 1024;
const CANONICAL_LOOPBACK_ISSUER: &str = "http://127.0.0.1:8080";
const DDL: &str = "PRAGMA journal_mode=WAL;PRAGMA synchronous=NORMAL;PRAGMA busy_timeout=10000;\
CREATE TABLE IF NOT EXISTS ci_artifacts(id INTEGER PRIMARY KEY AUTOINCREMENT,run_id INTEGER NOT NULL,job_id TEXT NOT NULL,name TEXT NOT NULL,sha256 TEXT NOT NULL,size_bytes INTEGER NOT NULL,rel_path TEXT NOT NULL,created_at INTEGER NOT NULL);\
CREATE TABLE IF NOT EXISTS ci_caches(cache_key TEXT PRIMARY KEY,restore_prefix TEXT NOT NULL,sha256 TEXT NOT NULL,size_bytes INTEGER NOT NULL,rel_path TEXT NOT NULL,created_at INTEGER NOT NULL,last_accessed_at INTEGER NOT NULL);\
CREATE TABLE IF NOT EXISTS ci_runners(runner_id TEXT PRIMARY KEY,name TEXT NOT NULL,labels_json TEXT NOT NULL,token_hash TEXT NOT NULL,status TEXT NOT NULL,last_heartbeat INTEGER NOT NULL,registered_at INTEGER NOT NULL);\
CREATE TABLE IF NOT EXISTS ci_jobs(job_id TEXT PRIMARY KEY,run_id INTEGER NOT NULL,workflow TEXT NOT NULL,job_name TEXT NOT NULL,matrix_json TEXT NOT NULL,needs_json TEXT NOT NULL,steps_json TEXT NOT NULL,status TEXT NOT NULL,runner_id TEXT,exit_code INTEGER,log_text TEXT NOT NULL,run_always INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);";
const SEL_JOB_ID: &str = "SELECT job_id,run_id,workflow,job_name,matrix_json,needs_json,steps_json,status,runner_id,exit_code,log_text,run_always,created_at,updated_at FROM ci_jobs WHERE job_id=?1";
const SEL_JOB_ORD: &str = "SELECT job_id,run_id,workflow,job_name,matrix_json,needs_json,steps_json,status,runner_id,exit_code,log_text,run_always,created_at,updated_at FROM ci_jobs ORDER BY created_at ASC, rowid ASC";
const SEL_ART_ID: &str = "SELECT id,run_id,job_id,name,sha256,size_bytes,rel_path,created_at FROM ci_artifacts WHERE id=?1";
const SEL_CACHE_K: &str = "SELECT cache_key,restore_prefix,sha256,size_bytes,rel_path,created_at,last_accessed_at FROM ci_caches WHERE cache_key=?1";
const SEL_CACHE_P: &str = "SELECT cache_key,restore_prefix,sha256,size_bytes,rel_path,created_at,last_accessed_at FROM ci_caches WHERE cache_key LIKE ?1 ESCAPE '\\' OR restore_prefix=?2 ORDER BY created_at DESC, rowid DESC LIMIT 1";
const INS_ART: &str = "INSERT INTO ci_artifacts(run_id,job_id,name,sha256,size_bytes,rel_path,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)";
const UPS_CACHE: &str = "INSERT OR REPLACE INTO ci_caches(cache_key,restore_prefix,sha256,size_bytes,rel_path,created_at,last_accessed_at) VALUES(?1,?2,?3,?4,?5,?6,?7)";
const INS_JOB: &str = "INSERT INTO ci_jobs(job_id,run_id,workflow,job_name,matrix_json,needs_json,steps_json,status,runner_id,exit_code,log_text,run_always,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'queued',NULL,NULL,'',?8,?9,?10)";
const INS_RUN: &str = "INSERT INTO ci_runners(runner_id,name,labels_json,token_hash,status,last_heartbeat,registered_at) VALUES(?1,?2,?3,?4,'idle',?5,?6)";
const RECLAIM_SQL: &str = "UPDATE ci_jobs SET status='queued',runner_id=NULL,updated_at=?1 WHERE status='running' AND (runner_id IS NULL OR runner_id NOT IN (SELECT runner_id FROM ci_runners WHERE last_heartbeat>=?2))";

type HttpRes = Result<Option<HttpResponse>, HttpResponse>;
type RowFn<T> = fn(&Row<'_>) -> sqlite_compat::Result<T>;

fn se(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn safe_rel(p: &str) -> bool {
    if p.is_empty() || p.starts_with('/') || p.contains("..") || p.contains('\\') || p.contains(':')
    {
        return false;
    }
    let mut comps = Path::new(p).components().peekable();
    comps.peek().is_some() && comps.all(|c| matches!(c, Component::Normal(_)))
}

// --- 1. Honest Linux Sandbox Capability Probe & Strict Policy ---

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CiSandboxCapabilities {
    pub ci_sandbox_namespace_available: bool,
    pub cgroup_v2_available: bool,
    pub seccomp_available: bool,
    pub oci_runtime: Option<String>,
    pub platform: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiSandboxPolicy {
    pub strict_sandbox: bool,
    pub max_wall_secs: u64,
    pub allow_network: bool,
}

impl Default for CiSandboxPolicy {
    fn default() -> Self {
        Self {
            strict_sandbox: true,
            max_wall_secs: 300,
            allow_network: false,
        }
    }
}

#[cfg(target_os = "linux")]
fn find_exe(bin: &str, extra: &[&str]) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let ok = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let pv = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&pv)
        .map(|d| d.join(bin))
        .chain(extra.iter().map(std::path::PathBuf::from))
        .find(|p| ok(p))
}

#[cfg(target_os = "linux")]
fn find_unshare_bin() -> Option<std::path::PathBuf> {
    find_exe("unshare", &["/usr/bin/unshare", "/bin/unshare"])
}

/// Probe host kernel sandbox capabilities honestly without spawning untrusted binaries.
pub fn probe_ci_sandbox_capabilities() -> CiSandboxCapabilities {
    let platform = std::env::consts::OS;
    #[cfg(not(target_os = "linux"))]
    return CiSandboxCapabilities {
        ci_sandbox_namespace_available: false,
        cgroup_v2_available: false,
        seccomp_available: false,
        oci_runtime: None,
        platform,
        detail: format!("Linux sandbox unavailable on '{platform}'"),
    };
    #[cfg(target_os = "linux")]
    {
        let rd = |p: &str| fs::read_to_string(p).ok()?.trim().parse::<i64>().ok();
        let st = fs::read_to_string("/proc/self/status").unwrap_or_default();
        let root = st
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|r| r.split_whitespace().nth(1))
            == Some("0");
        let mut why = Vec::new();
        if !Path::new("/proc/self/ns/user").exists() {
            why.push("no-userns");
        }
        if rd("/proc/sys/kernel/unprivileged_userns_clone") == Some(0) {
            why.push("userns_clone=0");
        }
        if rd("/proc/sys/user/max_user_namespaces").is_some_and(|v| v <= 0) {
            why.push("max_userns=0");
        }
        if !root && rd("/proc/sys/kernel/apparmor_restrict_unprivileged_userns") == Some(1) {
            why.push("apparmor=1");
        }
        if find_unshare_bin().is_none() {
            why.push("no-unshare");
        }
        let ns = why.is_empty();
        let cg2 = fs::read_to_string("/sys/fs/cgroup/cgroup.controllers")
            .is_ok_and(|s| !s.trim().is_empty());
        let sc = st.lines().any(|l| l.starts_with("Seccomp:"));
        let oci = ["runc", "crun"]
            .into_iter()
            .find(|b| find_exe(b, &[]).is_some())
            .map(String::from);
        let note = if ns { "ready".into() } else { why.join(",") };
        let detail = format!(
            "linux: userns={ns}({note}) cg2={cg2} seccomp={sc} oci={}",
            oci.as_deref().unwrap_or("none")
        );
        CiSandboxCapabilities {
            ci_sandbox_namespace_available: ns,
            cgroup_v2_available: cg2,
            seccomp_available: sc,
            oci_runtime: oci,
            platform,
            detail,
        }
    }
}

/// Fail closed when `strict_sandbox` is enabled without Linux user namespaces or `unshare`.
pub fn check_sandbox_policy(p: &CiSandboxPolicy, c: &CiSandboxCapabilities) -> Result<(), String> {
    if !p.strict_sandbox {
        return Ok(());
    }
    if c.platform != "linux" || !c.ci_sandbox_namespace_available {
        return Err(format!(
            "strict sandbox refused on '{}': {}",
            c.platform, c.detail
        ));
    }
    #[cfg(target_os = "linux")]
    if find_unshare_bin().is_some() {
        Ok(())
    } else {
        Err("strict sandbox refused on 'linux': unshare unavailable".into())
    }
    #[cfg(not(target_os = "linux"))]
    Err(format!(
        "strict sandbox refused on '{}': Linux unshare unavailable",
        std::env::consts::OS
    ))
}

// --- 2. Multi-Job Workflow DAG Parser & Matrix Expander ---

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowStepSpec {
    pub name: String,
    pub run: String,
    pub working_directory: Option<String>,
    pub continue_on_error: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobSpec {
    pub id: String,
    pub name: String,
    pub needs: Vec<String>,
    pub matrix: BTreeMap<String, Vec<String>>,
    pub if_expr: Option<String>,
    pub steps: Vec<WorkflowStepSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowSpec {
    pub name: String,
    pub jobs: BTreeMap<String, JobSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpandedJob {
    pub job_id: String,
    pub logical_job: String,
    pub display_name: String,
    pub needs: Vec<String>,
    pub matrix_values: BTreeMap<String, String>,
    pub run_always: bool,
    pub steps: Vec<WorkflowStepSpec>,
}

fn clean(s: &str, strip_cmt: bool) -> &str {
    let mut t = s.trim();
    if strip_cmt
        && !t.starts_with('"')
        && !t.starts_with('\'')
        && let Some((l, _)) = t.split_once(" #")
    {
        t = l.trim_end();
    }
    let q = (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''));
    if q && t.len() >= 2 {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn push_list(raw: &str, out: &mut Vec<String>) {
    let v = clean(raw, true);
    if let Some(inn) = v.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        for x in inn.split(',') {
            let x = clean(x, false);
            if !x.is_empty() {
                out.push(x.into());
            }
        }
    } else if !v.is_empty() {
        out.push(v.into());
    }
}

/// Parse a multi-job Actions YAML workflow (`jobs:` block) into [`WorkflowSpec`].
pub fn parse_workflow_spec(fallback_name: &str, yaml: &str) -> Result<WorkflowSpec, String> {
    #[derive(PartialEq)]
    enum Sec {
        Top,
        Job,
        Needs,
        Mat,
        Steps,
    }
    let (mut name, mut jobs, mut sec) = (fallback_name.to_string(), BTreeMap::new(), Sec::Top);
    let (mut j_ind, mut sec_i, mut step_i) = (0usize, 0usize, 0usize);
    let (mut cur, mut mat_k, mut run_blk) = (
        String::new(),
        (0usize, String::new()),
        None::<(usize, usize)>,
    );
    for raw in yaml.lines() {
        let ind = raw.len() - raw.trim_start().len();
        if let Some((ki, base)) = run_blk {
            if raw.trim().is_empty() || ind > ki {
                if let Some(s) = jobs
                    .get_mut(&cur)
                    .and_then(|j: &mut JobSpec| j.steps.last_mut())
                {
                    if !s.run.is_empty() {
                        s.run.push('\n');
                    }
                    if !raw.trim().is_empty() {
                        let b = if base == 0 { ind } else { base };
                        run_blk = Some((ki, b));
                        let cut = raw.bytes().take(b).take_while(|&c| c == b' ').count();
                        s.run.push_str(&raw[cut..]);
                    }
                }
                continue;
            }
            run_blk = None;
        }
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if ind == 0 {
            sec = if clean(t, true) == "jobs:" {
                Sec::Job
            } else {
                Sec::Top
            };
            if let Some(r) = t.strip_prefix("name:")
                && !clean(r, true).is_empty()
            {
                name = clean(r, true).into();
            }
            continue;
        }
        if sec == Sec::Top {
            continue;
        }
        if j_ind == 0 {
            j_ind = ind;
        }
        if ind == j_ind {
            let id = clean(t, true)
                .strip_suffix(':')
                .map(|x| clean(x, false))
                .unwrap_or("");
            if id.is_empty() || id.starts_with('-') {
                return Err(format!("invalid job key '{t}'"));
            }
            jobs.insert(
                id.into(),
                JobSpec {
                    id: id.into(),
                    name: id.into(),
                    ..JobSpec::default()
                },
            );
            (cur, sec) = (id.into(), Sec::Job);
            continue;
        }
        let Some(job) = jobs.get_mut(&cur) else {
            continue;
        };
        if sec != Sec::Job && ind <= sec_i {
            sec = Sec::Job;
        }
        match sec {
            Sec::Needs => {
                if let Some(v) = t.strip_prefix("- ") {
                    push_list(v, &mut job.needs);
                }
            }
            Sec::Mat => {
                if ind > mat_k.0
                    && !mat_k.1.is_empty()
                    && let Some(v) = t.strip_prefix("- ")
                {
                    push_list(v, job.matrix.entry(mat_k.1.clone()).or_default());
                } else if let Some((k, v)) = t.split_once(':') {
                    let (key, vs) = (clean(k, false).to_string(), clean(v, true));
                    let vals = job.matrix.entry(key.clone()).or_default();
                    if vs.is_empty() {
                        mat_k = (ind, key);
                    } else {
                        push_list(vs, vals);
                        mat_k.1.clear();
                    }
                }
            }
            Sec::Steps => {
                let item = t.starts_with("- ");
                if item && step_i == 0 {
                    step_i = ind;
                }
                if item && ind == step_i {
                    job.steps.push(WorkflowStepSpec::default());
                }
                let body = t.strip_prefix("- ").map_or(t, str::trim);
                if let Some(st) = job.steps.last_mut()
                    && let Some((k, r)) = body.split_once(':')
                {
                    match k.trim() {
                        "name" => st.name = clean(r, true).into(),
                        "working-directory" => st.working_directory = Some(clean(r, true).into()),
                        "continue-on-error" => {
                            st.continue_on_error = clean(r, true).eq_ignore_ascii_case("true")
                        }
                        "run" if matches!(r.trim(), "|" | "|-" | ">" | ">-") => {
                            run_blk = Some((if item { ind + 2 } else { ind }, 0));
                        }
                        "run" => st.run = clean(r, false).into(),
                        _ => {}
                    }
                }
            }
            Sec::Job => {
                if let Some((k, r)) = t.split_once(':') {
                    let rv = clean(r, true);
                    match k.trim() {
                        "name" if !rv.is_empty() => job.name = rv.into(),
                        "if" => job.if_expr = Some(rv.into()),
                        "needs" if rv.is_empty() => (sec, sec_i) = (Sec::Needs, ind),
                        "needs" => push_list(rv, &mut job.needs),
                        "matrix" => {
                            (sec, sec_i) = (Sec::Mat, ind);
                            mat_k = (0, String::new());
                        }
                        "steps" => {
                            (sec, sec_i, step_i) = (Sec::Steps, ind, 0);
                        }
                        _ => {}
                    }
                }
            }
            Sec::Top => {}
        }
    }
    for j in jobs.values_mut() {
        j.steps.retain(|s| !s.run.trim().is_empty());
        for (i, s) in j.steps.iter_mut().enumerate() {
            s.run = s.run.trim_end().into();
            if s.name.is_empty() {
                s.name = format!("Step {}", i + 1);
            }
        }
    }
    if jobs.is_empty() {
        return Err("workflow YAML contains no jobs under 'jobs:'".into());
    }
    Ok(WorkflowSpec { name, jobs })
}

fn sub_m(s: &str, vals: &BTreeMap<String, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in vals {
        out = out.replace(&format!("${{{{ matrix.{k} }}}}"), v);
        out = out.replace(&format!("${{{{matrix.{k}}}}}"), v);
    }
    out
}

/// Topologically sort and matrix-expand a [`WorkflowSpec`] via Kahn's algorithm.
pub fn plan_workflow_dag(spec: &WorkflowSpec) -> Result<Vec<ExpandedJob>, String> {
    if spec.jobs.is_empty() {
        return Err("workflow contains no jobs".into());
    }
    let mut deg: BTreeMap<String, usize> = spec.jobs.keys().map(|k| (k.clone(), 0)).collect();
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, job) in &spec.jobs {
        let mut seen = BTreeSet::new();
        for dep in &job.needs {
            if !spec.jobs.contains_key(dep) {
                return Err(format!("unknown dependency '{dep}'"));
            }
            if dep == id {
                return Err(format!("dependency cycle on '{id}'"));
            }
            if seen.insert(dep) {
                *deg.entry(id.clone()).or_default() += 1;
                adj.entry(dep.clone()).or_default().push(id.clone());
            }
        }
    }
    let mut ready = BTreeSet::new();
    for (k, &d) in &deg {
        if d == 0 {
            ready.insert(k.clone());
        }
    }
    let mut topo = Vec::with_capacity(spec.jobs.len());
    while let Some(cur) = ready.pop_first() {
        topo.push(cur.clone());
        for next in adj.get(&cur).into_iter().flatten() {
            let d = deg.entry(next.clone()).or_default();
            *d = d.saturating_sub(1);
            if *d == 0 {
                ready.insert(next.clone());
            }
        }
    }
    if topo.len() != spec.jobs.len() {
        let rem: Vec<_> = deg
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(k, _)| k)
            .collect();
        return Err(format!("dependency cycle in jobs: {}", rem.join(", ")));
    }
    let (mut by_id, mut out) = (BTreeMap::<String, Vec<String>>::new(), Vec::new());
    for lid in topo {
        let Some(job) = spec.jobs.get(&lid) else {
            continue;
        };
        let mut combos = vec![BTreeMap::<String, String>::new()];
        for (k, vals) in &job.matrix {
            if vals.is_empty() {
                return Err(format!("empty matrix key '{k}'"));
            }
            let n = combos.len().saturating_mul(vals.len());
            if n > MAX_MATRIX_EXPANSION {
                return Err(format!(
                    "matrix ({n}) > MAX_MATRIX_EXPANSION ({MAX_MATRIX_EXPANSION})"
                ));
            }
            let mut next = Vec::with_capacity(n);
            for b in &combos {
                for v in vals {
                    let mut m = b.clone();
                    m.insert(k.clone(), v.clone());
                    next.push(m);
                }
            }
            combos = next;
        }
        let always = job.if_expr.as_deref().is_some_and(|e| {
            let t = e.trim();
            let s = t
                .strip_prefix("${{")
                .and_then(|x| x.strip_suffix("}}"))
                .unwrap_or(t);
            s.trim().eq_ignore_ascii_case("always()")
        });
        let mut needs = Vec::new();
        for id in job
            .needs
            .iter()
            .flat_map(|d| by_id.get(d).into_iter().flatten())
        {
            if !needs.contains(id) {
                needs.push(id.clone());
            }
        }
        let mut ids = Vec::with_capacity(combos.len());
        for c in combos {
            let kv: Vec<_> = c.iter().map(|(k, v)| format!("{k}={v}")).collect();
            let jid = if c.is_empty() {
                lid.clone()
            } else {
                format!("{lid}[{}]", kv.join(","))
            };
            let sub = sub_m(&job.name, &c);
            let vs: Vec<_> = c.values().cloned().collect();
            let dn = if c.is_empty() || sub != job.name {
                sub
            } else {
                format!("{} ({})", job.name, vs.join(", "))
            };
            let mut steps = Vec::with_capacity(job.steps.len());
            for s in &job.steps {
                let wd = s.working_directory.as_deref().map(|w| sub_m(w, &c));
                steps.push(WorkflowStepSpec {
                    name: sub_m(&s.name, &c),
                    run: sub_m(&s.run, &c),
                    working_directory: wd,
                    continue_on_error: s.continue_on_error,
                });
            }
            ids.push(jid.clone());
            out.push(ExpandedJob {
                job_id: jid,
                logical_job: lid.clone(),
                display_name: dn,
                needs: needs.clone(),
                matrix_values: c,
                run_always: always,
                steps,
            });
            if out.len() > MAX_MATRIX_EXPANSION {
                return Err(format!(
                    "expanded jobs > MAX_MATRIX_EXPANSION ({MAX_MATRIX_EXPANSION})"
                ));
            }
        }
        by_id.insert(lid, ids);
    }
    Ok(out)
}

// --- 3. SQLite-Backed CI State (Artifacts, Caches, Runners, Jobs) ---

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiArtifactRecord {
    pub id: i64,
    pub run_id: i64,
    pub job_id: String,
    pub name: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub rel_path: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiCacheRecord {
    pub cache_key: String,
    pub restore_prefix: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub rel_path: String,
    pub created_at: i64,
    pub last_accessed_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredRunner {
    pub runner_id: String,
    pub name: String,
    pub labels: Vec<String>,
    pub token: String,
    pub registered_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiJobRecord {
    pub job_id: String,
    pub run_id: i64,
    pub workflow: String,
    pub job_name: String,
    pub matrix: BTreeMap<String, String>,
    pub needs: Vec<String>,
    pub steps: Vec<WorkflowStepSpec>,
    pub status: String,
    pub runner_id: Option<String>,
    pub exit_code: Option<i32>,
    pub log_text: String,
    pub run_always: bool,
    pub created_at: i64,
    pub updated_at: i64,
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

fn with_busy_retry<T, F: FnMut() -> Result<T, DbOpErr>>(mut op: F) -> Result<T, String> {
    static JITTER: AtomicU64 = AtomicU64::new(1);
    let (deadline, mut n) = (Instant::now() + Duration::from_secs(15), 0u32);
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(DbOpErr::Sqlite(e))
                if (matches!(
                    e.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                ) || matches!(e, sqlite_compat::Error::SqliteFailure(f, _) if matches!(f.extended_code & 0xff, 5 | 6)))
                    && n < 128
                    && Instant::now() < deadline =>
            {
                let ns = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| u64::from(d.subsec_nanos()));
                let mut x = JITTER
                    .fetch_add(1, Ordering::Relaxed)
                    .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    .wrapping_add(ns ^ (u64::from(n) << 17));
                x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                std::thread::sleep(Duration::from_millis(
                    1 + ((x ^ (x >> 27)) % (2u64 << n.min(4))),
                ));
                n += 1;
            }
            Err(DbOpErr::Sqlite(e)) => return Err(se(e)),
            Err(DbOpErr::Msg(m)) => return Err(m),
        }
    }
}

fn open_db_raw(dir: &Path) -> Result<Connection, DbOpErr> {
    let db = active_forge_dir(dir).join("ci_state.db");
    if let Some(p) = db.parent() {
        fs::create_dir_all(p).map_err(|e| DbOpErr::Msg(se(e)))?;
    }
    let mut c = Connection::open(&db)?;
    c.busy_timeout(Duration::from_millis(10_000))?;
    c.execute_batch(DDL)?;
    Ok(c)
}

fn open_db(dir: &Path) -> Result<Connection, String> {
    with_busy_retry(|| open_db_raw(dir))
}

fn load_job(dir: &Path, jid: &str) -> Result<Option<CiJobRecord>, String> {
    with_busy_retry(|| {
        Ok(open_db_raw(dir)?
            .query_row(SEL_JOB_ID, params![jid], map_job)
            .optional()?)
    })
}

fn q_opt<T>(c: &Connection, sql: &str, p: impl Params, f: RowFn<T>) -> Result<Option<T>, String> {
    c.query_row(sql, p, f).optional().map_err(se)
}

fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn safe_key(raw: &str, label: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty()
        || t.len() > 256
        || t.starts_with('.')
        || !safe_rel(t)
        || t.contains(['/', '\\', ':'])
        || t.bytes().any(|b| !(0x20..=0x7e).contains(&b))
    {
        return Err(format!(
            "invalid {label}: traversal or forbidden characters"
        ));
    }
    Ok(t.into())
}

fn sanitize_header_ascii(raw: &str) -> String {
    raw.bytes()
        .filter(|b| (0x20..=0x7e).contains(b))
        .map(char::from)
        .collect()
}

fn write_blob(dir: &Path, data: &[u8]) -> Result<(String, String), String> {
    let h = sha256_hex(data);
    let p = active_forge_dir(dir).join("ci_blobs").join(&h);
    if !p.exists() {
        atomic_write_file(&p, data).map_err(se)?;
    }
    Ok((h.clone(), format!("ci_blobs/{h}")))
}

fn read_blob(dir: &Path, rel: &str, want: &str) -> Result<Vec<u8>, String> {
    let n = rel
        .strip_prefix("ci_blobs/")
        .ok_or("invalid blob rel_path")?;
    if n.len() != 64 || !n.bytes().all(|b| b.is_ascii_hexdigit()) || n != want {
        return Err("corrupted blob digest".into());
    }
    let b = fs::read(active_forge_dir(dir).join("ci_blobs").join(n)).map_err(se)?;
    if sha256_hex(&b) != want {
        return Err("ci blob sha256 mismatch".into());
    }
    Ok(b)
}

fn map_art(r: &Row<'_>) -> sqlite_compat::Result<CiArtifactRecord> {
    Ok(CiArtifactRecord {
        id: r.get(0)?,
        run_id: r.get(1)?,
        job_id: r.get(2)?,
        name: r.get(3)?,
        sha256: r.get(4)?,
        size_bytes: r.get::<_, i64>(5)?.max(0) as u64,
        rel_path: r.get(6)?,
        created_at: r.get(7)?,
    })
}

fn map_cache(r: &Row<'_>) -> sqlite_compat::Result<CiCacheRecord> {
    Ok(CiCacheRecord {
        cache_key: r.get(0)?,
        restore_prefix: r.get(1)?,
        sha256: r.get(2)?,
        size_bytes: r.get::<_, i64>(3)?.max(0) as u64,
        rel_path: r.get(4)?,
        created_at: r.get(5)?,
        last_accessed_at: r.get(6)?,
    })
}

fn map_job(r: &Row<'_>) -> sqlite_compat::Result<CiJobRecord> {
    Ok(CiJobRecord {
        job_id: r.get(0)?,
        run_id: r.get(1)?,
        workflow: r.get(2)?,
        job_name: r.get(3)?,
        matrix: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
        needs: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        steps: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
        status: r.get(7)?,
        runner_id: r.get(8)?,
        exit_code: r.get(9)?,
        log_text: r.get(10)?,
        run_always: r.get::<_, i64>(11)? != 0,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

pub fn upload_artifact(
    dir: &Path,
    run_id: i64,
    job_id: &str,
    name: &str,
    data: &[u8],
) -> Result<CiArtifactRecord, String> {
    let (nm, jb) = (safe_key(name, "artifact name")?, job_id.trim());
    if jb.is_empty() {
        return Err("job_id is required".into());
    }
    let ((sha, rel), now, sz) = (
        write_blob(dir, data)?,
        now_unix(),
        i64::try_from(data.len()).map_err(se)?,
    );
    with_busy_retry(|| {
        let c = open_db_raw(dir)?;
        c.execute(INS_ART, params![run_id, jb, nm, sha, sz, rel, now])?;
        Ok(c.query_row(SEL_ART_ID, params![c.last_insert_rowid()], map_art)?)
    })
}

pub fn download_artifact(
    dir: &Path,
    id: i64,
) -> Result<Option<(CiArtifactRecord, Vec<u8>)>, String> {
    let Some(r) = q_opt(&open_db(dir)?, SEL_ART_ID, params![id], map_art)? else {
        return Ok(None);
    };
    let b = read_blob(dir, &r.rel_path, &r.sha256)?;
    Ok(Some((r, b)))
}

pub fn save_cache(dir: &Path, key: &str, pfx: &str, data: &[u8]) -> Result<CiCacheRecord, String> {
    let k = safe_key(key, "cache key")?;
    let p = if pfx.trim().is_empty() {
        k.clone()
    } else {
        safe_key(pfx, "restore prefix")?
    };
    let ((sha, rel), now, sz) = (
        write_blob(dir, data)?,
        now_unix(),
        i64::try_from(data.len()).map_err(se)?,
    );
    with_busy_retry(|| {
        let c = open_db_raw(dir)?;
        c.execute(UPS_CACHE, params![k, p, sha, sz, rel, now, now])?;
        Ok(c.query_row(SEL_CACHE_K, params![k], map_cache)?)
    })
}

pub fn restore_cache(
    dir: &Path,
    key: &str,
    prefix: Option<&str>,
) -> Result<Option<(CiCacheRecord, Vec<u8>, bool)>, String> {
    let (k, c, mut exact) = (safe_key(key, "cache key")?, open_db(dir)?, true);
    let mut hit = q_opt(&c, SEL_CACHE_K, params![k], map_cache)?;
    if hit.is_none()
        && let Some(raw) = prefix
        && !raw.trim().is_empty()
    {
        let p = safe_key(raw, "restore prefix")?;
        let esc = p
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        exact = false;
        hit = q_opt(&c, SEL_CACHE_P, params![format!("{esc}%"), p], map_cache)?;
    }
    let Some(mut rec) = hit else { return Ok(None) };
    rec.last_accessed_at = now_unix();
    let _ = c.execute(
        "UPDATE ci_caches SET last_accessed_at=?1 WHERE cache_key=?2",
        params![rec.last_accessed_at, rec.cache_key],
    );
    let b = read_blob(dir, &rec.rel_path, &rec.sha256)?;
    Ok(Some((rec, b, exact)))
}

// --- 4. Distributed Pull Runners, Atomic Claims & Local Execution ---

pub fn enqueue_workflow_jobs(
    dir: &Path,
    wf: &str,
    jobs: &[ExpandedJob],
) -> Result<(i64, Vec<CiJobRecord>), String> {
    if jobs.is_empty() {
        return Err("cannot enqueue empty job list".into());
    }
    with_busy_retry(|| {
        let mut c = open_db_raw(dir)?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let r: i64 = tx.query_row("SELECT COALESCE(MAX(run_id),0)+1 FROM ci_jobs", [], |x| {
            x.get(0)
        })?;
        let (now, mut out) = (now_unix(), Vec::with_capacity(jobs.len()));
        for j in jobs {
            let id = format!("run-{r}-{}", j.job_id);
            let nd: Vec<_> = j.needs.iter().map(|d| format!("run-{r}-{d}")).collect();
            let mj = serde_json::to_string(&j.matrix_values).map_err(|e| DbOpErr::Msg(se(e)))?;
            let nj = serde_json::to_string(&nd).map_err(|e| DbOpErr::Msg(se(e)))?;
            let sj = serde_json::to_string(&j.steps).map_err(|e| DbOpErr::Msg(se(e)))?;
            let al = i64::from(j.run_always);
            tx.execute(
                INS_JOB,
                params![id, r, wf, j.display_name, mj, nj, sj, al, now, now],
            )?;
            out.push(tx.query_row(SEL_JOB_ID, params![id], map_job)?);
        }
        tx.commit()?;
        Ok((r, out))
    })
}

pub fn register_runner(
    dir: &Path,
    name: &str,
    labels: Vec<String>,
) -> Result<RegisteredRunner, String> {
    let nm = name.trim();
    if nm.is_empty() || nm.len() > 128 {
        return Err("runner name must be 1..=128 chars".into());
    }
    let (rid, tok, now) = (
        generate_token("runner_"),
        generate_token(RUNNER_PREF),
        now_unix(),
    );
    let (lj, h) = (
        serde_json::to_string(&labels).map_err(se)?,
        sha256_hex(tok.as_bytes()),
    );
    with_busy_retry(|| {
        open_db_raw(dir)?.execute(INS_RUN, params![rid, nm, lj, h, now, now])?;
        Ok(())
    })?;
    Ok(RegisteredRunner {
        runner_id: rid,
        name: nm.into(),
        labels,
        token: tok,
        registered_at: now,
    })
}

pub fn authenticate_runner_token(dir: &Path, token: &str) -> Result<Option<String>, String> {
    let (want, c) = (sha256_hex(token.trim().as_bytes()), open_db(dir)?);
    let mut s = c
        .prepare("SELECT runner_id,token_hash FROM ci_runners")
        .map_err(se)?;
    let rows = s
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(se)?;
    for row in rows {
        let (rid, hash) = row.map_err(se)?;
        if ct_str_eq(&hash, &want) {
            return Ok(Some(rid));
        }
    }
    Ok(None)
}

pub fn heartbeat_runner(dir: &Path, rid: &str) -> Result<bool, String> {
    let u = "UPDATE ci_runners SET last_heartbeat=?1,status=CASE WHEN status='offline' THEN 'idle' ELSE status END WHERE runner_id=?2";
    let id = rid.trim();
    with_busy_retry(|| Ok(open_db_raw(dir)?.execute(u, params![now_unix(), id])? > 0))
}

/// Atomically claim the next ready job (`BEGIN IMMEDIATE`), reclaiming stale heartbeats.
pub fn claim_next_job(dir: &Path, rid: &str, stale: i64) -> Result<Option<CiJobRecord>, String> {
    claim_job_inner(dir, rid, stale, None)
}

fn claim_job_inner(
    dir: &Path,
    rid: &str,
    stale: i64,
    run: Option<i64>,
) -> Result<Option<CiJobRecord>, String> {
    let (now, cut) = (now_unix(), now_unix() - stale.max(1));
    with_busy_retry(|| {
        let mut c = open_db_raw(dir)?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ok = tx
            .query_row(
                "SELECT 1 FROM ci_runners WHERE runner_id=?1",
                params![rid],
                |_| Ok(true),
            )
            .optional()?;
        if ok.is_none() {
            return Err(DbOpErr::Msg(format!("unknown runner_id '{rid}'")));
        }
        tx.execute(RECLAIM_SQL, params![now, cut])?;
        let off =
            "UPDATE ci_runners SET status='offline' WHERE last_heartbeat<?1 AND runner_id!=?2";
        tx.execute(off, params![cut, rid])?;
        let jobs: Vec<CiJobRecord> = {
            let mut s = tx.prepare(SEL_JOB_ORD)?;
            s.query_map([], map_job)?.collect::<Result<_, _>>()?
        };
        let mut st: BTreeMap<String, String> = jobs
            .iter()
            .map(|j| (j.job_id.clone(), j.status.clone()))
            .collect();
        let mut claimed = None;
        for mut job in jobs {
            if job.status != "queued" || run.is_some_and(|r| job.run_id != r) {
                continue;
            }
            let deps: Vec<&str> = job
                .needs
                .iter()
                .map(|d| st.get(d).map_or("", String::as_str))
                .collect();
            if deps
                .iter()
                .any(|s| !matches!(*s, "succeeded" | "failed" | "skipped" | "cancelled"))
            {
                continue;
            }
            if deps.iter().any(|s| *s != "succeeded") && !job.run_always {
                let sk = "UPDATE ci_jobs SET status='skipped',updated_at=?1 WHERE job_id=?2 AND status='queued'";
                tx.execute(sk, params![now, job.job_id])?;
                st.insert(job.job_id, "skipped".into());
                continue;
            }
            let cl = "UPDATE ci_jobs SET status='running',runner_id=?1,updated_at=?2 WHERE job_id=?3 AND status='queued'";
            if tx.execute(cl, params![rid, now, job.job_id])? == 1 {
                let busy =
                    "UPDATE ci_runners SET status='busy',last_heartbeat=?1 WHERE runner_id=?2";
                tx.execute(busy, params![now, rid])?;
                (job.status, job.runner_id, job.updated_at) =
                    ("running".into(), Some(rid.into()), now);
                claimed = Some(job);
                break;
            }
        }
        tx.commit()?;
        Ok(claimed)
    })
}

pub fn complete_job(
    dir: &Path,
    rid: &str,
    jid: &str,
    ec: i32,
    log_text: &str,
) -> Result<CiJobRecord, String> {
    let log = redact_secrets(log_text, &ForgeStore::load_shared(dir).action_secrets);
    let (st, now) = (if ec == 0 { "succeeded" } else { "failed" }, now_unix());
    with_busy_retry(|| {
        let mut c = open_db_raw(dir)?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let u = "UPDATE ci_jobs SET status=?1,exit_code=?2,log_text=?3,updated_at=?4 WHERE job_id=?5 AND runner_id=?6 AND status='running'";
        if tx.execute(u, params![st, ec, log, now, jid, rid])? == 0 {
            return Err(DbOpErr::Msg(format!(
                "job '{jid}' not actively claimed by '{rid}'"
            )));
        }
        let idle = "UPDATE ci_runners SET status='idle',last_heartbeat=?1 WHERE runner_id=?2";
        tx.execute(idle, params![now, rid])?;
        let rec = tx.query_row(SEL_JOB_ID, params![jid], map_job)?;
        tx.commit()?;
        Ok(rec)
    })
}

fn drain_pipe<R: std::io::Read>(mut r: R) -> (Vec<u8>, bool) {
    let (mut buf, mut trunc, mut sink) = (Vec::new(), false, [0u8; 8192]);
    let _ = r.by_ref().take(MAX_STEP_OUTPUT_BYTES).read_to_end(&mut buf);
    while r.read(&mut sink).is_ok_and(|n| n > 0) {
        trunc = true;
    }
    (buf, trunc)
}

fn build_step_command(cmd: &str, pol: &CiSandboxPolicy) -> Result<Command, (i32, String)> {
    if pol.strict_sandbox {
        #[cfg(target_os = "linux")]
        {
            let Some(bin) = find_unshare_bin() else {
                return Err((
                    126,
                    "[strict sandbox refused: unshare unavailable]\n".into(),
                ));
            };
            let mut p = Command::new(bin);
            let args = [
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--mount-proc",
            ];
            p.args(args);
            if !pol.allow_network {
                p.arg("--net");
            }
            p.args(["--", "/bin/sh", "-c", cmd]);
            return Ok(p);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let os = std::env::consts::OS;
            return Err((126, format!("[strict sandbox refused on '{os}']\n")));
        }
    }
    let (sh, fl) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("/bin/sh", "-c")
    };
    let mut p = Command::new(sh);
    p.args([fl, cmd]);
    Ok(p)
}

fn run_cmd(cmd: &str, cwd: &Path, limit: Duration, pol: &CiSandboxPolicy) -> (i32, String) {
    let mut p = match build_step_command(cmd, pol) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let path = std::env::var_os("PATH")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/bin:/bin".into());
    p.env_clear()
        .env("PATH", path)
        .env("HOME", cwd)
        .env("CI", "true")
        .env("ARKS_WORKSPACE", cwd)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let Ok(mut ch) = p.spawn() else {
        return (127, "[spawn failed]\n".into());
    };
    let (op, ep) = (ch.stdout.take(), ch.stderr.take());
    let (code, timed_out, (ob, otr), (eb, etr)) = std::thread::scope(|s| {
        let ho = s.spawn(|| op.map(drain_pipe).unwrap_or_default());
        let he = s.spawn(|| ep.map(drain_pipe).unwrap_or_default());
        let t0 = Instant::now();
        let (ec, to) = loop {
            match ch.try_wait() {
                Ok(Some(st)) => break (st.code().unwrap_or(1), false),
                Ok(None) if t0.elapsed() >= limit => {
                    let _ = ch.kill();
                    let _ = ch.wait();
                    break (124, true);
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(15)),
                Err(_) => {
                    let _ = ch.kill();
                    break (1, false);
                }
            }
        };
        let (o, e) = (ho.join().unwrap_or_default(), he.join().unwrap_or_default());
        (ec, to, o, e)
    });
    let mut msg = String::from_utf8_lossy(&ob).into_owned();
    msg.push_str(&String::from_utf8_lossy(&eb));
    let (mut trunc, cap) = (otr || etr, MAX_STEP_OUTPUT_BYTES as usize);
    if msg.len() > cap {
        let mut end = cap;
        while end > 0 && !msg.is_char_boundary(end) {
            end -= 1;
        }
        msg.truncate(end);
        trunc = true;
    }
    if trunc {
        msg.push_str("\n[output truncated at 2 MiB]\n");
    }
    if timed_out {
        let secs = limit.as_secs();
        msg.push_str(&format!("[step exceeded max_wall_secs={secs}s]\n"));
    }
    (code, msg)
}

pub fn execute_run_locally(
    repo: &Repository,
    run_id: i64,
    pol: &CiSandboxPolicy,
    caps: &CiSandboxCapabilities,
) -> Result<Vec<CiJobRecord>, String> {
    check_sandbox_policy(pol, caps)?;
    let dir = repo.common_dir();
    let head = resolve_rev_oid(repo, &head_branch_label(repo));
    let tree = head
        .and_then(|o| commit_tree_map(repo, &o).ok())
        .unwrap_or_default();
    let secs = ForgeStore::load_shared(dir).action_secrets.clone();
    let r = register_runner(dir, "local-in-process", vec!["local".into()])?;
    let limit = Duration::from_secs(pol.max_wall_secs.max(1));
    let mut done = Vec::new();
    while let Some(job) =
        claim_job_inner(dir, &r.runner_id, DEFAULT_RUNNER_STALE_SECS, Some(run_id))?
    {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let tag = format!(
            "arks-ci-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let wd = std::env::temp_dir().join(tag);
        let _ = fs::remove_dir_all(&wd);
        fs::create_dir_all(&wd).map_err(se)?;
        for (rel, oid) in &tree {
            if safe_rel(rel)
                && let Some(b) = load_blob(repo, oid)
            {
                let p = wd.join(rel);
                if let Some(par) = p.parent() {
                    let _ = fs::create_dir_all(par);
                }
                let _ = fs::write(&p, b);
            }
        }
        let (mut log, mut code) = (format!("Job: {}\n", job.job_name), 0);
        for s in &job.steps {
            let sub = s
                .working_directory
                .as_deref()
                .filter(|x| safe_rel(x))
                .map(|x| wd.join(x));
            let cwd = sub.filter(|p| p.is_dir()).unwrap_or_else(|| wd.clone());
            let (ec, txt) = run_cmd(&substitute_secrets(&s.run, &secs), &cwd, limit, pol);
            log.push_str(&redact_secrets(&txt, &secs));
            if ec != 0 && !s.continue_on_error {
                code = ec;
                break;
            }
        }
        let _ = fs::remove_dir_all(&wd);
        done.push(complete_job(dir, &r.runner_id, &job.job_id, code, &log)?);
    }
    Ok(done)
}

// --- 5. Per-Job ES256 OIDC JWT Minting & JWKS Verification ---

fn default_ttl() -> i64 {
    300
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOidcClaims {
    #[serde(default)]
    pub run_id: i64,
    pub job_id: String,
    #[serde(default)]
    pub workflow: String,
    #[serde(default)]
    pub repository: String,
    #[serde(default)]
    pub ref_name: String,
    #[serde(default)]
    pub sha: String,
    #[serde(default)]
    pub actor: String,
    pub audience: String,
    #[serde(default = "default_ttl")]
    pub ttl_secs: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOidcToken {
    pub token: String,
    pub kid: String,
    pub issuer: String,
    pub subject: String,
    pub audience: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// Mint an ES256 JWT signed with the repository's persisted OIDC keyring (`oauth_oidc`).
pub fn mint_job_oidc_token(
    repo: &Repository,
    c: &JobOidcClaims,
    issuer: &str,
) -> Result<JobOidcToken, String> {
    let (iss, aud, jid) = (
        issuer.trim().trim_end_matches('/'),
        c.audience.trim(),
        c.job_id.trim(),
    );
    if iss.is_empty() || aud.is_empty() || jid.is_empty() {
        return Err("issuer, audience, job_id required".into());
    }
    let kr = load_or_init_keyring(repo.common_dir())?;
    let act = kr
        .keys
        .iter()
        .find(|k| k.active)
        .ok_or("no active ES256 key")?;
    let pkcs8 = B64.decode(&act.pkcs8_b64).map_err(se)?;
    let rng = SystemRandom::new();
    let alg = &ECDSA_P256_SHA256_FIXED_SIGNING;
    let pair = EcdsaKeyPair::from_pkcs8(alg, &pkcs8, &rng).map_err(se)?;
    let (now, exp) = (now_unix(), now_unix() + c.ttl_secs.clamp(60, 3600));
    let sub = format!(
        "repo:{}:ref:{}:job:{jid}",
        c.repository.trim(),
        c.ref_name.trim()
    );
    let hdr = json!({"alg": "ES256", "typ": "JWT", "kid": act.kid});
    let pay = json!({
        "iss": iss, "sub": sub, "aud": aud, "iat": now, "nbf": now, "exp": exp,
        "jti": generate_token("jti_"), "run_id": c.run_id, "job_id": jid,
        "workflow": c.workflow.trim(), "repository": c.repository.trim(),
        "ref": c.ref_name.trim(), "sha": c.sha.trim(), "actor": c.actor.trim(),
    });
    let h64 = b64url_encode(hdr.to_string().as_bytes());
    let p64 = b64url_encode(pay.to_string().as_bytes());
    let inp = format!("{h64}.{p64}");
    let sig = pair.sign(&rng, inp.as_bytes()).map_err(se)?;
    let token = format!("{inp}.{}", b64url_encode(sig.as_ref()));
    Ok(JobOidcToken {
        token,
        kid: act.kid.clone(),
        issuer: iss.into(),
        subject: sub,
        audience: aud.into(),
        issued_at: now,
        expires_at: exp,
    })
}

pub fn job_oidc_jwks_json(repo: &Repository) -> Value {
    build_jwks_json(repo.common_dir())
}

pub fn job_oidc_discovery_json(issuer: &str) -> Value {
    let iss = issuer.trim().trim_end_matches('/');
    json!({
        "issuer": iss,
        "jwks_uri": format!("{iss}/api/v1/actions/oidc/jwks"),
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256"],
        "claims_supported": ["iss","sub","aud","iat","nbf","exp","jti","run_id","job_id","workflow","repository","ref","sha","actor"],
    })
}

pub fn verify_job_oidc_token_with_jwks(
    token: &str,
    jwks: &Value,
    iss: &str,
    aud: &str,
) -> Result<Value, String> {
    verify_es256_jwt_with_jwks(token, jwks, iss, aud, None)
}

// --- 6. HTTP API Dispatch Entrypoint (`/api/v1/actions/*`) ---

fn err_r(st: u16, msg: impl Into<String>) -> HttpResponse {
    json_response(st, &json!({"ok": false, "error": msg.into()}))
}
fn bad(msg: impl Into<String>) -> HttpResponse {
    err_r(400, msg)
}
fn ok_kv<T: Serialize>(st: u16, k: &str, v: T) -> HttpRes {
    Ok(Some(json_response(st, &json!({"ok": true, k: v}))))
}
fn js<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn jbody(req: &HttpRequest) -> Result<Value, HttpResponse> {
    serde_json::from_slice(&req.body).map_err(|e| bad(se(e)))
}

fn auth_r(
    dir: &Path,
    st: &ForgeStore,
    req: &HttpRequest,
    wr: bool,
    arch: bool,
) -> Result<Option<String>, HttpResponse> {
    let tok = req
        .authorization
        .as_deref()
        .and_then(|a| a.strip_prefix("Bearer "))
        .map(str::trim);
    let rid = if let Some(t) = tok
        && t.starts_with(RUNNER_PREF)
    {
        authenticate_runner_token(dir, t)
            .map_err(|e| err_r(500, e))?
            .ok_or_else(|| err_r(401, "invalid runner bearer token"))?
            .into()
    } else {
        if wr {
            enforce_write_rbac(st, req)?;
        } else {
            enforce_read_visibility(st, req)?;
        }
        None
    };
    if arch && st.archived {
        return Err(err_r(403, "Repository is archived"));
    }
    Ok(rid)
}

fn load_repo_yaml(repo: &Repository, rel: &str) -> Result<String, String> {
    let t = rel.trim();
    if !safe_rel(t) || !(t.ends_with(".yml") || t.ends_with(".yaml")) {
        return Err("workflow path must be a safe relative .yml/.yaml path".into());
    }
    let head = resolve_rev_oid(repo, &head_branch_label(repo)).ok_or("HEAD not found")?;
    let oid = commit_tree_map(repo, &head)
        .map_err(se)?
        .remove(t)
        .ok_or_else(|| format!("workflow '{t}' not found"))?;
    String::from_utf8(load_blob(repo, &oid).ok_or("unreadable workflow blob")?).map_err(se)
}

fn valid_public_origin(raw: &str) -> Option<String> {
    let t = raw.trim().trim_end_matches('/');
    let r = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))?;
    let bad = r.is_empty()
        || t.bytes().any(|b| !(0x21..=0x7e).contains(&b))
        || r.contains(['@', '?', '#', '\\'])
        || r.split('/').next().is_none_or(str::is_empty);
    (!bad).then(|| t.into())
}

fn is_loopback_authority(raw: &str) -> bool {
    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || b"/\\@?#".contains(&b))
    {
        return false;
    }
    let ok_p =
        |p: &str| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0);
    if let Some(a) = raw.strip_prefix("[::1]") {
        return a.is_empty() || a.strip_prefix(':').is_some_and(ok_p);
    }
    let (h, p) = raw
        .split_once(':')
        .map_or((raw, None), |(a, b)| (a, Some(b)));
    (h == "127.0.0.1" || h.eq_ignore_ascii_case("localhost")) && p.is_none_or(ok_p)
}

fn resolve_oidc_issuer_with(explicit: &str, env_url: Option<&str>, req: &HttpRequest) -> String {
    let exp = explicit.trim().trim_end_matches('/');
    if !exp.is_empty() {
        return exp.into();
    }
    if let Some(u) = env_url.and_then(valid_public_origin) {
        return u;
    }
    if let Some(h) = req.host.as_deref()
        && is_loopback_authority(h)
    {
        return format!("{}://{h}", if req.is_https() { "https" } else { "http" });
    }
    CANONICAL_LOOPBACK_ISSUER.into()
}

fn derive_repo_name(repo: &Repository) -> String {
    let c = repo.common_dir();
    let p = if c.file_name().and_then(|s| s.to_str()) == Some(".git") {
        c.parent().unwrap_or(c)
    } else {
        c
    };
    p.file_name()
        .and_then(|s| s.to_str())
        .map(|n| n.trim_end_matches(".git"))
        .filter(|s| !s.is_empty())
        .unwrap_or("repository")
        .into()
}

fn derive_head_ref(repo: &Repository) -> String {
    if let Ok(RefTarget::Symbolic(s)) = repo.head_target()
        && !s.trim().is_empty()
    {
        return s;
    }
    let l = head_branch_label(repo);
    if l == "HEAD" || l.starts_with("refs/") {
        l
    } else {
        format!("refs/heads/{l}")
    }
}

fn check_job_owner(
    dir: &Path,
    jid: &str,
    auth_rid: Option<&str>,
    must_run: bool,
) -> Result<CiJobRecord, HttpResponse> {
    if jid.is_empty() {
        return Err(bad("job_id is required"));
    }
    let Some(job) = load_job(dir, jid).map_err(|e| err_r(500, e))? else {
        return Err(err_r(403, format!("unknown job_id '{jid}'")));
    };
    if must_run && job.status != "running" {
        return Err(err_r(403, format!("job '{jid}' is not running")));
    }
    if let Some(own) = auth_rid
        && job.runner_id.as_deref() != Some(own)
    {
        return Err(err_r(403, format!("job '{jid}' not owned by runner")));
    }
    Ok(job)
}

fn dispatch_ci(
    repo: &Repository,
    req: &HttpRequest,
    sub: &str,
    local_ok: bool,
    strict: bool,
    iss: &str,
) -> HttpRes {
    let dir = repo.common_dir();
    let st = ForgeStore::load_shared(dir);
    if st.corrupt {
        return Ok(Some(corrupt_store_json_response()));
    }
    let b64 = |v: &Value| B64.decode(js(v, "data_b64").trim()).map_err(|e| bad(se(e)));
    let rid = |b: &Value, arch: bool| {
        Ok(auth_r(dir, &st, req, true, arch)?.unwrap_or_else(|| js(b, "runner_id").into()))
    };
    let wr_unarch = || {
        enforce_write_rbac(&st, req)?;
        if st.archived {
            return Err(err_r(403, "Repository is archived"));
        }
        Ok(())
    };
    match (req.method.as_str(), sub) {
        ("GET", "capabilities") => {
            enforce_read_visibility(&st, req)?;
            let v = serde_json::to_value(probe_ci_sandbox_capabilities()).unwrap_or_default();
            Ok(Some(json_response(200, &v)))
        }
        ("POST", "dag/plan") => {
            enforce_write_rbac(&st, req)?;
            let p = serde_json::from_slice::<Value>(&req.body).ok();
            let wf = p
                .as_ref()
                .map(|v| js(v, "name"))
                .filter(|x| !x.is_empty())
                .unwrap_or("workflow");
            let yaml = match p.as_ref().and_then(|v| v["yaml"].as_str()) {
                Some(s) => s,
                None => std::str::from_utf8(&req.body).map_err(|_| bad("bad UTF-8"))?,
            };
            let sp = parse_workflow_spec(wf, yaml).map_err(bad)?;
            let jobs = plan_workflow_dag(&sp).map_err(bad)?;
            let out = json!({"ok":true,"workflow":sp.name,"jobs":jobs});
            Ok(Some(json_response(200, &out)))
        }
        ("POST", "runs/dispatch") => {
            wr_unarch()?;
            let b = jbody(req)?;
            let wf = match js(&b, "workflow") {
                "" => "ci.yml",
                s => s,
            };
            let yaml = match js(&b, "yaml").trim() {
                "" => load_repo_yaml(repo, wf).map_err(bad)?,
                s => s.into(),
            };
            let local = b["execute_local"].as_bool().unwrap_or(false);
            let wall = u64::try_from(b["max_wall_secs"].as_i64().unwrap_or(300))
                .unwrap_or(300)
                .max(1);
            let pol = CiSandboxPolicy {
                strict_sandbox: strict,
                max_wall_secs: wall,
                allow_network: b["allow_network"].as_bool().unwrap_or(false),
            };
            let caps = probe_ci_sandbox_capabilities();
            if local {
                if !local_ok {
                    return Err(err_r(403, "local Actions disabled (fail-closed)"));
                }
                if let Err(e) = check_sandbox_policy(&pol, &caps) {
                    let body = json!({"ok":false,"error":e,"capabilities":caps});
                    return Err(json_response(403, &body));
                }
            }
            let sp = parse_workflow_spec(wf, &yaml).map_err(bad)?;
            let plan = plan_workflow_dag(&sp).map_err(bad)?;
            let (run_id, mut jobs) =
                enqueue_workflow_jobs(dir, wf, &plan).map_err(|e| err_r(500, e))?;
            if local {
                jobs = execute_run_locally(repo, run_id, &pol, &caps).map_err(|e| err_r(403, e))?;
            }
            let out = json!({"ok":true,"run_id":run_id,"jobs":jobs});
            Ok(Some(json_response(201, &out)))
        }
        ("POST", "runners/register") => {
            wr_unarch()?;
            let b = jbody(req)?;
            let lbs = b["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let reg = register_runner(dir, js(&b, "name"), lbs).map_err(bad)?;
            ok_kv(201, "runner", reg)
        }
        ("POST", "runners/claim") => {
            let b: Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let s = b["stale_after_secs"]
                .as_i64()
                .unwrap_or(DEFAULT_RUNNER_STALE_SECS)
                .max(DEFAULT_RUNNER_STALE_SECS);
            let job = claim_next_job(dir, &rid(&b, true)?, s).map_err(bad)?;
            ok_kv(200, "job", job)
        }
        ("POST", "runners/heartbeat") => {
            let b: Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let id = rid(&b, false)?;
            if heartbeat_runner(dir, &id).map_err(|e| err_r(500, e))? {
                ok_kv(200, "runner_id", id)
            } else {
                Err(err_r(404, "runner not found"))
            }
        }
        ("POST", "runners/complete") => {
            let b = jbody(req)?;
            let ec = i32::try_from(b["exit_code"].as_i64().unwrap_or(1)).unwrap_or(1);
            let id = rid(&b, false)?;
            let j = complete_job(dir, &id, js(&b, "job_id"), ec, js(&b, "log")).map_err(bad)?;
            ok_kv(200, "job", j)
        }
        ("POST", "artifacts") => {
            let auth_rid = auth_r(dir, &st, req, true, true)?;
            let b = jbody(req)?;
            let (r, jid) = (b["run_id"].as_i64().unwrap_or(0), js(&b, "job_id").trim());
            let job = check_job_owner(dir, jid, auth_rid.as_deref(), false)?;
            if job.run_id != r {
                return Err(err_r(403, "run_id does not match job_id"));
            }
            let a = upload_artifact(dir, r, jid, js(&b, "name"), &b64(&b)?).map_err(bad)?;
            ok_kv(201, "artifact", a)
        }
        ("GET", s) if s.starts_with("artifacts/") => {
            auth_r(dir, &st, req, false, false)?;
            let id = s
                .strip_prefix("artifacts/")
                .unwrap_or("")
                .parse::<i64>()
                .map_err(|_| bad("bad id"))?;
            let (rec, body) = download_artifact(dir, id)
                .map_err(|e| err_r(500, e))?
                .ok_or_else(|| err_r(404, "not found"))?;
            let nm = sanitize_header_ascii(&rec.name);
            let hdrs = vec![
                ("X-Content-Type-Options".into(), "nosniff".into()),
                ("X-Arks-Artifact-Name".into(), nm),
                ("X-Arks-Sha256".into(), rec.sha256),
            ];
            Ok(Some(HttpResponse {
                status: 200,
                content_type: "application/octet-stream".into(),
                body,
                www_authenticate: None,
                extra_headers: hdrs,
            }))
        }
        ("POST", "cache") => {
            auth_r(dir, &st, req, true, true)?;
            let b = jbody(req)?;
            let c =
                save_cache(dir, js(&b, "key"), js(&b, "restore_prefix"), &b64(&b)?).map_err(bad)?;
            ok_kv(201, "cache", c)
        }
        ("GET", "cache") => {
            auth_r(dir, &st, req, false, false)?;
            let q = parse_form_urlencoded(req.query.as_bytes());
            let k = q.get("key").map_or("", String::as_str);
            let hit = restore_cache(dir, k, q.get("prefix").map(String::as_str)).map_err(bad)?;
            let Some((c, bytes, exact)) = hit else {
                return Ok(Some(json_response(404, &json!({"ok":false,"hit":false}))));
            };
            let out = json!({"ok":true,"hit":true,"exact_match":exact,"cache":c,"data_b64":B64.encode(&bytes)});
            Ok(Some(json_response(200, &out)))
        }
        ("POST", "oidc/token") => {
            let auth_rid = auth_r(dir, &st, req, true, true)?;
            let mut cl: JobOidcClaims =
                serde_json::from_slice(&req.body).map_err(|e| bad(se(e)))?;
            let job = check_job_owner(dir, cl.job_id.trim(), auth_rid.as_deref(), true)?;
            (cl.run_id, cl.job_id, cl.workflow) = (job.run_id, job.job_id, job.workflow);
            if let Some(oid) = resolve_rev_oid(repo, &head_branch_label(repo)) {
                cl.sha = oid.to_hex();
            }
            if cl.repository.trim().is_empty() {
                cl.repository = derive_repo_name(repo);
            }
            if cl.ref_name.trim().is_empty() {
                cl.ref_name = derive_head_ref(repo);
            }
            if cl.actor.trim().is_empty() {
                let dflt = || "arks-runner".into();
                cl.actor = auth_rid.or(job.runner_id).unwrap_or_else(dflt);
            }
            let tok = mint_job_oidc_token(repo, &cl, iss).map_err(bad)?;
            ok_kv(200, "oidc", tok)
        }
        _ => Ok(None),
    }
}

/// Dispatch `/api/v1/actions/*` endpoints for capabilities, DAG planning, pull runners,
/// artifacts, caches, and per-job OIDC tokens.
pub fn handle_ci_api(
    repo: &Repository,
    req: &HttpRequest,
    allow_local_actions: bool,
    strict_sandbox: bool,
    issuer: &str,
) -> Option<HttpResponse> {
    let sub = req.path.strip_prefix("/api/v1/actions/").or_else(|| {
        let mut p = req.path.strip_prefix("/api/v1/repos/")?.splitn(4, '/');
        let (_, _, tag, s) = (p.next()?, p.next()?, p.next()?, p.next()?);
        (tag == "actions").then_some(s)
    })?;
    let env_url = std::env::var("ARKS_SERVE_PUBLIC_URL").ok();
    let iss = resolve_oidc_issuer_with(issuer, env_url.as_deref(), req);
    if req.method == "GET" && sub == "oidc/jwks" {
        return Some(json_response(200, &job_oidc_jwks_json(repo)));
    }
    if req.method == "GET" && sub == "oidc/.well-known/openid-configuration" {
        return Some(json_response(200, &job_oidc_discovery_json(&iss)));
    }
    match dispatch_ci(repo, req, sub, allow_local_actions, strict_sandbox, &iss) {
        Ok(o) => o,
        Err(e) => Some(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::store::UserAccount;
    use tempfile::TempDir;

    fn bare(root: &Path) -> Result<Repository, String> {
        fs::create_dir_all(root.join("objects")).map_err(se)?;
        fs::create_dir_all(root.join("refs/heads")).map_err(se)?;
        fs::write(root.join("HEAD"), b"ref: refs/heads/main\n").map_err(se)?;
        fs::write(root.join("config"), b"[core]\n\tbare = true\n").map_err(se)?;
        Repository::open(root).map_err(se)
    }

    fn loose_pol() -> CiSandboxPolicy {
        CiSandboxPolicy {
            strict_sandbox: false,
            ..CiSandboxPolicy::default()
        }
    }

    #[test]
    fn sandbox_and_workflow_dag_tests() -> Result<(), String> {
        let caps = probe_ci_sandbox_capabilities();
        assert!(caps.platform == std::env::consts::OS && !caps.detail.is_empty());
        let no_ns = CiSandboxCapabilities {
            ci_sandbox_namespace_available: false,
            cgroup_v2_available: false,
            seccomp_available: false,
            oci_runtime: None,
            platform: "linux",
            detail: "off".into(),
        };
        let mut non_lin = no_ns.clone();
        (non_lin.ci_sandbox_namespace_available, non_lin.platform) = (true, "macos");
        assert!(check_sandbox_policy(&CiSandboxPolicy::default(), &no_ns).is_err());
        assert!(check_sandbox_policy(&CiSandboxPolicy::default(), &non_lin).is_err());
        check_sandbox_policy(&loose_pol(), &no_ns)?;
        let y = "name: CI\njobs:\n  deploy:\n    needs:\n      - test\n    if: always()\n    steps:\n      - run: echo d\n  test:\n    needs: [build, lint]\n    name: Test ${{ matrix.os }} ${{ matrix.rust }}\n    strategy:\n      matrix:\n        os:\n          - linux\n          - macos\n        rust: [1.88, stable]\n    steps:\n      - name: Run ${{ matrix.os }}\n        working-directory: crates/demo\n        continue-on-error: true\n        run: |\n          echo ${{ matrix.os }}:${{ matrix.rust }}\n      - name: After\n        run: echo done\n  lint:\n    needs: build\n    steps:\n      - run: echo l\n  build:\n    steps:\n      - run: echo b\n";
        let p = plan_workflow_dag(&parse_workflow_spec("ci.yml", y)?)?;
        let ts: Vec<_> = p.iter().filter(|j| j.logical_job == "test").collect();
        let dep = p.last().ok_or("dep")?;
        assert!(p.len() == 7 && p[0].job_id == "build" && p[1].job_id == "lint" && ts.len() == 4);
        assert!(ts[0].display_name == "Test linux 1.88" && ts[0].steps.len() == 2);
        assert!(ts[0].steps[0].continue_on_error && ts[0].steps[0].run.contains("linux:1.88"));
        assert!(dep.run_always && dep.needs.len() == 4);
        let bads = [
            "jobs:\n  a:\n    needs: b\n    steps:\n      - run: echo a\n  b:\n    needs: a\n    steps:\n      - run: echo b\n",
            "jobs:\n  a:\n    needs: ghost\n    steps:\n      - run: echo a\n",
            "jobs:\n  x:\n    strategy:\n      matrix:\n        a: [1,2,3,4,5,6,7,8,9]\n        b: [1,2,3,4,5,6,7,8]\n    steps:\n      - run: echo ${{ matrix.a }}\n",
        ];
        for b in bads {
            assert!(plan_workflow_dag(&parse_workflow_spec("b", b)?).is_err());
        }
        Ok(())
    }

    #[test]
    fn sqlite_artifacts_caches_and_pull_runners() -> Result<(), String> {
        let tmp = TempDir::new().map_err(se)?;
        let d = bare(tmp.path())?.common_dir().to_path_buf();
        for bad in "../x|a/b|a\\b|.dot||C:/w|C:r|caf\u{00e9}|a\nb".split('|') {
            assert!(upload_artifact(&d, 1, "j1", bad, b"x").is_err());
            assert!(save_cache(&d, bad, "p", b"x").is_err());
        }
        assert!(!safe_rel("C:/foo") && !safe_rel("C:foo") && !safe_rel("./a") && !safe_rel("."));
        assert!(safe_rel("crates/demo") && safe_rel(".arks/workflows/ci.yml"));
        assert_eq!(sanitize_header_ascii("ok\r\nX: 1\u{00e9}"), "okX: 1");
        let a = upload_artifact(&d, 3, "run-3-b", "out.bin", b"payload")?;
        assert_eq!(download_artifact(&d, a.id)?.ok_or("art")?.1, b"payload");
        let (k1, k2, k3, p) = ("deps-1", "deps-2", "deps-3", "deps-");
        let pfx = |k| restore_cache(&d, k, Some(p));
        let pk = || Ok::<_, String>(pfx(k3)?.ok_or("k")?.0.cache_key);
        save_cache(&d, k1, p, b"v1")?;
        save_cache(&d, k2, p, b"v2")?;
        let ((r1, b1, e1), (r2, b2, e2)) = (pfx(k1)?.ok_or("e1")?, pfx(k3)?.ok_or("e2")?);
        assert!(e1 && r1.cache_key == k1 && b1 == b"v1");
        assert!(!e2 && r2.cache_key == k2 && b2 == b"v2");
        let db = open_db(&d)?;
        let set_ts = |sql| db.execute(sql, []).map_err(se);
        let q = "UPDATE ci_caches SET created_at=1000,last_accessed_at=CASE cache_key WHEN 'deps-1' THEN 2000 ELSE 1000 END";
        set_ts(q)?;
        assert_eq!(pk()?, k2);
        save_cache(&d, k1, p, b"v3")?;
        set_ts("UPDATE ci_caches SET created_at=1000")?;
        assert_eq!(pk()?, k1);
        ForgeStore::update(&d, |s| {
            s.action_secrets.insert("TOK".into(), "sec42".into());
        })
        .map_err(se)?;
        let y = "jobs:\n  b:\n    steps:\n      - run: echo b\n  t:\n    needs: b\n    steps:\n      - run: echo t\n  s:\n    needs: t\n    steps:\n      - run: echo s\n  c:\n    needs: t\n    if: always()\n    steps:\n      - run: echo c\n";
        let plan = plan_workflow_dag(&parse_workflow_spec("ci.yml", y)?)?;
        enqueue_workflow_jobs(&d, "ci.yml", &plan)?;
        let w1 = register_runner(&d, "w1", vec!["linux".into()])?;
        let w2 = register_runner(&d, "w2", vec!["linux".into()])?;
        let j1 = claim_next_job(&d, &w1.runner_id, 60)?.ok_or("j1")?;
        assert!(j1.job_name == "b" && claim_next_job(&d, &w2.runner_id, 60)?.is_none());
        let q = "UPDATE ci_runners SET last_heartbeat=1 WHERE runner_id=?1";
        open_db(&d)?.execute(q, params![w1.runner_id]).map_err(se)?;
        let rec = claim_next_job(&d, &w2.runner_id, 30)?.ok_or("reclaim")?;
        assert!(rec.job_id == j1.job_id && heartbeat_runner(&d, &w2.runner_id)?);
        let fin = complete_job(&d, &w2.runner_id, &rec.job_id, 0, "leak sec42")?;
        assert!(!fin.log_text.contains("sec42"));
        let jt = claim_next_job(&d, &w2.runner_id, 60)?.ok_or("jt")?;
        complete_job(&d, &w2.runner_id, &jt.job_id, 1, "fail")?;
        let jc = claim_next_job(&d, &w2.runner_id, 60)?.ok_or("jc")?;
        assert_eq!(jc.job_name, "c");
        complete_job(&d, &w2.runner_id, &jc.job_id, 0, "ok")?;
        assert!(claim_next_job(&d, &w2.runner_id, 60)?.is_none());
        Ok(())
    }

    #[test]
    fn oidc_jwt_jwks_and_http_api_rbac() -> Result<(), String> {
        let tmp = TempDir::new().map_err(se)?;
        let repo = bare(tmp.path())?;
        let iss = "https://arks-ci.internal";
        let go = |m: &str, s: &str, tok: Option<&str>, b: &[u8]| {
            let mut r = HttpRequest::new(m, format!("/api/v1/actions/{s}"), "", b.to_vec());
            r.authorization = tok.map(|t| format!("Bearer {t}"));
            handle_ci_api(&repo, &r, false, true, iss).ok_or_else(|| "none".to_string())
        };
        let pst = |s: &str, tok: Option<&str>, b: &[u8]| go("POST", s, tok, b).map(|r| r.status);
        let jv = |r: &HttpResponse| serde_json::from_slice::<Value>(&r.body).map_err(se);
        let cj = json!({"run_id":9,"job_id":"run-9-b","workflow":"ci.yml","repository":"org/repo","ref_name":"refs/heads/main","sha":"0123456789abcdef0123456789abcdef01234567","actor":"ci-bot","audience":"pkg-reg","ttl_secs":300});
        let cl: JobOidcClaims = serde_json::from_value(cj).map_err(se)?;
        let tok = mint_job_oidc_token(&repo, &cl, iss)?;
        let jwks = job_oidc_jwks_json(&repo);
        let v0 = verify_job_oidc_token_with_jwks(&tok.token, &jwks, iss, "pkg-reg")?;
        assert_eq!(v0["run_id"], 9);
        assert!(verify_job_oidc_token_with_jwks(&tok.token, &jwks, iss, "wrong").is_err());
        let disc = "oidc/.well-known/openid-configuration";
        assert_eq!(go("GET", "capabilities", None, b"")?.status, 200);
        assert_eq!(go("GET", disc, None, b"")?.status, 200);
        let reg = |n: &[u8]| -> Result<String, String> {
            let r = go("POST", "runners/register", None, n)?;
            Ok(jv(&r)?["runner"]["token"].as_str().ok_or("t")?.into())
        };
        let (t1, t2) = (reg(br#"{"name":"w1"}"#)?, reg(br#"{"name":"w2"}"#)?);
        let db = br#"{"workflow":"ci.yml","yaml":"jobs:\n  a:\n    steps:\n      - run: echo ok\n","execute_local":true}"#;
        let qd =
            br#"{"workflow":"ci.yml","yaml":"jobs:\n  a:\n    steps:\n      - run: echo ok\n"}"#;
        assert_eq!(pst("runs/dispatch", None, db)?, 403);
        let d_res = go("POST", "runs/dispatch", None, qd)?;
        let rid = jv(&d_res)?["run_id"].as_i64().ok_or("rid")?;
        let clm = go("POST", "runners/claim", Some(&t1), b"{}")?;
        let jid = jv(&clm)?["job"]["job_id"].as_str().ok_or("j")?.to_string();
        let sb = br#"{"stale_after_secs":1}"#;
        let hj = go("POST", "runners/claim", Some(&t2), sb)?;
        assert!(hj.status == 200 && jv(&hj)?["job"].is_null());
        let uj =
            json!({"username":"admin","password_hash":"x","role":"admin","created_at":now_unix()});
        let u: UserAccount = serde_json::from_value(uj).map_err(se)?;
        ForgeStore::update(repo.common_dir(), |s| s.users.push(u)).map_err(se)?;
        let pb = b"jobs:\n  a:\n    steps:\n      - run: echo\n";
        assert_eq!(pst("dag/plan", None, pb)?, 401);
        let bad_b = serde_json::to_vec(&cl).map_err(se)?;
        let oj = json!({"run_id":999,"job_id":jid,"workflow":"spoof.yml","audience":"pkg-reg"});
        let ok_b = serde_json::to_vec(&oj).map_err(se)?;
        assert_eq!(pst("oidc/token", Some(&t1), &bad_b)?, 403);
        assert_eq!(pst("oidc/token", Some(&t2), &ok_b)?, 403);
        let mint = go("POST", "oidc/token", Some(&t1), &ok_b)?;
        assert_eq!(mint.status, 200);
        let mv = jv(&mint)?;
        let jwt = mv["oidc"]["token"].as_str().ok_or("jwt")?;
        let vc = verify_job_oidc_token_with_jwks(jwt, &jwks, iss, "pkg-reg")?;
        assert!(vc["run_id"].as_i64() == Some(rid) && vc["workflow"].as_str() == Some("ci.yml"));
        assert!(!vc["repository"].as_str().unwrap_or("").is_empty());
        let ab = |r: i64, j: &str| {
            let v = json!({"run_id":r,"job_id":j,"name":"a.bin","data_b64":B64.encode(b"hi")});
            serde_json::to_vec(&v).unwrap_or_default()
        };
        assert_eq!(pst("artifacts", Some(&t1), &ab(rid, "missing"))?, 403);
        assert_eq!(pst("artifacts", Some(&t1), &ab(rid + 1, &jid))?, 403);
        assert_eq!(pst("artifacts", Some(&t2), &ab(rid, &jid))?, 403);
        assert_eq!(pst("artifacts", Some(&t1), &ab(rid, &jid))?, 201);
        let dj = json!({"job_id":jid,"exit_code":0,"log":"ok"});
        let done = serde_json::to_vec(&dj).map_err(se)?;
        assert_eq!(pst("runners/complete", Some(&t1), &done)?, 200);
        assert_eq!(pst("oidc/token", Some(&t1), &ok_b)?, 403);
        ForgeStore::update(repo.common_dir(), |s| s.archived = true).map_err(se)?;
        assert_eq!(pst("runners/claim", Some(&t1), b"{}")?, 403);
        assert_eq!(pst("oidc/token", Some(&t1), &ok_b)?, 403);
        Ok(())
    }

    #[test]
    fn hardening_issuer_utf8_env_clear_and_pipe_drain() -> Result<(), String> {
        let tmp = TempDir::new().map_err(se)?;
        let repo = bare(tmp.path())?;
        let p = "/api/v1/actions/oidc/.well-known/openid-configuration";
        let iss = |e: &str, u: Option<&str>, h: &str| {
            let mut q = HttpRequest::new("GET", p, "", vec![]);
            q.host = Some(h.into());
            resolve_oidc_issuer_with(e, u, &q)
        };
        let def = CANONICAL_LOOPBACK_ISSUER;
        assert_eq!(iss("", None, "spoofed.invalid"), def);
        let (fi, ei) = ("https://f.internal", "https://e.internal");
        assert!(iss("", Some("https://f.internal/"), "x") == fi);
        assert!(iss("https://e.internal/", Some(fi), "x") == ei);
        for h in "x.invalid|localhost.invalid|127.0.0.1:8080/x|127.0.0.1@b|localhost:0".split('|') {
            assert_eq!(iss("", None, h), def);
        }
        assert_eq!(iss("", None, "127.0.0.1:9090"), "http://127.0.0.1:9090");
        assert_eq!(iss("", None, "[::1]:8443"), "http://[::1]:8443");
        let mut r = HttpRequest::new("GET", p, "", vec![]);
        r.host = Some("spoofed.invalid".into());
        let disc = handle_ci_api(&repo, &r, false, true, "").ok_or("disc")?;
        let dv: Value = serde_json::from_slice(&disc.body).map_err(se)?;
        assert!(!dv["issuer"].as_str().unwrap_or("").contains("spoofed"));
        assert!(!dv["jwks_uri"].as_str().unwrap_or("").contains("spoofed"));
        let u = "jobs:\n  u:\n    steps:\n      - run: |\n          echo first\n         \u{00e9}cho \u{20ac}\n";
        let sp = parse_workflow_spec("u.yml", u)?;
        let run_s = &sp.jobs.get("u").ok_or("u")?.steps[0].run;
        assert!(run_s.contains("echo first") && run_s.contains("\u{00e9}cho \u{20ac}"));
        #[cfg(unix)]
        {
            let loose = loose_pol();
            let c_env = "printf 'CI=%s KEK=%s WS=%s' \"$CI\" \"${ARKS_SERVE_SECRETS_KEK:-none}\" \"$ARKS_WORKSPACE\"";
            let (ec_e, out_e) = run_cmd(c_env, tmp.path(), Duration::from_secs(5), &loose);
            let want = format!("CI=true KEK=none WS={}", tmp.path().display());
            assert!(ec_e == 0 && out_e == want);
            let big = "s=aaaaaaaaaaaaaaaa; s=$s$s$s$s; s=$s$s$s$s; s=$s$s$s$s; i=0; while [ $i -lt 300 ]; do printf '%s\\n' \"$s\"; printf '%s\\n' \"$s\" >&2; i=$((i+1)); done";
            let (ec_b, out_b) = run_cmd(big, tmp.path(), Duration::from_secs(10), &loose);
            assert!(ec_b == 0 && out_b.len() > 300 * 1024);
            let lim = Duration::from_millis(200);
            let (ec_t, out_t) = run_cmd("printf partial; exec sleep 3", tmp.path(), lim, &loose);
            assert!(ec_t == 124 && out_t.contains("partial") && out_t.contains("max_wall_secs="));
        }
        Ok(())
    }
}
