//! Parallel object loading, delta search, batch deflation, and pack streaming.

use super::{Opts, Want};
use crate::error::{CliError, CliResult};
use arks_object::{ObjectKind, RawObject};
use arks_oid::{Oid, OidHashMap, OidPrefixBuildHasher};
use arks_pack::{
    DeltaIndex, PackCompressor, PackIndex, PackIndexEntry, StreamedPack, StreamingPackWriter,
    pack_name_hash,
};
use arks_repo::Repository;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum uncompressed bytes per parallel deflate batch (keeps RAM << 64 MiB).
const DEFLATE_BATCH_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Maximum object count per parallel deflate batch.
const DEFLATE_BATCH_MAX_OBJECTS: usize = 2048;
/// Buffered chunk size (64 KiB) for positional large-pack reads and stdout copies.
pub(super) const STREAM_COPY_CHUNK: usize = 64 * 1024;
/// Cap on retained per-reader scratch buffer capacity (1 MiB).
pub(super) const MAX_SCRATCH_CAP: usize = 1024 * 1024;

static TMP_PACK_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary pack file (`tmp_pack_<pid>_<seq>.pack`, NOT `.lock` so
/// `maint.rs` PACK-001 lock checks stay clean). Automatically unlinked on drop
/// unless persisted via [`Self::persist`].
pub(crate) struct TempPackFile {
    path: PathBuf,
    armed: bool,
}

impl TempPackFile {
    pub(crate) fn create(dir: &Path) -> CliResult<(Self, fs::File)> {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir)?;
        }
        let pid = std::process::id();
        loop {
            let seq = TMP_PACK_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("tmp_pack_{pid}_{seq}.pack"));
            match fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Ok((Self { path, armed: true }, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Atomically move the completed pack file to `dest` and disarm drop cleanup.
    pub(crate) fn persist(mut self, dest: &Path) -> CliResult<()> {
        if dest.is_file() {
            self.armed = false;
            let _ = fs::remove_file(&self.path);
            return Ok(());
        }
        if let Err(e) = fs::rename(&self.path, dest) {
            if dest.is_file() {
                self.armed = false;
                let _ = fs::remove_file(&self.path);
                return Ok(());
            }
            return Err(e.into());
        }
        self.armed = false;
        Ok(())
    }
}

impl Drop for TempPackFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn parent_dir_for_base(base: &str) -> PathBuf {
    let p = Path::new(base);
    match p.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    }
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
    name_hash: u32,
    /// Delta base index and instruction stream, when deltified.
    delta: Option<(usize, Vec<u8>)>,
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
            .map(|h| {
                h.join()
                    .map_err(|_| CliError::fatal("pack loader worker panicked"))?
            })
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
) -> CliResult<()> {
    if window == 0 || max_depth == 0 || entries.len() < 2 {
        return Ok(());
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
                    if let Some(idx) = j_idx.as_ref() {
                        if let Some(d) = idx.create_delta(target, limit) {
                            best = Some((*j, *j_depth + 1, d));
                        }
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
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                out.push(
                    h.join()
                        .map_err(|_| CliError::fatal("delta search worker panicked"))?,
                );
            }
            Ok::<_, CliError>(out)
        })?
    };

    for batch in all_found {
        for (target_idx, base_idx, delta) in batch {
            entries[target_idx].delta = Some((base_idx, delta));
        }
    }
    Ok(())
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
            if let Some((b, _)) = &entries[i].delta {
                if !placed[*b] {
                    stack.push(*b);
                    continue;
                }
            }
            stack.pop();
            placed[i] = true;
            write_order.push(i);
        }
    }
    write_order
}

