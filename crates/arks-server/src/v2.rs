//! Protocol v2 server subset: capability advertisement, `ls-refs`, `fetch`.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-v2>
//! Claimed commands only — never invent capabilities ([[sot:root/arks-server]]).

use crate::advertise::is_internal_arks_ref;
use crate::error::ServerError;
use crate::fabric::list_fabric_drafts;
use crate::push_onto::normalize_target_ref;
use crate::upload::{
    collect_objects_with_bitmap, encode_pack_streaming, encode_pack_with_deltas,
    uploadpack_allow_filter,
};
use crate::walk::{ObjectFilter, collect_closure_filtered};
use arks_kinetic::{KineticDag, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_protocol::{
    KINETIC_V1_CAPABILITY, KINETIC_V1_COMMAND, KineticV1Request, Packet, decode_kinetic_v1_args,
    decode_packet, decode_text_line, encode_kinetic_v1_response, encode_packet, encode_text_line,
    encode_v2_capability_advertisement,
};
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::{ObjectFormat, ObjectStore};
use std::collections::{HashMap, HashSet, VecDeque};

fn v2_capability_lines_for_format(format: ObjectFormat, allow_filter: bool) -> Vec<String> {
    // gitprotocol-v2: command features as `fetch=<feature>...` (SP-separated values).
    // `ofs-delta` is a built-in fetch argument per gitprotocol-v2(5), not a fetch= feature token.
    // G3 / NET-006 server: advertise `bundle-uri` (command handled below).
    // Wave 4 (arks v2.0): advertise `arks-kinetic-v1` (ignored by stock Git clients).
    // INT-S07: advertise the repository's actual object format (`sha1` or `sha256`).
    // Cite: https://git-scm.com/docs/gitprotocol-v2
    let object_format = match format {
        ObjectFormat::Sha1 => "object-format=sha1",
        ObjectFormat::Sha256 => "object-format=sha256",
    };
    let fetch_cap = if allow_filter {
        "fetch=shallow filter ref-in-want packfile-uris"
    } else {
        "fetch=shallow ref-in-want packfile-uris"
    };
    vec![
        "ls-refs".into(),
        fetch_cap.into(),
        "object-info".into(),
        "server-option".into(),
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
/// HTTP (stateless): omit trailing `response-end-pkt` (`0002`) so stock Git
/// remote-curl (2.39+) parses `ls-refs`, `fetch`, `object-info`, and `bundle-uri`
/// cleanly. Cite: gitprotocol-v2 Packet-Line Framing.
pub fn handle_v2_request(
    repo: &Repository,
    body: &[u8],
    stateless: bool,
) -> Result<Vec<u8>, ServerError> {
    let (command, caps, args) = parse_command_request(body)?;
    validate_v2_client_caps(repo, &caps)?;
    let out = match command.as_str() {
        "ls-refs" => ls_refs(repo, &args)?,
        "fetch" => fetch_v2(repo, &args)?,
        "object-info" => object_info_v2(repo, &args)?,
        "bundle-uri" => bundle_uri_command(repo)?,
        KINETIC_V1_COMMAND => kinetic_v1_command(repo, &args)?,
        other => {
            return Err(ServerError::Protocol(format!(
                "unknown or unclaimed v2 command: {other}"
            )));
        }
    };
    let _ = stateless;
    Ok(out)
}

fn validate_v2_client_caps(repo: &Repository, caps: &[String]) -> Result<(), ServerError> {
    let expected = match repo.object_format() {
        ObjectFormat::Sha1 => "sha1",
        ObjectFormat::Sha256 => "sha256",
    };
    for cap in caps {
        if let Some(fmt) = cap.strip_prefix("object-format=") {
            if fmt.trim() != expected {
                return Err(ServerError::Protocol(format!(
                    "client object-format={fmt} does not match repository object-format={expected}"
                )));
            }
        }
        // `server-option=<val>`, `agent=<val>`, and `session-id=<val>` are accepted cleanly.
    }
    Ok(())
}

fn parse_command_request(body: &[u8]) -> Result<(String, Vec<String>, Vec<String>), ServerError> {
    let mut offset = 0;
    let mut command = None;
    let mut caps_done = false;
    let mut caps = Vec::new();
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
                    caps.push(text);
                    continue;
                }
                args.push(text);
            }
            Packet::ResponseEnd => break,
        }
    }
    let command =
        command.ok_or_else(|| ServerError::Protocol("v2 request missing command".into()))?;
    Ok((command, caps, args))
}

fn peel_annotated_tag(repo: &Repository, oid: &Oid) -> Option<Oid> {
    let mut current = *oid;
    let mut peeled = None;
    for _ in 0..8 {
        let Ok(obj) = repo.store().get(&current) else {
            break;
        };
        if obj.kind != ObjectKind::Tag {
            break;
        }
        let Ok(text) = std::str::from_utf8(&obj.payload) else {
            break;
        };
        let mut next = None;
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            if let Some(hex) = line.strip_prefix("object ") {
                if let Ok(target) = Oid::from_hex(hex.trim()) {
                    next = Some(target);
                }
                break;
            }
        }
        let Some(target) = next else {
            break;
        };
        current = target;
        peeled = Some(target);
    }
    peeled
}

