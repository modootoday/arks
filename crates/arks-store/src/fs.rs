//! Filesystem Git object backend (`objects/` root: loose + pack/idx).
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout>,
//! <https://git-scm.com/docs/gitformat-loose>,
//! <https://git-scm.com/docs/gitformat-pack>

use crate::{ObjectStore, StoreError};
use arks_hash::ObjectFormat;
use arks_object::{ObjectError, RawObject, loose_rel_path, read_loose_hot, write_loose};
use arks_oid::Oid;
use arks_pack::{DecodedPack, PackIndex, PackIndexEntry, PackReader, ResolvedObject};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// Deferred pack+idx disk write (RAM cache already live). Clone overlaps this
/// with worktree checkout on the smart-HTTP hot path.
#[derive(Debug)]
pub struct PendingPackPersist {
    pack_path: PathBuf,
    /// HTTP body (or pack bytes); pack file starts at [`Self::pack_at`].
    pack: Vec<u8>,
    /// Byte offset of `PACK` magic inside [`Self::pack`] (0 when already sliced).
    pack_at: usize,
    idx_path: PathBuf,
    idx: Vec<u8>,
    /// When true, also write sibling `.promisor` (partial-clone).
    promisor: bool,
}

impl PendingPackPersist {
    /// Mark this deferred pack as a promisor pack (`.promisor` sibling).
    pub fn mark_promisor(mut self) -> Self {
        self.promisor = true;
        self
    }

    /// Write pack + idx to `objects/pack/` (gitrepository-layout).
    pub fn persist(self) -> Result<(), StoreError> {
        if let Some(parent) = self.pack_path.parent() {
            // objects/ already exists on clone; skip create_dir_all when present.
            if !parent.is_dir() {
                fs::create_dir_all(parent).map_err(|e| StoreError::Io(e.to_string()))?;
            }
        }
        if !self.pack_path.is_file() {
            fs::write(&self.pack_path, &self.pack[self.pack_at..])
                .map_err(|e| StoreError::Io(e.to_string()))?;
        }
        if !self.idx_path.is_file() {
            fs::write(&self.idx_path, &self.idx).map_err(|e| StoreError::Io(e.to_string()))?;
        }
        if self.promisor {
            write_promisor_marker(&self.pack_path)?;
        }
        Ok(())
    }
}

/// Write empty `pack-<checksum>.promisor` beside a pack (partial-clone design).
pub fn write_promisor_marker(pack_path: &Path) -> Result<(), StoreError> {
    let marker = pack_path.with_extension("promisor");
    if !marker.is_file() {
        fs::write(&marker, b"").map_err(|e| StoreError::Io(e.to_string()))?;
    }
    Ok(())
}

/// Loose + pack object store rooted at a Git `objects/` directory.
///
/// Pf4-2 / Pf5: `RwLock` + `Arc` pack cache so parallel checkout readers share
/// decoded blobs without exclusive-lock serialization or deep payload clones.
/// Wave P1: on-disk `.pack`+`.idx` pairs use random-access [`PackReader`]
/// (`O(log(N/256))` fanout lookup + positional `pread`), avoiding eager full-pack
/// decode and unbounded RAM consumption.
#[derive(Debug)]
pub struct FilesystemGitStore {
    /// When true, the next non-deferred pack ingest also writes `.promisor`.
    mark_next_promisor: bool,
    objects_dir: PathBuf,
    /// Freshly ingested in-memory pack objects (clone hot path) or orphan `.pack`
    /// fallback when no sibling `.idx` exists on disk.
    pack_objects: RwLock<HashMap<Oid, Arc<RawObject>>>,
    /// Lock-free fast check: true iff `pack_objects` may be non-empty.
    has_pack_objects: AtomicBool,
    /// Random-access `.pack` + `.idx` v2 readers opened lazily on first packed lookup.
    pack_readers: RwLock<Vec<Arc<PackReader>>>,
    packs_loaded: RwLock<bool>,
    /// Lock-free fast check mirroring `packs_loaded` so hot lookups skip `RwLock`.
    packs_loaded_fast: AtomicBool,
    /// Per-2-hex-char loose object directory cache for `O(1)` repeated `abbrev_hex`.
    loose_buckets: RwLock<HashMap<[u8; 2], Vec<Oid>>>,
    /// Presence bitmap for the 256 two-hex-char loose object directories under
    /// `objects/`, populated by one `read_dir` on first prefix lookup so packed
    /// repositories skip repeated `ENOENT` `openat` syscalls.
    loose_dir_mask: RwLock<Option<[bool; 256]>>,
    /// Optional pack+idx bytes waiting for disk (clone overlaps with checkout).
    pending_pack: Option<PendingPackPersist>,
    /// Stores named by `objects/info/alternates`, opened on the first miss.
    alternates: OnceLock<Vec<FilesystemGitStore>>,
}

