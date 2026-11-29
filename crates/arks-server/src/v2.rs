//! Protocol v2 server subset: capability advertisement, `ls-refs`, `fetch`.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-v2>
//! Claimed commands only — never invent capabilities ([[sot:root/arks-server]]).

use crate::error::ServerError;
use crate::fabric::list_fabric_drafts;
use crate::push_onto::normalize_target_ref;
use crate::walk::collect_closure;
use arks_kinetic::{KineticDag, KineticStore};
use arks_oid::Oid;
use arks_pack::EncodedPack;
use arks_protocol::{
    KINETIC_V1_CAPABILITY, KINETIC_V1_COMMAND, KineticV1Request, Packet, decode_kinetic_v1_args,
    decode_packet, decode_text_line, encode_kinetic_v1_response, encode_packet, encode_text_line,
    encode_v2_capability_advertisement,
};
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;

/// Capability lines advertised for v2 (commands + agent + optional Kinetic extension).
pub fn v2_capability_lines() -> Vec<String> {
    // gitprotocol-v2: command features as `fetch=<feature>…` (SP-separated values).
    // G3 / NET-006 server: advertise `bundle-uri` (command handled below).
    // Wave 4 (arks v2.0): advertise `arks-kinetic-v1` (ignored by stock Git clients).
    // Cite: https://git-scm.com/docs/gitprotocol-v2#_bundle_uri
    vec![
        "ls-refs".into(),
        "fetch=ofs-delta".into(),
        "bundle-uri".into(),
        KINETIC_V1_CAPABILITY.into(),
        "agent=arks/2.0.0".into(),
        "object-format=sha1".into(),
    ]
}

pub fn v2_capability_advertisement() -> Result<Vec<u8>, ServerError> {
    encode_v2_capability_advertisement(&v2_capability_lines())
        .map_err(|e| ServerError::Protocol(e.to_string()))
}

/// Handle a v2 command request body (after capability advertisement).
///
/// HTTP (stateless): append response-end-pkt after **fetch** only. Stock Git
/// `ls-refs` over HTTP (2.39+) errors on response-end immediately after the
/// listing flush (`unexpected response end packet`); Content-Length close is
/// enough for that RPC. Cite: gitprotocol-v2 Packet-Line Framing.
pub fn handle_v2_request(
    repo: &Repository,
    body: &[u8],
    stateless: bool,
) -> Result<Vec<u8>, ServerError> {
    let (command, args) = parse_command_request(body)?;
    let out = match command.as_str() {
        "ls-refs" => ls_refs(repo, &args)?,
        "fetch" => fetch_v2(repo, &args)?,
        "bundle-uri" => bundle_uri_command(repo)?,
        KINETIC_V1_COMMAND => kinetic_v1_command(repo, &args)?,
        other => {
            return Err(ServerError::Protocol(format!(
                "unknown or unclaimed v2 command: {other}"
            )));
        }
    };
    // Do not append response-end-pkt: stock Git remote-curl (2.39+) surfaces
    // `unexpected response end packet` for our claimed ls-refs/fetch subset when
    // 0002 follows the command flush. HTTP Content-Length end is sufficient.
    let _ = stateless;
    Ok(out)
}

fn parse_command_request(body: &[u8]) -> Result<(String, Vec<String>), ServerError> {
    let mut offset = 0;
    let mut command = None;
    let mut caps_done = false;
    let mut args = Vec::new();
    while offset < body.len() {
        let (packet, n) =
            decode_packet(&body[offset..]).map_err(|e| ServerError::Protocol(e.to_string()))?;
        offset += n;
        match packet {
            Packet::Flush => break,
            Packet::Delim => {
                caps_done = true;
            }
            Packet::Data(payload) => {
                let text =
                    decode_text_line(&payload).map_err(|e| ServerError::Protocol(e.to_string()))?;
                if command.is_none() {
                    if let Some(rest) = text.strip_prefix("command=") {
                        command = Some(rest.to_string());
                        continue;
                    }
                    return Err(ServerError::Protocol("v2 request missing command=".into()));
                }
                if !caps_done {
                    continue;
                }
                args.push(text);
            }
            Packet::ResponseEnd => break,
        }
    }
    let command =
        command.ok_or_else(|| ServerError::Protocol("v2 request missing command".into()))?;
    Ok((command, args))
}

