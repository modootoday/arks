//! Fetch: smart HTTP (`info/refs` + `git-upload-pack`) or SSH pack protocol.
//!
//! Protocol v1. The want line lists only capabilities the peer advertised and
//! this client implements (`ofs-delta`, `no-progress`, `agent`, `shallow` when
//! `--depth` / local shallow file requires it, and `filter` when
//! `--filter=blob:none|tree:0` is claimed). Side-band is omitted so upload-pack
//! returns a contiguous PACK (no pkt-line demux on J-CLONE-LOCAL).
//! `thin-pack` is not requested, so the pack is self-contained.
//! Have lines name local tips when present; `done` ends the
//! stateless request.
//!
//! Shallow (`--depth N`): request `shallow`, send `deepen N`, parse server
//! `shallow`/`unshallow`, write `$GIT_DIR/shallow`.
//! Partial-clone (`--filter=blob:none|tree:0`): request `filter`, send
//! `filter <spec>`, mark pack promisor, set `extensions.partialClone`.
//! Cite: <https://git-scm.com/docs/gitprotocol-capabilities>,
//! <https://git-scm.com/docs/gitprotocol-pack>,
//! <https://git-scm.com/docs/partial-clone>,
//! <https://git-scm.com/docs/git-clone#Documentation/git-clone.txt---depthltdepthgt>.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-http>,
//! <https://git-scm.com/docs/gitprotocol-pack>

use crate::advertise::{
    AdvertisedRef, Advertisement, cap_advertised, content_type_is, ensure_remote_object_format,
    parse_advertisement, parse_pack_advertisement, symref_target,
};
use crate::config::{fetch_specs_for, map_refspec};
use crate::error::RemoteError;
use crate::git::{GitDaemonService, GitDaemonSession};
use crate::http::UreqTransport;
use crate::shallow::{apply_shallow_update, read_shallow, write_shallow};
use crate::ssh::{SshService, SshSession};
use crate::transport::{HttpRequest, Transport, header, require_success};
use crate::url::{GitDaemonUrl, SshRemoteUrl, join_url};
use arks_oid::Oid;
use arks_protocol::{
    Packet, V2FetchRequest, V2LsRefsRequest, V2ObjectInfoEntry, decode_packet, decode_text_line,
    encode_packet, encode_text_line, encode_v2_fetch, encode_v2_ls_refs, encode_v2_object_info,
    parse_v2_capability_advertisement, parse_v2_fetch_sections, parse_v2_ls_refs_response,
    parse_v2_object_info_response,
};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::HashSet;

const UPLOAD_AD: &str = "application/x-git-upload-pack-advertisement";
const UPLOAD_REQ: &str = "application/x-git-upload-pack-request";
const UPLOAD_RES: &str = "application/x-git-upload-pack-result";
const V2_AGENT: &str = "arks/2.0.0";

/// Options for a single fetch/clone pack negotiation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchOptions {
    /// Positive commit depth (`--depth N`). `None` = no deepen request.
    pub depth: Option<u32>,
    /// When true, ingest keeps pack objects in RAM and defers pack+idx disk
    /// write (`FilesystemGitStore::take_pending_pack`) so clone can overlap
    /// persist with worktree checkout. Fetch callers that set this MUST flush.
    pub defer_pack_disk: bool,
    /// Claimed partial-clone filter-spec (`blob:none` / `tree:0`). `None` = full pack.
    pub filter: Option<String>,
    /// When set, want these OIDs instead of advertised branch tips (promisor backfill).
    pub want_oids: Option<Vec<Oid>>,
    /// Force `.promisor` marking even without `filter` (demand-fetch packs).
    pub mark_promisor: bool,
    /// Tag mode (git-fetch TAG AUTO-FOLLOWING): `None` follows the tags that
    /// point into the fetched history, `Some(true)` fetches every advertised
    /// tag (`--tags`, and `git clone`), `Some(false)` fetches none (`--no-tags`).
    pub tags: Option<bool>,
    /// Protocol v2 `server-option=<val>` strings sent in the capability section.
    pub server_options: Vec<String>,
    /// Protocol v2 `want-ref <refname>` targets used when the server advertises `ref-in-want`.
    pub want_refs: Vec<String>,
    /// Explicit Protocol v2 override (`Some(true)` prefer v2, `Some(false)` force v1,
    /// `None` follow env/config with default v2 and automatic v1 fallback).
    pub protocol_v2: Option<bool>,
}

/// Refs updated by one fetch, plus the peer HEAD branch when advertised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchOutcome {
    pub updated: Vec<(String, Oid)>,
    pub head_branch: Option<String>,
    pub head_oid: Option<Oid>,
}

#[derive(Debug, Default, Clone)]
struct ShallowUpdate {
    shallow: Vec<Oid>,
    unshallow: Vec<Oid>,
}

/// Owned buffer holding a PACK, plus byte offset where the PACK starts (`buf[at..]`).
type PackBufAt = Option<(Vec<u8>, usize)>;

pub fn fetch_http(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
) -> Result<FetchOutcome, RemoteError> {
    fetch_http_with(repo, url, remote_name, &FetchOptions::default())
}

pub fn fetch_http_with(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
    opts: &FetchOptions,
) -> Result<FetchOutcome, RemoteError> {
    let mut transport = UreqTransport::new();
    fetch_with(&mut transport, repo, url, remote_name, opts)
}

/// Query raw object sizes over Git Wire Protocol v2 `command=object-info`.
///
/// Primary: <https://git-scm.com/docs/gitprotocol-v2> (`object-info`).
#[allow(dead_code)]
pub fn fetch_object_info_v2_http(
    url: &str,
    oids: &[Oid],
) -> Result<Vec<V2ObjectInfoEntry>, RemoteError> {
    let mut transport = UreqTransport::new();
    fetch_object_info_v2_with(&mut transport, url, oids)
}

#[allow(dead_code)]
pub(crate) fn fetch_object_info_v2_with<T: Transport>(
    transport: &mut T,
    url: &str,
    oids: &[Oid],
) -> Result<Vec<V2ObjectInfoEntry>, RemoteError> {
    let info_url = join_url(url, "info/refs?service=git-upload-pack");
    let info = transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: info_url,
        headers: vec![
            ("Accept".into(), UPLOAD_AD.into()),
            ("Git-Protocol".into(), "version=2".into()),
        ],
        body: Vec::new(),
    })?;
    require_success(&info, "info/refs")?;
    let caps = try_parse_http_v2_capabilities(&info.body, "git-upload-pack").ok_or_else(|| {
        RemoteError::NotImplemented(
            "peer did not negotiate protocol v2; object-info requires protocol v2".into(),
        )
    })?;
    if !v2_cap_present(&caps, "object-info") {
        return Err(RemoteError::NotImplemented(
            "peer did not advertise object-info capability".into(),
        ));
    }
    let hexes: Vec<String> = oids.iter().map(Oid::to_hex).collect();
    let agent = v2_cap_present(&caps, "agent").then_some(V2_AGENT);
    let fmt = if v2_cap_present(&caps, "object-format") {
        oids.first().map(|o| match o.kind() {
            arks_oid::OidKind::Sha1 => "sha1",
            arks_oid::OidKind::Sha256 => "sha256",
        })
    } else {
        None
    };
    let req_body = encode_v2_object_info(&hexes, agent, fmt)
        .map_err(|e| RemoteError::Protocol(e.to_string()))?;
    let post_url = join_url(url, "git-upload-pack");
    let posted = transport.exchange(&HttpRequest {
        method: "POST".into(),
        url: post_url,
        headers: vec![
            ("Content-Type".into(), UPLOAD_REQ.into()),
            ("Accept".into(), UPLOAD_RES.into()),
            ("Git-Protocol".into(), "version=2".into()),
        ],
        body: req_body,
    })?;
    require_success(&posted, "git-upload-pack object-info")?;
    parse_v2_object_info_response(&posted.body).map_err(RemoteError::Protocol)
}

/// Fetch over OpenSSH (`ssh://` or SCP-like URL) speaking upload-pack pkt-line.
pub fn fetch_ssh(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
) -> Result<FetchOutcome, RemoteError> {
    fetch_ssh_with(repo, url, remote_name, &FetchOptions::default())
}