/// Alternate object stores nest at most this deep (git uses the same bound).
const ALTERNATES_MAX_DEPTH: usize = 5;

impl Clone for FilesystemGitStore {
    fn clone(&self) -> Self {
        let pack_obj = self.pack_objects.read().expect("pack_objects").clone();
        let has_po = !pack_obj.is_empty();
        let loaded = *self.packs_loaded.read().expect("packs_loaded");
        Self {
            mark_next_promisor: false,
            objects_dir: self.objects_dir.clone(),
            pack_objects: RwLock::new(pack_obj),
            has_pack_objects: AtomicBool::new(has_po),
            pack_readers: RwLock::new(self.pack_readers.read().expect("pack_readers").clone()),
            packs_loaded: RwLock::new(loaded),
            packs_loaded_fast: AtomicBool::new(loaded),
            loose_buckets: RwLock::new(HashMap::new()),
            loose_dir_mask: RwLock::new(None),
            // Pending disk bytes stay with the owning store (clone is for readers).
            pending_pack: None,
            alternates: OnceLock::new(),
        }
    }
}

impl FilesystemGitStore {
    /// Opens a store at `objects_dir`, creating the directory if missing.
    pub fn new(objects_dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let objects_dir = objects_dir.into();
        fs::create_dir_all(&objects_dir).map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(Self::open(objects_dir))
    }

    /// Opens a store at `objects_dir` without creating directories.
    pub fn open(objects_dir: impl Into<PathBuf>) -> Self {
        Self {
            mark_next_promisor: false,
            objects_dir: objects_dir.into(),
            pack_objects: RwLock::new(HashMap::new()),
            has_pack_objects: AtomicBool::new(false),
            pack_readers: RwLock::new(Vec::new()),
            packs_loaded: RwLock::new(false),
            packs_loaded_fast: AtomicBool::new(false),
            loose_buckets: RwLock::new(HashMap::new()),
            loose_dir_mask: RwLock::new(None),
            pending_pack: None,
            alternates: OnceLock::new(),
        }
    }

    /// Stores listed in `objects/info/alternates` (absolute paths, or paths
    /// relative to this `objects/` directory; `#` comments skipped).
    /// Cite: <https://git-scm.com/docs/gitrepository-layout> (`objects/info/alternates`).
    fn alternate_stores(&self) -> &[FilesystemGitStore] {
        self.alternates_at(0)
    }