/// Compress and stream `entries` in `write_order` into `writer` using bounded
/// batches (`<= 16 MiB` uncompressed or `<= 2048` objects) so peak compressed
/// staging RAM stays well under 64 MiB.
pub(super) fn stream_entries_batched<W: Write>(
    writer: &mut StreamingPackWriter<W>,
    entries: &[Entry],
    write_order: &[usize],
    ofs_delta: bool,
    level: Option<u32>,
    threads: usize,
) -> CliResult<usize> {
    if write_order.is_empty() {
        return Ok(0);
    }
    let mut deltas = 0usize;
    let mut cursor = 0usize;
    let mut single_comp = PackCompressor::new(level);
    let mut single_scratch: Vec<u8> = Vec::new();

    while cursor < write_order.len() {
        let mut batch_end = cursor;
        let mut batch_bytes = 0usize;
        while batch_end < write_order.len() && (batch_end - cursor) < DEFLATE_BATCH_MAX_OBJECTS {
            let e = &entries[write_order[batch_end]];
            let sz = match &e.delta {
                Some((_, d)) => d.len(),
                None => e.obj.payload.len(),
            };
            if batch_end > cursor && batch_bytes.saturating_add(sz) > DEFLATE_BATCH_MAX_BYTES {
                break;
            }
            batch_bytes = batch_bytes.saturating_add(sz);
            batch_end += 1;
        }
        let batch = &write_order[cursor..batch_end];
        let n_workers = threads.min((batch.len() / 32).max(1)).max(1);

        if n_workers == 1 {
            for &i in batch {
                let e = &entries[i];
                let raw: &[u8] = match &e.delta {
                    Some((_, d)) => d,
                    None => &e.obj.payload,
                };
                single_comp.compress_into(raw, &mut single_scratch)?;
                deltas += emit_precompressed_entry(writer, entries, e, &single_scratch, ofs_delta)?;
                if single_scratch.capacity() > MAX_SCRATCH_CAP {
                    single_scratch = Vec::new();
                }
            }
        } else {
            let chunk_size = batch.len().div_ceil(n_workers);
            let compressed_chunks: Vec<Vec<Vec<u8>>> = std::thread::scope(|s| {
                let handles: Vec<_> = batch
                    .chunks(chunk_size)
                    .map(|chunk| {
                        s.spawn(move || -> Result<Vec<Vec<u8>>, arks_pack::PackError> {
                            let mut comp = PackCompressor::new(level);
                            let mut out = Vec::with_capacity(chunk.len());
                            for &i in chunk {
                                let raw: &[u8] = match &entries[i].delta {
                                    Some((_, d)) => d,
                                    None => &entries[i].obj.payload,
                                };
                                out.push(comp.compress(raw)?);
                            }
                            Ok(out)
                        })
                    })
                    .collect();
                let mut parts = Vec::with_capacity(handles.len());
                for h in handles {
                    let part = h
                        .join()
                        .map_err(|_| CliError::fatal("pack deflate worker panicked"))??;
                    parts.push(part);
                }
                Ok::<_, CliError>(parts)
            })?;

            let mut idx_iter = batch.iter();
            for part in &compressed_chunks {
                for z in part {
                    if let Some(&i) = idx_iter.next() {
                        let e = &entries[i];
                        deltas += emit_precompressed_entry(writer, entries, e, z, ofs_delta)?;
                    }
                }
            }
        }
        cursor = batch_end;
    }
    Ok(deltas)
}

#[inline]
fn emit_precompressed_entry<W: Write>(
    writer: &mut StreamingPackWriter<W>,
    entries: &[Entry],
    e: &Entry,
    compressed: &[u8],
    ofs_delta: bool,
) -> CliResult<usize> {
    match &e.delta {
        Some((b, d)) => {
            if ofs_delta {
                let base_off = writer
                    .offset_of(&entries[*b].oid)
                    .ok_or(arks_pack::PackError::BadOfsOffset)?;
                writer.add_ofs_delta_precompressed(e.oid, base_off, d.len(), compressed)?;
            } else {
                writer.add_ref_delta_precompressed(e.oid, entries[*b].oid, d.len(), compressed)?;
            }
            Ok(1)
        }
        None => {
            writer.add_full_precompressed(e.oid, e.obj.kind, e.obj.payload.len(), compressed)?;
            Ok(0)
        }
    }
}

/// Stream a single pack directly to `sink` using bounded parallel deflate batches.
fn assemble_single_pack<W: Write>(
    sink: W,
    format: arks_hash::ObjectFormat,
    entries: &[Entry],
    ofs_delta: bool,
    level: Option<u32>,
    threads: usize,
) -> CliResult<(StreamedPack<W>, usize)> {
    let write_order = compute_write_order(entries);
    let count =
        u32::try_from(write_order.len()).map_err(|_| arks_pack::PackError::CountOverflow)?;
    let mut writer = StreamingPackWriter::new(sink, format, count, level)?;
    let deltas = stream_entries_batched(
        &mut writer,
        entries,
        &write_order,
        ofs_delta,
        level,
        threads,
    )?;
    let streamed = writer.finish()?;
    Ok((streamed, deltas))
}