pub fn fetch_ssh_with(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
    opts: &FetchOptions,
) -> Result<FetchOutcome, RemoteError> {
    let ssh_url = SshRemoteUrl::parse(url)?;
    let use_v2 = wants_protocol_v2(opts, repo);
    let mut session = if use_v2 {
        SshSession::connect_v2(&ssh_url, SshService::UploadPack)?
    } else {
        SshSession::connect(&ssh_url, SshService::UploadPack)?
    };
    let raw_ad = session.read_advertisement_raw()?;
    let outcome = if use_v2 {
        if let Ok((caps, _)) = parse_v2_capability_advertisement(&raw_ad) {
            let mut peer = SshV2Peer {
                session: &mut session,
            };
            apply_fetch_v2(repo, remote_name, &caps, opts, &mut peer)?
        } else {
            let ad = parse_pack_advertisement(&raw_ad)?;
            apply_fetch_from_ad(
                repo,
                remote_name,
                &ad,
                opts,
                |cap_list, haves, wants, client_shallows, depth, filter| {
                    let body = encode_fetch_request(
                        wants,
                        cap_list,
                        haves,
                        client_shallows,
                        depth,
                        filter,
                    )?;
                    session.write_all(&body)?;
                    session.close_stdin();
                    session.read_to_end()
                },
            )?
        }
    } else {
        let ad = parse_pack_advertisement(&raw_ad)?;
        apply_fetch_from_ad(
            repo,
            remote_name,
            &ad,
            opts,
            |cap_list, haves, wants, client_shallows, depth, filter| {
                let body =
                    encode_fetch_request(wants, cap_list, haves, client_shallows, depth, filter)?;
                session.write_all(&body)?;
                session.close_stdin();
                session.read_to_end()
            },
        )?
    };
    // Pack already applied; ssh/upload-pack exit status is advisory.
    let _ = session.finish();
    Ok(outcome)
}

/// Fetch over `git://` speaking upload-pack pkt-line (git-daemon transport).
pub fn fetch_git(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
) -> Result<FetchOutcome, RemoteError> {
    fetch_git_with(repo, url, remote_name, &FetchOptions::default())
}

pub fn fetch_git_with(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
    opts: &FetchOptions,
) -> Result<FetchOutcome, RemoteError> {
    let git_url = GitDaemonUrl::parse(url)?;
    let mut session = GitDaemonSession::connect(&git_url, GitDaemonService::UploadPack)?;
    let ad = session.read_advertisement()?;
    apply_fetch_from_ad(
        repo,
        remote_name,
        &ad,
        opts,
        |cap_list, haves, wants, client_shallows, depth, filter| {
            let body =
                encode_fetch_request(wants, cap_list, haves, client_shallows, depth, filter)?;
            session.write_all(&body)?;
            session.read_to_end()
        },
    )
}

/// Dispatch HTTP / SSH / `git://` from the remote URL scheme.
pub fn fetch_remote(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
) -> Result<FetchOutcome, RemoteError> {
    fetch_remote_with(repo, url, remote_name, &FetchOptions::default())
}

pub fn fetch_remote_with(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
    opts: &FetchOptions,
) -> Result<FetchOutcome, RemoteError> {
    if SshRemoteUrl::parse(url).is_ok() {
        fetch_ssh_with(repo, url, remote_name, opts)
    } else if GitDaemonUrl::parse(url).is_ok() {
        fetch_git_with(repo, url, remote_name, opts)
    } else {
        fetch_http_with(repo, url, remote_name, opts)
    }
}

pub(crate) fn fetch_with<T: Transport>(
    transport: &mut T,
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
    opts: &FetchOptions,
) -> Result<FetchOutcome, RemoteError> {
    let use_v2 = wants_protocol_v2(opts, repo);
    let info_url = join_url(url, "info/refs?service=git-upload-pack");
    let mut info_headers = vec![("Accept".into(), UPLOAD_AD.into())];
    if use_v2 {
        info_headers.push(("Git-Protocol".into(), "version=2".into()));
    }
    let info = transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: info_url,
        headers: info_headers,
        body: Vec::new(),
    })?;
    require_success(&info, "info/refs")?;
    let ct = header(&info.headers, "content-type");
    // Smart clients MUST fall back to dumb when the peer returns a non-smart
    // Content-Type / dumb body (gitprotocol-http Smart Clients).
    if crate::dumb::looks_like_dumb_info_refs(ct, &info.body) {
        let ad = crate::dumb::parse_dumb_info_refs(&info.body)?;
        return crate::dumb::fetch_dumb_with(transport, repo, url, remote_name, opts, &ad);
    }
    if !content_type_is(ct, "git-upload-pack-advertisement") {
        return Err(RemoteError::Protocol(
            "info/refs was not a git-upload-pack advertisement".into(),
        ));
    }
    if use_v2 {
        if let Some(caps) = try_parse_http_v2_capabilities(&info.body, "git-upload-pack") {
            let post_url = join_url(url, "git-upload-pack");
            let mut peer = HttpV2Peer {
                transport,
                post_url,
            };
            return apply_fetch_v2(repo, remote_name, &caps, opts, &mut peer);
        }
    }
    let ad = parse_advertisement(&info.body, "git-upload-pack")?;
    apply_fetch_from_ad(
        repo,
        remote_name,
        &ad,
        opts,
        |cap_list, haves, wants, client_shallows, depth, filter| {
            let body =
                encode_fetch_request(wants, cap_list, haves, client_shallows, depth, filter)?;
            let post_url = join_url(url, "git-upload-pack");
            let posted = transport.exchange(&HttpRequest {
                method: "POST".into(),
                url: post_url,
                headers: vec![
                    ("Content-Type".into(), UPLOAD_REQ.into()),
                    ("Accept".into(), UPLOAD_RES.into()),
                ],
                body,
            })?;
            require_success(&posted, "git-upload-pack")?;
            if !content_type_is(
                header(&posted.headers, "content-type"),
                "git-upload-pack-result",
            ) {
                return Err(RemoteError::Protocol(
                    "git-upload-pack result had an unexpected content type".into(),
                ));
            }
            Ok(posted.body)
        },
    )
}

trait V2Peer {
    fn ls_refs(&mut self, req: &[u8]) -> Result<Vec<u8>, RemoteError>;
    fn fetch(&mut self, req: &[u8]) -> Result<Vec<u8>, RemoteError>;
    fn fetch_packfile_uri(&mut self, uri: &str) -> Result<Vec<u8>, RemoteError>;
}

struct HttpV2Peer<'a, T: Transport> {
    transport: &'a mut T,
    post_url: String,
}

impl<T: Transport> V2Peer for HttpV2Peer<'_, T> {
    fn ls_refs(&mut self, req: &[u8]) -> Result<Vec<u8>, RemoteError> {
        post_v2_upload_pack(self.transport, &self.post_url, req.to_vec())
    }

    fn fetch(&mut self, req: &[u8]) -> Result<Vec<u8>, RemoteError> {
        post_v2_upload_pack(self.transport, &self.post_url, req.to_vec())
    }

    fn fetch_packfile_uri(&mut self, uri: &str) -> Result<Vec<u8>, RemoteError> {
        let resp = self.transport.exchange(&HttpRequest {
            method: "GET".into(),
            url: uri.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        })?;
        require_success(&resp, "packfile-uri")?;
        Ok(resp.body)
    }
}

struct SshV2Peer<'a> {
    session: &'a mut SshSession,
}

impl V2Peer for SshV2Peer<'_> {
    fn ls_refs(&mut self, req: &[u8]) -> Result<Vec<u8>, RemoteError> {
        self.session.write_all(req)?;
        self.session.read_until_flush()
    }

    fn fetch(&mut self, req: &[u8]) -> Result<Vec<u8>, RemoteError> {
        self.session.write_all(req)?;
        self.session.close_stdin();
        self.session.read_to_end()
    }

    fn fetch_packfile_uri(&mut self, uri: &str) -> Result<Vec<u8>, RemoteError> {
        crate::http::http_get(uri).map(|resp| resp.body)
    }
}

