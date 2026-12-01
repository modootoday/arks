//! Protocol v2 server subset: capability advertisement, `ls-refs`, `fetch`.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-v2>
//! Claimed commands only — never invent capabilities ([[sot:root/arks-server]]).

use crate::advertise::is_internal_arks_ref;
use crate::error::ServerError;
use crate::fabric::list_fabric_drafts;
use crate::push_onto::normalize_target_ref;
use crate::upload::{collect_objects_with_bitmap, encode_pack_streaming, uploadpack_allow_filter};
use crate::walk::{ObjectFilter, collect_closure_filtered};
use arks_kinetic::{KineticDag, KineticStore};
use arks_oid::{Oid, OidKind};
use arks_protocol::{
    KINETIC_V1_CAPABILITY, KINETIC_V1_COMMAND, KineticV1Request, Packet, decode_kinetic_v1_args,
    decode_packet, decode_text_line, encode_kinetic_v1_response, encode_packet, encode_text_line,
    encode_v2_capability_advertisement,
};
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::{ObjectFormat, ObjectStore};

fn v2_capability_lines_for_format(format: ObjectFormat, allow_filter: bool) -> Vec<String> {
    // gitprotocol-v2: command features as `fetch=<feature>…` (SP-separated values).
    // G3 / NET-006 server: advertise `bundle-uri` (command handled below).
    // Wave 4 (arks v2.0): advertise `arks-kinetic-v1` (ignored by stock Git clients).
    // INT-S07: advertise the repository's actual object format (`sha1` or `sha256`).
    // Cite: https://git-scm.com/docs/gitprotocol-v2#_bundle_uri
    let object_format = match format {
        ObjectFormat::Sha1 => "object-format=sha1",
        ObjectFormat::Sha256 => "object-format=sha256",
    };
    let fetch_cap = if allow_filter {
        "fetch=ofs-delta filter"
    } else {
        "fetch=ofs-delta"
    };
    vec![
        "ls-refs".into(),
        fetch_cap.into(),
        "bundle-uri".into(),
        KINETIC_V1_CAPABILITY.into(),
        "agent=arks/2.0.0".into(),
        object_format.into(),
    ]
}

/// Capability lines advertised for Protocol v2 matching `repo.object_format()` (`INT-S07`)
/// and `uploadpack.allowFilter`.
pub fn v2_capability_lines_for(repo: &Repository) -> Vec<String> {
    v2_capability_lines_for_format(repo.object_format(), uploadpack_allow_filter(repo))
}

/// Capability lines advertised for v2 (default SHA-1 compatibility wrapper).
pub fn v2_capability_lines() -> Vec<String> {
    v2_capability_lines_for_format(ObjectFormat::Sha1, false)
}