struct DiskPackCtx<'a> {
    repo: &'a Repository,
    opts: &'a Opts,
    base: &'a str,
    write_rev: bool,
    mtimes: Option<&'a HashMap<Oid, u32>>,
    kind_map: &'a OidHashMap<ObjectKind>,
}

fn finalize_disk_pack(
    ctx: &DiskPackCtx<'_>,
    tmp: TempPackFile,
    entries: Vec<PackIndexEntry>,
    checksum: Vec<u8>,
) -> CliResult<()> {
    let format = ctx.repo.object_format();
    let hex: String = checksum.iter().map(|b| format!("{b:02x}")).collect();
    let stem = format!("{}-{hex}", ctx.base);
    if let Some(parent) = Path::new(&stem).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let index = PackIndex::from_entries(format, entries, checksum)?;
    tmp.persist(&PathBuf::from(format!("{stem}.pack")))?;
    let idx = if ctx.opts.index_version == 1 {
        arks_pack::encode_idx_v1(&index)?
    } else {
        index.encode()?
    };
    if let Some(m) = ctx.mtimes {
        fs::write(
            format!("{stem}.mtimes"),
            arks_pack::encode_mtimes(&index, m),
        )?;
    }
    if ctx.write_rev || ctx.mtimes.is_some() || ctx.opts.write_bitmap {
        fs::write(format!("{stem}.rev"), arks_pack::encode_rev(&index))?;
    }
    if ctx.opts.write_bitmap {
        let kinds = entries_kinds(ctx.repo, &index, ctx.kind_map);
        let bitmap = crate::cmd::pack_bitmap::encode(ctx.repo, &index, &kinds)?;
        fs::write(format!("{stem}.bitmap"), bitmap)?;
    }
    fs::write(format!("{stem}.idx"), idx)?;
    println!("{hex}");
    Ok(())
}