    fn alternates_at(&self, depth: usize) -> &[FilesystemGitStore] {
        self.alternates.get_or_init(|| {
            if depth >= ALTERNATES_MAX_DEPTH {
                return Vec::new();
            }
            let Ok(text) = fs::read_to_string(self.objects_dir.join("info/alternates")) else {
                return Vec::new();
            };
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| {
                    let p = Path::new(l);
                    if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        self.objects_dir.join(p)
                    }
                })
                .filter(|p| p.is_dir() && *p != self.objects_dir)
                .map(|p| {
                    let alt = FilesystemGitStore::open(p);
                    let _ = alt.alternates_at(depth + 1);
                    alt
                })
                .collect()
        })
    }

    pub fn objects_dir(&self) -> &Path {
        &self.objects_dir
    }

    /// Enumerate OIDs present as loose objects and/or loaded pack objects.
    pub fn collect_oids(&self) -> Result<Vec<Oid>, StoreError> {
        let mut oids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entry in fs::read_dir(&self.objects_dir).map_err(|e| StoreError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.len() != 2 || !name.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }
            if !entry.path().is_dir() {
                continue;
            }
            for file in fs::read_dir(entry.path()).map_err(|e| StoreError::Io(e.to_string()))? {
                let file = file.map_err(|e| StoreError::Io(e.to_string()))?;
                if !file.path().is_file() {
                    continue;
                }
                let rest = file.file_name();
                let rest = rest.to_string_lossy();
                let hex = format!("{name}{rest}");
                let oid = Oid::from_hex(&hex).map_err(|e| StoreError::Io(e.to_string()))?;
                if seen.insert(oid) {
                    oids.push(oid);
                }
            }
        }
        self.load_packs_if_needed()?;
        if self.has_pack_objects.load(Ordering::Acquire) {
            for &oid in self.pack_objects.read().expect("pack_objects").keys() {
                if seen.insert(oid) {
                    oids.push(oid);
                }
            }
        }
        for reader in self.pack_readers.read().expect("pack_readers").iter() {
            for oid in reader.index().iter_oids() {
                if seen.insert(oid) {
                    oids.push(oid);
                }
            }
        }
        oids.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        Ok(oids)
    }

    fn loose_path(&self, oid: &Oid) -> PathBuf {
        self.objects_dir.join(loose_rel_path(oid))
    }

    /// Persist a received pack + matching idx and cache resolved objects.
    ///
    /// Writes `objects/pack/pack-<checksum>.{pack,idx}` (gitrepository-layout).
    /// Callers SHOULD prefer this over exploding every object to loose on fetch/clone.
    pub fn ingest_pack_bytes(
        &mut self,
        pack: &[u8],
        format: ObjectFormat,
    ) -> Result<(), StoreError> {
        self.ingest_pack_bytes_inner(pack, format, false)
    }

    /// Cache pack objects in RAM and defer pack+idx disk write.
    ///
    /// Smart-HTTP clone takes the pending job via [`Self::take_pending_pack`]
    /// and persists after checkout (same thread — no overlap thrash). Prefer
    /// [`Self::ingest_pack_bytes_deferred_owned`] when the caller already holds
    /// an owned pack buffer (avoids a second full copy on J-CLONE-LOCAL).
    pub fn ingest_pack_bytes_deferred(
        &mut self,
        pack: &[u8],
        format: ObjectFormat,
    ) -> Result<(), StoreError> {
        self.ingest_pack_bytes_inner(pack, format, true)
    }

    /// Like [`Self::ingest_pack_bytes_deferred`], but moves `pack` into the
    /// pending job (no `pack.to_vec()` on the clone hot path).
    pub fn ingest_pack_bytes_deferred_owned(
        &mut self,
        pack: Vec<u8>,
        format: ObjectFormat,
    ) -> Result<(), StoreError> {
        self.ingest_pack_bytes_deferred_at(pack, 0, format)
    }

    /// Decode+cache pack bytes starting at `pack_at` inside `buf` (NAK prefix
    /// stays in the buffer; persist writes only the PACK suffix — no memmove).
    pub fn ingest_pack_bytes_deferred_at(
        &mut self,
        buf: Vec<u8>,
        pack_at: usize,
        format: ObjectFormat,
    ) -> Result<(), StoreError> {
        if pack_at > buf.len() {
            return Err(StoreError::Io("pack offset past end of buffer".into()));
        }
        let decoded = DecodedPack::decode(&buf[pack_at..], format)
            .map_err(|e| StoreError::Io(e.to_string()))?;
        let pack_dir = self.objects_dir.join("pack");
        let hex = checksum_hex(&decoded.checksum);
        let pack_path = pack_dir.join(format!("pack-{hex}.pack"));
        let idx_path = pack_dir.join(format!("pack-{hex}.idx"));
        let entries: Vec<PackIndexEntry> = decoded
            .objects
            .iter()
            .map(|o| PackIndexEntry {
                oid: o.oid,
                crc32: o.crc32,
                offset: o.offset,
            })
            .collect();
        let index = PackIndex::from_entries(format, entries, decoded.checksum)
            .map_err(|e| StoreError::Io(e.to_string()))?;
        let idx = index.encode().map_err(|e| StoreError::Io(e.to_string()))?;
        self.install_pack_objects(decoded.objects);
        self.flush_pending_pack()?;
        let promisor = self.mark_next_promisor;
        self.mark_next_promisor = false;
        self.pending_pack = Some(PendingPackPersist {
            pack_path,
            pack: buf,
            pack_at,
            idx_path,
            idx,
            promisor,
        });
        Ok(())
    }

    /// Take a deferred pack+idx disk job (if any).
    pub fn take_pending_pack(&mut self) -> Option<PendingPackPersist> {
        self.pending_pack.take()
    }

    /// Persist any deferred pack+idx (no-op when none pending).
    pub fn flush_pending_pack(&mut self) -> Result<(), StoreError> {
        if let Some(pending) = self.pending_pack.take() {
            pending.persist()?;
        }
        Ok(())
    }

    fn ingest_pack_bytes_inner(
        &mut self,
        pack: &[u8],
        format: ObjectFormat,
        defer_disk: bool,
    ) -> Result<(), StoreError> {
        let decoded =
            DecodedPack::decode(pack, format).map_err(|e| StoreError::Io(e.to_string()))?;
        let pack_dir = self.objects_dir.join("pack");
        let hex = checksum_hex(&decoded.checksum);
        let pack_path = pack_dir.join(format!("pack-{hex}.pack"));
        let idx_path = pack_dir.join(format!("pack-{hex}.idx"));
        let entries: Vec<PackIndexEntry> = decoded
            .objects
            .iter()
            .map(|o| PackIndexEntry {
                oid: o.oid,
                crc32: o.crc32,
                offset: o.offset,
            })
            .collect();
        let index = PackIndex::from_entries(format, entries, decoded.checksum)
            .map_err(|e| StoreError::Io(e.to_string()))?;
        let idx = index.encode().map_err(|e| StoreError::Io(e.to_string()))?;
        self.install_pack_objects(decoded.objects);
        if defer_disk {
            // Flush any prior deferred pack before replacing.
            self.flush_pending_pack()?;
            let promisor = self.mark_next_promisor;
            self.mark_next_promisor = false;
            self.pending_pack = Some(PendingPackPersist {
                pack_path,
                pack: pack.to_vec(),
                pack_at: 0,
                idx_path,
                idx,
                promisor,
            });
        } else {
            // Sync hot path: write the received slice (no extra pack.to_vec).
            if let Some(parent) = pack_path.parent() {
                fs::create_dir_all(parent).map_err(|e| StoreError::Io(e.to_string()))?;
            }
            if !pack_path.is_file() {
                fs::write(&pack_path, pack).map_err(|e| StoreError::Io(e.to_string()))?;
            }
            if !idx_path.is_file() {
                fs::write(&idx_path, idx).map_err(|e| StoreError::Io(e.to_string()))?;
            }
            if self.mark_next_promisor {
                write_promisor_marker(&pack_path)?;
                self.mark_next_promisor = false;
            }
        }
        Ok(())
    }

    /// Next sync ingest writes a `.promisor` sibling (partial-clone).
    pub fn mark_next_pack_promisor(&mut self, mark: bool) {
        self.mark_next_promisor = mark;
    }

    /// Install decoded pack objects into the RAM cache.
    ///
    /// Clone hot path starts empty -> replace with a pre-sized map. Incremental
    /// fetch / multi-pack must merge (never wipe prior OIDs). Does not mark
    /// on-disk `objects/pack/` scanned so pre-existing packs remain discoverable.
    fn install_pack_objects(&self, objects: Vec<ResolvedObject>) {
        if objects.is_empty() {
            return;
        }
        let mut pack_objects = self.pack_objects.write().expect("pack_objects");
        if pack_objects.is_empty() {
            let mut loaded = HashMap::with_capacity(objects.len());
            for resolved in objects {
                loaded.insert(resolved.oid, Arc::new(resolved.object));
            }
            *pack_objects = loaded;
        } else {
            pack_objects.reserve(objects.len());
            for resolved in objects {
                pack_objects.insert(resolved.oid, Arc::new(resolved.object));
            }
        }
        self.has_pack_objects.store(true, Ordering::Release);
    }

    /// Drop open random-access `.pack` file handles and mark on-disk packs for
    /// lazy rediscovery (required on Windows before `repack -ad` unlinks old
    /// packfiles).
    pub fn release_pack_readers(&self) {
        let mut flag = self.packs_loaded.write().expect("packs_loaded");
        self.pack_readers.write().expect("pack_readers").clear();
        *flag = false;
        self.packs_loaded_fast.store(false, Ordering::Release);
    }

    /// Bulk pack-cache lookup under a single read lock (clone checkout hot path).
    ///
    /// Only consults already-ingested in-memory pack objects (does not trigger
    /// eager full-pack decoding). Returns `None` when empty or any OID misses,
    /// letting parallel callers read lock-free via [`Self::get_shared`] and
    /// [`PackReader`].
    pub fn lookup_pack_cached(&self, oids: &[Oid]) -> Option<Vec<Arc<RawObject>>> {
        if !self.has_pack_objects.load(Ordering::Acquire) {
            return None;
        }
        let pack = self.pack_objects.read().expect("pack_objects");
        if pack.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(oids.len());
        for oid in oids {
            out.push(Arc::clone(pack.get(oid)?));
        }
        Some(out)
    }

    /// Shared object handle (cheap `Arc` clone). Prefer for parallel checkout.
    pub fn get_shared(&self, oid: &Oid) -> Result<Arc<RawObject>, StoreError> {
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().expect("pack_objects");
            if let Some(obj) = pack.get(oid) {
                return Ok(Arc::clone(obj));
            }
        }
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            self.load_packs_if_needed()?;
        }
        // Find matching (reader, offset) under read lock, then drop lock before
        // positional disk I/O and recursive REF_DELTA resolution.
        let hit = {
            let readers = self.pack_readers.read().expect("pack_readers");
            readers
                .iter()
                .find_map(|r| r.index().find_offset(oid).map(|off| (Arc::clone(r), off)))
        };
        if let Some((reader, offset)) = hit {
            return reader
                .read_at_offset(offset, &|base| self.get_shared(base).ok())
                .map_err(|e| StoreError::Io(e.to_string()));
        }
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().expect("pack_objects");
            if let Some(obj) = pack.get(oid) {
                return Ok(Arc::clone(obj));
            }
        }
        match read_loose_hot(&self.objects_dir, oid) {
            Ok(obj) => return Ok(Arc::new(obj)),
            Err(e) => match map_read_error(oid, e) {
                StoreError::NotFound(_) => {}
                other => return Err(other),
            },
        }
        for alt in self.alternate_stores() {
            if let Ok(obj) = alt.get_shared(oid) {
                return Ok(obj);
            }
        }
        Err(StoreError::NotFound(oid.to_hex()))
    }

    /// Visit an object's `(kind, payload)` without allocating a `Vec<u8>` or
    /// `Arc<RawObject>` when it is stored as an undeltified pack entry.
    pub fn visit_object<R>(
        &self,
        oid: &Oid,
        f: impl FnOnce(arks_object::ObjectKind, &[u8]) -> R,
    ) -> Result<R, StoreError> {
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().expect("pack_objects");
            if let Some(obj) = pack.get(oid) {
                return Ok(f(obj.kind, &obj.payload));
            }
        }
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            self.load_packs_if_needed()?;
        }
        let hit = {
            let readers = self.pack_readers.read().expect("pack_readers");
            readers
                .iter()
                .find_map(|r| r.index().find_offset(oid).map(|off| (Arc::clone(r), off)))
        };
        if let Some((reader, offset)) = hit {
            return reader
                .visit_at_offset(offset, &|base| self.get_shared(base).ok(), f)
                .map_err(|e| StoreError::Io(e.to_string()));
        }
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().expect("pack_objects");
            if let Some(obj) = pack.get(oid) {
                return Ok(f(obj.kind, &obj.payload));
            }
        }
        match read_loose_hot(&self.objects_dir, oid) {
            Ok(obj) => return Ok(f(obj.kind, &obj.payload)),
            Err(e) => match map_read_error(oid, e) {
                StoreError::NotFound(_) => {}
                other => return Err(other),
            },
        }
        let mut f_opt = Some(f);
        for alt in self.alternate_stores() {
            if let Ok(obj) = alt.get_shared(oid) {
                let func = f_opt.take().expect("closure once");
                return Ok(func(obj.kind, &obj.payload));
            }
        }
        Err(StoreError::NotFound(oid.to_hex()))
    }

    /// Collect up to `limit` distinct OIDs matching `prefix_hex` (len >= 2)
    /// across packs (`.idx` binary search), cached loose buckets, and alternates.
    pub fn find_oid_prefix(&self, prefix_hex: &str, limit: usize) -> Vec<Oid> {
        let mut hits = Vec::new();
        self.find_oid_prefix_into(prefix_hex, limit, &mut hits);
        hits
    }

    fn find_oid_prefix_into(&self, prefix_hex: &str, limit: usize, hits: &mut Vec<Oid>) {
        if hits.len() >= limit || prefix_hex.len() < 2 {
            return;
        }
        let Some(prefix) = HexPrefix::parse(prefix_hex) else {
            return;
        };

        let _ = self.load_packs_if_needed();
        {
            let readers = self.pack_readers.read().expect("pack_readers");
            for reader in readers.iter() {
                reader.index().find_prefix(prefix_hex, hits, limit);
                if hits.len() >= limit {
                    return;
                }
            }
        }
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().expect("pack_objects");
            if !pack.is_empty() {
                for &oid in pack.keys() {
                    if prefix.matches(&oid) && !hits.contains(&oid) {
                        hits.push(oid);
                        if hits.len() >= limit {
                            return;
                        }
                    }
                }
            }
        }

        // Cached 2-char loose object bucket: skip immediately when `objects/` has no
        // matching fanout directory (avoids 50-256 ENOENT `openat` syscalls on packed repos).
        if self.loose_dir_exists(prefix.lower[0]) {
            let mut found_cached = false;
            {
                let guard = self.loose_buckets.read().expect("loose_buckets");
                if let Some(list) = guard.get(&prefix.bucket) {
                    found_cached = true;
                    for oid in list {
                        if prefix.matches(oid) && !hits.contains(oid) {
                            hits.push(*oid);
                            if hits.len() >= limit {
                                return;
                            }
                        }
                    }
                }
            }
            if !found_cached {
                let list = self.scan_loose_bucket(prefix.bucket);
                for oid in &list {
                    if prefix.matches(oid) && !hits.contains(oid) {
                        hits.push(*oid);
                        if hits.len() >= limit {
                            self.loose_buckets
                                .write()
                                .expect("loose_buckets")
                                .insert(prefix.bucket, list);
                            return;
                        }
                    }
                }
                self.loose_buckets
                    .write()
                    .expect("loose_buckets")
                    .insert(prefix.bucket, list);
            }
        }

        for alt in self.alternate_stores() {
            alt.find_oid_prefix_into(prefix_hex, limit, hits);
            if hits.len() >= limit {
                return;
            }
        }
    }

    /// Return the total object count across already-loaded pack indices without
    /// reopening `.idx` files, or `None` if packs have not been loaded yet.
    pub fn loaded_packed_object_count(&self) -> Option<u64> {
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            return None;
        }
        let readers = self.pack_readers.read().expect("pack_readers");
        let total = readers
            .iter()
            .fold(0u64, |acc, r| acc.saturating_add(r.index().len() as u64));
        Some(total)
    }

    fn loose_dir_exists(&self, first_byte: u8) -> bool {
        if let Some(mask) = *self.loose_dir_mask.read().expect("loose_dir_mask") {
            return mask[first_byte as usize];
        }
        let mut mask = [false; 256];
        if let Ok(rd) = fs::read_dir(&self.objects_dir) {
            for ent in rd.flatten() {
                let name = ent.file_name();
                if let Some(s) = name.to_str() {
                    let b = s.as_bytes();
                    if b.len() == 2
                        && let (Some(hi), Some(lo)) = (hex_nibble(b[0]), hex_nibble(b[1]))
                    {
                        mask[((hi << 4) | lo) as usize] = true;
                    }
                }
            }
        }
        let present = mask[first_byte as usize];
        *self.loose_dir_mask.write().expect("loose_dir_mask") = Some(mask);
        present
    }

    fn scan_loose_bucket(&self, bucket: [u8; 2]) -> Vec<Oid> {
        let Ok(prefix_str) = std::str::from_utf8(&bucket) else {
            return Vec::new();
        };
        let dir = self.objects_dir.join(prefix_str);
        let Ok(rd) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut full = [0u8; 64];
        full[0] = bucket[0];
        full[1] = bucket[1];
        for entry in rd.flatten() {
            let rest = entry.file_name();
            let Some(rest_str) = rest.to_str() else {
                continue;
            };
            let rest_bytes = rest_str.as_bytes();
            let total_len = 2 + rest_bytes.len();
            if total_len != 40 && total_len != 64 {
                continue;
            }
            full[2..total_len].copy_from_slice(rest_bytes);
            if let Ok(hex) = std::str::from_utf8(&full[..total_len])
                && let Ok(oid) = Oid::from_hex(hex)
            {
                out.push(oid);
            }
        }
        out
    }

    fn load_packs_if_needed(&self) -> Result<(), StoreError> {
        if self.packs_loaded_fast.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut loaded_flag = self.packs_loaded.write().expect("packs_loaded");
        if *loaded_flag {
            self.packs_loaded_fast.store(true, Ordering::Release);
            return Ok(());
        }
        let pack_dir = self.objects_dir.join("pack");
        if !pack_dir.is_dir() {
            *loaded_flag = true;
            self.packs_loaded_fast.store(true, Ordering::Release);
            return Ok(());
        }
        let mut readers: Vec<Arc<PackReader>> = Vec::new();
        let mut orphan_objects: HashMap<Oid, Arc<RawObject>> = HashMap::new();
        for entry in fs::read_dir(&pack_dir).map_err(|e| StoreError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.ends_with(".pack") {
                continue;
            }
            let pack_path = entry.path();
            let idx_path = pack_path.with_extension("idx");
            if idx_path.is_file()
                && let Ok(reader) = PackReader::open(&pack_path, &idx_path, ObjectFormat::Sha1)
                    .or_else(|_| PackReader::open(&pack_path, &idx_path, ObjectFormat::Sha256))
            {
                readers.push(Arc::new(reader));
                continue;
            }
            // Fallback for orphan `.pack` files lacking a valid `.idx` v2 sibling.
            let bytes = fs::read(&pack_path).map_err(|e| StoreError::Io(e.to_string()))?;
            let decoded = match DecodedPack::decode(&bytes, ObjectFormat::Sha1) {
                Ok(d) => d,
                Err(_) => DecodedPack::decode(&bytes, ObjectFormat::Sha256)
                    .map_err(|e| StoreError::Io(e.to_string()))?,
            };
            for resolved in decoded.objects {
                orphan_objects.insert(resolved.oid, Arc::new(resolved.object));
            }
        }
        // Largest pack first so the main pack hits on iteration 0.
        readers.sort_by_key(|r| std::cmp::Reverse(r.index().len()));
        *self.pack_readers.write().expect("pack_readers") = readers;
        if !orphan_objects.is_empty() {
            self.pack_objects
                .write()
                .expect("pack_objects")
                .extend(orphan_objects);
            self.has_pack_objects.store(true, Ordering::Release);
        }
        *loaded_flag = true;
        self.packs_loaded_fast.store(true, Ordering::Release);
        Ok(())
    }
}