fn post_v2_upload_pack<T: Transport>(
    transport: &mut T,
    post_url: &str,
    body: Vec<u8>,
) -> Result<Vec<u8>, RemoteError> {
    let posted = transport.exchange(&HttpRequest {
        method: "POST".into(),
        url: post_url.to_string(),
        headers: vec![
            ("Content-Type".into(), UPLOAD_REQ.into()),
            ("Accept".into(), UPLOAD_RES.into()),
            ("Git-Protocol".into(), "version=2".into()),
        ],
        body,
    })?;
    require_success(&posted, "git-upload-pack")?;
    if !content_type_is(
        header(&posted.headers, "content-type"),
        "git-upload-pack-result",
    ) {
        return Err(RemoteError::Protocol(
            "git-upload-pack result had an unexpected content type".into(),
        ));
    }
    Ok(posted.body)
}

fn wants_protocol_v2(opts: &FetchOptions, repo: &Repository) -> bool {
    if let Some(explicit) = opts.protocol_v2 {
        return explicit;
    }
    if !opts.want_refs.is_empty() || !opts.server_options.is_empty() {
        return true;
    }
    if let Ok(env) = std::env::var("ARKS_PROTOCOL_VERSION") {
        let v = env.trim();
        if v == "0" || v == "1" {
            return false;
        }
        if v == "2" {
            return true;
        }
    }
    if let Ok(env) = std::env::var("GIT_PROTOCOL") {
        if env
            .split(':')
            .any(|part| matches!(part.trim(), "version=0" | "version=1"))
        {
            return false;
        }
        if env.split(':').any(|part| part.trim() == "version=2") {
            return true;
        }
    }
    if let Some(val) = read_protocol_version_config(&repo.git_dir().join("config")) {
        let v = val.trim();
        if v == "0" || v == "1" {
            return false;
        }
        if v == "2" {
            return true;
        }
    }
    true
}

fn read_protocol_version_config(config_path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(config_path).ok()?;
    let mut in_protocol = false;
    let mut result = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            in_protocol = section.eq_ignore_ascii_case("protocol");
            continue;
        }
        if in_protocol {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case("version") {
                    result = Some(v.trim().trim_matches('"').to_string());
                }
            }
        }
    }
    result
}

fn try_parse_http_v2_capabilities(body: &[u8], expected_service: &str) -> Option<Vec<String>> {
    if let Ok((Packet::Data(payload), n)) = decode_packet(body) {
        if let Ok(text) = decode_text_line(&payload) {
            if text == format!("# service={expected_service}") {
                if let Ok((Packet::Flush, n2)) = decode_packet(&body[n..]) {
                    if let Ok((caps, _)) = parse_v2_capability_advertisement(&body[n + n2..]) {
                        return Some(caps);
                    }
                }
            }
        }
    }
    parse_v2_capability_advertisement(body)
        .ok()
        .map(|(caps, _)| caps)
}

fn v2_cap_present(caps: &[String], key: &str) -> bool {
    let prefix = format!("{key}=");
    caps.iter().any(|c| c == key || c.starts_with(&prefix))
}

fn v2_cap_value<'a>(caps: &'a [String], key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    caps.iter().find_map(|c| c.strip_prefix(&prefix))
}

fn v2_cap_has_feature(caps: &[String], key: &str, feature: &str) -> bool {
    v2_cap_value(caps, key)
        .map(|v| v.split_whitespace().any(|tok| tok == feature))
        .unwrap_or(false)
}

fn ensure_v2_object_format(
    repo: &Repository,
    caps: &[String],
) -> Result<&'static str, RemoteError> {
    let local = match repo.oid_kind() {
        arks_oid::OidKind::Sha1 => "sha1",
        arks_oid::OidKind::Sha256 => "sha256",
    };
    let remote = v2_cap_value(caps, "object-format").unwrap_or("sha1");
    if remote != local {
        return Err(RemoteError::NotImplemented(format!(
            "mixed objectFormat remotes not claimed (local {local}, remote protocol v2 object-format={remote}); use a matching extensions.objectFormat peer"
        )));
    }
    Ok(local)
}

