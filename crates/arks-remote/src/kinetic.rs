//! Kinetic v2.0 remote client helpers: Commit Fabric mirror/recovery,
//! Server-Side Atomic `push --onto`, and live PR/CI badge queries.
//!
//! Pure Rust over `arks-remote::UreqTransport` + `arks-pack` — zero `git`/`gh` spawns.
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.3.

use crate::error::RemoteError;
use arks_kinetic::{KineticEnvelope, PathConflict};
use arks_object::{Commit, ObjectKind, RawObject, Tree};
use arks_oid::Oid;
use arks_pack::{DecodedPack, EncodedPack};
use arks_repo::Repository;
use arks_store::ObjectStore;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};

/// Client request for `POST /api/v1/kinetic/push-onto`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushOntoClientRequest {
    pub target_ref: String,
    #[serde(default)]
    pub old_base_oid: Option<String>,
    pub commit_oids: Vec<String>,
    #[serde(default)]
    pub pack_b64: String,
    #[serde(default)]
    pub envelopes: Vec<KineticEnvelope>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub allow_conflicts: bool,
}

/// One landed commit mapping returned by `push --onto`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushOntoRewrittenCommit {
    pub old_oid: String,
    pub new_oid: String,
    pub change_uid: String,
}

/// Response from `POST /api/v1/kinetic/push-onto`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushOntoClientResponse {
    pub ok: bool,
    pub status: String,
    pub target_ref: String,
    #[serde(default)]
    pub previous_tip: Option<String>,
    #[serde(default)]
    pub new_tip: Option<String>,
    #[serde(default)]
    pub rebased: bool,
    #[serde(default)]
    pub rewritten: Vec<PushOntoRewrittenCommit>,
    #[serde(default)]
    pub conflicted_commit: Option<String>,
    #[serde(default)]
    pub conflicts: Vec<PathConflict>,
    #[serde(default)]
    pub message: Option<String>,
}

/// One mirrored draft head pointer in `POST /api/v1/kinetic/fabric/sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricHeadClientEntry {
    pub change_uid: String,
    pub commit_oid: String,
}

/// Client request for `POST /api/v1/kinetic/fabric/sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricSyncClientRequest {
    pub actor: String,
    #[serde(default)]
    pub pack_b64: String,
    #[serde(default)]
    pub envelopes: Vec<KineticEnvelope>,
    pub heads: Vec<FabricHeadClientEntry>,
}

/// Response from `POST /api/v1/kinetic/fabric/sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricSyncClientResponse {
    pub ok: bool,
    pub synced_changes: usize,
    #[serde(default)]
    pub refs: Vec<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// One draft entry returned by `GET /api/v1/kinetic/fabric/list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricDraftClientSummary {
    pub actor: String,
    pub change_uid: String,
    pub commit_oid: String,
    pub ref_name: String,
    pub subject: String,
}

/// Response from `GET /api/v1/kinetic/fabric/recover/<uid>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricRecoverClientResponse {
    pub ok: bool,
    #[serde(default)]
    pub actor: String,
    #[serde(default)]
    pub change_uid: String,
    #[serde(default)]
    pub commit_oid: String,
    #[serde(default)]
    pub envelope: Option<KineticEnvelope>,
    #[serde(default)]
    pub pack_b64: String,
    #[serde(default)]
    pub message: Option<String>,
}