struct HexPrefix {
    lower: [u8; 32],
    full_bytes: usize,
    odd_nibble: Option<u8>,
    hex_len: usize,
    bucket: [u8; 2],
}

impl HexPrefix {
    fn parse(prefix_hex: &str) -> Option<Self> {
        if prefix_hex.len() < 2 || prefix_hex.len() > 64 {
            return None;
        }
        let raw = prefix_hex.as_bytes();
        let bucket = [raw[0].to_ascii_lowercase(), raw[1].to_ascii_lowercase()];
        let mut lower = [0u8; 32];
        let full_bytes = raw.len() / 2;
        for i in 0..full_bytes {
            let hi = hex_nibble(raw[i * 2])?;
            let lo = hex_nibble(raw[i * 2 + 1])?;
            lower[i] = (hi << 4) | lo;
        }
        let odd_nibble = if raw.len() % 2 == 1 {
            let hi = hex_nibble(raw[full_bytes * 2])?;
            lower[full_bytes] = hi << 4;
            Some(hi)
        } else {
            None
        };
        Some(Self {
            lower,
            full_bytes,
            odd_nibble,
            hex_len: raw.len(),
            bucket,
        })
    }

    #[inline]
    fn matches(&self, oid: &Oid) -> bool {
        let raw = oid.as_bytes();
        if self.hex_len > raw.len() * 2 {
            return false;
        }
        if raw[..self.full_bytes] != self.lower[..self.full_bytes] {
            return false;
        }
        self.odd_nibble
            .is_none_or(|n| (raw[self.full_bytes] >> 4) == n)
    }
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline]
fn oid_bucket_key(oid: &Oid) -> [u8; 2] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let b = oid.as_bytes()[0];
    [HEX[(b >> 4) as usize], HEX[(b & 0x0f) as usize]]
}