fn apply_fetch_v2<P: V2Peer>(
    repo: &mut Repository,
    remote_name: &str,
    caps: &[String],
    opts: &FetchOptions,
    peer: &mut P,
) -> Result<FetchOutcome, RemoteError> {
    if let Some(depth) = opts.depth {
        if depth == 0 {
            return Err(RemoteError::Msg(
                "fetch --depth 0 is not a deepen request; omit --depth".into(),
            ));
        }
    }
    if let Some(filter) = opts.filter.as_deref() {
        validate_claimed_filter(filter)?;
    }
    let local_fmt = ensure_v2_object_format(repo, caps)?;
    if !opts.server_options.is_empty() && !v2_cap_present(caps, "server-option") {
        return Err(RemoteError::NotImplemented(
            "peer did not advertise server-option; cannot transmit server options".into(),
        ));
    }

    let client_shallows = read_shallow(repo.git_dir())?;
    let need_shallow_cap = opts.depth.is_some() || !client_shallows.is_empty();
    if need_shallow_cap && !v2_cap_has_feature(caps, "fetch", "shallow") {
        return Err(RemoteError::NotImplemented(
            "peer did not advertise fetch=shallow; --depth / shallow fetch not claimed against this peer"
                .into(),
        ));
    }
    if opts.filter.is_some() && !v2_cap_has_feature(caps, "fetch", "filter") {
        return Err(RemoteError::NotImplemented(
            "peer did not advertise fetch=filter; --filter partial-clone not claimed against this peer"
                .into(),
        ));
    }

    let use_ref_in_want =
        !opts.want_refs.is_empty() && v2_cap_has_feature(caps, "fetch", "ref-in-want");
    let send_agent = v2_cap_present(caps, "agent").then(|| V2_AGENT.to_string());
    let send_object_format = v2_cap_present(caps, "object-format").then(|| local_fmt.to_string());

    let mut ad = Advertisement {
        capabilities: Vec::new(),
        refs: Vec::new(),
    };
    if opts.want_oids.is_none() && !use_ref_in_want {
        let ls_req = V2LsRefsRequest {
            symrefs: true,
            peel: true,
            unborn: v2_cap_has_feature(caps, "ls-refs", "unborn"),
            ref_prefixes: Vec::new(),
            server_options: opts.server_options.clone(),
            agent: send_agent.clone(),
            object_format: send_object_format.clone(),
        };
        let ls_bytes =
            encode_v2_ls_refs(&ls_req).map_err(|e| RemoteError::Protocol(e.to_string()))?;
        let ls_resp = peer.ls_refs(&ls_bytes)?;
        let entries = parse_v2_ls_refs_response(&ls_resp).map_err(RemoteError::Protocol)?;
        for entry in entries {
            if entry.name == "HEAD" {
                if let Some(target) = entry.symref_target {
                    ad.capabilities.push(format!("symref=HEAD:{target}"));
                }
            }
            if entry.oid == "unborn" {
                continue;
            }
            let oid = Oid::from_hex(&entry.oid)
                .map_err(|e| RemoteError::Protocol(format!("ls-refs oid: {e}")))?;
            if oid.as_bytes().iter().all(|b| *b == 0) {
                continue;
            }
            ad.refs.push(AdvertisedRef {
                name: entry.name,
                oid,
            });
        }
        ensure_remote_object_format(repo, &ad)?;
    }

    let (mut head_branch, mut head_oid) = head_from_ad(&ad);
    let specs = fetch_specs_for(&repo.git_dir().join("config"), remote_name);

    let (wants, want_refs): (Vec<Oid>, Vec<String>) = if use_ref_in_want {
        (Vec::new(), opts.want_refs.clone())
    } else if let Some(extra) = &opts.want_oids {
        (extra.clone(), Vec::new())
    } else if !opts.want_refs.is_empty() {
        let mut resolved = Vec::new();
        for want_name in &opts.want_refs {
            if let Some(r) = ad.refs.iter().find(|r| &r.name == want_name) {
                if !resolved.contains(&r.oid) {
                    resolved.push(r.oid);
                }
            }
        }
        (resolved, Vec::new())
    } else {
        let mut tips = Vec::new();
        for r in &ad.refs {
            let by_spec = if specs.is_empty() {
                r.name.starts_with("refs/heads/")
            } else {
                specs
                    .iter()
                    .any(|spec| map_refspec(spec, &r.name).is_some())
            };
            let tag_wanted = opts.tags == Some(true) && r.name.starts_with("refs/tags/");
            if (by_spec || tag_wanted) && !tips.contains(&r.oid) {
                tips.push(r.oid);
            }
        }
        (tips, Vec::new())
    };

    if wants.is_empty() && want_refs.is_empty() {
        return Ok(FetchOutcome {
            updated: Vec::new(),
            head_branch,
            head_oid,
        });
    }

    let haves = if opts.want_oids.is_some() {
        Vec::new()
    } else {
        local_haves(repo)
    };
    let packfile_uris = if v2_cap_has_feature(caps, "fetch", "packfile-uris") {
        vec!["http".into(), "https".into()]
    } else {
        Vec::new()
    };
    let fetch_req = V2FetchRequest {
        wants: wants.iter().map(Oid::to_hex).collect(),
        haves: haves.iter().map(Oid::to_hex).collect(),
        want_refs,
        shallows: client_shallows.iter().map(Oid::to_hex).collect(),
        deepen: opts.depth,
        deepen_relative: false,
        deepen_since: None,
        deepen_not: Vec::new(),
        filter: opts.filter.clone(),
        packfile_uris,
        include_tag: opts.tags.is_none() && opts.want_oids.is_none() && opts.want_refs.is_empty(),
        ofs_delta: true,
        thin_pack: false,
        no_progress: true,
        done: true,
        server_options: opts.server_options.clone(),
        agent: send_agent,
        object_format: send_object_format,
    };
    let fetch_bytes =
        encode_v2_fetch(&fetch_req).map_err(|e| RemoteError::Protocol(e.to_string()))?;
    let fetch_raw = peer.fetch(&fetch_bytes)?;
    let v2_resp = parse_v2_fetch_sections(&fetch_raw).map_err(RemoteError::Protocol)?;

    let mark_promisor = opts.mark_promisor || opts.filter.is_some();
    let format = repo.object_format();
    let expected_oid_kind = repo.oid_kind();
    let mut ingested_pack = false;

    for (expected_hash, uri) in &v2_resp.packfile_uris {
        let uri_pack = peer.fetch_packfile_uri(uri)?;
        if !uri_pack.starts_with(b"PACK") {
            return Err(RemoteError::Protocol(format!(
                "packfile-uri {uri} did not return a PACK payload"
            )));
        }
        let expected_oid = Oid::from_hex(expected_hash).map_err(|e| {
            RemoteError::Protocol(format!(
                "packfile-uri {uri} has invalid checksum `{expected_hash}`: {e}"
            ))
        })?;
        if expected_oid.kind() != expected_oid_kind {
            return Err(RemoteError::Protocol(format!(
                "packfile-uri {uri} checksum format mismatch: expected {:?}, got {:?}",
                expected_oid_kind,
                expected_oid.kind()
            )));
        }
        let trailer_len = expected_oid.as_bytes().len();
        if uri_pack.len() < trailer_len
            || &uri_pack[uri_pack.len() - trailer_len..] != expected_oid.as_bytes()
        {
            return Err(RemoteError::Protocol(format!(
                "packfile-uri {uri} checksum mismatch (expected {expected_hash})"
            )));
        }
        if mark_promisor {
            repo.store_mut().mark_next_pack_promisor(true);
        }
        repo.store_mut()
            .ingest_pack_bytes(&uri_pack, format)
            .map_err(|e| RemoteError::Protocol(format!("packfile-uri pack: {e}")))?;
        ingested_pack = true;
    }

    if !v2_resp.packfile.is_empty() {
        if !v2_resp.packfile.starts_with(b"PACK") {
            return Err(RemoteError::Protocol(
                "protocol v2 packfile payload did not start with PACK".into(),
            ));
        }
        if mark_promisor {
            repo.store_mut().mark_next_pack_promisor(true);
        }
        if opts.defer_pack_disk {
            repo.store_mut()
                .ingest_pack_bytes_deferred_at(v2_resp.packfile, 0, format)
                .map_err(|e| RemoteError::Protocol(format!("pack: {e}")))?;
        } else {
            repo.store_mut()
                .ingest_pack_bytes(&v2_resp.packfile, format)
                .map_err(|e| RemoteError::Protocol(format!("pack: {e}")))?;
        }
        ingested_pack = true;
    }

    let mut update = ShallowUpdate::default();
    for hex in &v2_resp.shallow {
        let oid = Oid::from_hex(hex.trim())
            .map_err(|e| RemoteError::Protocol(format!("shallow oid: {e}")))?;
        update.shallow.push(oid);
    }
    for hex in &v2_resp.unshallow {
        let oid = Oid::from_hex(hex.trim())
            .map_err(|e| RemoteError::Protocol(format!("unshallow oid: {e}")))?;
        update.unshallow.push(oid);
    }
    if need_shallow_cap || !update.shallow.is_empty() || !update.unshallow.is_empty() {
        let next = apply_shallow_update(&client_shallows, &update.shallow, &update.unshallow);
        write_shallow(repo.git_dir(), &next)?;
    }

    if let Some(filter_spec) = opts.filter.as_deref() {
        crate::config::enable_partial_clone(repo.git_dir(), remote_name, Some(filter_spec))?;
    }

    let mut expected_tips = wants;
    for (oid_hex, refname) in &v2_resp.wanted_refs {
        let oid = Oid::from_hex(oid_hex.trim())
            .map_err(|e| RemoteError::Protocol(format!("wanted-refs oid: {e}")))?;
        if !expected_tips.contains(&oid) {
            expected_tips.push(oid);
        }
        if !ad.refs.iter().any(|r| &r.name == refname) {
            ad.refs.push(AdvertisedRef {
                name: refname.clone(),
                oid,
            });
        }
    }
    if head_branch.is_none() && !ad.refs.is_empty() {
        let (hb, ho) = head_from_ad(&ad);
        head_branch = hb;
        head_oid = ho;
    }

    if !ingested_pack {
        for oid in &expected_tips {
            let present = repo
                .store()
                .exists(oid)
                .map_err(|e| RemoteError::Msg(e.to_string()))?;
            if !present {
                return Err(RemoteError::Protocol(format!(
                    "peer sent no pack and wanted object {} is not local",
                    oid.to_hex()
                )));
            }
        }
    }

    if opts.want_oids.is_some() {
        return Ok(FetchOutcome {
            updated: Vec::new(),
            head_branch,
            head_oid,
        });
    }

    let mut updated = Vec::new();
    for r in &ad.refs {
        for spec in &specs {
            if let Some(dest) = map_refspec(spec, &r.name) {
                repo.refs_mut()
                    .update(&dest, &r.oid, None)
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
                updated.push((dest, r.oid));
                break;
            }
        }
    }
    store_fetched_tags(repo, &ad, opts.tags, &mut updated)?;
    if let Some(branch) = &head_branch {
        if let Some(rest) = branch.strip_prefix("refs/heads/") {
            let tracking = format!("refs/remotes/{remote_name}/{rest}");
            let sym = format!("refs/remotes/{remote_name}/HEAD");
            repo.refs_mut()
                .set_symbolic(&sym, &tracking)
                .map_err(|e| RemoteError::Msg(e.to_string()))?;
        }
    }
    Ok(FetchOutcome {
        updated,
        head_branch,
        head_oid,
    })
}

