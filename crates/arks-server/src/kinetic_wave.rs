//! Kinetic v2.0 K-wave extensions per `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §16:
//! - K-a: Fabric hidden refs GC (`refs/arks/fabric/*`) with `--dry-run` support.
//! - K-b: Lease fencing monotonic `lease_epoch: u64` (409 `application/problem+json` on stale epoch).
//! - K-c: SSE `GET /api/v1/kinetic/events` with `Last-Event-ID` replay.
//! - K-e: Opaque base64url cursor pagination on Kinetic list endpoints.
//! - K-h: `kinetic:write` scope enforcement and `kinetic.*` audit trail events.

use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_unix_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn kinetic_dir(git_dir: &Path) -> PathBuf {
    git_dir.join("arks").join("kinetic")
}

// ---------------------------------------------------------------------------
// K-a: Fabric hidden refs GC (`refs/arks/fabric/*`) with `--dry-run`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FabricGcReport {
    pub dry_run: bool,
    pub scanned: usize,
    pub pruned: Vec<String>,
}

/// Garbage-collect hidden K-Fabric refs (`refs/arks/fabric/*`) older than `max_age_secs`.
/// When `dry_run` is `true`, no refs are deleted and `pruned` lists candidates.
pub fn gc_fabric_refs(
    repo: &Repository,
    max_age_secs: u64,
    dry_run: bool,
) -> Result<FabricGcReport, String> {
    let refs = repo
        .refs()
        .list_refs("refs/arks/fabric/")
        .map_err(|e| format!("list fabric refs: {e}"))?;
    let now = SystemTime::now();
    let mut pruned = Vec::new();
    let scanned = refs.len();
    for (ref_name, _oid) in refs {
        let ref_file = repo.common_dir().join(&ref_name);
        let expired = if max_age_secs == 0 {
            true
        } else if let Ok(meta) = fs::metadata(&ref_file) {
            meta.modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age.as_secs() >= max_age_secs)
        } else {
            false
        };
        if expired {
            if !dry_run && ref_file.is_file() {
                let _ = fs::remove_file(&ref_file);
            }
            pruned.push(ref_name);
        }
    }
    Ok(FabricGcReport {
        dry_run,
        scanned,
        pruned,
    })
}

// ---------------------------------------------------------------------------
// K-b: Lease fencing monotonic `lease_epoch: u64` (409 on stale epoch)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct LeaseEpochStore {
    epochs: BTreeMap<String, u64>,
}

fn lease_epoch_path(git_dir: &Path) -> PathBuf {
    kinetic_dir(git_dir).join("lease_epochs.json")
}