/// Collect a valid Git packfile containing all commits, trees, and blobs reachable
/// from `tips`, stopping commit traversal at `stop_at` (objects already on server).
pub fn build_pack_for_commits(
    repo: &Repository,
    tips: &[Oid],
    stop_at: &[Oid],
) -> Result<Vec<u8>, RemoteError> {
    let stop_set: HashSet<Oid> = stop_at.iter().copied().collect();
    let mut visited: HashSet<Oid> = HashSet::new();
    let mut queue: VecDeque<Oid> = VecDeque::new();
    let mut objects: Vec<RawObject> = Vec::new();

    for &t in tips {
        if !stop_set.contains(&t) {
            queue.push_back(t);
        }
    }

    while let Some(oid) = queue.pop_front() {
        if stop_set.contains(&oid) || !visited.insert(oid) {
            continue;
        }
        let raw = repo
            .store()
            .get(&oid)
            .map_err(|e| RemoteError::Protocol(format!("object {} missing: {e}", oid.to_hex())))?;
        match raw.kind {
            ObjectKind::Commit => {
                let commit = Commit::decode(&raw.payload)
                    .map_err(|e| RemoteError::Protocol(format!("decode commit: {e}")))?;
                queue.push_back(commit.tree);
                for p in commit.parents {
                    if !stop_set.contains(&p) {
                        queue.push_back(p);
                    }
                }
            }
            ObjectKind::Tree => {
                let tree = Tree::decode(&raw.payload, repo.oid_kind())
                    .map_err(|e| RemoteError::Protocol(format!("decode tree: {e}")))?;
                for entry in tree.entries {
                    queue.push_back(entry.oid);
                }
            }
            ObjectKind::Blob | ObjectKind::Tag => {}
        }
        objects.push(raw);
    }

    let encoded = EncodedPack::from_undeltified(repo.object_format(), &objects)
        .map_err(|e| RemoteError::Protocol(format!("encode pack: {e}")))?;
    Ok(encoded.pack)
}