fn apply_fetch_from_ad<F>(
    repo: &mut Repository,
    remote_name: &str,
    ad: &Advertisement,
    opts: &FetchOptions,
    mut request_pack: F,
) -> Result<FetchOutcome, RemoteError>
where
    F: FnMut(
        &str,
        &[Oid],
        &[Oid],
        &[Oid],
        Option<u32>,
        Option<&str>,
    ) -> Result<Vec<u8>, RemoteError>,
{
    if let Some(depth) = opts.depth {
        if depth == 0 {
            return Err(RemoteError::Msg(
                "fetch --depth 0 is not a deepen request; omit --depth".into(),
            ));
        }
    }
    if let Some(filter) = opts.filter.as_deref() {
        validate_claimed_filter(filter)?;
    }
    ensure_remote_object_format(repo, ad)?;

    let (head_branch, head_oid) = head_from_ad(ad);
    let specs = fetch_specs_for(&repo.git_dir().join("config"), remote_name);
    let wants: Vec<Oid> = if let Some(extra) = &opts.want_oids {
        extra.clone()
    } else {
        // Want what the configured fetch refspecs map (git fetches only the
        // refs they name), plus every tag under `--tags`.
        let mut tips = Vec::new();
        for r in &ad.refs {
            let by_spec = if specs.is_empty() {
                r.name.starts_with("refs/heads/")
            } else {
                specs
                    .iter()
                    .any(|spec| map_refspec(spec, &r.name).is_some())
            };
            let tag_wanted = opts.tags == Some(true) && r.name.starts_with("refs/tags/");
            if (by_spec || tag_wanted) && !tips.contains(&r.oid) {
                tips.push(r.oid);
            }
        }
        tips
    };
    if wants.is_empty() {
        return Ok(FetchOutcome {
            updated: Vec::new(),
            head_branch,
            head_oid,
        });
    }

    let client_shallows = read_shallow(repo.git_dir())?;
    let need_shallow_cap = opts.depth.is_some() || !client_shallows.is_empty();
    if need_shallow_cap && !cap_advertised(&ad.capabilities, "shallow") {
        return Err(RemoteError::NotImplemented(
            "peer did not advertise shallow; --depth / shallow fetch not claimed against this peer"
                .into(),
        ));
    }
    let need_filter_cap = opts.filter.is_some();
    if need_filter_cap && !cap_advertised(&ad.capabilities, "filter") {
        return Err(RemoteError::NotImplemented(
            "peer did not advertise filter; --filter partial-clone not claimed against this peer"
                .into(),
        ));
    }

    let (mut cap_list, sideband) =
        negotiate_fetch_caps(&ad.capabilities, need_shallow_cap, need_filter_cap);
    // Auto-follow: ask the peer to add annotated tags that point into the pack.
    if opts.tags.is_none()
        && opts.want_oids.is_none()
        && cap_advertised(&ad.capabilities, "include-tag")
    {
        if !cap_list.is_empty() {
            cap_list.push(' ');
        }
        cap_list.push_str("include-tag");
    }
    let haves = if opts.want_oids.is_some() {
        Vec::new()
    } else {
        local_haves(repo)
    };
    let response_body = request_pack(
        &cap_list,
        &haves,
        &wants,
        &client_shallows,
        opts.depth,
        opts.filter.as_deref(),
    )?;

    let (pack_opt, update) = extract_pack_and_shallow(response_body, sideband)?;
    let mark_promisor = opts.mark_promisor || opts.filter.is_some();
    let mut ingested_pack = false;
    match pack_opt {
        Some((buf, pack_at)) => {
            // Keep the received pack as pack+idx (Git layout) instead of
            // exploding every object to loose — fetch/clone hot path for M14.
            // Clone defers disk via owned move; pack_at skips NAK prefix copy.
            if mark_promisor {
                repo.store_mut().mark_next_pack_promisor(true);
            }
            if opts.defer_pack_disk {
                let format = repo.object_format();
                repo.store_mut()
                    .ingest_pack_bytes_deferred_at(buf, pack_at, format)
                    .map_err(|e| RemoteError::Protocol(format!("pack: {e}")))?;
            } else {
                let format = repo.object_format();
                repo.store_mut()
                    .ingest_pack_bytes(&buf[pack_at..], format)
                    .map_err(|e| RemoteError::Protocol(format!("pack: {e}")))?;
            }
            ingested_pack = true;
        }
        None => {
            for oid in &wants {
                let present = repo
                    .store()
                    .exists(oid)
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
                if !present {
                    return Err(RemoteError::Protocol(
                        "peer sent no pack and wanted objects are not local".into(),
                    ));
                }
            }
        }
    }

    if need_shallow_cap || !update.shallow.is_empty() || !update.unshallow.is_empty() {
        let next = apply_shallow_update(&client_shallows, &update.shallow, &update.unshallow);
        write_shallow(repo.git_dir(), &next)?;
    }

    if let Some(filter_spec) = opts.filter.as_deref() {
        crate::config::enable_partial_clone(repo.git_dir(), remote_name, Some(filter_spec))?;
    }

    // Tips must resolve before refs move. After a successful pack ingest the
    // decoder already reconstructed tip OIDs into the pack cache — skip the
    // redundant exists() walk on that hot path.
    if !ingested_pack {
        for oid in &wants {
            let present = repo
                .store()
                .exists(oid)
                .map_err(|e| RemoteError::Msg(e.to_string()))?;
            if !present {
                return Err(RemoteError::Protocol(format!(
                    "missing tip object {}",
                    oid.to_hex()
                )));
            }
        }
    }

    // Demand-fetch (want_oids) only fills missing objects; do not rewrite tracking refs.
    if opts.want_oids.is_some() {
        return Ok(FetchOutcome {
            updated: Vec::new(),
            head_branch,
            head_oid,
        });
    }

    let mut updated = Vec::new();
    for r in &ad.refs {
        for spec in &specs {
            if let Some(dest) = map_refspec(spec, &r.name) {
                repo.refs_mut()
                    .update(&dest, &r.oid, None)
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
                updated.push((dest, r.oid));
                break;
            }
        }
    }
    store_fetched_tags(repo, ad, opts.tags, &mut updated)?;
    if let Some(branch) = &head_branch {
        if let Some(rest) = branch.strip_prefix("refs/heads/") {
            let tracking = format!("refs/remotes/{remote_name}/{rest}");
            let sym = format!("refs/remotes/{remote_name}/HEAD");
            repo.refs_mut()
                .set_symbolic(&sym, &tracking)
                .map_err(|e| RemoteError::Msg(e.to_string()))?;
        }
    }
    Ok(FetchOutcome {
        updated,
        head_branch,
        head_oid,
    })
}

/// Store advertised `refs/tags/*` per git-fetch TAG AUTO-FOLLOWING: with
/// `--tags` every tag, by default every tag whose object is now local (the
/// peer sent it, or it already was), never with `--no-tags`. A tag that
/// already exists locally is left alone, as git does without `--force`; a
/// configured refspec that already wrote the ref is not repeated.
fn store_fetched_tags(
    repo: &mut Repository,
    ad: &Advertisement,
    mode: Option<bool>,
    updated: &mut Vec<(String, Oid)>,
) -> Result<(), RemoteError> {
    if mode == Some(false) {
        return Ok(());
    }
    for r in &ad.refs {
        if !r.name.starts_with("refs/tags/") || updated.iter().any(|(n, _)| n == &r.name) {
            continue;
        }
        if repo.refs().resolve(&r.name).is_ok() {
            continue;
        }
        let present = repo
            .store()
            .exists(&r.oid)
            .map_err(|e| RemoteError::Msg(e.to_string()))?;
        if !present {
            continue;
        }
        repo.refs_mut()
            .update(&r.name, &r.oid, None)
            .map_err(|e| RemoteError::Msg(e.to_string()))?;
        updated.push((r.name.clone(), r.oid));
    }
    Ok(())
}

/// Claimed filter-spec gate (S1/O2 + FS4 + G6 + sparse:oid).
///
/// Claimed: `blob:none`, `tree:0`, `tree:<depth>` (non-neg int), `blob:limit=<n>`
/// (`n` bytes, optional `k`/`m`/`g` suffix), `object:type=(blob|tree|commit|tag)`,
/// `sparse:oid=<hex>` (40/64-char OID of a sparse-checkout blob), and `combine:`
/// of already-Claimed children joined by `+`. Multi-`--filter` remains refuse.
/// Cite: git-rev-list `--filter`.
pub fn validate_claimed_filter(spec: &str) -> Result<(), RemoteError> {
    validate_claimed_filter_inner(spec, 0)
}

fn validate_claimed_filter_inner(spec: &str, depth: u8) -> Result<(), RemoteError> {
    if depth > 8 {
        return Err(RemoteError::NotImplemented(
            "clone/fetch --filter=combine: nesting too deep".into(),
        ));
    }
    if spec == "blob:none" || spec == "tree:0" {
        return Ok(());
    }
    if let Some(rest) = spec.strip_prefix("tree:") {
        if rest.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty() {
            return Ok(());
        }
    }
    if let Some(rest) = spec.strip_prefix("blob:limit=") {
        if parse_blob_limit(rest).is_some() {
            return Ok(());
        }
    }
    if let Some("blob" | "tree" | "commit" | "tag") = spec.strip_prefix("object:type=") {
        return Ok(());
    }
    if let Some(rest) = spec.strip_prefix("sparse:oid=") {
        // Hex OID of the sparse-checkout blob (sha1 40 / sha256 64). Blob-ish
        // names beyond raw hex remain refuse (peer resolves object id).
        if (rest.len() == 40 || rest.len() == 64)
            && rest.chars().all(|c| c.is_ascii_hexdigit())
            && Oid::from_hex(rest).is_ok()
        {
            return Ok(());
        }
        return Err(RemoteError::NotImplemented(
            "clone/fetch --filter=sparse:oid=<hex> requires a 40- or 64-char object id".into(),
        ));
    }
    if let Some(rest) = spec.strip_prefix("combine:") {
        if rest.is_empty() {
            return Err(RemoteError::NotImplemented(
                "clone/fetch --filter=combine: requires claimed children".into(),
            ));
        }
        for part in rest.split('+') {
            validate_claimed_filter_inner(part, depth + 1)?;
        }
        return Ok(());
    }
    Err(RemoteError::NotImplemented(format!(
        "clone/fetch --filter={spec} not claimed; claimed: blob:none, tree:0, tree:<depth>, blob:limit=<n>, object:type=<blob|tree|commit|tag>, sparse:oid=<hex>, combine:<claimed>+…"
    )))
}

