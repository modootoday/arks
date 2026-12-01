//! upload-pack service (fetch/clone path).

use crate::advertise::{
    encode_http_advertisement, encode_pack_advertisement, is_internal_arks_ref,
};
use crate::error::ServerError;
use crate::walk::{ObjectFilter, collect_closure_filtered};
use arks_config::ConfigSet;
use arks_oid::Oid;
use arks_pack::EncodedPack;
use arks_protocol::{Packet, decode_packet, decode_text_line, encode_packet, encode_text_line};
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::{ObjectFormat, ObjectStore};

type RefsAndCaps = (Vec<(String, Oid)>, Vec<String>);
type RefsAndHead = (Vec<(String, Oid)>, Option<String>);

/// True when `uploadpack.allowFilter` is enabled in repository or global Git config.
/// Primary: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-uploadpackallowFilter>.
pub(crate) fn uploadpack_allow_filter(repo: &Repository) -> bool {
    ConfigSet::load(Some(repo.common_dir()))
        .get_bool("uploadpack.allowFilter")
        .unwrap_or(false)
}

fn upload_caps(repo: &Repository) -> Result<RefsAndCaps, ServerError> {
    let (refs, head) = list_refs_and_head(repo)?;
    let mut caps = vec![
        "ofs-delta".into(),
        "side-band-64k".into(),
        "no-progress".into(),
        "include-tag".into(),
        "agent=arks/0.0.0".into(),
    ];
    if uploadpack_allow_filter(repo) {
        caps.push("filter".into());
    }
    if repo.object_format() == ObjectFormat::Sha256 {
        caps.push("object-format=sha256".into());
    }
    if let Some(h) = &head {
        caps.insert(0, format!("symref=HEAD:{h}"));
    }
    Ok((refs, caps))
}

/// Smart-HTTP upload-pack advertisement (`# service=git-upload-pack`).
pub fn upload_advertisement(repo: &Repository) -> Result<Vec<u8>, ServerError> {
    let (refs, caps) = upload_caps(repo)?;
    encode_http_advertisement("git-upload-pack", &caps, &refs)
}

/// Pack-protocol duplex advertisement (SSH / `git://` / stdio) — no HTTP service line.
pub fn upload_pack_advertisement(repo: &Repository) -> Result<Vec<u8>, ServerError> {
    let (refs, caps) = upload_caps(repo)?;
    encode_pack_advertisement(&caps, &refs)
}

pub fn upload_pack_result(repo: &Repository, body: &[u8]) -> Result<Vec<u8>, ServerError> {
    upload_pack_result_with_nak(repo, body, true)
}

