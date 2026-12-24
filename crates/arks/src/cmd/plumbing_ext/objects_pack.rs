//! Reachability walks, loose object enumeration, and pack verification helpers.

use super::packs::Packs;
use super::promised::Promised;
use super::roots::{Roots, Source, collect};
use super::unreadable::{Edge, corrupt, missing};
use crate::error::{CliError, CliResult};
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::StoreError;
use std::collections::HashMap;

/// Every object reachable from the refs, logs, indexes and stopped rebases of
/// all worktrees, and from the `extra` tips.
pub(crate) fn reachable_all(repo: &Repository, extra: &[Oid]) -> CliResult<arks_oid::OidHashSet> {
    let (seen, _) = reachable_with_name_hashes(
        repo,
        extra,
        &Packs::open(repo)?,
        arks_pack::NameHashVersion::V1,
    )?;
    Ok(seen)
}

pub(crate) type ReachableWalk = (arks_oid::OidHashSet, Vec<(Oid, u32)>);

/// Like [`reachable_all`], also returning reachable `(oid, name_hash)` pairs in
/// commit-recency / tree-walk order so adjacent revisions of the same tree or
/// file land side-by-side inside `repack`'s delta sliding window.
///
/// The callers delete what is not in the result, so an object that is needed
/// and cannot be read is an error. A missing one is accepted where Git accepts
/// it: named by a log only, behind a shallow boundary, or promised to a
/// partial clone.
///
/// `packs` is listed before the call: an object that comes into the repository
/// after the names are read here is then in none of these packs.
pub(crate) fn reachable_with_name_hashes(
    repo: &Repository,
    extra: &[Oid],
    packs: &Packs,
    hash_ver: arks_pack::NameHashVersion,
) -> CliResult<ReachableWalk> {
    use arks_oid::{OidHashSet, OidPrefixBuildHasher};
    use arks_pack::{
        NameHashVersion, pack_name_hash, pack_name_hash_v1_extend, pack_name_hash_v2_combine,
        pack_name_hash_v2_dir_extend,
    };

    let Roots { tips, staged } = collect(repo, extra)?;
    let (tips, sources): (Vec<Oid>, Vec<Source>) = tips.into_iter().unzip();
    let mut promised = Promised::new(repo);
    let mut seen = OidHashSet::with_capacity_and_hasher(4096, OidPrefixBuildHasher);
    let mut ordered: Vec<(Oid, u32)> = Vec::with_capacity(4096);
    let oid_kind = repo.oid_kind();

    // Stack item: `(oid, own_hash, child_dir_hash, has_prefix, edge)`.
    // Walk commits/trees first so HEAD's commit->tree->subtree->blob recency order
    // is preserved for delta window locality.
    let mut stack: Vec<(Oid, u32, u32, bool, Edge)> = tips
        .into_iter()
        .enumerate()
        .rev()
        .map(|(n, o)| (o, 0u32, 0u32, false, Edge::Root(n)))
        .collect();
    let mut parents: Vec<Oid> = Vec::with_capacity(4);
    let mut subtrees: Vec<(Oid, u32, u32, bool, Edge)> = Vec::new();
    while let Some((oid, own_hash, dir_hash, has_prefix, edge)) = stack.pop() {
        if !seen.insert(oid) {
            continue;
        }
        ordered.push((oid, own_hash));
        // `Some(why)`: the object is there and its content is not usable.
        let read = if packs.is_lost(repo, &oid) {
            Err(StoreError::NotFound(oid.to_hex()))
        } else {
            repo.store().visit_object(&oid, |kind, payload| {
                if !edge.allows(kind) {
                    return Some("it has the wrong type");
                }
                match kind {
                    ObjectKind::Commit => {
                        let tree_oid = commit_links(payload, &mut parents);
                        if repo.is_shallow_commit(&oid) {
                            parents.clear();
                        }
                        // Push parents first, tree last -> pop tree immediately after its commit,
                        // then pop first parent next (chronological newest-to-oldest order!).
                        for &p in parents.iter().rev() {
                            if !seen.contains(&p) {
                                stack.push((p, 0, 0, false, Edge::Parent));
                            }
                        }
                        let Some(t) = tree_oid else {
                            return Some("it names no tree");
                        };
                        if !seen.contains(&t) {
                            stack.push((t, 0, 0, false, Edge::Tree));
                        }
                    }
                    ObjectKind::Tree => {
                        subtrees.clear();
                        let slash_hash = match hash_ver {
                            NameHashVersion::V1 if has_prefix => {
                                pack_name_hash_v1_extend(dir_hash, b"/")
                            }
                            _ => dir_hash,
                        };
                        // The hash of an entry and the one its own entries start from.
                        let hashes = |name: &[u8]| match hash_ver {
                            NameHashVersion::V1 => {
                                let own = pack_name_hash_v1_extend(slash_hash, name);
                                (own, own)
                            }
                            NameHashVersion::V2 => (
                                pack_name_hash_v2_combine(dir_hash, name),
                                pack_name_hash_v2_dir_extend(dir_hash, name),
                            ),
                        };
                        let entries =
                            arks_object::Tree::visit_raw(payload, oid_kind, |mode, name, e_oid| {
                                if mode == arks_object::TreeMode::Gitlink {
                                    return;
                                }
                                if mode.is_tree() {
                                    if !seen.contains(&e_oid) {
                                        let (own, next_dir) = hashes(name);
                                        subtrees.push((e_oid, own, next_dir, true, Edge::Tree));
                                    }
                                } else if seen.insert(e_oid) {
                                    // Leaf blob has no outgoing references: never inflate during reachability walk.
                                    ordered.push((e_oid, hashes(name).0));
                                }
                            });
                        if entries.is_err() {
                            return Some("its entries cannot be read");
                        }
                        for item in subtrees.drain(..).rev() {
                            stack.push(item);
                        }
                    }
                    ObjectKind::Tag => {
                        let Some(t) = crate::cmd::shared::tag_target(payload) else {
                            return Some("it names no object");
                        };
                        if !seen.contains(&t) {
                            stack.push((t, 0, 0, false, Edge::Tag));
                        }
                    }
                    ObjectKind::Blob => {}
                }
                None
            })
        };
        match read {
            Ok(None) => {}
            Ok(Some(why)) => return Err(corrupt(repo, &oid, why)),
            Err(StoreError::NotFound(_)) => {
                ordered.pop();
                if matches!(edge, Edge::Root(n) if sources[n].may_be_gone()) {
                    // Another object may still need this one.
                    seen.remove(&oid);
                } else if !promised.contains(&oid) {
                    return Err(missing(repo, &oid, edge, &sources, &ordered));
                }
            }
            Err(e) => return Err(corrupt(repo, &oid, &e.to_string())),
        }
    }
    for (oid, path) in staged {
        if seen.insert(oid) {
            ordered.push((oid, pack_name_hash(hash_ver, path.as_bytes())));
        }
    }
    Ok((seen, ordered))
}