fn parse_blob_limit(raw: &str) -> Option<u64> {
    if raw.is_empty() {
        return None;
    }
    let (num, mul) = match raw.as_bytes().last().map(|b| b.to_ascii_lowercase()) {
        Some(b @ (b'k' | b'm' | b'g')) => {
            let n = raw[..raw.len() - 1].parse::<u64>().ok()?;
            let m = match b {
                b'k' => 1024u64,
                b'm' => 1024 * 1024,
                b'g' => 1024 * 1024 * 1024,
                _ => 1,
            };
            (n, m)
        }
        _ => (raw.parse::<u64>().ok()?, 1),
    };
    num.checked_mul(mul)
}

fn head_from_ad(ad: &Advertisement) -> (Option<String>, Option<Oid>) {
    if let Some(target) = symref_target(&ad.capabilities, "HEAD") {
        let oid = ad.refs.iter().find(|r| r.name == target).map(|r| r.oid);
        return (Some(target), oid);
    }
    if let Some(r) = ad
        .refs
        .iter()
        .find(|r| r.name == "refs/heads/main")
        .or_else(|| ad.refs.iter().find(|r| r.name.starts_with("refs/heads/")))
    {
        return (Some(r.name.clone()), Some(r.oid));
    }
    (None, None)
}

fn negotiate_fetch_caps(
    advertised: &[String],
    want_shallow: bool,
    want_filter: bool,
) -> (String, bool) {
    let mut caps = Vec::new();
    if cap_advertised(advertised, "ofs-delta") {
        caps.push("ofs-delta");
    }
    // Skip side-band / side-band-64k: progress is unused (no-progress) and a raw
    // PACK after NAK avoids pkt-line demux copies on J-CLONE-LOCAL. Stock
    // http-backend and MemoryPeer/arks-server emit contiguous pack when omitted.
    let sideband = false;
    if cap_advertised(advertised, "no-progress") {
        caps.push("no-progress");
    }
    if want_shallow && cap_advertised(advertised, "shallow") {
        caps.push("shallow");
    }
    if want_filter && cap_advertised(advertised, "filter") {
        caps.push("filter");
    }
    if cap_advertised(advertised, "agent") {
        caps.push("agent=arks/0.0.0");
    }
    (caps.join(" "), sideband)
}

fn local_haves(repo: &Repository) -> Vec<Oid> {
    let Ok(refs) = repo.refs().list_refs("") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (_name, oid) in refs {
        if !seen.insert(oid) {
            continue;
        }
        if repo.store().exists(&oid).unwrap_or(false) {
            out.push(oid);
        }
        if out.len() == 32 {
            break;
        }
    }
    out
}

fn encode_fetch_request(
    wants: &[Oid],
    caps: &str,
    haves: &[Oid],
    client_shallows: &[Oid],
    depth: Option<u32>,
    filter: Option<&str>,
) -> Result<Vec<u8>, RemoteError> {
    let mut body = Vec::new();
    for (i, oid) in wants.iter().enumerate() {
        let line = if i == 0 && !caps.is_empty() {
            format!("want {} {caps}", oid.to_hex())
        } else {
            format!("want {}", oid.to_hex())
        };
        body.extend(encode_text_line(&line).map_err(|e| RemoteError::Protocol(e.to_string()))?);
    }
    for oid in client_shallows {
        body.extend(
            encode_text_line(&format!("shallow {}", oid.to_hex()))
                .map_err(|e| RemoteError::Protocol(e.to_string()))?,
        );
    }
    if let Some(depth) = depth {
        body.extend(
            encode_text_line(&format!("deepen {depth}"))
                .map_err(|e| RemoteError::Protocol(e.to_string()))?,
        );
    }
    if let Some(spec) = filter {
        body.extend(
            encode_text_line(&format!("filter {spec}"))
                .map_err(|e| RemoteError::Protocol(e.to_string()))?,
        );
    }
    body.extend(encode_packet(&Packet::Flush).map_err(|e| RemoteError::Protocol(e.to_string()))?);
    for oid in haves {
        if wants.contains(oid) {
            body.extend(
                encode_text_line(&format!("have {}", oid.to_hex()))
                    .map_err(|e| RemoteError::Protocol(e.to_string()))?,
            );
        }
    }
    body.extend(encode_text_line("done").map_err(|e| RemoteError::Protocol(e.to_string()))?);
    Ok(body)
}

/// Demux a v1 upload-pack result, collecting optional shallow-update lines.
///
/// With side-band, band 1 is pack data, band 2 is progress, band 3 is fatal.
/// Without side-band, pkt-line `NAK`/`ACK` is followed by a raw pack.
/// `None` pack means the peer finished negotiation without a pack (already up to date).
#[allow(dead_code)]
pub(crate) fn extract_pack(body: Vec<u8>, sideband: bool) -> Result<Option<Vec<u8>>, RemoteError> {
    let (pack, _) = extract_pack_and_shallow(body, sideband)?;
    Ok(pack.map(|(buf, at)| if at == 0 { buf } else { buf[at..].to_vec() }))
}

/// Returns `(buf, pack_at)` where `buf[pack_at..]` is the raw PACK (or a
/// side-band-demuxed pack with `pack_at == 0`).
fn extract_pack_and_shallow(
    body: Vec<u8>,
    sideband: bool,
) -> Result<(PackBufAt, ShallowUpdate), RemoteError> {
    let mut offset = 0;
    // Side-band demux still accumulates; raw PACK keeps offset into `body`.
    let mut pack = Vec::new();
    let mut saw_status = false;
    let mut update = ShallowUpdate::default();
    let mut raw_pack_at: Option<usize> = None;
    while offset < body.len() {
        if !sideband && body[offset..].starts_with(b"PACK") {
            raw_pack_at = Some(offset);
            break;
        }
        if body.len() - offset < 4 {
            break;
        }
        let (packet, n) = match decode_packet(&body[offset..]) {
            Ok(v) => v,
            Err(_) if !pack.is_empty() => break,
            Err(e) => return Err(RemoteError::Protocol(e.to_string())),
        };
        offset += n;
        match packet {
            Packet::Flush => {
                if saw_status || !pack.is_empty() {
                    break;
                }
            }
            Packet::Data(payload) => {
                if payload.is_empty() {
                    continue;
                }
                if sideband && matches!(payload[0], 1..=3) {
                    match payload[0] {
                        1 => pack.extend_from_slice(&payload[1..]),
                        2 => {}
                        3 => {
                            let msg = String::from_utf8_lossy(&payload[1..]);
                            return Err(RemoteError::Protocol(format!("remote: {msg}")));
                        }
                        _ => {}
                    }
                    saw_status = true;
                } else {
                    let text = decode_text_line(&payload).unwrap_or_default();
                    if text.starts_with("ERR ") || text.starts_with("error") {
                        return Err(RemoteError::Protocol(text));
                    }
                    if let Some(hex) = text.strip_prefix("shallow ") {
                        let oid = Oid::from_hex(hex.trim())
                            .map_err(|e| RemoteError::Protocol(format!("shallow oid: {e}")))?;
                        update.shallow.push(oid);
                        continue;
                    }
                    if let Some(hex) = text.strip_prefix("unshallow ") {
                        let oid = Oid::from_hex(hex.trim())
                            .map_err(|e| RemoteError::Protocol(format!("unshallow oid: {e}")))?;
                        update.unshallow.push(oid);
                        continue;
                    }
                    if text.starts_with("NAK")
                        || text.starts_with("ACK")
                        || matches!(
                            text.trim(),
                            "acknowledgments"
                                | "shallow-info"
                                | "wanted-refs"
                                | "packfile"
                                | "ready"
                        )
                    {
                        saw_status = true;
                    }
                }
            }
            Packet::Delim => {
                // Protocol v2 section delimiter (acknowledgments / shallow-info / wanted-refs / packfile).
                saw_status = true;
            }
            Packet::ResponseEnd => {
                // Protocol v2 end-of-response packet.
                saw_status = true;
                break;
            }
        }
    }
    let extracted = if let Some(at) = raw_pack_at {
        if at >= body.len() || !body[at..].starts_with(b"PACK") {
            return Err(RemoteError::Protocol(
                "demultiplexed payload is not a pack".into(),
            ));
        }
        Some((body, at))
    } else if pack.is_empty() {
        if saw_status {
            None
        } else {
            return Err(RemoteError::Protocol(
                "upload-pack response did not contain a pack".into(),
            ));
        }
    } else if !pack.starts_with(b"PACK") {
        return Err(RemoteError::Protocol(
            "demultiplexed payload is not a pack".into(),
        ));
    } else {
        Some((pack, 0))
    };
    Ok((extracted, update))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn sideband_pack(pack: &[u8]) -> Result<Vec<u8>, RemoteError> {
    let mut out = encode_text_line("NAK").map_err(|e| RemoteError::Protocol(e.to_string()))?;
    // gitprotocol-common max data is 65516; one byte is the sideband designator.
    const CHUNK: usize = 65_515;
    for chunk in pack.chunks(CHUNK) {
        let mut payload = Vec::with_capacity(1 + chunk.len());
        payload.push(1);
        payload.extend_from_slice(chunk);
        out.extend(
            encode_packet(&Packet::Data(payload))
                .map_err(|e| RemoteError::Protocol(e.to_string()))?,
        );
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| RemoteError::Protocol(e.to_string()))?);
    Ok(out)
}