/// Like [`upload_pack_result`], but skip the leading NAK when negotiation already
/// sent one (avoids `bad band #78` when the client has entered side-band mode).
pub fn upload_pack_result_with_nak(
    repo: &Repository,
    body: &[u8],
    include_nak: bool,
) -> Result<Vec<u8>, ServerError> {
    let req = parse_upload_request(body)?;
    let mut wants = req.wants;
    let filter = match req.filter_spec {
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
    let want_sideband = request_wants_sideband(body);
    if request_has_cap(body, "include-tag") {
        include_tags_for(repo, &mut wants)?;
    }
    if wants.is_empty() {
        return if want_sideband {
            sideband_pack(&[], include_nak)
        } else {
            raw_pack_result(&[], include_nak)
        };
    }
    // J-CLONE-LOCAL / bare clone: tips already live in objects/pack/*.pack.
    // Reuse the on-disk pack when no negotiation `have`s or shallow/filter
    // clauses apply instead of re-walking + zlib re-encoding undeltified.
    if req.haves.is_empty() && !req.has_shallow_or_filter && filter.is_none() {
        if let Some(pack) = try_reuse_on_disk_pack(repo, &wants)? {
            return if want_sideband {
                sideband_pack(&pack, include_nak)
            } else {
                raw_pack_result(&pack, include_nak)
            };
        }
    }
    let objects = match collect_objects_with_bitmap(
        repo,
        &wants,
        &req.haves,
        req.has_shallow_or_filter || filter.is_some(),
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
    if want_sideband {
        sideband_pack(&pack, include_nak)
    } else {
        raw_pack_result(&pack, include_nak)
    }
}

/// Attempt fast reachability collection via `.bitmap` when no shallow/filter
/// options apply. Returns `Ok(Some(objects))` only when the bitmap covers all
/// `wants` (and every known `have`) cleanly; fails closed with `Ok(None)` so
/// the caller falls back to `collect_closure`.
pub(crate) fn collect_objects_with_bitmap(
    repo: &Repository,
    wants: &[Oid],
    haves: &[Oid],
    has_shallow_or_filter: bool,
) -> Result<Option<Vec<arks_object::RawObject>>, ServerError> {
    if has_shallow_or_filter || wants.is_empty() {
        return Ok(None);
    }
    let Some(bitmap) =
        arks_pack::BitmapIndex::open(repo.store().objects_dir(), repo.object_format())
    else {
        return Ok(None);
    };
    let mut known_haves = Vec::new();
    for h in haves {
        if repo.store().exists(h).unwrap_or(false) {
            known_haves.push(*h);
        }
    }
    let mut parents_of = |oid: &Oid| -> Option<Vec<Oid>> {
        repo.store()
            .visit_object(oid, |kind, payload| {
                if kind != arks_object::ObjectKind::Commit {
                    return None;
                }
                let mut parents = Vec::new();
                for line in payload.split(|&b| b == b'\n') {
                    if line.is_empty() || line.starts_with(b"author ") {
                        break;
                    }
                    if let Some(rest) = line.strip_prefix(b"parent ") {
                        let s = std::str::from_utf8(rest).ok()?;
                        parents.push(Oid::from_hex(s).ok()?);
                    }
                }
                Some(parents)
            })
            .ok()
            .flatten()
    };
    let Some(oids) =
        bitmap.collect_reachable_oids(wants, &known_haves, true, true, true, true, &mut parents_of)
    else {
        return Ok(None);
    };
    let mut objects = Vec::with_capacity(oids.len());
    for (oid, _) in oids {
        match repo.store().get(&oid) {
            Ok(obj) => objects.push(obj),
            Err(_) => return Ok(None),
        }
    }
    Ok(Some(objects))
}

/// Stream an undeltified pack directly into a pre-sized buffer using
/// `EncodedPack::write_undeltified_streaming` (reusing a single `PackCompressor`
/// without allocating an unused `.idx`).
pub(crate) fn encode_pack_streaming(
    format: ObjectFormat,
    objects: &[arks_object::RawObject],
) -> Result<Vec<u8>, ServerError> {
    let cap_hint = objects
        .iter()
        .map(|o| (o.payload.len() / 2).saturating_add(16))
        .fold(64usize, usize::saturating_add);
    let streamed =
        EncodedPack::write_undeltified_streaming(format, objects, Vec::with_capacity(cap_hint))
            .map_err(|e| ServerError::Protocol(format!("pack encode: {e}")))?;
    Ok(streamed.writer)
}

/// Encode `objects` into a packfile with sliding-window `OBJ_OFS_DELTA` compression.
///
/// Deduplicates objects by OID, sorts by `(ObjectKind, payload.len() desc)` so larger
/// bases precede smaller targets of the same type, and tries up to `WINDOW = 10` recent
/// bases (max chain depth `50`). Falls back to a full object entry unless a delta saves
/// at least half of the target's raw payload bytes.
pub(crate) fn encode_pack_with_deltas(
    format: ObjectFormat,
    objects: &[arks_object::RawObject],
) -> Result<Vec<u8>, ServerError> {
    const WINDOW: usize = 10;
    const MAX_DEPTH: usize = 50;
    const MIN_DELTA_LEN: usize = 32;

    if objects.is_empty() {
        let writer = arks_pack::PackWriter::new(format, 0, None);
        return Ok(writer.finish().pack);
    }

    let mut seen = std::collections::HashSet::with_capacity(objects.len());
    let mut items: Vec<(Oid, usize)> = Vec::with_capacity(objects.len());
    for (idx, obj) in objects.iter().enumerate() {
        let oid = obj
            .oid(format)
            .map_err(|e| ServerError::Protocol(format!("object oid: {e}")))?;
        if seen.insert(oid) {
            items.push((oid, idx));
        }
    }

    let kind_rank = |k: arks_object::ObjectKind| -> u8 {
        match k {
            arks_object::ObjectKind::Commit => 0,
            arks_object::ObjectKind::Tree => 1,
            arks_object::ObjectKind::Blob => 2,
            arks_object::ObjectKind::Tag => 3,
        }
    };
    items.sort_by(|a, b| {
        let oa = &objects[a.1];
        let ob = &objects[b.1];
        kind_rank(oa.kind)
            .cmp(&kind_rank(ob.kind))
            .then_with(|| ob.payload.len().cmp(&oa.payload.len()))
            .then_with(|| a.0.as_bytes().cmp(b.0.as_bytes()))
    });

    let byte_hint: usize = items
        .iter()
        .map(|&(_, idx)| (objects[idx].payload.len() / 2).saturating_add(16))
        .fold(64usize, usize::saturating_add);
    let count = u32::try_from(items.len())
        .map_err(|_| ServerError::Protocol("pack object count exceeds u32".into()))?;
    let mut writer = arks_pack::PackWriter::with_capacity(format, count, None, byte_hint);

    struct WindowBase<'a> {
        oid: Oid,
        depth: usize,
        index: arks_pack::DeltaIndex<'a>,
    }

    let mut cur_kind: Option<arks_object::ObjectKind> = None;
    let mut window: std::collections::VecDeque<WindowBase<'_>> =
        std::collections::VecDeque::with_capacity(WINDOW);

    for (oid, idx) in items {
        let obj = &objects[idx];
        if cur_kind != Some(obj.kind) {
            cur_kind = Some(obj.kind);
            window.clear();
        }
        let mut chosen_depth = 0usize;
        let mut best: Option<(Oid, usize, Vec<u8>)> = None;
        if obj.payload.len() >= MIN_DELTA_LEN {
            let mut best_limit = obj.payload.len() / 2;
            for base in &window {
                if base.depth >= MAX_DEPTH {
                    continue;
                }
                if let Some(delta) = base.index.create_delta(&obj.payload, best_limit) {
                    if delta.len() < best_limit {
                        best_limit = delta.len();
                        best = Some((base.oid, base.depth + 1, delta));
                    }
                }
            }
        }
        if let Some((base_oid, depth, delta)) = best {
            writer
                .add_ofs_delta(oid, &base_oid, &delta)
                .map_err(|e| ServerError::Protocol(format!("pack delta encode: {e}")))?;
            chosen_depth = depth;
        } else {
            writer
                .add_full(oid, obj.kind, &obj.payload)
                .map_err(|e| ServerError::Protocol(format!("pack full encode: {e}")))?;
        }
        if chosen_depth < MAX_DEPTH && obj.payload.len() >= MIN_DELTA_LEN {
            if let Some(index) = arks_pack::DeltaIndex::build(&obj.payload) {
                if window.len() == WINDOW {
                    window.pop_front();
                }
                window.push_back(WindowBase {
                    oid,
                    depth: chosen_depth,
                    index,
                });
            }
        }
    }

    Ok(writer.finish().pack)
}

/// When every `want` is present in a single on-disk pack+idx, return that pack's
/// bytes. Extra objects in the pack are fine (client did not request thin-pack).
fn try_reuse_on_disk_pack(
    repo: &Repository,
    wants: &[Oid],
) -> Result<Option<Vec<u8>>, ServerError> {
    let pack_dir = repo.store().objects_dir().join("pack");
    if !pack_dir.is_dir() {
        return Ok(None);
    }
    let entries = std::fs::read_dir(&pack_dir).map_err(|e| ServerError::Msg(e.to_string()))?;
    for entry in entries {
        let entry = entry.map_err(|e| ServerError::Msg(e.to_string()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.ends_with(".pack") {
            continue;
        }
        let pack_path = entry.path();
        let idx_path = pack_path.with_extension("idx");
        if !idx_path.is_file() {
            continue;
        }
        let idx_bytes = std::fs::read(&idx_path).map_err(|e| ServerError::Msg(e.to_string()))?;
        let idx = match arks_pack::PackIndex::decode(&idx_bytes, repo.object_format()) {
            Ok(i) => i,
            Err(_) => continue,
        };
        if wants.iter().all(|w| idx.lookup(w).is_some()) {
            let pack = std::fs::read(&pack_path).map_err(|e| ServerError::Msg(e.to_string()))?;
            if std::env::var_os("ARKS_SERVER_PROFILE").is_some() {
                eprintln!(
                    "UPLOAD_PACK_REUSE path={} wants={} bytes={}",
                    pack_path.display(),
                    wants.len(),
                    pack.len()
                );
            }
            return Ok(Some(pack));
        }
    }
    Ok(None)
}

fn list_refs_and_head(repo: &Repository) -> Result<RefsAndHead, ServerError> {
    let mut refs = repo
        .refs()
        .list_refs("refs/")
        .map_err(|e| ServerError::Msg(e.to_string()))?;
    refs.retain(|(name, _)| !is_internal_arks_ref(name));
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    let head = match repo.head_target() {
        Ok(RefTarget::Symbolic(t)) => {
            if is_internal_arks_ref(&t) {
                None
            } else {
                if let Ok(oid) = repo.refs().resolve("HEAD") {
                    if !refs.iter().any(|(n, _)| n == "HEAD") {
                        refs.insert(0, ("HEAD".into(), oid));
                    }
                }
                Some(t)
            }
        }
        Ok(RefTarget::Direct(oid)) => {
            if !refs.iter().any(|(n, _)| n == "HEAD") {
                refs.insert(0, ("HEAD".into(), oid));
            }
            None
        }
        Err(_) => None,
    };
    Ok((refs, head))
}

struct UploadRequest {
    wants: Vec<Oid>,
    haves: Vec<Oid>,
    has_shallow_or_filter: bool,
    filter_spec: Option<String>,
}

fn parse_upload_request(body: &[u8]) -> Result<UploadRequest, ServerError> {
    let mut offset = 0;
    let mut wants = Vec::new();
    let mut haves = Vec::new();
    let mut has_shallow_or_filter = false;
    let mut filter_spec = None;
    while offset < body.len() {
        let (packet, n) =
            decode_packet(&body[offset..]).map_err(|e| ServerError::Protocol(e.to_string()))?;
        offset += n;
        match packet {
            Packet::Flush => {
                // continue for have/done after flush
            }
            Packet::Data(payload) => {
                let text =
                    decode_text_line(&payload).map_err(|e| ServerError::Protocol(e.to_string()))?;
                if let Some(rest) = text.strip_prefix("want ") {
                    let hex = rest.split_whitespace().next().unwrap_or("");
                    let oid = Oid::from_hex(hex)
                        .map_err(|e| ServerError::Protocol(format!("want oid: {e}")))?;
                    if !wants.contains(&oid) {
                        wants.push(oid);
                    }
                } else if let Some(rest) = text.strip_prefix("have ") {
                    let hex = rest.split_whitespace().next().unwrap_or("");
                    if let Ok(oid) = Oid::from_hex(hex) {
                        if !haves.contains(&oid) {
                            haves.push(oid);
                        }
                    }
                } else if let Some(spec) = text.strip_prefix("filter ") {
                    if filter_spec.is_some() {
                        return Err(ServerError::Protocol(
                            "multiple filter lines are not supported".into(),
                        ));
                    }
                    filter_spec = Some(spec.trim().to_string());
                    has_shallow_or_filter = true;
                } else if text.starts_with("shallow ") || text.starts_with("deepen") {
                    has_shallow_or_filter = true;
                }
            }
            _ => {}
        }
    }
    Ok(UploadRequest {
        wants,
        haves,
        has_shallow_or_filter,
        filter_spec,
    })
}

/// True when the first `want` line lists `side-band` / `side-band-64k`.
/// gitprotocol-capabilities `include-tag`: send every annotated tag (and the
/// tags it points to) whose peeled object is a commit the pack already holds,
/// so a client that auto-follows tags gets the tag objects in the same pack.
fn include_tags_for(repo: &Repository, wants: &mut Vec<Oid>) -> Result<(), ServerError> {
    let tags = repo
        .refs()
        .list_refs("refs/tags/")
        .map_err(|e| ServerError::Msg(e.to_string()))?;
    let mut annotated: Vec<(Oid, Oid)> = Vec::new();
    for (name, oid) in &tags {
        if is_internal_arks_ref(name) {
            continue;
        }
        if let Some(peeled) = peel_annotated(repo, oid)? {
            annotated.push((*oid, peeled));
        }
    }
    if annotated.is_empty() {
        return Ok(());
    }
    let reachable = reachable_commits(repo, wants)?;
    for (tag, peeled) in annotated {
        if reachable.contains(&peeled) && !wants.contains(&tag) {
            wants.push(tag);
        }
    }
    Ok(())
}

/// The non-tag object an annotated tag (chain) points to; `None` when `oid`
/// is not a tag object (a lightweight tag needs no extra object).
fn peel_annotated(repo: &Repository, oid: &Oid) -> Result<Option<Oid>, ServerError> {
    let mut cur = *oid;
    let mut seen_tag = false;
    for _ in 0..32 {
        let obj = match repo.store().get(&cur) {
            Ok(o) => o,
            Err(arks_store::StoreError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(ServerError::Msg(e.to_string())),
        };
        if obj.kind != arks_object::ObjectKind::Tag {
            return Ok(seen_tag.then_some(cur));
        }
        seen_tag = true;
        let target = std::str::from_utf8(&obj.payload)
            .ok()
            .and_then(|t| t.lines().find_map(|l| l.strip_prefix("object ")))
            .and_then(|h| Oid::from_hex(h.trim()).ok());
        match target {
            Some(t) => cur = t,
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// Commits reachable from `tips` (tag tips peeled), walking parents only.
fn reachable_commits(
    repo: &Repository,
    tips: &[Oid],
) -> Result<std::collections::HashSet<Oid>, ServerError> {
    let mut seen = std::collections::HashSet::new();
    let mut stack: Vec<Oid> = Vec::new();
    for tip in tips {
        stack.push(peel_annotated(repo, tip)?.unwrap_or(*tip));
    }
    while let Some(oid) = stack.pop() {
        if !seen.insert(oid) {
            continue;
        }
        let obj = match repo.store().get(&oid) {
            Ok(o) => o,
            Err(arks_store::StoreError::NotFound(_)) => continue,
            Err(e) => return Err(ServerError::Msg(e.to_string())),
        };
        if obj.kind != arks_object::ObjectKind::Commit {
            continue;
        }
        let commit = arks_object::Commit::decode(&obj.payload)
            .map_err(|e| ServerError::Protocol(e.to_string()))?;
        stack.extend(commit.parents);
    }
    Ok(seen)
}

/// Whether the first `want` line of the request lists capability `cap`.
fn request_has_cap(body: &[u8], cap: &str) -> bool {
    let mut offset = 0;
    while offset < body.len() {
        let Ok((packet, n)) = decode_packet(&body[offset..]) else {
            break;
        };
        offset += n;
        match packet {
            Packet::Flush => break,
            Packet::Data(payload) => {
                let Ok(text) = decode_text_line(&payload) else {
                    continue;
                };
                if let Some(rest) = text.strip_prefix("want ") {
                    return rest.split_whitespace().any(|c| c == cap);
                }
            }
            _ => {}
        }
    }
    false
}

fn request_wants_sideband(body: &[u8]) -> bool {
    let mut offset = 0;
    while offset < body.len() {
        let Ok((packet, n)) = decode_packet(&body[offset..]) else {
            break;
        };
        offset += n;
        match packet {
            Packet::Flush => break,
            Packet::Data(payload) => {
                let Ok(text) = decode_text_line(&payload) else {
                    continue;
                };
                if let Some(rest) = text.strip_prefix("want ") {
                    return rest
                        .split_whitespace()
                        .any(|c| c == "side-band" || c == "side-band-64k");
                }
            }
            _ => {}
        }
    }
    false
}

fn sideband_pack(pack: &[u8], include_nak: bool) -> Result<Vec<u8>, ServerError> {
    // Optional final NAK then side-band-64k pack (gitprotocol-pack).
    let mut out = Vec::new();
    if include_nak {
        out.extend(encode_text_line("NAK").map_err(|e| ServerError::Protocol(e.to_string()))?);
    }
    const CHUNK: usize = 65_514; // 1 band byte + payload ≤ 65516
    for chunk in pack.chunks(CHUNK) {
        let mut payload = Vec::with_capacity(1 + chunk.len());
        payload.push(1); // side-band stream 1 = pack data
        payload.extend_from_slice(chunk);
        out.extend(
            encode_packet(&Packet::Data(payload))
                .map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    Ok(out)
}

/// NAK (optional) + raw PACK when the client omitted side-band caps.
fn raw_pack_result(pack: &[u8], include_nak: bool) -> Result<Vec<u8>, ServerError> {
    let mut out = Vec::with_capacity(pack.len() + 8);
    if include_nak {
        out.extend(encode_text_line("NAK").map_err(|e| ServerError::Protocol(e.to_string()))?);
    }
    out.extend_from_slice(pack);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use tempfile::TempDir;

    fn seed_repo_with_internal_refs() -> (TempDir, Repository, Oid) {
        let dir = TempDir::new().unwrap();
        let git = dir.path();
        std::fs::create_dir_all(git.join("objects")).unwrap();
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(git).unwrap();
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"hello\n".to_vec()),
            )
            .unwrap();
        let tree = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "a.txt".into(),
            oid: blob,
        }])
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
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
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/arks/keep/pin1", &oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/arks/fabric/alice/change1", &oid, None)
            .unwrap();
        (dir, repo, oid)
    }

    #[test]
    fn upload_advertisements_hide_internal_arks_refs() {
        let (_dir, repo, _oid) = seed_repo_with_internal_refs();
        let http_ad = String::from_utf8_lossy(&upload_advertisement(&repo).unwrap()).into_owned();
        assert!(http_ad.contains("refs/heads/main"), "{http_ad}");
        assert!(!http_ad.contains("refs/arks/"), "{http_ad}");

        let pack_ad =
            String::from_utf8_lossy(&upload_pack_advertisement(&repo).unwrap()).into_owned();
        assert!(pack_ad.contains("refs/heads/main"), "{pack_ad}");
        assert!(!pack_ad.contains("refs/arks/"), "{pack_ad}");
        assert!(
            !pack_ad.contains(" filter"),
            "filter cap must stay disabled by default: {pack_ad}"
        );
    }

    #[test]
    fn upload_pack_honors_allow_filter_and_fails_closed_when_disabled() {
        let (dir, repo, oid) = seed_repo_with_internal_refs();

        let mut req = encode_text_line(&format!("want {} filter", oid.to_hex())).unwrap();
        req.extend(encode_text_line("filter blob:none").unwrap());
        req.extend(encode_packet(&Packet::Flush).unwrap());
        req.extend(encode_text_line("done").unwrap());

        // Disabled by default -> fail closed.
        assert!(upload_pack_result(&repo, &req).is_err());

        // Enable uploadpack.allowFilter = true -> advertise filter and omit blobs.
        std::fs::write(
            dir.path().join("config"),
            "[uploadpack]\n\tallowFilter = true\n",
        )
        .unwrap();
        let ad = String::from_utf8_lossy(&upload_advertisement(&repo).unwrap()).into_owned();
        assert!(ad.contains("filter"), "missing filter cap: {ad}");

        let resp = upload_pack_result(&repo, &req).unwrap();
        // Raw pack follows "0008NAK\n".
        let pack_start = resp.windows(4).position(|w| w == b"PACK").unwrap();
        let decoded =
            arks_pack::DecodedPack::decode(&resp[pack_start..], ObjectFormat::Sha1).unwrap();
        assert_eq!(
            decoded.objects.len(),
            2,
            "blob:none must omit blob (commit + tree)"
        );
        assert!(
            decoded
                .objects
                .iter()
                .all(|o| o.object.kind != ObjectKind::Blob)
        );
    }

    fn encode_ewah_simple(bits: &[usize]) -> Vec<u8> {
        let bit_size = bits.iter().max().map_or(0, |m| m + 1);
        let nwords = bit_size.div_ceil(64);
        let mut words = vec![0u64; nwords];
        for &b in bits {
            words[b / 64] |= 1u64 << (b % 64);
        }
        let mut buf: Vec<u64> = vec![0];
        let mut rlw = 0usize;
        let max_run: u64 = (1 << 32) - 1;
        let max_lit: u64 = (1 << 31) - 1;
        for w in words {
            if w == 0 || w == u64::MAX {
                let bit = u64::from(w != 0);
                let r = buf[rlw];
                let run_len = (r >> 1) & max_run;
                let lits = r >> 33;
                if lits == 0 && (run_len == 0 || (r & 1) == bit) && run_len < max_run {
                    buf[rlw] = (r & !1 & !(max_run << 1)) | bit | ((run_len + 1) << 1);
                } else {
                    buf.push(bit | (1 << 1));
                    rlw = buf.len() - 1;
                }
            } else {
                let r = buf[rlw];
                let lits = r >> 33;
                if lits < max_lit {
                    buf[rlw] = (r & ((1u64 << 33) - 1)) | ((lits + 1) << 33);
                } else {
                    buf.push(1u64 << 33);
                    rlw = buf.len() - 1;
                }
                buf.push(w);
            }
        }
        let mut out = Vec::with_capacity(12 + buf.len() * 8);
        out.extend_from_slice(&(bit_size as u32).to_be_bytes());
        out.extend_from_slice(&(buf.len() as u32).to_be_bytes());
        for w in &buf {
            out.extend_from_slice(&w.to_be_bytes());
        }
        out.extend_from_slice(&(rlw as u32).to_be_bytes());
        out
    }

    #[test]
    fn upload_and_v2_use_bitmap_fast_path_and_fail_closed() {
        let dir = TempDir::new().unwrap();
        let git = dir.path();
        std::fs::create_dir_all(git.join("objects/pack")).unwrap();
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git.join("config"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
        )
        .unwrap();

        let sig = Signature {
            name: "arks".into(),
            email: "arks@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let b1 = RawObject::new(ObjectKind::Blob, b"first\n".to_vec());
        let b1_oid = b1.oid(ObjectFormat::Sha1).unwrap();
        let t1 = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "a.txt".into(),
            oid: b1_oid,
        }])
        .unwrap();
        let t1_obj = RawObject::new(ObjectKind::Tree, t1.encode().unwrap());
        let t1_oid = t1_obj.oid(ObjectFormat::Sha1).unwrap();
        let c1 = Commit {
            tree: t1_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig.clone(),
            gpgsig: None,
            message: "c1\n".into(),
        };
        let c1_obj = RawObject::new(ObjectKind::Commit, c1.encode().unwrap());
        let c1_oid = c1_obj.oid(ObjectFormat::Sha1).unwrap();

        let b2 = RawObject::new(ObjectKind::Blob, b"second\n".to_vec());
        let b2_oid = b2.oid(ObjectFormat::Sha1).unwrap();
        let t2 = Tree::new(vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "a.txt".into(),
                oid: b1_oid,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "b.txt".into(),
                oid: b2_oid,
            },
        ])
        .unwrap();
        let t2_obj = RawObject::new(ObjectKind::Tree, t2.encode().unwrap());
        let t2_oid = t2_obj.oid(ObjectFormat::Sha1).unwrap();
        let c2 = Commit {
            tree: t2_oid,
            parents: vec![c1_oid],
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "c2\n".into(),
        };
        let c2_obj = RawObject::new(ObjectKind::Commit, c2.encode().unwrap());
        let c2_oid = c2_obj.oid(ObjectFormat::Sha1).unwrap();

        // Pack order: [c1(0), t1(1), b1(2), c2(3), t2(4), b2(5)]
        let objs = vec![c1_obj, t1_obj, b1, c2_obj, t2_obj, b2];
        let encoded = EncodedPack::from_undeltified(ObjectFormat::Sha1, &objs).unwrap();
        let idx = arks_pack::PackIndex::decode(&encoded.idx, ObjectFormat::Sha1).unwrap();
        let hex: String = idx
            .pack_checksum
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let pack_dir = git.join("objects/pack");
        std::fs::write(pack_dir.join(format!("pack-{hex}.pack")), &encoded.pack).unwrap();
        std::fs::write(pack_dir.join(format!("pack-{hex}.idx")), &encoded.idx).unwrap();
        std::fs::write(
            pack_dir.join(format!("pack-{hex}.rev")),
            arks_pack::encode_rev(&idx),
        )
        .unwrap();

        let idx_pos = |oid: Oid| idx.entries.iter().position(|e| e.oid == oid).unwrap() as u32;
        let mut bm = Vec::new();
        bm.extend_from_slice(b"BITM");
        bm.extend_from_slice(&1u16.to_be_bytes());
        bm.extend_from_slice(&arks_pack::BITMAP_OPT_FULL_DAG.to_be_bytes());
        bm.extend_from_slice(&2u32.to_be_bytes());
        bm.extend_from_slice(&idx.pack_checksum);
        bm.extend_from_slice(&encode_ewah_simple(&[0, 3])); // commits
        bm.extend_from_slice(&encode_ewah_simple(&[1, 4])); // trees
        bm.extend_from_slice(&encode_ewah_simple(&[2, 5])); // blobs
        bm.extend_from_slice(&encode_ewah_simple(&[])); // tags
        bm.extend_from_slice(&idx_pos(c1_oid).to_be_bytes());
        bm.push(0);
        bm.push(0);
        bm.extend_from_slice(&encode_ewah_simple(&[0, 1, 2]));
        bm.extend_from_slice(&idx_pos(c2_oid).to_be_bytes());
        bm.push(0);
        bm.push(0);
        bm.extend_from_slice(&encode_ewah_simple(&[0, 1, 2, 3, 4, 5]));
        arks_pack::trailer(&mut bm, ObjectFormat::Sha1);
        let bm_path = pack_dir.join(format!("pack-{hex}.bitmap"));
        std::fs::write(&bm_path, &bm).unwrap();

        let mut repo = Repository::open(git).unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c2_oid, None)
            .unwrap();

        // Full want via bitmap collects all 6 objects.
        let full = collect_objects_with_bitmap(&repo, &[c2_oid], &[], false)
            .unwrap()
            .expect("bitmap hit");
        assert_eq!(full.len(), 6);

        // Incremental want c2 with have c1 returns only the 3 new objects (c2, t2, b2).
        let inc = collect_objects_with_bitmap(&repo, &[c2_oid], &[c1_oid], false)
            .unwrap()
            .expect("incremental bitmap hit");
        assert_eq!(inc.len(), 3);

        // Shallow/filter bypasses bitmap fail-closed.
        assert!(
            collect_objects_with_bitmap(&repo, &[c2_oid], &[], true)
                .unwrap()
                .is_none()
        );

        // Protocol v2 fetch with `have c1` streams a 3-object incremental pack.
        let mut req = encode_text_line("command=fetch").unwrap();
        req.extend(encode_packet(&Packet::Delim).unwrap());
        req.extend(encode_text_line(&format!("want {}", c2_oid.to_hex())).unwrap());
        req.extend(encode_text_line(&format!("have {}", c1_oid.to_hex())).unwrap());
        req.extend(encode_text_line("done").unwrap());
        req.extend(encode_packet(&Packet::Flush).unwrap());
        let resp = crate::v2::handle_v2_request(&repo, &req, true).unwrap();
        let mut off = 0usize;
        let mut pack_bytes = Vec::new();
        while off < resp.len() {
            let (pkt, n) = decode_packet(&resp[off..]).unwrap();
            off += n;
            match pkt {
                Packet::Data(p) if p.first() == Some(&1) => pack_bytes.extend_from_slice(&p[1..]),
                Packet::Flush => break,
                _ => {}
            }
        }
        let decoded = arks_pack::DecodedPack::decode(&pack_bytes, ObjectFormat::Sha1).unwrap();
        assert_eq!(decoded.objects.len(), 3);

        // Corrupt bitmap fails closed and transparently falls back to collect_closure.
        std::fs::write(&bm_path, b"BITMcorrupt").unwrap();
        assert!(
            collect_objects_with_bitmap(&repo, &[c2_oid], &[c1_oid], false)
                .unwrap()
                .is_none()
        );
        let fallback_resp = crate::v2::handle_v2_request(&repo, &req, true).unwrap();
        let mut off = 0usize;
        let mut fb_pack = Vec::new();
        while off < fallback_resp.len() {
            let (pkt, n) = decode_packet(&fallback_resp[off..]).unwrap();
            off += n;
            match pkt {
                Packet::Data(p) if p.first() == Some(&1) => fb_pack.extend_from_slice(&p[1..]),
                Packet::Flush => break,
                _ => {}
            }
        }
        let fb_decoded = arks_pack::DecodedPack::decode(&fb_pack, ObjectFormat::Sha1).unwrap();
        assert_eq!(fb_decoded.objects.len(), 6);
    }

    #[test]
    fn encode_pack_with_deltas_shrinks_similar_blobs_and_decodes_losslessly() {
        let mut base = Vec::with_capacity(8192);
        for i in 0..512u32 {
            base.extend_from_slice(&format!("line-{i:04}: arks delta pack payload\n").into_bytes());
        }
        let mut modified = base.clone();
        modified.extend_from_slice(b"tail-extra-bytes-delta-target\n");
        let objs = vec![
            arks_object::RawObject::new(arks_object::ObjectKind::Blob, base.clone()),
            arks_object::RawObject::new(arks_object::ObjectKind::Blob, modified.clone()),
        ];
        let raw_pack = encode_pack_streaming(ObjectFormat::Sha1, &objs).unwrap();
        let delta_pack = encode_pack_with_deltas(ObjectFormat::Sha1, &objs).unwrap();
        assert!(
            delta_pack.len() < raw_pack.len(),
            "expected delta pack ({}) < undeltified pack ({})",
            delta_pack.len(),
            raw_pack.len()
        );
        let decoded = arks_pack::DecodedPack::decode(&delta_pack, ObjectFormat::Sha1).unwrap();
        assert_eq!(decoded.objects.len(), 2);
        let payloads: Vec<Vec<u8>> = decoded
            .objects
            .into_iter()
            .map(|o| o.object.payload)
            .collect();
        assert!(payloads.contains(&base));
        assert!(payloads.contains(&modified));
    }
}
