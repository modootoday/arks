//! Reusable source-pack scanning and streaming repack builder (`build_repack_pack`).

use super::writer::{
    MAX_SCRATCH_CAP, STREAM_COPY_CHUNK, TempPackFile, compute_write_order, find_deltas_parallel,
    kind_rank, load_entries_parallel, stream_entries_batched,
};
use crate::error::{CliError, CliResult};
use arks_object::ObjectKind;
use arks_oid::{Oid, OidHashMap, OidHashSet, OidPrefixBuildHasher};
use arks_pack::{
    PackIndexEntry, PackIndexView, ReusableFileEntry, ReusablePackEntry, ReusableRepr,
    StreamingPackWriter, scan_reusable_entries, scan_reusable_entries_file,
};
use arks_repo::Repository;
use std::fs;
use std::io::Write;
use std::path::Path;

/// Source packs larger than 32 MiB use `scan_reusable_entries_file` + positional
/// 64 KiB buffered reads instead of reading the whole pack into RAM.
const LARGE_SOURCE_PACK_BYTES: u64 = 32 * 1024 * 1024;

/// Already-loaded source pack descriptor passed from `maint.rs` into
/// [`build_repack_pack`] to avoid duplicate `.idx` reads/parses.
pub(crate) struct SourcePack<'a> {
    pub base: &'a Path,
    pub view: &'a PackIndexView,
}

/// Completed streaming repack output: RAII temp pack ready for atomic rename,
/// pack index entries, pack trailer checksum, and optional object kinds map.
pub(crate) struct RepackWritten {
    pub temp_pack: TempPackFile,
    pub entries: Vec<PackIndexEntry>,
    pub checksum: Vec<u8>,
    pub kinds: OidHashMap<ObjectKind>,
}

/// Positional 64 KiB windowed reader for reusing compressed slices from `> 32 MiB`
/// source packs without loading the full packfile into memory.
struct PositionalPackReader {
    file: fs::File,
    pack_len: u64,
    win_start: u64,
    win_len: usize,
    win_buf: Vec<u8>,
    scratch: Vec<u8>,
}

impl PositionalPackReader {
    fn new(file: &fs::File, pack_len: u64) -> CliResult<Self> {
        Ok(Self {
            file: file.try_clone()?,
            pack_len,
            win_start: 0,
            win_len: 0,
            win_buf: Vec::new(),
            scratch: Vec::new(),
        })
    }

    fn read_slice(&mut self, offset: u64, len: u64) -> CliResult<&[u8]> {
        let len_usize = usize::try_from(len).map_err(|_| arks_pack::PackError::SizeOverflow)?;
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.pack_len)
        {
            return Err(arks_pack::PackError::Truncated.into());
        }
        if len_usize <= STREAM_COPY_CHUNK {
            if self.scratch.capacity() > MAX_SCRATCH_CAP {
                self.scratch = Vec::new();
            }
            let win_end = self.win_start.saturating_add(self.win_len as u64);
            if offset >= self.win_start && offset + len <= win_end {
                let rel = (offset - self.win_start) as usize;
                return Ok(&self.win_buf[rel..rel + len_usize]);
            }
            let avail = (self.pack_len - offset).min(STREAM_COPY_CHUNK as u64) as usize;
            self.win_buf.resize(avail, 0);
            read_exact_pos(&mut self.file, offset, &mut self.win_buf)?;
            self.win_start = offset;
            self.win_len = avail;
            return Ok(&self.win_buf[..len_usize]);
        }
        if self.scratch.capacity() > MAX_SCRATCH_CAP && len_usize <= MAX_SCRATCH_CAP {
            self.scratch = Vec::new();
        }
        self.scratch.resize(len_usize, 0);
        let mut done = 0usize;
        while done < len_usize {
            let take = (len_usize - done).min(STREAM_COPY_CHUNK);
            read_exact_pos(
                &mut self.file,
                offset + done as u64,
                &mut self.scratch[done..done + take],
            )?;
            done += take;
        }
        Ok(&self.scratch[..len_usize])
    }
}

fn read_exact_pos(file: &mut fs::File, offset: u64, buf: &mut [u8]) -> CliResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buf)?;
        Ok(())
    }
}

enum SourceStorage {
    Mem(Vec<u8>),
    File(fs::File, u64),
}

enum PackScan<'a> {
    Mem(Vec<ReusablePackEntry<'a>>),
    File {
        file: &'a fs::File,
        pack_len: u64,
        entries: Vec<ReusableFileEntry>,
    },
}