fn ls_refs(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let mut want_symrefs = false;
    let mut prefixes: Vec<String> = Vec::new();
    for a in args {
        if a == "symrefs" {
            want_symrefs = true;
        } else if let Some(p) = a.strip_prefix("ref-prefix ") {
            prefixes.push(p.to_string());
        }
    }

    let mut refs = repo
        .refs()
        .list_refs("refs/")
        .map_err(|e| ServerError::Msg(e.to_string()))?;
    refs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::new();
    match repo.head_target() {
        Ok(RefTarget::Symbolic(target)) => {
            if let Ok(oid) = repo.refs().resolve("HEAD") {
                let mut line = format!("{} HEAD", oid.to_hex());
                if want_symrefs {
                    line.push_str(&format!(" symref-target:{target}"));
                }
                out.extend(
                    encode_text_line(&line).map_err(|e| ServerError::Protocol(e.to_string()))?,
                );
            }
        }
        Ok(RefTarget::Direct(oid)) => {
            out.extend(
                encode_text_line(&format!("{} HEAD", oid.to_hex()))
                    .map_err(|e| ServerError::Protocol(e.to_string()))?,
            );
        }
        Err(_) => {}
    }
    for (name, oid) in refs {
        if !prefixes.is_empty() && !prefixes.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        out.extend(
            encode_text_line(&format!("{} {name}", oid.to_hex()))
                .map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    Ok(out)
}

/// Protocol v2 `bundle-uri` command — key=value pkt-lines then flush.
///
/// Config: `ARKS_BUNDLE_URI` (comma-separated http(s)/path URIs) and/or
/// `$GIT_DIR/config` keys `bundle.<id>.uri`. Empty config still returns
/// `bundle.version=1` so advertise honesty stays Claimable without inventing CDN SLOs.
fn bundle_uri_command(repo: &Repository) -> Result<Vec<u8>, ServerError> {
    let mut out =
        encode_text_line("bundle.version=1").map_err(|e| ServerError::Protocol(e.to_string()))?;
    out.extend(
        encode_text_line("bundle.mode=all").map_err(|e| ServerError::Protocol(e.to_string()))?,
    );
    let mut n = 0usize;
    if let Ok(env) = std::env::var("ARKS_BUNDLE_URI") {
        for uri in env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            n += 1;
            let line = format!("bundle.seed{n}.uri={uri}");
            out.extend(encode_text_line(&line).map_err(|e| ServerError::Protocol(e.to_string()))?);
        }
    }
    // Optional file: one URI per line under $GIT_DIR/arks-bundle-uris (ops/config).
    let list = repo.git_dir().join("arks-bundle-uris");
    if list.is_file() {
        let text = std::fs::read_to_string(&list).map_err(|e| ServerError::Msg(e.to_string()))?;
        for uri in text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            n += 1;
            let line = format!("bundle.seed{n}.uri={uri}");
            out.extend(encode_text_line(&line).map_err(|e| ServerError::Protocol(e.to_string()))?);
        }
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    Ok(out)
}

fn fetch_v2(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let mut wants = Vec::new();
    let mut done = false;
    for a in args {
        if let Some(hex) = a.strip_prefix("want ") {
            let oid = Oid::from_hex(hex.trim())
                .map_err(|e| ServerError::Protocol(format!("want oid: {e}")))?;
            if !wants.contains(&oid) {
                wants.push(oid);
            }
        } else if a == "done" {
            done = true;
        }
    }
    if wants.is_empty() {
        return Err(ServerError::Protocol("fetch without want".into()));
    }
    if !done {
        // Ask client to continue / send done — acknowledgments section + flush.
        let mut out = encode_text_line("acknowledgments")
            .map_err(|e| ServerError::Protocol(e.to_string()))?;
        out.extend(encode_text_line("NAK").map_err(|e| ServerError::Protocol(e.to_string()))?);
        out.extend(
            encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
        return Ok(out);
    }

    let get = |oid: &Oid| match repo.store().get(oid) {
        Ok(obj) => Ok(Some(obj)),
        Err(arks_store::StoreError::NotFound(_)) => Ok(None),
        Err(e) => Err(ServerError::Msg(e.to_string())),
    };
    let objects = collect_closure(&wants, get)?;
    let pack = EncodedPack::from_undeltified(repo.object_format(), &objects)
        .map_err(|e| ServerError::Protocol(format!("pack encode: {e}")))?;

    // done was sent → omit acknowledgments; send packfile section only.
    let mut out = encode_text_line("packfile").map_err(|e| ServerError::Protocol(e.to_string()))?;
    const CHUNK: usize = 65_515;
    for chunk in pack.pack.chunks(CHUNK) {
        let mut payload = Vec::with_capacity(1 + chunk.len());
        payload.push(1);
        payload.extend_from_slice(chunk);
        out.extend(
            encode_packet(&Packet::Data(payload))
                .map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    Ok(out)
}

/// Protocol v2 `command=arks-kinetic-v1` handler:
/// - `op=dag-segments` -> compact linear `K-DAG` segment headers for lazy monorepo sync
/// - `op=envelopes` -> serialized `KineticEnvelope` JSON records for requested commit OIDs
/// - `op=fabric-lookup` -> Commit Fabric mirrored draft locations
/// - `op=push-onto-info` -> live target ref tip & HTTP endpoint metadata
fn kinetic_v1_command(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let req = decode_kinetic_v1_args(args).map_err(|e| ServerError::Protocol(e.to_string()))?;
    let mut lines = Vec::new();
    match req {
        KineticV1Request::DagSegments { max_segments } => {
            let mut heads: Vec<Oid> = repo
                .refs()
                .list_refs("refs/")
                .unwrap_or_default()
                .into_iter()
                .map(|(_, oid)| oid)
                .collect();
            if let Ok(h) = repo.refs().resolve("HEAD") {
                heads.push(h);
            }
            let dag = KineticDag::build_from_repo(repo, &heads)
                .map_err(|e| ServerError::Msg(e.to_string()))?;
            let segments = dag.linear_segments();
            let limit = max_segments.unwrap_or(segments.len());
            lines.push(format!("commits={}", dag.len()));
            lines.push(format!("segments_total={}", segments.len()));
            for seg in segments.into_iter().take(limit) {
                let json =
                    serde_json::to_string(&seg).map_err(|e| ServerError::Msg(e.to_string()))?;
                lines.push(format!("segment={json}"));
            }
        }
        KineticV1Request::Envelopes { commit_oids } => {
            let kstore = KineticStore::open(repo.common_dir())
                .map_err(|e| ServerError::Msg(e.to_string()))?;
            for hex in commit_oids {
                let oid = Oid::from_hex(&hex)
                    .map_err(|e| ServerError::Protocol(format!("commit oid `{hex}`: {e}")))?;
                if let Ok(env) = kstore.get_or_synth_envelope(repo, &oid) {
                    let json =
                        serde_json::to_string(&env).map_err(|e| ServerError::Msg(e.to_string()))?;
                    lines.push(format!("envelope={json}"));
                }
            }
        }
        KineticV1Request::FabricLookup { change_uid, actor } => {
            let norm = change_uid
                .trim()
                .strip_prefix("k-")
                .unwrap_or(change_uid.trim())
                .to_ascii_lowercase();
            let drafts = list_fabric_drafts(repo, actor.as_deref());
            for d in drafts
                .into_iter()
                .filter(|d| norm == "*" || d.change_uid.starts_with(&norm))
            {
                let json =
                    serde_json::to_string(&d).map_err(|e| ServerError::Msg(e.to_string()))?;
                lines.push(format!("draft={json}"));
            }
        }
        KineticV1Request::PushOntoInfo { target_ref } => {
            let norm_ref = normalize_target_ref(&target_ref).map_err(ServerError::Protocol)?;
            let tip = repo
                .refs()
                .resolve(&norm_ref)
                .ok()
                .map(|o| o.to_hex())
                .unwrap_or_else(|| "unborn".to_string());
            lines.push(format!("target_ref={norm_ref}"));
            lines.push(format!("tip={tip}"));
            lines.push("endpoint=/api/v1/kinetic/push-onto".to_string());
        }
    }
    encode_kinetic_v1_response(&lines).map_err(|e| ServerError::Protocol(e.to_string()))
}