/// The tree of a commit; its parents go to `parents`. Only the `tree ` and
/// `parent ` lines before the author are read.
fn commit_links(payload: &[u8], parents: &mut Vec<Oid>) -> Option<Oid> {
    let mut tree = None;
    parents.clear();
    for line in payload.split(|&b| b == b'\n') {
        if line.is_empty() || line.starts_with(b"author ") {
            break;
        }
        let oid = |hex: &[u8]| Oid::from_hex(std::str::from_utf8(hex).ok()?).ok();
        if let Some(hex) = line.strip_prefix(b"tree ") {
            tree = oid(hex);
        } else if let Some(hex) = line.strip_prefix(b"parent ") {
            parents.extend(oid(hex));
        }
    }
    tree
}

/// Non-empty two-hex-char fanout directories currently present under `objects/`.
pub(crate) fn loose_fanout_dirs(repo: &Repository) -> Vec<std::path::PathBuf> {
    let dir = repo.store().objects_dir();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            out.push(ent.path());
        }
    }
    out
}

/// Loose objects as (oid, path), sorted by object name.
pub(crate) fn loose_objects(repo: &Repository) -> Vec<(Oid, std::path::PathBuf)> {
    let mut out = Vec::new();
    for fanout in loose_fanout_dirs(repo) {
        let Some(prefix) = fanout.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(inner) = std::fs::read_dir(&fanout) else {
            continue;
        };
        for obj in inner.flatten() {
            let fname = obj.file_name();
            let Some(rest) = fname.to_str() else { continue };
            let mut hex = String::with_capacity(2 + rest.len());
            hex.push_str(prefix);
            hex.push_str(rest);
            if let Ok(oid) = Oid::from_hex(&hex) {
                out.push((oid, obj.path()));
            }
        }
    }
    out.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    out
}