#[cfg(test)]
mod shallow_wire_tests {
    use super::*;
    use arks_protocol::encode_text_line;

    #[test]
    fn encode_includes_deepen_and_shallow_cap() {
        let oid = Oid::from_hex("0123456789abcdef0123456789abcdef01234567").unwrap();
        let body =
            encode_fetch_request(&[oid], "ofs-delta shallow", &[], &[], Some(1), None).unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("want 0123456789abcdef0123456789abcdef01234567 ofs-delta shallow"));
        assert!(text.contains("deepen 1"));
    }

    #[test]
    fn extract_parses_shallow_before_nak() {
        let tip = Oid::from_hex("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let mut body = encode_text_line(&format!("shallow {}", tip.to_hex())).unwrap();
        body.extend(encode_packet(&Packet::Flush).unwrap());
        body.extend(encode_text_line("NAK").unwrap());
        let mut pack = b"PACK".to_vec();
        pack.extend_from_slice(&[0u8; 8]);
        body.extend_from_slice(&pack);
        let (got, update) = extract_pack_and_shallow(body, false).unwrap();
        assert_eq!(update.shallow, vec![tip]);
        let (buf, at) = got.unwrap();
        assert!(buf[at..].starts_with(b"PACK"));
    }

    #[test]
    fn extract_parses_protocol_v2_fetch_packfile_response() {
        let mut body = encode_text_line("acknowledgments").unwrap();
        body.extend(encode_text_line("ready").unwrap());
        body.extend(encode_packet(&Packet::Delim).unwrap());
        body.extend(encode_text_line("packfile").unwrap());
        let mut sb = vec![1u8];
        sb.extend_from_slice(b"PACK\x00\x00\x00\x02\x00\x00\x00\x00");
        body.extend(encode_packet(&Packet::Data(sb)).unwrap());
        body.extend(encode_packet(&Packet::ResponseEnd).unwrap());
        let (got, update) = extract_pack_and_shallow(body, true).unwrap();
        assert!(update.shallow.is_empty());
        let (buf, at) = got.unwrap();
        assert!(buf[at..].starts_with(b"PACK"));
    }
}

#[cfg(test)]
mod protocol_v2_tests {
    use super::*;
    use crate::transport::HttpResponse;
    use arks_object::{ObjectKind, RawObject};
    use arks_pack::PackWriter;
    use arks_protocol::encode_v2_capability_advertisement;
    use std::collections::VecDeque;

    struct ScriptTransport {
        responses: VecDeque<HttpResponse>,
        requests: Vec<HttpRequest>,
    }

