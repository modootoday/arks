//! Parallel object loading, delta search, deflation, and pack writing.

use super::{Opts, Want};
use crate::cmd::plumbing_ext::flush_setting;
use crate::error::{CliError, CliResult};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_pack::{DeltaIndex, PackCompressor, PackIndex, PackWriter, WrittenPack};
use arks_repo::Repository;
use arks_store::pack_files::{PackContent, place_pack};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

/// Incremental Git-style trailing path hash (`pack-objects.c` `pack_name_hash`).
#[inline]
pub(crate) fn pack_name_hash_extend(mut h: u32, bytes: &[u8]) -> u32 {
    for &c in bytes {
        if !c.is_ascii_whitespace() {
            h = (h >> 2).wrapping_add(u32::from(c) << 24);
        }
    }
    h
}

/// Delta grouping key: objects with the same trailing path sort together.
#[inline]
pub(crate) fn pack_name_hash(name: &str) -> u32 {
    pack_name_hash_extend(0, name.as_bytes())
}

pub(super) fn kind_rank(k: ObjectKind) -> u8 {
    match k {
        ObjectKind::Commit => 0,
        ObjectKind::Tag => 1,
        ObjectKind::Tree => 2,
        ObjectKind::Blob => 3,
    }
}

pub(super) struct Entry {
    pub(super) oid: Oid,
    pub(super) obj: Arc<RawObject>,
    pub(super) name_hash: u32,
    /// Delta base index and instruction stream, when deltified.
    pub(super) delta: Option<(usize, Vec<u8>)>,
}