/// `verify-pack` for one pack/idx pair: checks the pack checksum, every
/// object, and the idx; returns the verbose / stat text.
pub(crate) fn verify_one_pack(
    pack: &std::path::Path,
    idx: &std::path::Path,
    format: arks_store::ObjectFormat,
    verbose: bool,
    stat_only: bool,
) -> CliResult<String> {
    let bytes = std::fs::read(pack).map_err(|e| {
        CliError::Msg(format!(
            "packfile {} cannot be accessed: {e}",
            pack.display()
        ))
    })?;
    let idx_bytes =
        std::fs::read(idx).map_err(|e| CliError::Msg(format!("{}: {e}", idx.display())))?;
    let index = arks_pack::PackIndex::decode(&idx_bytes, format)
        .map_err(|e| CliError::Msg(format!("{}: {e}", idx.display())))?;
    let decoded = arks_pack::DecodedPack::decode(&bytes, format)
        .map_err(|e| CliError::Msg(format!("{}: {e}", pack.display())))?;
    if index.entries.len() != decoded.objects.len() || index.pack_checksum != decoded.checksum {
        return Err(CliError::Msg(format!(
            "Packfile index for {} SHA1 mismatch",
            pack.display()
        )));
    }
    if !verbose && !stat_only {
        return Ok(String::new());
    }
    let hash_len = format.digest_len();
    let body_end = bytes.len() - hash_len;
    let mut by_offset: Vec<&arks_pack::ResolvedObject> = decoded.objects.iter().collect();
    by_offset.sort_by_key(|o| o.offset);
    let offsets: Vec<u64> = by_offset.iter().map(|o| o.offset).collect();
    let oid_at: HashMap<u64, Oid> = by_offset.iter().map(|o| (o.offset, o.oid)).collect();
    // Per entry: (declared size, base offset if delta).
    let mut meta: HashMap<u64, (u64, Option<u64>)> = HashMap::new();
    for &off in &offsets {
        let mut p = off as usize;
        let mut c = bytes[p];
        p += 1;
        let ty = (c >> 4) & 7;
        let mut size = u64::from(c & 15);
        let mut shift = 4;
        while c & 0x80 != 0 {
            c = bytes[p];
            p += 1;
            size |= u64::from(c & 0x7f) << shift;
            shift += 7;
        }
        let base = match ty {
            6 => {
                let mut c = bytes[p];
                p += 1;
                let mut ofs = u64::from(c & 0x7f);
                while c & 0x80 != 0 {
                    c = bytes[p];
                    p += 1;
                    ofs = ((ofs + 1) << 7) | u64::from(c & 0x7f);
                }
                Some(off - ofs)
            }
            7 => {
                let base = Oid::from_bytes(
                    match format {
                        arks_store::ObjectFormat::Sha1 => arks_oid::OidKind::Sha1,
                        _ => arks_oid::OidKind::Sha256,
                    },
                    &bytes[p..p + hash_len],
                )
                .ok();
                base.and_then(|b| decoded.objects.iter().find(|o| o.oid == b))
                    .map(|o| o.offset)
            }
            _ => None,
        };
        meta.insert(off, (size, base));
    }
    let depth = |mut off: u64| {
        let mut d = 0usize;
        while let Some((_, Some(b))) = meta.get(&off) {
            d += 1;
            off = *b;
        }
        d
    };
    let mut out = String::new();
    let mut chains: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    let mut non_delta = 0usize;
    // Objects are listed in idx (object name) order? git lists in pack order.
    for (i, o) in by_offset.iter().enumerate() {
        let next = offsets.get(i + 1).copied().unwrap_or(body_end as u64);
        let (size, base) = meta[&o.offset];
        let in_pack = next - o.offset;
        match base {
            None => {
                non_delta += 1;
                if !stat_only {
                    out.push_str(&format!(
                        "{} {:<6} {size} {in_pack} {}\n",
                        o.oid.to_hex(),
                        o.object.kind.as_str(),
                        o.offset
                    ));
                }
            }
            Some(b) => {
                let d = depth(o.offset);
                *chains.entry(d).or_default() += 1;
                if !stat_only {
                    out.push_str(&format!(
                        "{} {:<6} {size} {in_pack} {} {d} {}\n",
                        o.oid.to_hex(),
                        o.object.kind.as_str(),
                        o.offset,
                        oid_at.get(&b).map(Oid::to_hex).unwrap_or_default()
                    ));
                }
            }
        }
    }
    if non_delta > 0 {
        out.push_str(&format!("non delta: {non_delta} objects\n"));
    }
    for (d, n) in chains {
        out.push_str(&format!(
            "chain length = {d}: {n} object{}\n",
            if n == 1 { "" } else { "s" }
        ));
    }
    Ok(out)
}
