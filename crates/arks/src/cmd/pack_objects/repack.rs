//! Repack builder that reuses objects of the source packs (`build_repack_pack`).

use super::writer::{
    compress_entries_parallel, compute_write_order, find_deltas_parallel, kind_rank,
    load_entries_parallel,
};
use crate::error::CliResult;
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_pack::{PackIndexView, PackWriter, WrittenPack};
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

/// Build one deltified pack (`OBJ_OFS_DELTA`) in parallel for `arks repack`,
/// optionally reusing already-compressed objects and deltas from `source_packs`
/// (matching Git's default `--reuse-object` / `--reuse-delta`, disabled by `-F`/`-f`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_repack_pack(
    repo: &Repository,
    wants: &[(Oid, u32)],
    source_packs: &[PathBuf],
    reuse_object: bool,
    reuse_delta: bool,
    window: usize,
    depth: usize,
    threads: usize,
    level: Option<u32>,
) -> CliResult<Option<WrittenPack>> {
    if wants.is_empty() {
        return Ok(None);
    }
    let format = repo.object_format();

    // Load source pack buffers + indices for zero-inflate/zero-deflate reuse.
    let mut loaded_sources: Vec<(Vec<u8>, PackIndexView)> = Vec::new();
    if reuse_object && !source_packs.is_empty() {
        for base in source_packs {
            let Ok(pack_bytes) = fs::read(base.with_extension("pack")) else {
                continue;
            };
            let Ok(idx_bytes) = fs::read(base.with_extension("idx")) else {
                continue;
            };
            let Ok(view) = PackIndexView::from_bytes(idx_bytes, format) else {
                continue;
            };
            loaded_sources.push((pack_bytes, view));
        }
    }

    let want_set: HashSet<Oid> = wants.iter().map(|&(o, _)| o).collect();
    let mut raw_reused: HashMap<Oid, arks_pack::ReusablePackEntry<'_>> = HashMap::new();
    for (pack_bytes, view) in &loaded_sources {
        let Ok(scanned) = arks_pack::scan_reusable_entries(pack_bytes, view) else {
            continue;
        };
        for entry in scanned {
            if !want_set.contains(&entry.oid) || raw_reused.contains_key(&entry.oid) {
                continue;
            }
            match entry.repr {
                arks_pack::ReusableRepr::Full(_) => {
                    raw_reused.insert(entry.oid, entry);
                }
                arks_pack::ReusableRepr::Delta { base_oid }
                    if reuse_delta && want_set.contains(&base_oid) =>
                {
                    raw_reused.insert(entry.oid, entry);
                }
                _ => {}
            }
        }
    }

    // Validate reusable delta chains: every accepted delta must terminate at a
    // Full entry in `raw_reused` without cycles and within `depth`.
    let mut reused_kind: HashMap<Oid, ObjectKind> = HashMap::with_capacity(raw_reused.len());
    let mut accepted_reused: Vec<Oid> = Vec::with_capacity(raw_reused.len());
    let mut chain_buf: Vec<Oid> = Vec::new();
    for &(oid, _) in wants {
        if !raw_reused.contains_key(&oid) {
            continue;
        }
        if reused_kind.contains_key(&oid) {
            accepted_reused.push(oid);
            continue;
        }
        chain_buf.clear();
        let mut cur = oid;
        let resolved: Option<ObjectKind> = loop {
            if let Some(&k) = reused_kind.get(&cur) {
                break Some(k);
            }
            let Some(e) = raw_reused.get(&cur) else {
                break None;
            };
            match e.repr {
                arks_pack::ReusableRepr::Full(k) => {
                    reused_kind.insert(cur, k);
                    break Some(k);
                }
                arks_pack::ReusableRepr::Delta { base_oid } => {
                    if chain_buf.len() >= depth || chain_buf.contains(&cur) || base_oid == cur {
                        break None;
                    }
                    chain_buf.push(cur);
                    cur = base_oid;
                }
            }
        };
        if let Some(k) = resolved {
            for c in &chain_buf {
                reused_kind.insert(*c, k);
            }
            accepted_reused.push(oid);
        }
    }
    let reused_set: HashSet<Oid> = accepted_reused.iter().copied().collect();

    // Only objects not reused from existing packs need loading, delta search, and deflate.
    let fresh_wants: Vec<(Oid, u32)> = wants
        .iter()
        .copied()
        .filter(|(o, _)| !reused_set.contains(o))
        .collect();
    let mut fresh_entries = load_entries_parallel(repo, &fresh_wants, "allow-any", threads)?;
    if accepted_reused.is_empty() && fresh_entries.is_empty() {
        return Ok(None);
    }

    let eff_level = level.or(Some(1));
    find_deltas_parallel(&mut fresh_entries, window, depth, threads);
    let fresh_order = compute_write_order(&fresh_entries);
    let fresh_compressed =
        compress_entries_parallel(&fresh_entries, &fresh_order, eff_level, threads)?;

    // Topologically order reused entries (commits, tags, trees, blobs; bases first).
    accepted_reused.sort_by_key(|o| kind_rank(reused_kind[o]));
    let mut reused_order: Vec<Oid> = Vec::with_capacity(accepted_reused.len());
    let mut reused_placed: HashSet<Oid> = HashSet::with_capacity(accepted_reused.len());
    let mut rstack: Vec<Oid> = Vec::new();
    for &start in &accepted_reused {
        if reused_placed.contains(&start) {
            continue;
        }
        rstack.push(start);
        while let Some(&o) = rstack.last() {
            if reused_placed.contains(&o) {
                rstack.pop();
                continue;
            }
            if let arks_pack::ReusableRepr::Delta { base_oid } = raw_reused[&o].repr
                && !reused_placed.contains(&base_oid)
            {
                rstack.push(base_oid);
                continue;
            }
            rstack.pop();
            reused_placed.insert(o);
            reused_order.push(o);
        }
    }

    let total_count = reused_order.len() + fresh_order.len();
    let mut byte_hint: usize = 64;
    for o in &reused_order {
        byte_hint += raw_reused[o].compressed.len() + 16;
    }
    for z in &fresh_compressed {
        byte_hint += z.len() + 16;
    }

    let mut writer = PackWriter::with_capacity(format, total_count as u32, eff_level, byte_hint);
    for o in &reused_order {
        let e = &raw_reused[o];
        match e.repr {
            arks_pack::ReusableRepr::Full(kind) => {
                writer.add_full_precompressed(e.oid, kind, e.raw_len, e.compressed)?;
            }
            arks_pack::ReusableRepr::Delta { base_oid } => {
                writer.add_ofs_delta_precompressed(e.oid, &base_oid, e.raw_len, e.compressed)?;
            }
        }
    }
    for (&i, z) in fresh_order.iter().zip(fresh_compressed.iter()) {
        let e = &fresh_entries[i];
        match &e.delta {
            Some((b, d)) => {
                writer.add_ofs_delta_precompressed(
                    e.oid,
                    &fresh_entries[*b].oid,
                    d.len() as u64,
                    z,
                )?;
            }
            None => {
                writer.add_full_precompressed(e.oid, e.obj.kind, e.obj.payload.len() as u64, z)?;
            }
        }
    }
    Ok(Some(writer.finish()))
}