fn checksum_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn map_read_error(oid: &Oid, err: ObjectError) -> StoreError {
    match err {
        ObjectError::Io(ref msg) if io_msg_is_not_found(msg) => StoreError::NotFound(oid.to_hex()),
        other => StoreError::Object(other),
    }
}

fn io_msg_is_not_found(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("not found")
        || lower.contains("no such file")
        || lower.contains("(os error 2)")
        || lower.contains("(os error 3)")
}

impl ObjectStore for FilesystemGitStore {
    type Error = StoreError;

    fn put(&mut self, format: ObjectFormat, obj: &RawObject) -> Result<Oid, Self::Error> {
        // Disk is source of truth after write_loose. Skipping overlay insert
        // avoids cloning every blob into RAM on bulk `add` (M17 Pf3-2).
        let oid = write_loose(&self.objects_dir, format, obj)?;
        if let Some(mask) = self
            .loose_dir_mask
            .write()
            .expect("loose_dir_mask")
            .as_mut()
        {
            mask[oid.as_bytes()[0] as usize] = true;
        }
        if !self.loose_buckets.read().expect("loose_buckets").is_empty() {
            let key = oid_bucket_key(&oid);
            self.loose_buckets
                .write()
                .expect("loose_buckets")
                .remove(&key);
        }
        Ok(oid)
    }