fn stream_file_to_stdout(file: &mut fs::File) -> CliResult<()> {
    use std::io::Read;
    file.seek(SeekFrom::Start(0))?;
    let mut out = io::stdout().lock();
    let mut buf = vec![0u8; STREAM_COPY_CHUNK];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    Ok(())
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
        .map(|w| {
            let nh = w
                .name_hash
                .unwrap_or_else(|| pack_name_hash(o.name_hash_version, w.name.as_bytes()));
            (w.oid, nh)
        })
        .collect();
    let mut entries = load_entries_parallel(repo, &want_hashes, &o.missing, o.threads)?;
    if entries.is_empty() && o.non_empty {
        return Ok(());
    }
    find_deltas_parallel(&mut entries, o.window, o.depth, o.threads)?;

    let kind_map: OidHashMap<ObjectKind> = if o.write_bitmap && !o.stdout {
        let mut m = OidHashMap::with_capacity_and_hasher(entries.len(), OidPrefixBuildHasher);
        for e in &entries {
            m.insert(e.oid, e.obj.kind);
        }
        m
    } else {
        OidHashMap::default()
    };

    let write_rev = !o.stdout
        && arks_config::ConfigSet::load(Some(repo.common_dir()))
            .get("pack.writeReverseIndex")
            .is_some_and(|v| {
                matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1")
            });

    if o.max_pack_size == 0 {
        let total = entries.len();
        if o.stdout {
            let stdout = io::stdout().lock();
            let (_streamed, deltas) =
                assemble_single_pack(stdout, format, &entries, o.ofs_delta, o.level, o.threads)?;
            if o.progress && !o.quiet {
                eprintln!("Total {total} (delta {deltas}), reused 0 (delta 0), pack-reused 0");
            }
            return Ok(());
        }
        let base = &argv[0];
        let tmp_dir = parent_dir_for_base(base);
        let (tmp, file) = TempPackFile::create(&tmp_dir)?;
        let (streamed, deltas) =
            assemble_single_pack(file, format, &entries, o.ofs_delta, o.level, o.threads)?;
        drop(streamed.writer);
        if o.progress && !o.quiet {
            eprintln!("Total {total} (delta {deltas}), reused 0 (delta 0), pack-reused 0");
        }
        let ctx = DiskPackCtx {
            repo,
            opts: o,
            base,
            write_rev,
            mtimes,
            kind_map: &kind_map,
        };
        return finalize_disk_pack(&ctx, tmp, streamed.entries, streamed.checksum);
    }

    // Split-pack streaming path (`--max-pack-size`): each pack streams into a
    // seekable `TempPackFile` and finalizes via `finish_patching_count()`.
    let tmp_dir = if o.stdout {
        std::env::temp_dir()
    } else {
        parent_dir_for_base(&argv[0])
    };
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|i| kind_rank(entries[*i].obj.kind));
    let (mut cur_tmp, first_file) = TempPackFile::create(&tmp_dir)?;
    let mut writer = StreamingPackWriter::new(first_file, format, 0, o.level)?;
    let mut pack_idx = 0usize;
    let mut placed: Vec<Option<usize>> = vec![None; entries.len()];
    let mut stack: Vec<usize> = Vec::new();
    let (mut deltas, mut total) = (0usize, 0usize);

    let disk_ctx = (!o.stdout).then(|| DiskPackCtx {
        repo,
        opts: o,
        base: &argv[0],
        write_rev,
        mtimes,
        kind_map: &kind_map,
    });
    let finish_split = |tmp: TempPackFile, sw: StreamingPackWriter<fs::File>| -> CliResult<()> {
        let mut streamed = sw.finish_patching_count()?;
        if let Some(ref ctx) = disk_ctx {
            drop(streamed.writer);
            finalize_disk_pack(ctx, tmp, streamed.entries, streamed.checksum)
        } else {
            stream_file_to_stdout(&mut streamed.writer)?;
            drop(streamed.writer);
            drop(tmp);
            Ok(())
        }
    };

    for &start in &order {
        stack.push(start);
        while let Some(&i) = stack.last() {
            if placed[i].is_some() {
                stack.pop();
                continue;
            }
            if let Some((b, _)) = &entries[i].delta {
                if placed[*b].is_none() {
                    stack.push(*b);
                    continue;
                }
            }
            stack.pop();
            if writer.entry_count() > 0 && writer.bytes_written() >= o.max_pack_size {
                let (next_tmp, next_file) = TempPackFile::create(&tmp_dir)?;
                let next_writer = StreamingPackWriter::new(next_file, format, 0, o.level)?;
                let full_tmp = std::mem::replace(&mut cur_tmp, next_tmp);
                let full_writer = std::mem::replace(&mut writer, next_writer);
                finish_split(full_tmp, full_writer)?;
                pack_idx += 1;
            }
            let e = &entries[i];
            match &e.delta {
                Some((b, d)) if placed[*b] == Some(pack_idx) => {
                    if o.ofs_delta {
                        if let Some(base_off) = writer.offset_of(&entries[*b].oid) {
                            writer.add_ofs_delta(e.oid, base_off, d)?;
                            deltas += 1;
                        } else {
                            writer.add_full(e.oid, e.obj.kind, &e.obj.payload)?;
                        }
                    } else {
                        writer.add_ref_delta(e.oid, entries[*b].oid, d)?;
                        deltas += 1;
                    }
                }
                _ => {
                    writer.add_full(e.oid, e.obj.kind, &e.obj.payload)?;
                }
            }
            total += 1;
            placed[i] = Some(pack_idx);
        }
    }
    finish_split(cur_tmp, writer)?;
    if o.progress && !o.quiet {
        eprintln!("Total {total} (delta {deltas}), reused 0 (delta 0), pack-reused 0");
    }
    Ok(())
}

fn entries_kinds(
    repo: &Repository,
    index: &PackIndex,
    kind_map: &OidHashMap<ObjectKind>,
) -> Vec<ObjectKind> {
    index
        .entries
        .iter()
        .map(|e| {
            kind_map
                .get(&e.oid)
                .copied()
                .or_else(|| repo.get_object(&e.oid).map(|o| o.kind).ok())
                .unwrap_or(ObjectKind::Blob)
        })
        .collect()
}