/// Decode a base64-encoded Git packfile and write every contained object into `repo`.
pub fn ingest_pack_b64_into_repo(
    repo: &mut Repository,
    pack_b64: &str,
) -> Result<usize, RemoteError> {
    if pack_b64.trim().is_empty() {
        return Ok(0);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(pack_b64.trim())
        .map_err(|e| RemoteError::Protocol(format!("decode pack_b64: {e}")))?;
    let format = repo.object_format();
    let decoded = DecodedPack::decode(&bytes, format)
        .map_err(|e| RemoteError::Protocol(format!("decode pack: {e}")))?;
    let count = decoded.objects.len();
    for obj in decoded.objects {
        repo.store_mut()
            .put(format, &obj.object)
            .map_err(|e| RemoteError::Protocol(format!("store object: {e}")))?;
    }
    Ok(count)
}

/// Normalize a remote base URL (`http://host:port` or `http://host:port/repo.git`) into
/// the base path serving `/api/v1/kinetic/*`.
pub fn kinetic_api_base(remote_url: &str) -> String {
    let trimmed = remote_url.trim().trim_end_matches('/');
    trimmed.strip_suffix(".git").unwrap_or(trimmed).to_string()
}

fn json_http_exchange(
    method: &str,
    url: &str,
    body: Option<Vec<u8>>,
    auth_header: Option<&str>,
) -> Result<(u16, Vec<u8>), RemoteError> {
    let agent = arks_net::HttpsPolicy::from_environment()
        .agent_config_builder(arks_net::url_host(url))
        .map_err(RemoteError::Http)?
        .max_redirects(0)
        .timeout_connect(std::time::Duration::from_secs(15).into())
        .timeout_per_read(std::time::Duration::from_secs(120).into())
        .timeout_per_write(std::time::Duration::from_secs(120).into())
        .user_agent("arks/2.0.0")
        .http_status_as_error(false)
        .build()
        .new_agent();

    let mut req_builder = ureq::http::Request::builder()
        .method(method)
        .uri(url)
        .header("Accept", "application/json")
        .header("Connection", "close");
    if body.is_some() {
        req_builder = req_builder.header("Content-Type", "application/json");
    }
    if let Some(auth) = auth_header {
        req_builder = req_builder.header("Authorization", auth);
    }

    let resp = match body {
        Some(bytes) => {
            let req = req_builder
                .body(bytes)
                .map_err(|e| RemoteError::Http(e.to_string()))?;
            agent
                .run(req)
                .map_err(|e| RemoteError::Http(e.to_string()))?
        }
        None => {
            let req = req_builder
                .body(())
                .map_err(|e| RemoteError::Http(e.to_string()))?;
            agent
                .run(req)
                .map_err(|e| RemoteError::Http(e.to_string()))?
        }
    };
    let status = resp.status().as_u16();
    let mut out = Vec::new();
    use std::io::Read as _;
    resp.into_body()
        .into_reader()
        .read_to_end(&mut out)
        .map_err(|e| RemoteError::Http(format!("read HTTP {status} body: {e}")))?;
    Ok((status, out))
}

/// Execute `POST <base>/api/v1/kinetic/push-onto` returning `(http_status, PushOntoClientResponse)`.
pub fn push_onto_http(
    remote_url: &str,
    req: &PushOntoClientRequest,
    auth_header: Option<&str>,
) -> Result<(u16, PushOntoClientResponse), RemoteError> {
    let url = format!("{}/api/v1/kinetic/push-onto", kinetic_api_base(remote_url));
    let body = serde_json::to_vec(req)
        .map_err(|e| RemoteError::Protocol(format!("encode push-onto JSON: {e}")))?;
    let (status, resp_bytes) = json_http_exchange("POST", &url, Some(body), auth_header)?;
    let parsed: PushOntoClientResponse = serde_json::from_slice(&resp_bytes).map_err(|e| {
        RemoteError::Protocol(format!(
            "decode push-onto response (HTTP {status}): {e} — body: {}",
            String::from_utf8_lossy(&resp_bytes)
        ))
    })?;
    Ok((status, parsed))
}

/// Execute `POST <base>/api/v1/kinetic/fabric/sync` mirroring local drafts to Commit Fabric.
pub fn fabric_sync_http(
    remote_url: &str,
    req: &FabricSyncClientRequest,
    auth_header: Option<&str>,
) -> Result<(u16, FabricSyncClientResponse), RemoteError> {
    let url = format!(
        "{}/api/v1/kinetic/fabric/sync",
        kinetic_api_base(remote_url)
    );
    let body = serde_json::to_vec(req)
        .map_err(|e| RemoteError::Protocol(format!("encode fabric sync JSON: {e}")))?;
    let (status, resp_bytes) = json_http_exchange("POST", &url, Some(body), auth_header)?;
    let parsed: FabricSyncClientResponse = serde_json::from_slice(&resp_bytes).map_err(|e| {
        RemoteError::Protocol(format!(
            "decode fabric sync response (HTTP {status}): {e} — body: {}",
            String::from_utf8_lossy(&resp_bytes)
        ))
    })?;
    Ok((status, parsed))
}

/// Execute `GET <base>/api/v1/kinetic/fabric/list` listing Commit Fabric drafts.
pub fn fabric_list_http(
    remote_url: &str,
    actor: Option<&str>,
    auth_header: Option<&str>,
) -> Result<Vec<FabricDraftClientSummary>, RemoteError> {
    let mut url = format!(
        "{}/api/v1/kinetic/fabric/list",
        kinetic_api_base(remote_url)
    );
    if let Some(a) = actor.map(str::trim).filter(|s| !s.is_empty()) {
        url.push_str(&format!("?actor={a}"));
    }
    let (status, resp_bytes) = json_http_exchange("GET", &url, None, auth_header)?;
    if status != 200 {
        return Err(RemoteError::Http(format!(
            "fabric list failed with HTTP {status}: {}",
            String::from_utf8_lossy(&resp_bytes)
        )));
    }
    let val: serde_json::Value = serde_json::from_slice(&resp_bytes)
        .map_err(|e| RemoteError::Protocol(format!("decode fabric list JSON: {e}")))?;
    let drafts = serde_json::from_value(
        val.get("drafts")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
    )
    .map_err(|e| RemoteError::Protocol(format!("decode fabric drafts: {e}")))?;
    Ok(drafts)
}

/// Execute `GET <base>/api/v1/kinetic/fabric/recover/<uid>` retrieving pack + envelope.
pub fn fabric_recover_http(
    remote_url: &str,
    change_uid_or_prefix: &str,
    actor: Option<&str>,
    auth_header: Option<&str>,
) -> Result<(u16, FabricRecoverClientResponse), RemoteError> {
    let mut url = format!(
        "{}/api/v1/kinetic/fabric/recover/{}",
        kinetic_api_base(remote_url),
        change_uid_or_prefix.trim()
    );
    if let Some(a) = actor.map(str::trim).filter(|s| !s.is_empty()) {
        url.push_str(&format!("?actor={a}"));
    }
    let (status, resp_bytes) = json_http_exchange("GET", &url, None, auth_header)?;
    let parsed: FabricRecoverClientResponse = serde_json::from_slice(&resp_bytes).map_err(|e| {
        RemoteError::Protocol(format!(
            "decode fabric recover response (HTTP {status}): {e} — body: {}",
            String::from_utf8_lossy(&resp_bytes)
        ))
    })?;
    Ok((status, parsed))
}

/// Encode raw pack bytes to standard base64 for Kinetic JSON transport.
pub fn encode_pack_b64(pack: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(pack)
}