    impl ScriptTransport {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: responses.into(),
                requests: Vec::new(),
            }
        }
    }

    impl Transport for ScriptTransport {
        fn exchange(&mut self, request: &HttpRequest) -> Result<HttpResponse, RemoteError> {
            self.requests.push(request.clone());
            self.responses
                .pop_front()
                .ok_or_else(|| RemoteError::Http("unexpected extra request".into()))
        }
    }

    fn make_single_commit_pack() -> (Oid, Vec<u8>) {
        let fmt = arks_store::ObjectFormat::Sha1;
        let blob = RawObject {
            kind: ObjectKind::Blob,
            payload: b"v2 hello\n".to_vec(),
        };
        let blob_oid = blob.oid(fmt).unwrap();
        let mut tree_payload = Vec::new();
        tree_payload.extend_from_slice(b"100644 README\0");
        tree_payload.extend_from_slice(blob_oid.as_bytes());
        let tree = RawObject {
            kind: ObjectKind::Tree,
            payload: tree_payload,
        };
        let tree_oid = tree.oid(fmt).unwrap();
        let commit_payload = format!(
            "tree {}\nauthor A <a@example.com> 1700000000 +0000\ncommitter A <a@example.com> 1700000000 +0000\n\nv2 init\n",
            tree_oid.to_hex()
        )
        .into_bytes();
        let commit = RawObject {
            kind: ObjectKind::Commit,
            payload: commit_payload,
        };
        let commit_oid = commit.oid(fmt).unwrap();
        let mut writer = PackWriter::new(fmt, 3, None);
        writer
            .add_full(commit_oid, commit.kind, &commit.payload)
            .unwrap();
        writer.add_full(tree_oid, tree.kind, &tree.payload).unwrap();
        writer.add_full(blob_oid, blob.kind, &blob.payload).unwrap();
        let pack = writer.finish().pack;
        (commit_oid, pack)
    }

    fn v2_http_ad(caps: &[&str]) -> Vec<u8> {
        let mut out = encode_text_line("# service=git-upload-pack").unwrap();
        out.extend(encode_packet(&Packet::Flush).unwrap());
        out.extend(encode_v2_capability_advertisement(caps).unwrap());
        out
    }

    fn sideband_v2_pack(pack: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in pack.chunks(32_000) {
            let mut sb = Vec::with_capacity(1 + chunk.len());
            sb.push(1);
            sb.extend_from_slice(chunk);
            out.extend(encode_packet(&Packet::Data(sb)).unwrap());
        }
        out
    }

    #[test]
    fn http_v2_fetch_supports_want_ref_shallow_packfile_uris_and_server_option() {
        let (commit_oid, pack) = make_single_commit_pack();
        let trailer_hex: String = pack[pack.len() - 20..]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let ad_body = v2_http_ad(&[
            "ls-refs=unborn",
            "fetch=shallow filter ref-in-want packfile-uris ofs-delta",
            "object-info",
            "server-option",
            "object-format=sha1",
        ]);
        let mut fetch_body = encode_text_line("shallow-info").unwrap();
        fetch_body.extend(encode_text_line(&format!("shallow {}", commit_oid.to_hex())).unwrap());
        fetch_body.extend(encode_packet(&Packet::Delim).unwrap());
        fetch_body.extend(encode_text_line("wanted-refs").unwrap());
        fetch_body
            .extend(encode_text_line(&format!("{} refs/heads/main", commit_oid.to_hex())).unwrap());
        fetch_body.extend(encode_packet(&Packet::Delim).unwrap());
        fetch_body.extend(encode_text_line("packfile-uris").unwrap());
        fetch_body
            .extend(encode_text_line(&format!("{trailer_hex} http://cdn.test/base.pack")).unwrap());
        fetch_body.extend(encode_packet(&Packet::Delim).unwrap());
        fetch_body.extend(encode_text_line("packfile").unwrap());
        let empty_pack = PackWriter::new(arks_store::ObjectFormat::Sha1, 0, None)
            .finish()
            .pack;
        fetch_body.extend(sideband_v2_pack(&empty_pack));
        fetch_body.extend(encode_packet(&Packet::Flush).unwrap());

        let mut transport = ScriptTransport::new(vec![
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), UPLOAD_AD.into())],
                body: ad_body,
            },
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), UPLOAD_RES.into())],
                body: fetch_body,
            },
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/octet-stream".into())],
                body: pack,
            },
        ]);

        let tmp = tempfile::TempDir::new().unwrap();
        let git = tmp.path().join(".git");
        std::fs::create_dir_all(git.join("objects")).unwrap();
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let mut repo = Repository::open(git).unwrap();
        crate::config::add_remote(
            &repo.git_dir().join("config"),
            "origin",
            "http://v2.test/r.git",
        )
        .unwrap();
        let opts = FetchOptions {
            depth: Some(1),
            want_refs: vec!["refs/heads/main".into()],
            server_options: vec!["trace=1".into()],
            protocol_v2: Some(true),
            ..FetchOptions::default()
        };
        let outcome = fetch_with(
            &mut transport,
            &mut repo,
            "http://v2.test/r.git",
            "origin",
            &opts,
        )
        .unwrap();
        assert_eq!(outcome.head_oid, Some(commit_oid));
        assert_eq!(
            repo.refs().resolve("refs/remotes/origin/main").unwrap(),
            commit_oid
        );
        assert_eq!(read_shallow(repo.git_dir()).unwrap(), vec![commit_oid]);
        assert!(repo.store().exists(&commit_oid).unwrap());
        // Skipped ls-refs thanks to ref-in-want: GET info/refs, POST fetch, GET packfile-uri.
        assert_eq!(transport.requests.len(), 3);
        let post_body = String::from_utf8_lossy(&transport.requests[1].body);
        assert!(post_body.contains("server-option=trace=1"));
        assert!(post_body.contains("want-ref refs/heads/main"));
        assert!(post_body.contains("packfile-uris http,https"));
        assert!(post_body.contains("deepen 1"));
    }

    #[test]
    fn http_v2_object_info_parses_sizes() {
        let oid = Oid::from_hex("0123456789abcdef0123456789abcdef01234567").unwrap();
        let ad_body = v2_http_ad(&["ls-refs", "fetch=ofs-delta", "object-info"]);
        let mut info_resp = encode_text_line("size").unwrap();
        info_resp.extend(encode_text_line(&format!("{} 42", oid.to_hex())).unwrap());
        info_resp.extend(encode_packet(&Packet::Flush).unwrap());
        let mut transport = ScriptTransport::new(vec![
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), UPLOAD_AD.into())],
                body: ad_body,
            },
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), UPLOAD_RES.into())],
                body: info_resp,
            },
        ]);
        let entries =
            fetch_object_info_v2_with(&mut transport, "http://v2.test/r.git", &[oid]).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].oid, oid.to_hex());
        assert_eq!(entries[0].size, 42);
        let obj_info_body = String::from_utf8_lossy(&transport.requests[1].body);
        assert!(!obj_info_body.contains("agent="));
        assert!(!obj_info_body.contains("object-format="));
    }

    #[test]
    fn http_v2_fetch_gates_unadvertised_caps_and_rejects_bad_packfile_uri_hash() {
        let (commit_oid, pack) = make_single_commit_pack();

        let make_repo = || {
            let tmp = tempfile::TempDir::new().unwrap();
            let git = tmp.path().join(".git");
            std::fs::create_dir_all(git.join("objects")).unwrap();
            std::fs::create_dir_all(git.join("refs/heads")).unwrap();
            std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
            std::fs::write(
                git.join("config"),
                b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
            )
            .unwrap();
            let repo = Repository::open(git).unwrap();
            crate::config::add_remote(
                &repo.git_dir().join("config"),
                "origin",
                "http://v2.test/r.git",
            )
            .unwrap();
            (tmp, repo)
        };

        // 1. Server omits `agent` and `object-format` caps -> client MUST NOT send them,
        //    and MUST send `ofs-delta` on v2 fetch.
        let ad_no_agent_fmt = v2_http_ad(&["ls-refs", "fetch=shallow"]);
        let mut ls_body =
            encode_text_line(&format!("{} refs/heads/main", commit_oid.to_hex())).unwrap();
        ls_body.extend(encode_packet(&Packet::Flush).unwrap());
        let mut fetch_ok = encode_text_line("packfile").unwrap();
        fetch_ok.extend(sideband_v2_pack(&pack));
        fetch_ok.extend(encode_packet(&Packet::Flush).unwrap());

        let mut transport = ScriptTransport::new(vec![
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), UPLOAD_AD.into())],
                body: ad_no_agent_fmt,
            },
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), UPLOAD_RES.into())],
                body: ls_body,
            },
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), UPLOAD_RES.into())],
                body: fetch_ok,
            },
        ]);
        let (_tmp1, mut repo1) = make_repo();
        let opts = FetchOptions {
            protocol_v2: Some(true),
            ..FetchOptions::default()
        };
        fetch_with(
            &mut transport,
            &mut repo1,
            "http://v2.test/r.git",
            "origin",
            &opts,
        )
        .unwrap();
        let ls_req_s = String::from_utf8_lossy(&transport.requests[1].body);
        assert!(
            !ls_req_s.contains("agent="),
            "ls-refs must omit unadvertised agent: {ls_req_s}"
        );
        assert!(
            !ls_req_s.contains("object-format="),
            "ls-refs must omit unadvertised object-format: {ls_req_s}"
        );
        let fetch_req_s = String::from_utf8_lossy(&transport.requests[2].body);
        assert!(
            !fetch_req_s.contains("agent="),
            "fetch must omit unadvertised agent: {fetch_req_s}"
        );
        assert!(
            !fetch_req_s.contains("object-format="),
            "fetch must omit unadvertised object-format: {fetch_req_s}"
        );
        assert!(
            fetch_req_s.contains("ofs-delta"),
            "fetch must send ofs-delta: {fetch_req_s}"
        );

        // 2. Malformed or wrong-OidKind packfile-uri checksum MUST fail closed with RemoteError::Protocol.
        for bad_hash in [
            "not-a-valid-hex-hash",
            // Valid 64-hex SHA-256 OID against a SHA-1 repository.
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            let ad_uri = v2_http_ad(&["ls-refs", "fetch=ref-in-want packfile-uris"]);
            let mut fetch_bad = encode_text_line("wanted-refs").unwrap();
            fetch_bad.extend(
                encode_text_line(&format!("{} refs/heads/main", commit_oid.to_hex())).unwrap(),
            );
            fetch_bad.extend(encode_packet(&Packet::Delim).unwrap());
            fetch_bad.extend(encode_text_line("packfile-uris").unwrap());
            fetch_bad
                .extend(encode_text_line(&format!("{bad_hash} http://cdn.test/bad.pack")).unwrap());
            fetch_bad.extend(encode_packet(&Packet::Delim).unwrap());
            fetch_bad.extend(encode_text_line("packfile").unwrap());
            fetch_bad.extend(encode_packet(&Packet::Flush).unwrap());

            let mut tr = ScriptTransport::new(vec![
                HttpResponse {
                    status: 200,
                    headers: vec![("content-type".into(), UPLOAD_AD.into())],
                    body: ad_uri,
                },
                HttpResponse {
                    status: 200,
                    headers: vec![("content-type".into(), UPLOAD_RES.into())],
                    body: fetch_bad,
                },
                HttpResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "application/octet-stream".into())],
                    body: pack.clone(),
                },
            ]);
            let (_tmp2, mut repo2) = make_repo();
            let err = fetch_with(
                &mut tr,
                &mut repo2,
                "http://v2.test/r.git",
                "origin",
                &FetchOptions {
                    want_refs: vec!["refs/heads/main".into()],
                    protocol_v2: Some(true),
                    ..FetchOptions::default()
                },
            )
            .expect_err("bad packfile-uri checksum must fail closed");
            assert!(
                matches!(err, RemoteError::Protocol(_)),
                "expected RemoteError::Protocol for `{bad_hash}`, got {err:?}"
            );
        }
    }
}