impl PackScan<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Mem(v) => v.len(),
            Self::File { entries, .. } => entries.len(),
        }
    }

    #[inline]
    fn meta(&self, i: usize) -> (Oid, u64, ReusableRepr) {
        match self {
            Self::Mem(v) => {
                let e = &v[i];
                (e.oid, e.raw_len, e.repr)
            }
            Self::File { entries, .. } => {
                let e = &entries[i];
                (e.oid, e.raw_len, e.repr)
            }
        }
    }

    fn emit_into<W: Write>(
        &self,
        i: usize,
        kind: ObjectKind,
        base_offset: Option<u64>,
        reader: &mut Option<PositionalPackReader>,
        writer: &mut StreamingPackWriter<W>,
    ) -> CliResult<u64> {
        let (oid, raw_len_u64, _repr) = self.meta(i);
        let raw_len =
            usize::try_from(raw_len_u64).map_err(|_| arks_pack::PackError::SizeOverflow)?;
        let compressed: &[u8] = match self {
            Self::Mem(v) => v[i].compressed,
            Self::File { entries, .. } => {
                let fe = &entries[i];
                let r = reader
                    .as_mut()
                    .ok_or_else(|| CliError::fatal("missing positional source pack reader"))?;
                r.read_slice(fe.data_offset, fe.data_len)?
            }
        };
        let off = match base_offset {
            Some(base_off) => {
                writer.add_ofs_delta_precompressed(oid, base_off, raw_len, compressed)?
            }
            None => writer.add_full_precompressed(oid, kind, raw_len, compressed)?,
        };
        Ok(off)
    }
}