/// Encode Protocol v2 capability advertisement for `repo` (SHA-1 or SHA-256).
pub fn v2_capability_advertisement_for(repo: &Repository) -> Result<Vec<u8>, ServerError> {
    encode_v2_capability_advertisement(&v2_capability_lines_for(repo))
        .map_err(|e| ServerError::Protocol(e.to_string()))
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
    refs.retain(|(name, _)| !is_internal_arks_ref(name));
    refs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::new();
    match repo.head_target() {
        Ok(RefTarget::Symbolic(target)) if !is_internal_arks_ref(&target) => {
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
        Ok(RefTarget::Symbolic(_)) => {}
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
    // Optional file: one URI per line under $GIT_COMMON_DIR/arks/state/bundle-uris
    // (with GA v1.x read-fallback to $GIT_COMMON_DIR/arks-bundle-uris).
    let list = resolve_bundle_uris_path(repo.common_dir());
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

fn resolve_bundle_uris_path(common_dir: &std::path::Path) -> std::path::PathBuf {
    let canonical = common_dir.join("arks").join("state").join("bundle-uris");
    if canonical.is_file() {
        canonical
    } else {
        let legacy = common_dir.join("arks-bundle-uris");
        if legacy.is_file() { legacy } else { canonical }
    }
}

fn fetch_v2(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let expected_kind = match repo.object_format() {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let mut wants = Vec::new();
    let mut haves = Vec::new();
    let mut has_shallow_or_filter = false;
    let mut filter_spec: Option<String> = None;
    let mut done = false;
    for a in args {
        if let Some(hex) = a.strip_prefix("want ") {
            let oid = Oid::from_hex(hex.trim())
                .map_err(|e| ServerError::Protocol(format!("want oid: {e}")))?;
            if oid.kind() != expected_kind {
                return Err(ServerError::Protocol(format!(
                    "want oid format mismatch: got {:?}, repository uses {:?}",
                    oid.kind(),
                    expected_kind
                )));
            }
            if !wants.contains(&oid) {
                wants.push(oid);
            }
        } else if let Some(hex) = a.strip_prefix("have ") {
            if let Ok(oid) = Oid::from_hex(hex.trim()) {
                if oid.kind() == expected_kind && !haves.contains(&oid) {
                    haves.push(oid);
                }
            }
        } else if let Some(spec) = a.strip_prefix("filter ") {
            if filter_spec.is_some() {
                return Err(ServerError::Protocol(
                    "multiple filter args are not supported".into(),
                ));
            }
            filter_spec = Some(spec.trim().to_string());
            has_shallow_or_filter = true;
        } else if a.starts_with("shallow ") || a.starts_with("deepen") {
            has_shallow_or_filter = true;
        } else if a == "done" {
            done = true;
        }
    }
    if wants.is_empty() {
        return Err(ServerError::Protocol("fetch without want".into()));
    }
    let filter = match filter_spec {
        Some(spec) => {
            if !uploadpack_allow_filter(repo) {
                return Err(ServerError::Protocol(
                    "filter requested but uploadpack.allowFilter is not enabled".into(),
                ));
            }
            Some(ObjectFilter::parse(&spec)?)
        }
        None => None,
    };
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

    let objects = match collect_objects_with_bitmap(
        repo,
        &wants,
        &haves,
        has_shallow_or_filter || filter.is_some(),
    )? {
        Some(objs) => objs,
        None => {
            let get = |oid: &Oid| match repo.store().get(oid) {
                Ok(obj) => Ok(Some(obj)),
                Err(arks_store::StoreError::NotFound(_)) => Ok(None),
                Err(e) => Err(ServerError::Msg(e.to_string())),
            };
            collect_closure_filtered(&wants, filter, get)?
        }
    };
    let pack = encode_pack_streaming(repo.object_format(), &objects)?;

    // done was sent -> omit acknowledgments; send packfile section only.
    let mut out = encode_text_line("packfile").map_err(|e| ServerError::Protocol(e.to_string()))?;
    const CHUNK: usize = 65_515;
    for chunk in pack.chunks(CHUNK) {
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
///
/// Strictly read-only (`OD-1` / `INT-S10`): never creates `.git/arks/kinetic/` on classic repos.
fn kinetic_v1_command(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let req = decode_kinetic_v1_args(args).map_err(|e| ServerError::Protocol(e.to_string()))?;
    let mut lines = Vec::new();
    match req {
        KineticV1Request::DagSegments { max_segments } => {
            let kinetic_enabled = KineticStore::open_readonly(repo.common_dir())
                .map_err(|e| ServerError::Msg(e.to_string()))?
                .is_some();
            let mut heads: Vec<Oid> = repo
                .refs()
                .list_refs("refs/")
                .unwrap_or_default()
                .into_iter()
                .filter(|(name, _)| !is_internal_arks_ref(name))
                .map(|(_, oid)| oid)
                .collect();
            if let Ok(h) = repo.refs().resolve("HEAD") {
                heads.push(h);
            }
            let dag = KineticDag::build_from_repo(repo, &heads)
                .map_err(|e| ServerError::Msg(e.to_string()))?;
            let segments = dag.linear_segments();
            let limit = max_segments.unwrap_or(segments.len());
            lines.push(format!("kinetic_enabled={kinetic_enabled}"));
            lines.push(format!("commits={}", dag.len()));
            lines.push(format!("segments_total={}", segments.len()));
            for seg in segments.into_iter().take(limit) {
                let json =
                    serde_json::to_string(&seg).map_err(|e| ServerError::Msg(e.to_string()))?;
                lines.push(format!("segment={json}"));
            }
        }
        KineticV1Request::Envelopes { commit_oids } => {
            let Some(kstore) = KineticStore::open_readonly(repo.common_dir())
                .map_err(|e| ServerError::Msg(e.to_string()))?
            else {
                lines.push("kinetic_enabled=false".to_string());
                lines.push("envelopes=[]".to_string());
                return encode_kinetic_v1_response(&lines)
                    .map_err(|e| ServerError::Protocol(e.to_string()));
            };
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
            if KineticStore::open_readonly(repo.common_dir())
                .map_err(|e| ServerError::Msg(e.to_string()))?
                .is_none()
            {
                lines.push("kinetic_enabled=false".to_string());
                lines.push("drafts=[]".to_string());
                return encode_kinetic_v1_response(&lines)
                    .map_err(|e| ServerError::Protocol(e.to_string()));
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_pack::DecodedPack;
    use arks_protocol::{
        decode_kinetic_v1_response, encode_kinetic_v1_request, parse_v2_capability_advertisement,
    };
    use tempfile::TempDir;

    fn seed_bare_with_format(format: ObjectFormat) -> (TempDir, Repository, Oid) {
        let dir = TempDir::new().unwrap();
        let git = dir.path();
        std::fs::create_dir_all(git.join("objects")).unwrap();
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        if format == ObjectFormat::Sha256 {
            std::fs::write(
                git.join("config"),
                "[core]\n\trepositoryformatversion = 1\n\tbare = true\n[extensions]\n\tobjectformat = sha256\n",
            )
            .unwrap();
        } else {
            std::fs::write(
                git.join("config"),
                "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
            )
            .unwrap();
        }
        let mut repo = Repository::open(git).unwrap();
        let blob = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Blob, b"hello v2\n".to_vec()),
            )
            .unwrap();
        let tree = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "file.txt".into(),
            oid: blob,
        }])
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap();
        let sig = Signature {
            name: "arks".into(),
            email: "arks@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "init\n".into(),
        };
        let oid = repo
            .store_mut()
            .put(
                format,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &oid, None)
            .unwrap();
        (dir, repo, oid)
    }

    #[test]
    fn v2_ls_refs_filters_internal_arks_refs() {
        let (_dir, mut repo, oid) = seed_bare_with_format(ObjectFormat::Sha1);
        repo.refs_mut()
            .update("refs/arks/keep/pin1", &oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/arks/fabric/alice/change1", &oid, None)
            .unwrap();

        let mut req = encode_text_line("command=ls-refs").unwrap();
        req.extend(encode_packet(&Packet::Delim).unwrap());
        req.extend(encode_text_line("symrefs").unwrap());
        req.extend(encode_packet(&Packet::Flush).unwrap());

        let resp = handle_v2_request(&repo, &req, true).unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(text.contains("refs/heads/main"), "{text}");
        assert!(!text.contains("refs/arks/"), "{text}");

        // Even an explicit ref-prefix request for refs/arks/ must return zero internal refs.
        let mut prefix_req = encode_text_line("command=ls-refs").unwrap();
        prefix_req.extend(encode_packet(&Packet::Delim).unwrap());
        prefix_req.extend(encode_text_line("ref-prefix refs/arks/").unwrap());
        prefix_req.extend(encode_packet(&Packet::Flush).unwrap());
        let prefix_resp = handle_v2_request(&repo, &prefix_req, true).unwrap();
        let prefix_text = String::from_utf8_lossy(&prefix_resp);
        assert!(!prefix_text.contains("refs/arks/"), "{prefix_text}");
    }

    #[test]
    fn v2_capability_advertisement_reflects_sha256_and_fetches_sha256_pack() {
        let (_dir1, sha1_repo, _) = seed_bare_with_format(ObjectFormat::Sha1);
        let sha1_caps = v2_capability_lines_for(&sha1_repo);
        assert!(sha1_caps.iter().any(|c| c == "object-format=sha1"));
        assert!(!sha1_caps.iter().any(|c| c == "object-format=sha256"));

        let (_dir2, sha256_repo, commit_oid) = seed_bare_with_format(ObjectFormat::Sha256);
        assert_eq!(commit_oid.to_hex().len(), 64);
        let sha256_caps = v2_capability_lines_for(&sha256_repo);
        assert!(sha256_caps.iter().any(|c| c == "object-format=sha256"));
        assert!(!sha256_caps.iter().any(|c| c == "object-format=sha1"));

        let ad = v2_capability_advertisement_for(&sha256_repo).unwrap();
        let (parsed, _) = parse_v2_capability_advertisement(&ad).unwrap();
        assert!(parsed.iter().any(|c| c == "object-format=sha256"));

        // Protocol v2 fetch on SHA-256 repo returns a valid SHA-256 packfile.
        let mut fetch_req = encode_text_line("command=fetch").unwrap();
        fetch_req.extend(encode_packet(&Packet::Delim).unwrap());
        fetch_req.extend(encode_text_line(&format!("want {}", commit_oid.to_hex())).unwrap());
        fetch_req.extend(encode_text_line("done").unwrap());
        fetch_req.extend(encode_packet(&Packet::Flush).unwrap());

        let fetch_resp = handle_v2_request(&sha256_repo, &fetch_req, true).unwrap();
        let mut offset = 0usize;
        let mut pack_bytes = Vec::new();
        while offset < fetch_resp.len() {
            let (pkt, n) = decode_packet(&fetch_resp[offset..]).unwrap();
            offset += n;
            match pkt {
                Packet::Data(payload) if payload.first() == Some(&1) => {
                    pack_bytes.extend_from_slice(&payload[1..]);
                }
                Packet::Flush => break,
                _ => {}
            }
        }
        let decoded = DecodedPack::decode(&pack_bytes, ObjectFormat::Sha256).unwrap();
        assert_eq!(decoded.objects.len(), 3);
    }

    #[test]
    fn v2_kinetic_readonly_commands_never_create_arks_kinetic_sidecar_od1() {
        let (_dir, repo, oid) = seed_bare_with_format(ObjectFormat::Sha1);
        let sidecar = repo.common_dir().join("arks");
        assert!(!sidecar.exists());

        // 1. Envelopes on a classic repo returns disabled/empty cleanly without creating .git/arks/kinetic.
        let env_req = encode_kinetic_v1_request(&KineticV1Request::Envelopes {
            commit_oids: vec![oid.to_hex()],
        })
        .unwrap();
        let env_resp = handle_v2_request(&repo, &env_req, true).unwrap();
        let env_lines = decode_kinetic_v1_response(&env_resp).unwrap();
        assert!(env_lines.iter().any(|l| l == "kinetic_enabled=false"));
        assert!(env_lines.iter().any(|l| l == "envelopes=[]"));
        assert!(
            !sidecar.exists(),
            "envelopes v2 query must not create arks sidecar dir (OD-1)"
        );

        // 2. FabricLookup on a classic repo returns disabled/empty cleanly without sidecar creation.
        let fab_req = encode_kinetic_v1_request(&KineticV1Request::FabricLookup {
            change_uid: "*".into(),
            actor: None,
        })
        .unwrap();
        let fab_resp = handle_v2_request(&repo, &fab_req, true).unwrap();
        let fab_lines = decode_kinetic_v1_response(&fab_resp).unwrap();
        assert!(fab_lines.iter().any(|l| l == "kinetic_enabled=false"));
        assert!(fab_lines.iter().any(|l| l == "drafts=[]"));
        assert!(
            !sidecar.exists(),
            "fabric-lookup v2 query must not create arks sidecar dir (OD-1)"
        );

        // 3. DagSegments on a classic repo computes in-memory without sidecar creation.
        let seg_req = encode_kinetic_v1_request(&KineticV1Request::DagSegments {
            max_segments: Some(8),
        })
        .unwrap();
        let seg_resp = handle_v2_request(&repo, &seg_req, true).unwrap();
        let seg_lines = decode_kinetic_v1_response(&seg_resp).unwrap();
        assert!(seg_lines.iter().any(|l| l == "kinetic_enabled=false"));
        assert!(seg_lines.iter().any(|l| l.starts_with("commits=")));
        assert!(
            !sidecar.exists(),
            "dag-segments v2 query must not create arks sidecar dir (OD-1)"
        );
    }

    #[test]
    fn v2_bundle_uris_prefers_canonical_path_and_supports_v1_fallback() {
        let (_dir, repo, _) = seed_bare_with_format(ObjectFormat::Sha1);
        let common = repo.common_dir();
        let mut req = encode_text_line("command=bundle-uri").unwrap();
        req.extend(encode_packet(&Packet::Flush).unwrap());

        // Legacy v1.x fallback when canonical file is absent.
        std::fs::write(
            common.join("arks-bundle-uris"),
            "https://example.invalid/legacy.bundle\n",
        )
        .unwrap();
        let legacy_out =
            String::from_utf8_lossy(&handle_v2_request(&repo, &req, true).unwrap()).into_owned();
        assert!(legacy_out.contains("bundle.seed1.uri=https://example.invalid/legacy.bundle"));

        // Canonical arks/state/bundle-uris takes precedence once present.
        let canonical = common.join("arks/state/bundle-uris");
        std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
        std::fs::write(&canonical, "https://example.invalid/canonical.bundle\n").unwrap();
        let canon_out =
            String::from_utf8_lossy(&handle_v2_request(&repo, &req, true).unwrap()).into_owned();
        assert!(canon_out.contains("bundle.seed1.uri=https://example.invalid/canonical.bundle"));
        assert!(!canon_out.contains("legacy.bundle"));
    }

    #[test]
    fn v2_fetch_honors_allow_filter_for_blob_none_and_tree_zero() {
        let (dir, repo, oid) = seed_bare_with_format(ObjectFormat::Sha1);
        assert!(
            v2_capability_lines_for(&repo)
                .iter()
                .any(|c| c == "fetch=ofs-delta"),
            "filter must stay hidden until uploadpack.allowFilter=true"
        );

        let build_req = |spec: &str| {
            let mut req = encode_text_line("command=fetch").unwrap();
            req.extend(encode_packet(&Packet::Delim).unwrap());
            req.extend(encode_text_line(&format!("want {}", oid.to_hex())).unwrap());
            req.extend(encode_text_line(&format!("filter {spec}")).unwrap());
            req.extend(encode_text_line("done").unwrap());
            req.extend(encode_packet(&Packet::Flush).unwrap());
            req
        };

        // Fail closed when disabled.
        assert!(handle_v2_request(&repo, &build_req("blob:none"), true).is_err());

        // Enable uploadpack.allowFilter = true.
        std::fs::write(
            dir.path().join("config"),
            "[uploadpack]\n\tallowFilter = true\n",
        )
        .unwrap();
        assert!(
            v2_capability_lines_for(&repo)
                .iter()
                .any(|c| c == "fetch=ofs-delta filter")
        );

        let extract_pack = |resp: &[u8]| -> Vec<u8> {
            let mut off = 0;
            let mut pack = Vec::new();
            while off < resp.len() {
                let (pkt, n) = decode_packet(&resp[off..]).unwrap();
                off += n;
                if let Packet::Data(p) = pkt {
                    if p.first() == Some(&1) {
                        pack.extend_from_slice(&p[1..]);
                    }
                }
            }
            pack
        };

        let resp_blob = handle_v2_request(&repo, &build_req("blob:none"), true).unwrap();
        let objs_blob =
            arks_pack::DecodedPack::decode(&extract_pack(&resp_blob), ObjectFormat::Sha1)
                .unwrap()
                .objects;
        assert_eq!(objs_blob.len(), 2);
        assert!(objs_blob.iter().all(|o| o.object.kind != ObjectKind::Blob));

        let resp_tree0 = handle_v2_request(&repo, &build_req("tree:0"), true).unwrap();
        let objs_tree0 =
            arks_pack::DecodedPack::decode(&extract_pack(&resp_tree0), ObjectFormat::Sha1)
                .unwrap()
                .objects;
        assert_eq!(objs_tree0.len(), 1);
        assert_eq!(objs_tree0[0].object.kind, ObjectKind::Commit);
    }
}