/// Load object payloads across `threads` workers using lock-free `get_shared`.
pub(super) fn load_entries_parallel(
    repo: &Repository,
    wants: &[(Oid, u32)],
    missing_mode: &str,
    threads: usize,
) -> CliResult<Vec<Entry>> {
    if wants.is_empty() {
        return Ok(Vec::new());
    }
    let store = repo.store();
    let n_workers = threads.min((wants.len() / 64).max(1)).max(1);
    if n_workers == 1 {
        let mut entries = Vec::with_capacity(wants.len());
        for &(oid, nh) in wants {
            match store.get_shared(&oid) {
                Ok(obj) => entries.push(Entry {
                    oid,
                    obj,
                    name_hash: nh,
                    delta: None,
                }),
                Err(_) if missing_mode != "error" => {}
                Err(_) => {
                    return Err(CliError::fatal(format!("unable to read {}", oid.to_hex())));
                }
            }
        }
        return Ok(entries);
    }

    let chunk_size = wants.len().div_ceil(n_workers);
    let results: Vec<CliResult<Vec<Entry>>> = std::thread::scope(|s| {
        let handles: Vec<_> = wants
            .chunks(chunk_size)
            .map(|chunk| {
                s.spawn(move || {
                    let mut local = Vec::with_capacity(chunk.len());
                    for &(oid, nh) in chunk {
                        match store.get_shared(&oid) {
                            Ok(obj) => local.push(Entry {
                                oid,
                                obj,
                                name_hash: nh,
                                delta: None,
                            }),
                            Err(_) if missing_mode != "error" => {}
                            Err(_) => {
                                return Err(CliError::fatal(format!(
                                    "unable to read {}",
                                    oid.to_hex()
                                )));
                            }
                        }
                    }
                    Ok(local)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("pack loader worker"))
            .collect()
    });

    let mut entries = Vec::with_capacity(wants.len());
    for part in results {
        entries.extend(part?);
    }
    Ok(entries)
}

/// Choose delta bases across `threads` workers using a reusable `DeltaIndex`
/// per sliding-window slot over objects sorted by `(kind, name_hash, -size)`.
pub(super) fn find_deltas_parallel(
    entries: &mut [Entry],
    window: usize,
    max_depth: usize,
    threads: usize,
) {
    if window == 0 || max_depth == 0 || entries.len() < 2 {
        return;
    }
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|a, b| {
        let (ea, eb) = (&entries[*a], &entries[*b]);
        kind_rank(ea.obj.kind)
            .cmp(&kind_rank(eb.obj.kind))
            .then(ea.name_hash.cmp(&eb.name_hash))
            .then(eb.obj.payload.len().cmp(&ea.obj.payload.len()))
    });

    let n_workers = threads.min((order.len() / 64).max(1)).max(1);
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(n_workers);
    let base_chunk = order.len().div_ceil(n_workers);
    let mut start = 0usize;
    while start < order.len() {
        let mut end = (start + base_chunk).min(order.len());
        // Avoid splitting right through a same-(kind, name_hash) revision group.
        if end < order.len() {
            let k = entries[order[end - 1]].obj.kind;
            let nh = entries[order[end - 1]].name_hash;
            let limit = (end + 64).min(order.len());
            while end < limit
                && entries[order[end]].obj.kind == k
                && entries[order[end]].name_hash == nh
            {
                end += 1;
            }
        }
        ranges.push((start, end));
        start = end;
    }

    let entries_ref: &[Entry] = entries;
    let order_ref: &[usize] = &order;

    let run_slice = |slice: &[usize]| -> Vec<(usize, usize, Vec<u8>)> {
        let mut found = Vec::new();
        let mut win: VecDeque<(usize, usize, Option<DeltaIndex<'_>>)> =
            VecDeque::with_capacity(window + 1);
        for &i in slice {
            let target_obj = &entries_ref[i].obj;
            let target = &target_obj.payload;
            let target_kind = target_obj.kind;
            let mut best: Option<(usize, usize, Vec<u8>)> = None;

            if target.len() >= 50 {
                let max_size = target.len() / 2 - 20;
                for (j, j_depth, j_idx) in win.iter_mut().rev() {
                    if *j_depth >= max_depth {
                        continue;
                    }
                    let base_obj = &entries_ref[*j].obj;
                    if base_obj.kind != target_kind {
                        break;
                    }
                    let base = &base_obj.payload;
                    if base.len() < 16
                        || base.len() > target.len().saturating_mul(32)
                        || target.len() > base.len().saturating_mul(32)
                    {
                        continue;
                    }
                    let scaled_max = max_size * (max_depth - *j_depth) / (max_depth + 1);
                    if scaled_max <= 2 {
                        continue;
                    }
                    let limit = best
                        .as_ref()
                        .map_or(scaled_max, |(_, _, d)| d.len().min(scaled_max));
                    if target.len() > base.len() && target.len() - base.len() >= limit {
                        continue;
                    }
                    if j_idx.is_none() {
                        *j_idx = DeltaIndex::build(base);
                    }
                    if let Some(idx) = j_idx.as_ref()
                        && let Some(d) = idx.create_delta(target, limit)
                    {
                        best = Some((*j, *j_depth + 1, d));
                    }
                }
            }

            let my_depth = if let Some((base_idx, d_depth, delta)) = best {
                found.push((i, base_idx, delta));
                d_depth
            } else {
                0
            };
            if win.len() == window {
                win.pop_front();
            }
            win.push_back((i, my_depth, None));
        }
        found
    };

    let all_found: Vec<Vec<(usize, usize, Vec<u8>)>> = if ranges.len() == 1 {
        vec![run_slice(order_ref)]
    } else {
        std::thread::scope(|s| {
            let handles: Vec<_> = ranges
                .iter()
                .map(|&(lo, hi)| s.spawn(move || run_slice(&order_ref[lo..hi])))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("delta worker"))
                .collect()
        })
    };

    for batch in all_found {
        for (target_idx, base_idx, delta) in batch {
            entries[target_idx].delta = Some((base_idx, delta));
        }
    }
}

/// Topological pack write order: commits, tags, trees, blobs, with every delta
/// base emitted strictly before any object depending on it.
pub(super) fn compute_write_order(entries: &[Entry]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|i| kind_rank(entries[*i].obj.kind));
    let mut write_order = Vec::with_capacity(entries.len());
    let mut placed = vec![false; entries.len()];
    let mut stack: Vec<usize> = Vec::new();
    for &start in &order {
        if placed[start] {
            continue;
        }
        stack.push(start);
        while let Some(&i) = stack.last() {
            if placed[i] {
                stack.pop();
                continue;
            }
            if let Some((b, _)) = &entries[i].delta
                && !placed[*b]
            {
                stack.push(*b);
                continue;
            }
            stack.pop();
            placed[i] = true;
            write_order.push(i);
        }
    }
    write_order
}

/// Compress all entries in `write_order` across `threads` workers, reusing one
/// `PackCompressor` per worker thread.
pub(super) fn compress_entries_parallel(
    entries: &[Entry],
    write_order: &[usize],
    level: Option<u32>,
    threads: usize,
) -> CliResult<Vec<Vec<u8>>> {
    if write_order.is_empty() {
        return Ok(Vec::new());
    }
    let n_workers = threads.min((write_order.len() / 64).max(1)).max(1);
    let compress_chunk = |indices: &[usize]| -> Result<Vec<Vec<u8>>, arks_pack::PackError> {
        let mut comp = PackCompressor::new(level);
        let mut out = Vec::with_capacity(indices.len());
        for &i in indices {
            let raw: &[u8] = match &entries[i].delta {
                Some((_, d)) => d,
                None => &entries[i].obj.payload,
            };
            out.push(comp.compress(raw)?);
        }
        Ok(out)
    };

    let compressed_chunks: Vec<Result<Vec<Vec<u8>>, arks_pack::PackError>> = if n_workers == 1 {
        vec![compress_chunk(write_order)]
    } else {
        let chunk_size = write_order.len().div_ceil(n_workers);
        std::thread::scope(|s| {
            let handles: Vec<_> = write_order
                .chunks(chunk_size)
                .map(|chunk| s.spawn(move || compress_chunk(chunk)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("pack deflate worker"))
                .collect()
        })
    };

    let mut compressed: Vec<Vec<u8>> = Vec::with_capacity(write_order.len());
    for part in compressed_chunks {
        compressed.extend(part?);
    }
    Ok(compressed)
}

/// Compress all entries in `write_order` across `threads` workers and assemble a single `WrittenPack`.
fn assemble_single_pack(
    format: arks_hash::ObjectFormat,
    entries: &[Entry],
    ofs_delta: bool,
    level: Option<u32>,
    threads: usize,
) -> CliResult<(WrittenPack, usize)> {
    let write_order = compute_write_order(entries);
    let compressed = compress_entries_parallel(entries, &write_order, level, threads)?;
    let mut byte_hint: usize = 64;
    for z in &compressed {
        byte_hint += z.len() + 16;
    }

    let mut writer = PackWriter::with_capacity(format, write_order.len() as u32, level, byte_hint);
    let mut deltas = 0usize;
    for (&i, z) in write_order.iter().zip(compressed.iter()) {
        let e = &entries[i];
        match &e.delta {
            Some((b, d)) => {
                if ofs_delta {
                    writer.add_ofs_delta_precompressed(
                        e.oid,
                        &entries[*b].oid,
                        d.len() as u64,
                        z,
                    )?;
                } else {
                    writer.add_ref_delta_precompressed(
                        e.oid,
                        &entries[*b].oid,
                        d.len() as u64,
                        z,
                    )?;
                }
                deltas += 1;
            }
            None => {
                writer.add_full_precompressed(e.oid, e.obj.kind, e.obj.payload.len() as u64, z)?;
            }
        }
    }
    Ok((writer.finish(), deltas))
}

pub(super) fn write_packs(
    repo: &Repository,
    o: &Opts,
    wants: &[Want],
    argv: &[String],
    mtimes: Option<&HashMap<Oid, u32>>,
) -> CliResult<()> {
    let format = repo.object_format();
    let want_hashes: Vec<(Oid, u32)> = wants
        .iter()
        .map(|w| (w.oid, pack_name_hash(&w.name)))
        .collect();
    let mut entries = load_entries_parallel(repo, &want_hashes, &o.missing, o.threads)?;
    if entries.is_empty() && o.non_empty {
        return Ok(());
    }
    find_deltas_parallel(&mut entries, o.window, o.depth, o.threads);

    let (packs, total, deltas) = if o.max_pack_size == 0 {
        let total = entries.len();
        let (pk, deltas) = assemble_single_pack(format, &entries, o.ofs_delta, o.level, o.threads)?;
        (vec![pk], total, deltas)
    } else {
        // Split-pack path (`--max-pack-size`): respect pack boundaries for delta bases.
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|i| kind_rank(entries[*i].obj.kind));
        let mut packs: Vec<WrittenPack> = Vec::new();
        let mut writer = PackWriter::new(format, 0, o.level);
        let mut placed: Vec<Option<usize>> = vec![None; entries.len()];
        let mut stack: Vec<usize> = Vec::new();
        let (mut deltas, mut total) = (0usize, 0usize);
        for &start in &order {
            stack.push(start);
            while let Some(&i) = stack.last() {
                if placed[i].is_some() {
                    stack.pop();
                    continue;
                }
                if let Some((b, _)) = &entries[i].delta
                    && placed[*b].is_none()
                {
                    stack.push(*b);
                    continue;
                }
                stack.pop();
                if !writer.is_empty() && writer.len() >= o.max_pack_size {
                    let full = std::mem::replace(&mut writer, PackWriter::new(format, 0, o.level));
                    packs.push(full.finish());
                }
                let e = &entries[i];
                let here = packs.len();
                match &e.delta {
                    Some((b, d)) if placed[*b] == Some(here) => {
                        if o.ofs_delta {
                            writer.add_ofs_delta(e.oid, &entries[*b].oid, d)?;
                        } else {
                            writer.add_ref_delta(e.oid, &entries[*b].oid, d)?;
                        }
                        deltas += 1;
                    }
                    _ => writer.add_full(e.oid, e.obj.kind, &e.obj.payload)?,
                }
                total += 1;
                placed[i] = Some(here);
            }
        }
        packs.push(writer.finish());
        (packs, total, deltas)
    };
    if o.progress && !o.quiet {
        eprintln!("Total {total} (delta {deltas}), reused 0 (delta 0), pack-reused 0");
    }
    if o.stdout {
        let mut out = io::stdout().lock();
        for pk in &packs {
            out.write_all(&pk.pack)?;
        }
        return Ok(out.flush()?);
    }
    let base = &argv[0];
    let write_rev = arks_config::ConfigSet::load(Some(repo.common_dir()))
        .get("pack.writeReverseIndex")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"));
    let flush = flush_setting(Some(repo.common_dir()));
    for pk in packs {
        let hex: String = pk.checksum.iter().map(|b| format!("{b:02x}")).collect();
        let index = PackIndex::from_entries(format, pk.entries.clone(), pk.checksum.clone())?;
        let idx = if o.index_version == 1 {
            arks_pack::encode_idx_v1(&index)?
        } else {
            index.encode()?
        };
        let mut others: Vec<(&str, Vec<u8>)> = Vec::new();
        if let Some(m) = mtimes {
            others.push(("mtimes", arks_pack::encode_mtimes(&index, m)));
        }
        if write_rev || mtimes.is_some() || o.write_bitmap {
            others.push(("rev", arks_pack::encode_rev(&index)));
        }
        if o.write_bitmap {
            let kinds = entries_kinds(repo, &index);
            others.push((
                "bitmap",
                crate::cmd::pack_bitmap::encode(repo, &index, &kinds)?,
            ));
        }
        let others: Vec<(&str, &[u8])> = others.iter().map(|(e, b)| (*e, &b[..])).collect();
        let base = PathBuf::from(format!("{base}-{hex}"));
        place_pack(&base, PackContent::Bytes(&pk.pack), &others, &idx, flush)?;
        println!("{hex}");
    }
    Ok(())
}

fn entries_kinds(repo: &Repository, index: &PackIndex) -> Vec<ObjectKind> {
    index
        .entries
        .iter()
        .map(|e| {
            repo.get_object(&e.oid)
                .map(|o| o.kind)
                .unwrap_or(ObjectKind::Blob)
        })
        .collect()
}