/// Build one streaming deltified pack (`OBJ_OFS_DELTA`) into a temporary file
/// in `pack_dir` for `arks repack`, reusing already-compressed objects and
/// deltas from `source_packs` (using already-loaded `PackIndexView`s, O(N)
/// single-pass `base_idx` delta validation, and zero full-pack reads for
/// source packs `> 32 MiB`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_repack_pack(
    repo: &Repository,
    pack_dir: &Path,
    wants: &[(Oid, u32)],
    source_packs: &[SourcePack<'_>],
    reuse_object: bool,
    reuse_delta: bool,
    window: usize,
    depth: usize,
    threads: usize,
    level: Option<u32>,
    collect_kinds: bool,
) -> CliResult<Option<RepackWritten>> {
    if wants.is_empty() {
        return Ok(None);
    }
    let format = repo.object_format();

    let mut want_set = OidHashSet::with_capacity_and_hasher(wants.len(), OidPrefixBuildHasher);
    for &(oid, _) in wants {
        want_set.insert(oid);
    }
    let want_count = want_set.len();

    // Open source packs: <= 32 MiB in memory, > 32 MiB file-backed via positional reads.
    let mut storages: Vec<(SourceStorage, &PackIndexView)> = Vec::new();
    if reuse_object && !source_packs.is_empty() {
        for sp in source_packs {
            let pack_path = sp.base.with_extension("pack");
            let Ok(meta) = fs::metadata(&pack_path) else {
                continue;
            };
            let pack_len = meta.len();
            if pack_len > LARGE_SOURCE_PACK_BYTES {
                let Ok(file) = fs::File::open(&pack_path) else {
                    continue;
                };
                storages.push((SourceStorage::File(file, pack_len), sp.view));
            } else {
                let Ok(bytes) = fs::read(&pack_path) else {
                    continue;
                };
                storages.push((SourceStorage::Mem(bytes), sp.view));
            }
        }
    }

    let mut scans: Vec<PackScan<'_>> = Vec::with_capacity(storages.len());
    for (storage, view) in &storages {
        match storage {
            SourceStorage::Mem(bytes) => {
                if let Ok(entries) = scan_reusable_entries(bytes, view) {
                    scans.push(PackScan::Mem(entries));
                }
            }
            SourceStorage::File(file, pack_len) => {
                if let Ok(entries) = scan_reusable_entries_file(file, *pack_len, view, format) {
                    scans.push(PackScan::File {
                        file,
                        pack_len: *pack_len,
                        entries,
                    });
                }
            }
        }
    }

    let max_depth_u16 = u16::try_from(depth).unwrap_or(u16::MAX);
    let eff_level = level.or(Some(1));

    // Single-source-pack O(N) forward-pass fast path (handles `deep_repack_1000`
    // 100%-reused packs and single-pack + fresh-objects repacks with zero
    // HashMap chain rebuilding or topological sort for reused entries).
    if scans.len() == 1 {
        let scan = &scans[0];
        let n = scan.len();
        let mut state: Vec<Option<(ObjectKind, u16)>> = vec![None; n];
        let mut accepted_count = 0usize;
        let mut has_ref_delta_wanted = false;

        for i in 0..n {
            let (oid, _, repr) = scan.meta(i);
            if !want_set.contains(&oid) {
                continue;
            }
            match repr {
                ReusableRepr::Full(kind) => {
                    state[i] = Some((kind, 0));
                    accepted_count += 1;
                }
                ReusableRepr::Delta {
                    base_idx: Some(pos),
                    ..
                } if reuse_delta => {
                    if let Some((base_kind, base_depth)) = state[pos] {
                        if base_depth < max_depth_u16 {
                            state[i] = Some((base_kind, base_depth + 1));
                            accepted_count += 1;
                        }
                    }
                }
                ReusableRepr::Delta {
                    base_oid,
                    base_idx: None,
                } if reuse_delta && want_set.contains(&base_oid) => {
                    has_ref_delta_wanted = true;
                }
                _ => {}
            }
        }

        if !has_ref_delta_wanted {
            // Fast path A: 100% of wants reused from this single pack in exact pack-offset order.
            if accepted_count == want_count {
                let mut pos_reader = match scan {
                    PackScan::File { file, pack_len, .. } => {
                        Some(PositionalPackReader::new(file, *pack_len)?)
                    }
                    PackScan::Mem(_) => None,
                };
                let (tmp, file) = TempPackFile::create(pack_dir)?;
                let count = u32::try_from(accepted_count)
                    .map_err(|_| arks_pack::PackError::CountOverflow)?;
                let mut writer = StreamingPackWriter::new(file, format, count, eff_level)?;
                let mut out_offsets = vec![0u64; n];
                let mut kinds = if collect_kinds {
                    OidHashMap::with_capacity_and_hasher(accepted_count, OidPrefixBuildHasher)
                } else {
                    OidHashMap::default()
                };
                for i in 0..n {
                    let Some((kind, _)) = state[i] else {
                        continue;
                    };
                    let (oid, _, repr) = scan.meta(i);
                    let base_off = match repr {
                        ReusableRepr::Full(_) => None,
                        ReusableRepr::Delta {
                            base_idx: Some(pos),
                            ..
                        } => Some(out_offsets[pos]),
                        ReusableRepr::Delta { base_idx: None, .. } => None,
                    };
                    let off = scan.emit_into(i, kind, base_off, &mut pos_reader, &mut writer)?;
                    out_offsets[i] = off;
                    if collect_kinds {
                        kinds.insert(oid, kind);
                    }
                }
                let streamed = writer.finish()?;
                drop(streamed.writer);
                return Ok(Some(RepackWritten {
                    temp_pack: tmp,
                    entries: streamed.entries,
                    checksum: streamed.checksum,
                    kinds,
                }));
            }

            // Fast path B: single source pack + fresh objects; reused entries still stream
            // directly in pack-offset order with zero HashMap chain rebuilding.
            let mut reused_set =
                OidHashSet::with_capacity_and_hasher(accepted_count, OidPrefixBuildHasher);
            for (i, st) in state.iter().enumerate() {
                if st.is_some() {
                    reused_set.insert(scan.meta(i).0);
                }
            }
            let fresh_wants: Vec<(Oid, u32)> = wants
                .iter()
                .copied()
                .filter(|(o, _)| !reused_set.contains(o))
                .collect();
            let mut fresh_entries =
                load_entries_parallel(repo, &fresh_wants, "allow-any", threads)?;
            if accepted_count == 0 && fresh_entries.is_empty() {
                return Ok(None);
            }
            find_deltas_parallel(&mut fresh_entries, window, depth, threads)?;
            let fresh_order = compute_write_order(&fresh_entries);
            let total_count = accepted_count + fresh_order.len();
            let count =
                u32::try_from(total_count).map_err(|_| arks_pack::PackError::CountOverflow)?;

            let mut pos_reader = match scan {
                PackScan::File { file, pack_len, .. } => {
                    Some(PositionalPackReader::new(file, *pack_len)?)
                }
                PackScan::Mem(_) => None,
            };
            let (tmp, file) = TempPackFile::create(pack_dir)?;
            let mut writer = StreamingPackWriter::new(file, format, count, eff_level)?;
            let mut out_offsets = vec![0u64; n];
            let mut kinds = if collect_kinds {
                OidHashMap::with_capacity_and_hasher(total_count, OidPrefixBuildHasher)
            } else {
                OidHashMap::default()
            };
            for i in 0..n {
                let Some((kind, _)) = state[i] else {
                    continue;
                };
                let (oid, _, repr) = scan.meta(i);
                let base_off = match repr {
                    ReusableRepr::Full(_) => None,
                    ReusableRepr::Delta {
                        base_idx: Some(pos),
                        ..
                    } => Some(out_offsets[pos]),
                    ReusableRepr::Delta { base_idx: None, .. } => None,
                };
                let off = scan.emit_into(i, kind, base_off, &mut pos_reader, &mut writer)?;
                out_offsets[i] = off;
                if collect_kinds {
                    kinds.insert(oid, kind);
                }
            }
            stream_entries_batched(
                &mut writer,
                &fresh_entries,
                &fresh_order,
                true,
                eff_level,
                threads,
            )?;
            if collect_kinds {
                for &i in &fresh_order {
                    kinds.insert(fresh_entries[i].oid, fresh_entries[i].obj.kind);
                }
            }
            let streamed = writer.finish()?;
            drop(streamed.writer);
            return Ok(Some(RepackWritten {
                temp_pack: tmp,
                entries: streamed.entries,
                checksum: streamed.checksum,
                kinds,
            }));
        }
    }

    // General path: zero, multiple, or REF_DELTA-bearing source packs.
    // Forward O(N) pass per pack using `base_idx` + `OidHashMap`.
    #[derive(Clone, Copy)]
    struct ClaimedEntry {
        pack_idx: usize,
        entry_idx: usize,
        kind: ObjectKind,
        depth: u16,
        base_oid: Option<Oid>,
    }

    let mut claimed: OidHashMap<ClaimedEntry> =
        OidHashMap::with_capacity_and_hasher(want_count.min(65_536), OidPrefixBuildHasher);
    let mut deferred_ref: OidHashMap<(usize, usize, Oid)> = OidHashMap::default();

    for (p_idx, scan) in scans.iter().enumerate() {
        let n = scan.len();
        let mut state: Vec<Option<(ObjectKind, u16)>> = vec![None; n];
        for i in 0..n {
            let (oid, _, repr) = scan.meta(i);
            if !want_set.contains(&oid) || claimed.contains_key(&oid) {
                continue;
            }
            match repr {
                ReusableRepr::Full(kind) => {
                    state[i] = Some((kind, 0));
                    claimed.insert(
                        oid,
                        ClaimedEntry {
                            pack_idx: p_idx,
                            entry_idx: i,
                            kind,
                            depth: 0,
                            base_oid: None,
                        },
                    );
                }
                ReusableRepr::Delta {
                    base_oid,
                    base_idx: Some(pos),
                } if reuse_delta => {
                    let base_info =
                        state[pos].or_else(|| claimed.get(&base_oid).map(|c| (c.kind, c.depth)));
                    if let Some((base_kind, base_depth)) = base_info {
                        if base_depth < max_depth_u16 {
                            let d = base_depth + 1;
                            state[i] = Some((base_kind, d));
                            claimed.insert(
                                oid,
                                ClaimedEntry {
                                    pack_idx: p_idx,
                                    entry_idx: i,
                                    kind: base_kind,
                                    depth: d,
                                    base_oid: Some(base_oid),
                                },
                            );
                        }
                    }
                }
                ReusableRepr::Delta {
                    base_oid,
                    base_idx: None,
                } if reuse_delta && want_set.contains(&base_oid) => {
                    deferred_ref.entry(oid).or_insert((p_idx, i, base_oid));
                }
                _ => {}
            }
        }
    }

    // Resolve any rare `OBJ_REF_DELTA` chains with strict cycle and depth bounds.
    if !deferred_ref.is_empty() {
        let candidates: Vec<Oid> = deferred_ref.keys().copied().collect();
        let mut chain_buf: Vec<(Oid, usize, usize, Oid)> = Vec::new();
        for start_oid in candidates {
            if claimed.contains_key(&start_oid) {
                continue;
            }
            chain_buf.clear();
            let mut cur = start_oid;
            let resolved: Option<(ObjectKind, u16)> = loop {
                if let Some(c) = claimed.get(&cur) {
                    break Some((c.kind, c.depth));
                }
                let Some(&(p_idx, e_idx, base_oid)) = deferred_ref.get(&cur) else {
                    break None;
                };
                if base_oid == cur
                    || chain_buf.len() >= depth
                    || chain_buf.iter().any(|(o, _, _, _)| *o == cur)
                {
                    break None;
                }
                chain_buf.push((cur, p_idx, e_idx, base_oid));
                cur = base_oid;
            };
            if let Some((kind, mut cur_depth)) = resolved {
                let total_depth = usize::from(cur_depth) + chain_buf.len();
                if total_depth <= depth && total_depth <= usize::from(max_depth_u16) {
                    for &(oid, p_idx, e_idx, base_oid) in chain_buf.iter().rev() {
                        cur_depth += 1;
                        claimed.insert(
                            oid,
                            ClaimedEntry {
                                pack_idx: p_idx,
                                entry_idx: e_idx,
                                kind,
                                depth: cur_depth,
                                base_oid: Some(base_oid),
                            },
                        );
                    }
                }
            }
        }
    }

    let fresh_wants: Vec<(Oid, u32)> = wants
        .iter()
        .copied()
        .filter(|(o, _)| !claimed.contains_key(o))
        .collect();
    let mut fresh_entries = load_entries_parallel(repo, &fresh_wants, "allow-any", threads)?;
    if claimed.is_empty() && fresh_entries.is_empty() {
        return Ok(None);
    }

    find_deltas_parallel(&mut fresh_entries, window, depth, threads)?;
    let fresh_order = compute_write_order(&fresh_entries);

    // Topologically order reused entries (commits, tags, trees, blobs; bases first).
    let mut accepted_reused: Vec<Oid> = claimed.keys().copied().collect();
    accepted_reused.sort_by_key(|o| claimed.get(o).map_or(u8::MAX, |c| kind_rank(c.kind)));
    let mut reused_order: Vec<Oid> = Vec::with_capacity(accepted_reused.len());
    let mut reused_placed =
        OidHashSet::with_capacity_and_hasher(accepted_reused.len(), OidPrefixBuildHasher);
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
            if let Some(c) = claimed.get(&o) {
                if let Some(base_oid) = c.base_oid {
                    if !reused_placed.contains(&base_oid) {
                        rstack.push(base_oid);
                        continue;
                    }
                }
            }
            rstack.pop();
            reused_placed.insert(o);
            reused_order.push(o);
        }
    }

    let total_count = reused_order.len() + fresh_order.len();
    let count = u32::try_from(total_count).map_err(|_| arks_pack::PackError::CountOverflow)?;

    let mut pos_readers: Vec<Option<PositionalPackReader>> = Vec::with_capacity(scans.len());
    for scan in &scans {
        match scan {
            PackScan::File { file, pack_len, .. } => {
                pos_readers.push(Some(PositionalPackReader::new(file, *pack_len)?));
            }
            PackScan::Mem(_) => pos_readers.push(None),
        }
    }

    let (tmp, file) = TempPackFile::create(pack_dir)?;
    let mut writer = StreamingPackWriter::new(file, format, count, eff_level)?;
    let mut kinds = if collect_kinds {
        OidHashMap::with_capacity_and_hasher(total_count, OidPrefixBuildHasher)
    } else {
        OidHashMap::default()
    };

    for o in &reused_order {
        let Some(&c) = claimed.get(o) else {
            continue;
        };
        let base_off = match c.base_oid {
            Some(base) => Some(
                writer
                    .offset_of(&base)
                    .ok_or(arks_pack::PackError::BadOfsOffset)?,
            ),
            None => None,
        };
        scans[c.pack_idx].emit_into(
            c.entry_idx,
            c.kind,
            base_off,
            &mut pos_readers[c.pack_idx],
            &mut writer,
        )?;
        if collect_kinds {
            kinds.insert(*o, c.kind);
        }
    }

    stream_entries_batched(
        &mut writer,
        &fresh_entries,
        &fresh_order,
        true,
        eff_level,
        threads,
    )?;
    if collect_kinds {
        for &i in &fresh_order {
            kinds.insert(fresh_entries[i].oid, fresh_entries[i].obj.kind);
        }
    }
    let streamed = writer.finish()?;
    drop(streamed.writer);
    Ok(Some(RepackWritten {
        temp_pack: tmp,
        entries: streamed.entries,
        checksum: streamed.checksum,
        kinds,
    }))
}