fn ls_refs(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let mut want_symrefs = false;
    let mut want_peel = false;
    let mut want_unborn = false;
    let mut prefixes: Vec<String> = Vec::new();
    for a in args {
        if a == "symrefs" {
            want_symrefs = true;
        } else if a == "peel" {
            want_peel = true;
        } else if a == "unborn" {
            want_unborn = true;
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

    let head_matches = prefixes.is_empty() || prefixes.iter().any(|p| "HEAD".starts_with(p));
    let mut out = Vec::new();
    if head_matches {
        match repo.head_target() {
            Ok(RefTarget::Symbolic(target)) if !is_internal_arks_ref(&target) => {
                if let Ok(oid) = repo.refs().resolve("HEAD") {
                    let mut line = format!("{} HEAD", oid.to_hex());
                    if want_symrefs {
                        line.push_str(&format!(" symref-target:{target}"));
                    }
                    if want_peel {
                        if let Some(peeled) = peel_annotated_tag(repo, &oid) {
                            line.push_str(&format!(" peeled:{}", peeled.to_hex()));
                        }
                    }
                    out.extend(
                        encode_text_line(&line)
                            .map_err(|e| ServerError::Protocol(e.to_string()))?,
                    );
                } else if want_unborn {
                    let mut line = "unborn HEAD".to_string();
                    if want_symrefs {
                        line.push_str(&format!(" symref-target:{target}"));
                    }
                    out.extend(
                        encode_text_line(&line)
                            .map_err(|e| ServerError::Protocol(e.to_string()))?,
                    );
                }
            }
            Ok(RefTarget::Symbolic(_)) => {}
            Ok(RefTarget::Direct(oid)) => {
                let mut line = format!("{} HEAD", oid.to_hex());
                if want_peel {
                    if let Some(peeled) = peel_annotated_tag(repo, &oid) {
                        line.push_str(&format!(" peeled:{}", peeled.to_hex()));
                    }
                }
                out.extend(
                    encode_text_line(&line).map_err(|e| ServerError::Protocol(e.to_string()))?,
                );
            }
            Err(_) => {}
        }
    }
    for (name, oid) in refs {
        if !prefixes.is_empty() && !prefixes.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let mut line = format!("{} {name}", oid.to_hex());
        if want_peel {
            if let Some(peeled) = peel_annotated_tag(repo, &oid) {
                line.push_str(&format!(" peeled:{}", peeled.to_hex()));
            }
        }
        out.extend(encode_text_line(&line).map_err(|e| ServerError::Protocol(e.to_string()))?);
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    Ok(out)
}

/// Protocol v2 `command=object-info`: return raw object sizes (`gitprotocol-v2(5)`).
fn object_info_v2(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let expected_kind = match repo.object_format() {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let mut want_size = false;
    let mut oids = Vec::new();
    for a in args {
        if a == "size" {
            want_size = true;
        } else if let Some(hex) = a.strip_prefix("oid ") {
            let oid = Oid::from_hex(hex.trim())
                .map_err(|e| ServerError::Protocol(format!("object-info oid: {e}")))?;
            if oid.kind() != expected_kind {
                return Err(ServerError::Protocol(format!(
                    "object-info oid format mismatch: got {:?}, repository uses {:?}",
                    oid.kind(),
                    expected_kind
                )));
            }
            oids.push(oid);
        } else if !a.is_empty() {
            return Err(ServerError::Protocol(format!(
                "unsupported object-info argument: {a}"
            )));
        }
    }
    let mut out = Vec::new();
    if want_size {
        out.extend(encode_text_line("size").map_err(|e| ServerError::Protocol(e.to_string()))?);
        for oid in oids {
            match repo.store().get(&oid) {
                Ok(obj) => {
                    let line = format!("{} {}", oid.to_hex(), obj.payload.len());
                    out.extend(
                        encode_text_line(&line)
                            .map_err(|e| ServerError::Protocol(e.to_string()))?,
                    );
                }
                Err(arks_store::StoreError::NotFound(_)) => {}
                Err(e) => return Err(ServerError::Msg(e.to_string())),
            }
        }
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

fn configured_packfile_uris(
    common_dir: &std::path::Path,
    allowed_protocols: &[String],
) -> Result<Vec<(String, String)>, ServerError> {
    if allowed_protocols.is_empty() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    let parse_entry = |raw: &str, out: &mut Vec<(String, String)>| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return;
        }
        let Some((hash, uri)) = trimmed.split_once(char::is_whitespace) else {
            return;
        };
        let hash = hash.trim();
        let uri = uri.trim();
        if hash.is_empty() || uri.is_empty() {
            return;
        }
        let Some((scheme, _)) = uri.split_once("://") else {
            return;
        };
        if allowed_protocols
            .iter()
            .any(|p| p.eq_ignore_ascii_case(scheme))
        {
            out.push((hash.to_string(), uri.to_string()));
        }
    };

    if let Ok(env) = std::env::var("ARKS_PACKFILE_URIS") {
        for part in env.split([',', ';', '\n']) {
            parse_entry(part, &mut entries);
        }
    }
    let path = common_dir.join("arks").join("state").join("packfile-uris");
    if path.is_file() {
        let text = std::fs::read_to_string(&path).map_err(|e| ServerError::Msg(e.to_string()))?;
        for line in text.lines() {
            parse_entry(line, &mut entries);
        }
    }
    Ok(entries)
}

fn load_commit_info(repo: &Repository, oid: &Oid) -> Option<(Vec<Oid>, i64)> {
    let obj = repo.store().get(oid).ok()?;
    if obj.kind != ObjectKind::Commit {
        return None;
    }
    let commit = Commit::decode(&obj.payload).ok()?;
    Some((commit.parents, commit.committer.timestamp))
}

fn resolve_deepen_not_tip(repo: &Repository, spec: &str) -> Result<Option<Oid>, ServerError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if is_internal_arks_ref(trimmed) {
        return Ok(None);
    }
    if let Ok(oid) = repo.refs().resolve(trimmed) {
        return Ok(Some(peel_annotated_tag(repo, &oid).unwrap_or(oid)));
    }
    let head_ref = format!("refs/heads/{trimmed}");
    if let Ok(oid) = repo.refs().resolve(&head_ref) {
        return Ok(Some(peel_annotated_tag(repo, &oid).unwrap_or(oid)));
    }
    let tag_ref = format!("refs/tags/{trimmed}");
    if let Ok(oid) = repo.refs().resolve(&tag_ref) {
        return Ok(Some(peel_annotated_tag(repo, &oid).unwrap_or(oid)));
    }
    if let Ok(oid) = Oid::from_hex(trimmed) {
        if repo.store().exists(&oid).unwrap_or(false) {
            return Ok(Some(peel_annotated_tag(repo, &oid).unwrap_or(oid)));
        }
    }
    Ok(None)
}

struct ShallowPlan {
    /// Emitted in `shallow-info` as `shallow <oid>` (sorted deterministically).
    new_shallows: Vec<Oid>,
    /// Emitted in `shallow-info` as `unshallow <oid>` (sorted deterministically).
    unshallows: Vec<Oid>,
    /// Commits whose parent pointers must NOT be traversed when packing.
    stop_parents_at: HashSet<Oid>,
    /// Commits completely excluded from the pack (by `deepen-since` / `deepen-not`).
    excluded_commits: HashSet<Oid>,
    /// Whether `shallow-info` section must be emitted.
    emit_section: bool,
}

fn compute_shallow_plan(
    repo: &Repository,
    wants: &[Oid],
    client_shallows: &HashSet<Oid>,
    deepen: Option<u32>,
    deepen_relative: bool,
    deepen_since: Option<i64>,
    deepen_not: &[String],
) -> Result<ShallowPlan, ServerError> {
    let has_deepen_clause = deepen.is_some() || deepen_since.is_some() || !deepen_not.is_empty();
    if !has_deepen_clause {
        return Ok(ShallowPlan {
            new_shallows: Vec::new(),
            unshallows: Vec::new(),
            stop_parents_at: client_shallows.clone(),
            excluded_commits: HashSet::new(),
            emit_section: false,
        });
    }

    // Collect every commit reachable from `deepen-not` references so they are excluded.
    let mut excluded_commits: HashSet<Oid> = HashSet::new();
    let mut not_queue: VecDeque<Oid> = VecDeque::new();
    for spec in deepen_not {
        if let Some(tip) = resolve_deepen_not_tip(repo, spec)? {
            if excluded_commits.insert(tip) {
                not_queue.push_back(tip);
            }
        }
    }
    while let Some(cid) = not_queue.pop_front() {
        if let Some((parents, _)) = load_commit_info(repo, &cid) {
            for p in parents {
                if excluded_commits.insert(p) {
                    not_queue.push_back(p);
                }
            }
        }
    }

    let mut included: HashSet<Oid> = HashSet::new();
    let mut new_shallows_set: HashSet<Oid> = HashSet::new();
    let mut min_depth: HashMap<Oid, u32> = HashMap::new();
    let mut queue: VecDeque<(Oid, u32)> = VecDeque::new();

    if deepen_relative && !client_shallows.is_empty() && deepen.is_some() {
        // Walk from wants down to existing client_shallows without counting depth,
        // then deepen by `deepen` commits below each client_shallow boundary.
        let mut above_queue: VecDeque<Oid> = VecDeque::new();
        for w in wants {
            let start = peel_annotated_tag(repo, w).unwrap_or(*w);
            if load_commit_info(repo, &start).is_some() && included.insert(start) {
                above_queue.push_back(start);
            }
        }
        while let Some(cid) = above_queue.pop_front() {
            if client_shallows.contains(&cid) {
                min_depth.insert(cid, 0);
                queue.push_back((cid, 0));
                continue;
            }
            if let Some((parents, _)) = load_commit_info(repo, &cid) {
                for p in parents {
                    if !excluded_commits.contains(&p) && included.insert(p) {
                        above_queue.push_back(p);
                    }
                }
            }
        }
        // Also seed any client_shallow directly in case wants already match it.
        for &cs in client_shallows {
            if !min_depth.contains_key(&cs) && load_commit_info(repo, &cs).is_some() {
                included.insert(cs);
                min_depth.insert(cs, 0);
                queue.push_back((cs, 0));
            }
        }
    } else {
        for w in wants {
            let start = peel_annotated_tag(repo, w).unwrap_or(*w);
            if let Some((_, ts)) = load_commit_info(repo, &start) {
                if excluded_commits.contains(&start) {
                    continue;
                }
                if deepen_since.is_some_and(|since| ts <= since) {
                    excluded_commits.insert(start);
                    continue;
                }
                if min_depth.get(&start).is_none_or(|&prev| 1 < prev) {
                    min_depth.insert(start, 1);
                    queue.push_back((start, 1));
                }
            }
        }
    }

    let max_depth = match (deepen, deepen_relative && !client_shallows.is_empty()) {
        (Some(n), true) => Some(n),
        (Some(n), false) => Some(n),
        (None, _) => None,
    };

    while let Some((cid, depth)) = queue.pop_front() {
        let Some((parents, _)) = load_commit_info(repo, &cid) else {
            continue;
        };
        included.insert(cid);
        if parents.is_empty() {
            continue;
        }
        if let Some(limit) = max_depth {
            if depth >= limit {
                new_shallows_set.insert(cid);
                continue;
            }
        }
        let mut cut_any_parent = false;
        for p in parents {
            if excluded_commits.contains(&p) {
                cut_any_parent = true;
                continue;
            }
            if let Some(since) = deepen_since {
                if let Some((_, p_ts)) = load_commit_info(repo, &p) {
                    if p_ts <= since {
                        excluded_commits.insert(p);
                        cut_any_parent = true;
                        continue;
                    }
                }
            }
            let next_depth = depth.saturating_add(1);
            if min_depth.get(&p).is_none_or(|&prev| next_depth < prev) {
                min_depth.insert(p, next_depth);
                queue.push_back((p, next_depth));
            }
        }
        if cut_any_parent {
            new_shallows_set.insert(cid);
        }
    }

    let mut unshallows: Vec<Oid> = client_shallows
        .iter()
        .copied()
        .filter(|old| included.contains(old) && !new_shallows_set.contains(old))
        .collect();
    unshallows.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    let mut new_shallows: Vec<Oid> = new_shallows_set.iter().copied().collect();
    new_shallows.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    Ok(ShallowPlan {
        new_shallows,
        unshallows,
        stop_parents_at: new_shallows_set,
        excluded_commits,
        emit_section: true,
    })
}

fn collect_closure_shallow_filtered<F>(
    tips: &[Oid],
    stop_parents_at: &HashSet<Oid>,
    excluded_commits: &HashSet<Oid>,
    filter: Option<ObjectFilter>,
    mut get: F,
) -> Result<Vec<RawObject>, ServerError>
where
    F: FnMut(&Oid) -> Result<Option<RawObject>, ServerError>,
{
    #[derive(Clone, Copy)]
    enum Node {
        Tip(Oid),
        CommitOrTag(Oid),
        Tree { oid: Oid, depth: usize },
        Blob { oid: Oid, depth: usize },
    }

    let mut emitted = HashSet::new();
    let mut visited_non_tree = HashSet::new();
    let mut min_tree_depth: HashMap<Oid, usize> = HashMap::new();
    let mut stack: Vec<Node> = tips.iter().copied().map(Node::Tip).collect();
    let mut out = Vec::new();

    while let Some(node) = stack.pop() {
        let (oid, is_tip, tree_depth) = match node {
            Node::Tip(id) => {
                if excluded_commits.contains(&id) {
                    continue;
                }
                (id, true, 0usize)
            }
            Node::CommitOrTag(id) => {
                if excluded_commits.contains(&id) || !visited_non_tree.insert(id) {
                    continue;
                }
                (id, false, 0usize)
            }
            Node::Tree { oid, depth } => {
                if let Some(ObjectFilter::TreeDepth(max_depth)) = filter {
                    if depth >= max_depth {
                        continue;
                    }
                }
                if min_tree_depth.get(&oid).is_some_and(|&prev| prev <= depth) {
                    continue;
                }
                min_tree_depth.insert(oid, depth);
                (oid, false, depth)
            }
            Node::Blob { oid, depth } => {
                if let Some(ObjectFilter::BlobNone) = filter {
                    continue;
                }
                if let Some(ObjectFilter::TreeDepth(max_depth)) = filter {
                    if depth >= max_depth {
                        continue;
                    }
                }
                if !visited_non_tree.insert(oid) {
                    continue;
                }
                (oid, false, depth)
            }
        };

        let Some(obj) = get(&oid)? else {
            return Err(ServerError::Protocol(format!(
                "missing object {}",
                oid.to_hex()
            )));
        };

        if !is_tip && obj.kind == ObjectKind::Blob {
            match filter {
                Some(ObjectFilter::BlobNone) => continue,
                Some(ObjectFilter::BlobLimit(limit)) if (obj.payload.len() as u64) >= limit => {
                    continue;
                }
                _ => {}
            }
        }

        match obj.kind {
            ObjectKind::Commit => {
                let commit = Commit::decode(&obj.payload)
                    .map_err(|e| ServerError::Protocol(e.to_string()))?;
                stack.push(Node::Tree {
                    oid: commit.tree,
                    depth: 0,
                });
                if !stop_parents_at.contains(&oid) {
                    for parent in commit.parents {
                        if !excluded_commits.contains(&parent) {
                            stack.push(Node::CommitOrTag(parent));
                        }
                    }
                }
            }
            ObjectKind::Tree => {
                let tree = Tree::decode(&obj.payload, oid.kind())
                    .map_err(|e| ServerError::Protocol(e.to_string()))?;
                let child_depth = tree_depth.saturating_add(1);
                for entry in tree.entries {
                    if entry.mode == TreeMode::Gitlink {
                        continue;
                    }
                    if entry.mode == TreeMode::Tree {
                        stack.push(Node::Tree {
                            oid: entry.oid,
                            depth: child_depth,
                        });
                    } else {
                        stack.push(Node::Blob {
                            oid: entry.oid,
                            depth: child_depth,
                        });
                    }
                }
            }
            ObjectKind::Tag => {
                if let Ok(text) = std::str::from_utf8(&obj.payload) {
                    for line in text.lines() {
                        if line.is_empty() {
                            break;
                        }
                        if let Some(hex) = line.strip_prefix("object ") {
                            if let Ok(id) = Oid::from_hex(hex.trim()) {
                                stack.push(Node::CommitOrTag(id));
                            }
                        }
                    }
                }
            }
            ObjectKind::Blob => {}
        }

        if emitted.insert(oid) {
            out.push(obj);
        }
    }
    Ok(out)
}

fn fetch_v2(repo: &Repository, args: &[String]) -> Result<Vec<u8>, ServerError> {
    let expected_kind = match repo.object_format() {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let mut wants = Vec::new();
    let mut wanted_refs: Vec<(Oid, String)> = Vec::new();
    let mut haves = Vec::new();
    let mut client_shallows: HashSet<Oid> = HashSet::new();
    let mut deepen: Option<u32> = None;
    let mut deepen_relative = false;
    let mut deepen_since: Option<i64> = None;
    let mut deepen_not: Vec<String> = Vec::new();
    let mut packfile_uri_protocols: Vec<String> = Vec::new();
    let mut filter_spec: Option<String> = None;
    let mut include_tag = false;
    let mut ofs_delta = false;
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
        } else if let Some(refname) = a.strip_prefix("want-ref ") {
            let refname = refname.trim();
            if refname.is_empty() || is_internal_arks_ref(refname) {
                return Err(ServerError::Protocol(format!(
                    "invalid or forbidden want-ref: {refname}"
                )));
            }
            let oid = repo.refs().resolve(refname).map_err(|_| {
                ServerError::Protocol(format!("unknown ref in want-ref: {refname}"))
            })?;
            if oid.kind() != expected_kind {
                return Err(ServerError::Protocol(format!(
                    "want-ref oid format mismatch for {refname}"
                )));
            }
            if !wants.contains(&oid) {
                wants.push(oid);
            }
            wanted_refs.push((oid, refname.to_string()));
        } else if let Some(hex) = a.strip_prefix("have ") {
            if let Ok(oid) = Oid::from_hex(hex.trim()) {
                if oid.kind() == expected_kind && !haves.contains(&oid) {
                    haves.push(oid);
                }
            }
        } else if let Some(hex) = a.strip_prefix("shallow ") {
            let oid = Oid::from_hex(hex.trim())
                .map_err(|e| ServerError::Protocol(format!("shallow oid: {e}")))?;
            if oid.kind() != expected_kind {
                return Err(ServerError::Protocol("shallow oid format mismatch".into()));
            }
            client_shallows.insert(oid);
        } else if let Some(n_raw) = a.strip_prefix("deepen ") {
            let n = n_raw
                .trim()
                .parse::<u32>()
                .map_err(|_| ServerError::Protocol(format!("invalid deepen value: {n_raw}")))?;
            if n == 0 {
                return Err(ServerError::Protocol(
                    "deepen depth must be a positive integer".into(),
                ));
            }
            deepen = Some(n);
        } else if a == "deepen-relative" {
            deepen_relative = true;
        } else if let Some(ts_raw) = a.strip_prefix("deepen-since ") {
            let ts = ts_raw
                .trim()
                .parse::<i64>()
                .map_err(|_| ServerError::Protocol(format!("invalid deepen-since: {ts_raw}")))?;
            deepen_since = Some(ts);
        } else if let Some(r) = a.strip_prefix("deepen-not ") {
            let r = r.trim();
            if !r.is_empty() {
                deepen_not.push(r.to_string());
            }
        } else if let Some(protos) = a.strip_prefix("packfile-uris ") {
            for p in protos.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !packfile_uri_protocols.iter().any(|x| x == p) {
                    packfile_uri_protocols.push(p.to_string());
                }
            }
        } else if let Some(spec) = a.strip_prefix("filter ") {
            if filter_spec.is_some() {
                return Err(ServerError::Protocol(
                    "multiple filter args are not supported".into(),
                ));
            }
            filter_spec = Some(spec.trim().to_string());
        } else if a == "include-tag" {
            include_tag = true;
        } else if a == "ofs-delta" {
            ofs_delta = true;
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
        let mut any_ack = false;
        for h in &haves {
            if repo.store().exists(h).unwrap_or(false) {
                out.extend(
                    encode_text_line(&format!("ACK {}", h.to_hex()))
                        .map_err(|e| ServerError::Protocol(e.to_string()))?,
                );
                any_ack = true;
            }
        }
        if !any_ack {
            out.extend(encode_text_line("NAK").map_err(|e| ServerError::Protocol(e.to_string()))?);
        }
        out.extend(
            encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
        return Ok(out);
    }

    let shallow_plan = compute_shallow_plan(
        repo,
        &wants,
        &client_shallows,
        deepen,
        deepen_relative,
        deepen_since,
        &deepen_not,
    )?;
    let has_shallow = shallow_plan.emit_section
        || !shallow_plan.stop_parents_at.is_empty()
        || !shallow_plan.excluded_commits.is_empty();

    if include_tag && !has_shallow {
        if let Ok(tags) = repo.refs().list_refs("refs/tags/") {
            for (name, tag_oid) in tags {
                if is_internal_arks_ref(&name) || wants.contains(&tag_oid) {
                    continue;
                }
                if let Some(target) = peel_annotated_tag(repo, &tag_oid) {
                    if wants.contains(&target) {
                        wants.push(tag_oid);
                    }
                }
            }
        }
    }

    let objects = if has_shallow {
        let get = |oid: &Oid| match repo.store().get(oid) {
            Ok(obj) => Ok(Some(obj)),
            Err(arks_store::StoreError::NotFound(_)) => Ok(None),
            Err(e) => Err(ServerError::Msg(e.to_string())),
        };
        collect_closure_shallow_filtered(
            &wants,
            &shallow_plan.stop_parents_at,
            &shallow_plan.excluded_commits,
            filter,
            get,
        )?
    } else {
        match collect_objects_with_bitmap(repo, &wants, &haves, filter.is_some())? {
            Some(objs) => objs,
            None => {
                let get = |oid: &Oid| match repo.store().get(oid) {
                    Ok(obj) => Ok(Some(obj)),
                    Err(arks_store::StoreError::NotFound(_)) => Ok(None),
                    Err(e) => Err(ServerError::Msg(e.to_string())),
                };
                collect_closure_filtered(&wants, filter, get)?
            }
        }
    };

    let pack = if ofs_delta {
        encode_pack_with_deltas(repo.object_format(), &objects)?
    } else {
        encode_pack_streaming(repo.object_format(), &objects)?
    };
    let matched_uris = configured_packfile_uris(repo.common_dir(), &packfile_uri_protocols)?;

    let mut out = Vec::new();
    if shallow_plan.emit_section {
        out.extend(
            encode_text_line("shallow-info").map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
        for oid in &shallow_plan.new_shallows {
            out.extend(
                encode_text_line(&format!("shallow {}", oid.to_hex()))
                    .map_err(|e| ServerError::Protocol(e.to_string()))?,
            );
        }
        for oid in &shallow_plan.unshallows {
            out.extend(
                encode_text_line(&format!("unshallow {}", oid.to_hex()))
                    .map_err(|e| ServerError::Protocol(e.to_string()))?,
            );
        }
        out.extend(
            encode_packet(&Packet::Delim).map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
    }
    if !wanted_refs.is_empty() {
        out.extend(
            encode_text_line("wanted-refs").map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
        for (oid, refname) in &wanted_refs {
            out.extend(
                encode_text_line(&format!("{} {refname}", oid.to_hex()))
                    .map_err(|e| ServerError::Protocol(e.to_string()))?,
            );
        }
        out.extend(
            encode_packet(&Packet::Delim).map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
    }
    if !matched_uris.is_empty() {
        out.extend(
            encode_text_line("packfile-uris").map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
        for (hash, uri) in &matched_uris {
            out.extend(
                encode_text_line(&format!("{hash} {uri}"))
                    .map_err(|e| ServerError::Protocol(e.to_string()))?,
            );
        }
        out.extend(
            encode_packet(&Packet::Delim).map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
    }

    out.extend(encode_text_line("packfile").map_err(|e| ServerError::Protocol(e.to_string()))?);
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
                .any(|c| c == "fetch=shallow ref-in-want packfile-uris"),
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
                .any(|c| c == "fetch=shallow filter ref-in-want packfile-uris")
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

    fn seed_three_commit_chain() -> (TempDir, Repository, Oid, Oid, Oid) {
        let (dir, mut repo, c1) = seed_bare_with_format(ObjectFormat::Sha1);
        let fmt = ObjectFormat::Sha1;
        let make_commit = |repo: &mut Repository, parent: Oid, body: &[u8], ts: i64| -> Oid {
            let blob = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, body.to_vec()))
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
                    fmt,
                    &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
                )
                .unwrap();
            let sig = Signature {
                name: "arks".into(),
                email: "arks@example.invalid".into(),
                timestamp: ts,
                timezone: "+0000".into(),
            };
            let commit = Commit {
                tree: tree_oid,
                parents: vec![parent],
                author: sig.clone(),
                committer: sig,
                gpgsig: None,
                message: format!("commit {ts}\n"),
            };
            repo.store_mut()
                .put(
                    fmt,
                    &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
                )
                .unwrap()
        };
        let c2 = make_commit(&mut repo, c1, b"second commit body\n", 1_700_001_000);
        let c3 = make_commit(&mut repo, c2, b"third commit body\n", 1_700_002_000);
        repo.refs_mut()
            .update("refs/heads/main", &c3, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/base", &c1, None)
            .unwrap();
        (dir, repo, c1, c2, c3)
    }

    #[test]
    fn v2_fetch_want_ref_server_option_packfile_uris_and_object_info() {
        let (_dir, repo, _c1, _c2, c3) = seed_three_commit_chain();
        let caps = v2_capability_lines_for(&repo);
        assert!(caps.iter().any(|c| c == "object-info"));
        assert!(caps.iter().any(|c| c == "server-option"));

        // Configure packfile-uris file under $GIT_COMMON_DIR/arks/state/packfile-uris.
        let uris_file = repo.common_dir().join("arks/state/packfile-uris");
        std::fs::create_dir_all(uris_file.parent().unwrap()).unwrap();
        std::fs::write(
            &uris_file,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa https://cdn.example.invalid/p1.pack\n\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb ftp://ignored.example.invalid/p2.pack\n",
        )
        .unwrap();

        let mut req = encode_text_line("command=fetch").unwrap();
        req.extend(encode_text_line("agent=arks/2.0.0").unwrap());
        req.extend(encode_text_line("server-option=trace=1").unwrap());
        req.extend(encode_packet(&Packet::Delim).unwrap());
        req.extend(encode_text_line("want-ref refs/heads/main").unwrap());
        req.extend(encode_text_line("packfile-uris https").unwrap());
        req.extend(encode_text_line("done").unwrap());
        req.extend(encode_packet(&Packet::Flush).unwrap());

        let resp = handle_v2_request(&repo, &req, true).unwrap();
        let parsed = arks_protocol::parse_v2_fetch_sections(&resp).unwrap();
        assert_eq!(
            parsed.wanted_refs,
            vec![(c3.to_hex(), "refs/heads/main".into())]
        );
        assert_eq!(
            parsed.packfile_uris,
            vec![(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                "https://cdn.example.invalid/p1.pack".into()
            )]
        );
        let decoded = DecodedPack::decode(&parsed.packfile, ObjectFormat::Sha1).unwrap();
        assert!(decoded.objects.iter().any(|o| o.oid == c3));

        // Reject internal refs/arks/* in want-ref.
        let mut bad_req = encode_text_line("command=fetch").unwrap();
        bad_req.extend(encode_packet(&Packet::Delim).unwrap());
        bad_req.extend(encode_text_line("want-ref refs/arks/keep/secret").unwrap());
        bad_req.extend(encode_text_line("done").unwrap());
        bad_req.extend(encode_packet(&Packet::Flush).unwrap());
        assert!(handle_v2_request(&repo, &bad_req, true).is_err());

        // command=object-info returns exact payload size.
        let expected_size = repo.store().get(&c3).unwrap().payload.len() as u64;
        let info_req =
            arks_protocol::encode_v2_object_info(&[c3.to_hex()], Some("arks/2.0.0"), Some("sha1"))
                .unwrap();
        let info_resp = handle_v2_request(&repo, &info_req, true).unwrap();
        let entries = arks_protocol::parse_v2_object_info_response(&info_resp).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].oid, c3.to_hex());
        assert_eq!(entries[0].size, expected_size);
    }

    #[test]
    fn v2_fetch_shallow_deepen_relative_since_and_not() {
        let (_dir, repo, c1, c2, c3) = seed_three_commit_chain();

        // 1. deepen 1 -> shallow c3, pack has only c3's commit/tree/blob (3 objects, not c2/c1).
        let req1 = arks_protocol::encode_v2_fetch(&arks_protocol::V2FetchRequest {
            wants: vec![c3.to_hex()],
            deepen: Some(1),
            done: true,
            ..Default::default()
        })
        .unwrap();
        let resp1 = handle_v2_request(&repo, &req1, true).unwrap();
        let parsed1 = arks_protocol::parse_v2_fetch_sections(&resp1).unwrap();
        assert_eq!(parsed1.shallow, vec![c3.to_hex()]);
        assert!(parsed1.unshallow.is_empty());
        let decoded1 = DecodedPack::decode(&parsed1.packfile, ObjectFormat::Sha1).unwrap();
        assert!(decoded1.objects.iter().any(|o| o.oid == c3));
        assert!(!decoded1.objects.iter().any(|o| o.oid == c2));
        assert!(!decoded1.objects.iter().any(|o| o.oid == c1));

        // 2. deepen-relative 1 from shallow c3 -> shallow c2, unshallow c3!
        let req2 = arks_protocol::encode_v2_fetch(&arks_protocol::V2FetchRequest {
            wants: vec![c3.to_hex()],
            shallows: vec![c3.to_hex()],
            deepen: Some(1),
            deepen_relative: true,
            done: true,
            ..Default::default()
        })
        .unwrap();
        let resp2 = handle_v2_request(&repo, &req2, true).unwrap();
        let parsed2 = arks_protocol::parse_v2_fetch_sections(&resp2).unwrap();
        assert_eq!(parsed2.shallow, vec![c2.to_hex()]);
        assert_eq!(parsed2.unshallow, vec![c3.to_hex()]);
        let decoded2 = DecodedPack::decode(&parsed2.packfile, ObjectFormat::Sha1).unwrap();
        assert!(decoded2.objects.iter().any(|o| o.oid == c2));
        assert!(!decoded2.objects.iter().any(|o| o.oid == c1));

        // 3. deepen-since 1_700_000_500 -> excludes c1 (ts=1_700_000_000), marks c2 shallow!
        let req3 = arks_protocol::encode_v2_fetch(&arks_protocol::V2FetchRequest {
            wants: vec![c3.to_hex()],
            deepen_since: Some(1_700_000_500),
            done: true,
            ..Default::default()
        })
        .unwrap();
        let resp3 = handle_v2_request(&repo, &req3, true).unwrap();
        let parsed3 = arks_protocol::parse_v2_fetch_sections(&resp3).unwrap();
        assert_eq!(parsed3.shallow, vec![c2.to_hex()]);
        let decoded3 = DecodedPack::decode(&parsed3.packfile, ObjectFormat::Sha1).unwrap();
        assert!(decoded3.objects.iter().any(|o| o.oid == c3));
        assert!(decoded3.objects.iter().any(|o| o.oid == c2));
        assert!(!decoded3.objects.iter().any(|o| o.oid == c1));

        // 4. deepen-not refs/heads/base (= c1) -> excludes c1, marks c2 shallow!
        let req4 = arks_protocol::encode_v2_fetch(&arks_protocol::V2FetchRequest {
            wants: vec![c3.to_hex()],
            deepen_not: vec!["refs/heads/base".into()],
            done: true,
            ..Default::default()
        })
        .unwrap();
        let resp4 = handle_v2_request(&repo, &req4, true).unwrap();
        let parsed4 = arks_protocol::parse_v2_fetch_sections(&resp4).unwrap();
        assert_eq!(parsed4.shallow, vec![c2.to_hex()]);
        let decoded4 = DecodedPack::decode(&parsed4.packfile, ObjectFormat::Sha1).unwrap();
        assert!(decoded4.objects.iter().any(|o| o.oid == c2));
        assert!(!decoded4.objects.iter().any(|o| o.oid == c1));
    }

    #[test]
    fn v2_fetch_emits_ofs_delta_only_when_requested() {
        let (_dir, mut repo, c1) = seed_bare_with_format(ObjectFormat::Sha1);
        let fmt = ObjectFormat::Sha1;
        // Two large similar blobs so sliding-window OBJ_OFS_DELTA compression triggers cleanly.
        let mut base_blob = Vec::new();
        for i in 0..200u32 {
            base_blob.extend_from_slice(
                format!("line-{i:04}: shared delta payload content\n").as_bytes(),
            );
        }
        let mut child_blob = base_blob.clone();
        child_blob.extend_from_slice(b"line-0200: tiny suffix delta\n");

        let make_commit = |repo: &mut Repository, parent: Oid, data: Vec<u8>, ts: i64| -> Oid {
            let blob = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, data))
                .unwrap();
            let tree = Tree::new(vec![TreeEntry {
                mode: TreeMode::File,
                name: "big.txt".into(),
                oid: blob,
            }])
            .unwrap();
            let tree_oid = repo
                .store_mut()
                .put(
                    fmt,
                    &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
                )
                .unwrap();
            let sig = Signature {
                name: "arks".into(),
                email: "arks@example.invalid".into(),
                timestamp: ts,
                timezone: "+0000".into(),
            };
            let commit = Commit {
                tree: tree_oid,
                parents: vec![parent],
                author: sig.clone(),
                committer: sig,
                gpgsig: None,
                message: format!("blob commit {ts}\n"),
            };
            repo.store_mut()
                .put(
                    fmt,
                    &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
                )
                .unwrap()
        };
        let c2 = make_commit(&mut repo, c1, base_blob, 1_700_001_000);
        let c3 = make_commit(&mut repo, c2, child_blob, 1_700_002_000);
        repo.refs_mut()
            .update("refs/heads/main", &c3, None)
            .unwrap();

        let has_ofs_delta_entry = |pack: &[u8], decoded: &DecodedPack| -> bool {
            decoded
                .objects
                .iter()
                .any(|o| ((pack[o.offset as usize] >> 4) & 0x07) == 6)
        };

        // 1. Without `ofs-delta`: server MUST emit undeltified pack (zero OBJ_OFS_DELTA entries).
        let req_no_ofs = arks_protocol::encode_v2_fetch(&arks_protocol::V2FetchRequest {
            wants: vec![c3.to_hex()],
            ofs_delta: false,
            done: true,
            ..Default::default()
        })
        .unwrap();
        let resp_no_ofs = handle_v2_request(&repo, &req_no_ofs, true).unwrap();
        let parsed_no_ofs = arks_protocol::parse_v2_fetch_sections(&resp_no_ofs).unwrap();
        let decoded_no_ofs =
            DecodedPack::decode(&parsed_no_ofs.packfile, ObjectFormat::Sha1).unwrap();
        assert!(
            !has_ofs_delta_entry(&parsed_no_ofs.packfile, &decoded_no_ofs),
            "pack without ofs-delta arg must not contain OBJ_OFS_DELTA entries"
        );

        // 2. With `ofs-delta`: server emits deltified pack containing OBJ_OFS_DELTA entries.
        let req_with_ofs = arks_protocol::encode_v2_fetch(&arks_protocol::V2FetchRequest {
            wants: vec![c3.to_hex()],
            ofs_delta: true,
            done: true,
            ..Default::default()
        })
        .unwrap();
        let resp_with_ofs = handle_v2_request(&repo, &req_with_ofs, true).unwrap();
        let parsed_with_ofs = arks_protocol::parse_v2_fetch_sections(&resp_with_ofs).unwrap();
        let decoded_with_ofs =
            DecodedPack::decode(&parsed_with_ofs.packfile, ObjectFormat::Sha1).unwrap();
        assert!(
            has_ofs_delta_entry(&parsed_with_ofs.packfile, &decoded_with_ofs),
            "pack with ofs-delta arg must emit OBJ_OFS_DELTA entries for similar blobs"
        );
        assert_eq!(decoded_with_ofs.objects.len(), decoded_no_ofs.objects.len());
    }
}