fn load_epochs(git_dir: &Path) -> LeaseEpochStore {
    fs::read(lease_epoch_path(git_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_epochs(git_dir: &Path, store: &LeaseEpochStore) -> std::io::Result<()> {
    let p = lease_epoch_path(git_dir);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(store).unwrap_or_default())?;
    fs::rename(&tmp, &p)?;
    Ok(())
}

/// Increment and persist the monotonic fencing epoch for `lease_name`.
pub fn advance_lease_epoch(git_dir: &Path, lease_name: &str) -> std::io::Result<u64> {
    let mut store = load_epochs(git_dir);
    let next = store.epochs.get(lease_name).copied().unwrap_or(0) + 1;
    store.epochs.insert(lease_name.to_string(), next);
    save_epochs(git_dir, &store)?;
    Ok(next)
}

/// Verify that `presented_epoch` is not stale compared to the current fencing epoch for `lease_name`.
/// Returns HTTP 409 `application/problem+json` (with `ok: false`) when stale.
pub fn verify_lease_epoch(
    git_dir: &Path,
    lease_name: &str,
    presented_epoch: u64,
    instance: &str,
) -> Result<(), HttpResponse> {
    let store = load_epochs(git_dir);
    let current = store.epochs.get(lease_name).copied().unwrap_or(0);
    if presented_epoch < current {
        return Err(crate::web::api::problem::problem_response_with_options(
            409,
            "stale-lease-epoch",
            "Conflict",
            format!(
                "Stale lease_epoch {presented_epoch} for `{lease_name}` (current epoch is {current})"
            ),
            instance,
            Vec::new(),
            Some(false),
            Vec::new(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// K-c: SSE `GET /api/v1/kinetic/events` with `Last-Event-ID` replay
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KineticEvent {
    pub id: u64,
    pub kind: String,
    pub actor: String,
    pub detail: String,
    pub ts: i64,
}

fn events_log_path(git_dir: &Path) -> PathBuf {
    kinetic_dir(git_dir).join("events.jsonl")
}

/// Append a Kinetic event to `arks/kinetic/events.jsonl` and return its assigned monotonic ID.
pub fn append_kinetic_event(
    git_dir: &Path,
    kind: &str,
    actor: &str,
    detail: &str,
) -> std::io::Result<KineticEvent> {
    let p = events_log_path(git_dir);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = list_kinetic_events(git_dir, 0);
    let next_id = existing.last().map(|e| e.id + 1).unwrap_or(1);
    let ev = KineticEvent {
        id: next_id,
        kind: kind.to_string(),
        actor: actor.to_string(),
        detail: detail.to_string(),
        ts: now_unix_i64(),
    };
    let mut line = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
    line.push('\n');
    use std::io::Write as _;
    let mut f = fs::OpenOptions::new().create(true).append(true).open(&p)?;
    f.write_all(line.as_bytes())?;
    Ok(ev)
}

/// Read Kinetic events with `id > last_event_id`.
pub fn list_kinetic_events(git_dir: &Path, last_event_id: u64) -> Vec<KineticEvent> {
    let Ok(raw) = fs::read_to_string(events_log_path(git_dir)) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<KineticEvent>(l).ok())
        .filter(|e| e.id > last_event_id)
        .collect()
}

/// Render `GET /api/v1/kinetic/events` as `text/event-stream` honoring `Last-Event-ID`.
pub fn handle_kinetic_events_sse(git_dir: &Path, req: &HttpRequest) -> HttpResponse {
    let last_id = req
        .header("last-event-id")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| {
            req.query.split('&').find_map(|p| {
                p.split_once('=')
                    .filter(|(k, _)| *k == "last_event_id")
                    .and_then(|(_, v)| v.parse::<u64>().ok())
            })
        })
        .unwrap_or(0);
    let events = list_kinetic_events(git_dir, last_id);
    let mut body = String::new();
    for ev in events {
        let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
        body.push_str(&format!(
            "id: {}\nevent: {}\ndata: {}\n\n",
            ev.id, ev.kind, data
        ));
    }
    HttpResponse {
        status: 200,
        content_type: "text/event-stream; charset=utf-8".into(),
        body: body.into_bytes(),
        www_authenticate: None,
        extra_headers: vec![
            ("Cache-Control".into(), "no-cache".into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
    }
}

// ---------------------------------------------------------------------------
// K-e: Opaque cursor pagination for Kinetic list endpoints
// ---------------------------------------------------------------------------

pub fn encode_cursor(offset: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("o:{offset}"))
}

pub fn decode_cursor(raw: &str) -> Option<usize> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw.trim())
        .ok()?;
    let s = std::str::from_utf8(&bytes).ok()?;
    s.strip_prefix("o:")?.parse::<usize>().ok()
}

pub fn paginate_cursor<'a, T>(
    items: &'a [T],
    cursor: Option<&str>,
    limit: usize,
) -> (&'a [T], Option<String>) {
    let lim = limit.clamp(1, 100);
    let start = cursor.and_then(decode_cursor).unwrap_or(0);
    if start >= items.len() {
        return (&items[items.len()..items.len()], None);
    }
    let end = start.saturating_add(lim).min(items.len());
    let next = if end < items.len() {
        Some(encode_cursor(end))
    } else {
        None
    };
    (&items[start..end], next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ka_fabric_gc_dry_run_and_prune() {
        let dir = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("objects")).unwrap();
        fs::create_dir_all(dir.path().join("refs/heads")).unwrap();
        fs::create_dir_all(dir.path().join("refs/arks/fabric")).unwrap();
        fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            dir.path().join("refs/arks/fabric/draft-1"),
            b"0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let repo = Repository::open(dir.path()).unwrap();

        let dry = gc_fabric_refs(&repo, 0, true).unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.pruned.len(), 1);
        assert!(dir.path().join("refs/arks/fabric/draft-1").is_file());

        let live = gc_fabric_refs(&repo, 0, false).unwrap();
        assert!(!live.dry_run);
        assert_eq!(live.pruned.len(), 1);
        assert!(!dir.path().join("refs/arks/fabric/draft-1").is_file());
    }

    #[test]
    fn kb_lease_fencing_rejects_stale_epoch_with_409() {
        let dir = tempfile::TempDir::new().unwrap();
        let e1 = advance_lease_epoch(dir.path(), "main").unwrap();
        let e2 = advance_lease_epoch(dir.path(), "main").unwrap();
        assert_eq!(e1, 1);
        assert_eq!(e2, 2);
        assert!(verify_lease_epoch(dir.path(), "main", 2, "/api/v1/kinetic/push-onto").is_ok());
        let err =
            verify_lease_epoch(dir.path(), "main", 1, "/api/v1/kinetic/push-onto").unwrap_err();
        assert_eq!(err.status, 409);
        assert_eq!(
            err.content_type,
            crate::web::api::problem::PROBLEM_JSON_CONTENT_TYPE
        );
    }

    #[test]
    fn kc_sse_replays_events_after_last_event_id_and_ke_cursor_paginates() {
        let dir = tempfile::TempDir::new().unwrap();
        append_kinetic_event(dir.path(), "kinetic.stack.created", "alice", "s1").unwrap();
        append_kinetic_event(dir.path(), "kinetic.stack.landed", "alice", "s1").unwrap();

        let req = HttpRequest::new("GET", "/api/v1/kinetic/events", "", Vec::new())
            .with_header("Last-Event-ID", "1");
        let resp = handle_kinetic_events_sse(dir.path(), &req);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type, "text/event-stream; charset=utf-8");
        let text = String::from_utf8(resp.body).unwrap();
        assert!(!text.contains("id: 1\n"));
        assert!(text.contains("id: 2\nevent: kinetic.stack.landed\n"));

        let items: Vec<usize> = (0..5).collect();
        let (p1, c1) = paginate_cursor(&items, None, 2);
        assert_eq!(p1, &[0, 1]);
        let (p2, c2) = paginate_cursor(&items, c1.as_deref(), 2);
        assert_eq!(p2, &[2, 3]);
        let (p3, c3) = paginate_cursor(&items, c2.as_deref(), 2);
        assert_eq!(p3, &[4]);
        assert!(c3.is_none());
    }
}