    fn get(&self, oid: &Oid) -> Result<RawObject, Self::Error> {
        Ok((*self.get_shared(oid)?).clone())
    }

    fn exists(&self, oid: &Oid) -> Result<bool, Self::Error> {
        if self.has_pack_objects.load(Ordering::Acquire)
            && self
                .pack_objects
                .read()
                .expect("pack_objects")
                .contains_key(oid)
        {
            return Ok(true);
        }
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            self.load_packs_if_needed()?;
        }
        if self
            .pack_readers
            .read()
            .expect("pack_readers")
            .iter()
            .any(|r| r.index().find_offset(oid).is_some())
        {
            return Ok(true);
        }
        if self.has_pack_objects.load(Ordering::Acquire)
            && self
                .pack_objects
                .read()
                .expect("pack_objects")
                .contains_key(oid)
        {
            return Ok(true);
        }
        if self.loose_path(oid).is_file() {
            return Ok(true);
        }
        Ok(self
            .alternate_stores()
            .iter()
            .any(|alt| alt.exists(oid).unwrap_or(false)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::ObjectKind;
    use arks_pack::EncodedPack;
    use tempfile::TempDir;

    fn store_in_temp() -> (TempDir, FilesystemGitStore) {
        let dir = TempDir::new().unwrap();
        let objects = dir.path().join("objects");
        let store = FilesystemGitStore::new(&objects).unwrap();
        (dir, store)
    }

    #[test]
    fn put_get_roundtrip() {
        let (_dir, mut store) = store_in_temp();
        let obj = RawObject::new(ObjectKind::Blob, b"hello");
        let oid = store.put(ObjectFormat::Sha1, &obj).unwrap();
        assert!(store.exists(&oid).unwrap());
        let got = store.get(&oid).unwrap();
        assert_eq!(got, obj);
    }

    #[test]
    fn alternates_supply_missing_objects() {
        let (_d1, mut donor) = store_in_temp();
        let obj = RawObject::new(ObjectKind::Blob, b"shared");
        let oid = donor.put(ObjectFormat::Sha1, &obj).unwrap();
        let dir = TempDir::new().unwrap();
        let objects = dir.path().join("objects");
        fs::create_dir_all(objects.join("info")).unwrap();
        fs::write(
            objects.join("info/alternates"),
            format!("# comment\n{}\n", donor.objects_dir().display()),
        )
        .unwrap();
        let store = FilesystemGitStore::open(&objects);
        assert!(store.exists(&oid).unwrap());
        assert_eq!(store.get(&oid).unwrap(), obj);
    }

    #[test]
    fn exists_false_and_get_not_found_for_missing() {
        let (_dir, store) = store_in_temp();
        let oid = Oid::from_hex("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391").unwrap();
        assert!(!store.exists(&oid).unwrap());
        assert!(matches!(store.get(&oid), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn put_is_idempotent_oid() {
        let (_dir, mut store) = store_in_temp();
        let obj = RawObject::new(ObjectKind::Blob, b"");
        let a = store.put(ObjectFormat::Sha1, &obj).unwrap();
        let b = store.put(ObjectFormat::Sha1, &obj).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn empty_and_hello_known_oids() {
        let (_dir, mut store) = store_in_temp();
        let empty = RawObject::new(ObjectKind::Blob, b"");
        let empty_oid = store.put(ObjectFormat::Sha1, &empty).unwrap();
        assert_eq!(
            empty_oid.to_hex(),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
        let hello = RawObject::new(ObjectKind::Blob, b"hello");
        let hello_oid = store.put(ObjectFormat::Sha1, &hello).unwrap();
        assert_eq!(
            hello_oid.to_hex(),
            "b6fc4c620b67d95f953a5c1c1230aaab5db5a1b0"
        );
    }

    #[test]
    fn ingest_pack_roundtrip_without_loose() {
        let (_dir, mut store) = store_in_temp();
        let blob = RawObject::new(ObjectKind::Blob, b"pack-ingest");
        let encoded =
            EncodedPack::from_undeltified(ObjectFormat::Sha1, std::slice::from_ref(&blob)).unwrap();
        store
            .ingest_pack_bytes(&encoded.pack, ObjectFormat::Sha1)
            .unwrap();
        let oid = blob.oid(ObjectFormat::Sha1).unwrap();
        assert!(store.exists(&oid).unwrap());
        assert_eq!(store.get(&oid).unwrap(), blob);
        // Pack file landed on disk.
        let pack_dir = store.objects_dir().join("pack");
        let packs: Vec<_> = fs::read_dir(&pack_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".pack"))
            .collect();
        assert_eq!(packs.len(), 1);
        // Re-open store: pack-aware get without loose objects (random-access PackReader).
        let reopened = FilesystemGitStore::open(store.objects_dir());
        assert!(reopened.exists(&oid).unwrap());
        assert_eq!(reopened.get(&oid).unwrap(), blob);
        // Verify pack_objects stays empty when reading from valid .pack+.idx on disk.
        assert!(reopened.pack_objects.read().unwrap().is_empty());
        assert_eq!(reopened.pack_readers.read().unwrap().len(), 1);
    }

    #[test]
    fn find_oid_prefix_packed_loose_and_bucket_invalidation() {
        let (_dir, mut store) = store_in_temp();
        let packed_blob = RawObject::new(ObjectKind::Blob, b"packed-prefix-item");
        let packed_oid = packed_blob.oid(ObjectFormat::Sha1).unwrap();
        let encoded =
            EncodedPack::from_undeltified(ObjectFormat::Sha1, std::slice::from_ref(&packed_blob))
                .unwrap();
        store
            .ingest_pack_bytes(&encoded.pack, ObjectFormat::Sha1)
            .unwrap();

        let mut reopened = FilesystemGitStore::open(store.objects_dir());
        let packed_hex = packed_oid.to_hex();
        assert_eq!(
            reopened.find_oid_prefix(&packed_hex[..7], 2),
            vec![packed_oid]
        );

        // Prime loose bucket for an absent object, then write it and verify cache invalidates.
        let loose_blob = RawObject::new(ObjectKind::Blob, b"late-loose-item");
        let loose_oid = loose_blob.oid(ObjectFormat::Sha1).unwrap();
        let loose_hex = loose_oid.to_hex();
        assert!(reopened.find_oid_prefix(&loose_hex[..7], 2).is_empty());

        let written = reopened.put(ObjectFormat::Sha1, &loose_blob).unwrap();
        assert_eq!(written, loose_oid);
        assert_eq!(
            reopened.find_oid_prefix(&loose_hex[..7], 2),
            vec![loose_oid]
        );

        // release_pack_readers drops open handles cleanly and reloads on next read.
        reopened.release_pack_readers();
        assert!(reopened.pack_readers.read().unwrap().is_empty());
        assert_eq!(reopened.get(&packed_oid).unwrap(), packed_blob);
        assert_eq!(reopened.pack_readers.read().unwrap().len(), 1);
    }

    #[test]
    fn io_msg_is_not_found_does_not_collide_with_other_os_errors() {
        assert!(io_msg_is_not_found(
            "No such file or directory (os error 2)"
        ));
        assert!(io_msg_is_not_found(
            "The system cannot find the path specified. (os error 3)"
        ));
        for code in [20, 21, 22, 24, 28, 30, 32, 33, 35, 36] {
            let msg = format!("transient error (os error {code})");
            assert!(!io_msg_is_not_found(&msg), "false positive on {msg}");
        }
    }
}
