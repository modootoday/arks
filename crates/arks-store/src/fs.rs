//! Filesystem Git object backend (`objects/` root: loose + pack/idx).
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout>,
//! <https://git-scm.com/docs/gitformat-loose>,
//! <https://git-scm.com/docs/gitformat-pack>

use crate::{ObjectStore, StoreError};
use arks_hash::ObjectFormat;
use arks_object::{
    ObjectError, ObjectKind, RawObject, Tree, loose_rel_path, read_loose_hot, write_loose,
};
use arks_oid::{Oid, OidKind};
use arks_pack::{
    DecodedPack, MultiPackIndex, PackIndex, PackIndexEntry, PackReader, ResolvedObject,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

/// Validated multi-pack-index paired with its indexed pack readers plus any
/// extra pack files on disk not yet covered by the MIDX (PACK-002/MAINT-006 safety).
#[derive(Debug)]
struct LoadedMidx {
    index: MultiPackIndex,
    readers: Vec<Arc<PackReader>>,
    uncovered: Vec<Arc<PackReader>>,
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
    /// Optional validated multi-pack-index routing lookups in one binary search.
    midx: RwLock<Option<Arc<LoadedMidx>>>,
    /// Lock-free fast check: true iff `midx` holds `Some(_)`.
    has_midx: AtomicBool,
    /// Random-access `.pack` + `.idx` v2 readers opened lazily on first packed lookup.
    pack_readers: RwLock<Vec<Arc<PackReader>>>,
    packs_loaded: RwLock<bool>,
    /// Lock-free fast check: true iff `packs_loaded` is set.
    packs_loaded_fast: AtomicBool,
    /// Monotonic counter bumped whenever loaded pack state changes (#957).
    pack_generation: AtomicU64,
    /// Names of the `.pack` files (with a sibling `.idx`) seen by the last pack load,
    /// sorted. Compared with the directory on a lookup miss to notice a concurrent
    /// `git gc` / `git repack` (#957).
    loaded_pack_names: RwLock<Vec<String>>,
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
    /// Bounded recent loose-write cache shielding ephemeral conflict/tree objects
    /// against concurrent `git gc --prune=now` within a process (#957).
    recent_writes: RwLock<RecentWriteCache>,
    /// Lock-free fast check: true iff `recent_writes` holds any entry.
    has_recent_writes: AtomicBool,
}

const MAX_RECENT_WRITE_BYTES: usize = 8 * 1024 * 1024;
const MAX_RECENT_WRITE_ENTRIES: usize = 512;
const MAX_SINGLE_RECENT_OBJECT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Default)]
struct RecentWriteCache {
    entries: HashMap<Oid, (ObjectFormat, Arc<RawObject>)>,
    order: VecDeque<Oid>,
    total_bytes: usize,
}

impl RecentWriteCache {
    fn insert(&mut self, oid: Oid, format: ObjectFormat, obj: &RawObject) {
        let payload_len = obj.payload.len();
        if payload_len > MAX_SINGLE_RECENT_OBJECT_BYTES {
            return;
        }
        if self.entries.contains_key(&oid) {
            self.order.retain(|existing| existing != &oid);
            self.order.push_back(oid);
            return;
        }
        while self.entries.len() >= MAX_RECENT_WRITE_ENTRIES
            || self.total_bytes + payload_len > MAX_RECENT_WRITE_BYTES
        {
            let Some(evicted) = self.order.pop_front() else {
                break;
            };
            if let Some((_, old)) = self.entries.remove(&evicted) {
                self.total_bytes = self.total_bytes.saturating_sub(old.payload.len());
            }
        }
        self.entries.insert(oid, (format, Arc::new(obj.clone())));
        self.order.push_back(oid);
        self.total_bytes += payload_len;
    }

    fn get(&self, oid: &Oid) -> Option<(ObjectFormat, Arc<RawObject>)> {
        self.entries
            .get(oid)
            .map(|(format, obj)| (*format, Arc::clone(obj)))
    }
}

/// Alternate object stores nest at most this deep (git uses the same bound).
const ALTERNATES_MAX_DEPTH: usize = 5;

impl Clone for FilesystemGitStore {
    fn clone(&self) -> Self {
        let pack_obj = self
            .pack_objects
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let has_po = !pack_obj.is_empty();
        let loaded = *self.packs_loaded.read().unwrap_or_else(|e| e.into_inner());
        let midx = self.midx.read().unwrap_or_else(|e| e.into_inner()).clone();
        let has_midx = midx.is_some();
        let pack_readers = self
            .pack_readers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let recent_writes = self
            .recent_writes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let has_recent_writes = !recent_writes.entries.is_empty();
        Self {
            mark_next_promisor: false,
            objects_dir: self.objects_dir.clone(),
            pack_objects: RwLock::new(pack_obj),
            has_pack_objects: AtomicBool::new(has_po),
            midx: RwLock::new(midx),
            has_midx: AtomicBool::new(has_midx),
            pack_readers: RwLock::new(pack_readers),
            packs_loaded: RwLock::new(loaded),
            packs_loaded_fast: AtomicBool::new(loaded),
            pack_generation: AtomicU64::new(self.pack_generation.load(Ordering::Acquire)),
            loaded_pack_names: RwLock::new(
                self.loaded_pack_names
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
            loose_buckets: RwLock::new(HashMap::new()),
            loose_dir_mask: RwLock::new(None),
            // Pending disk bytes stay with the owning store (clone is for readers).
            pending_pack: None,
            alternates: OnceLock::new(),
            recent_writes: RwLock::new(recent_writes),
            has_recent_writes: AtomicBool::new(has_recent_writes),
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
            midx: RwLock::new(None),
            has_midx: AtomicBool::new(false),
            pack_readers: RwLock::new(Vec::new()),
            packs_loaded: RwLock::new(false),
            packs_loaded_fast: AtomicBool::new(false),
            pack_generation: AtomicU64::new(0),
            loaded_pack_names: RwLock::new(Vec::new()),
            loose_buckets: RwLock::new(HashMap::new()),
            loose_dir_mask: RwLock::new(None),
            pending_pack: None,
            alternates: OnceLock::new(),
            recent_writes: RwLock::new(RecentWriteCache::default()),
            has_recent_writes: AtomicBool::new(false),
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
        let mut flag = self.packs_loaded.write().unwrap_or_else(|e| e.into_inner());
        self.clear_pack_and_loose_caches(&mut flag);
    }

    fn clear_pack_and_loose_caches(&self, loaded_flag: &mut bool) {
        *self.midx.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.has_midx.store(false, Ordering::Release);
        self.pack_readers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self
            .loose_dir_mask
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.loose_buckets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *loaded_flag = false;
        self.packs_loaded_fast.store(false, Ordering::Release);
        self.pack_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Look up `(reader, offset)` for `oid`, routing through `LoadedMidx` first
    /// (single `O(log(N/256))` MIDX lookup + uncovered packs) and falling back
    /// transparently to `pack_readers` when no valid MIDX is loaded.
    fn find_in_packs(&self, oid: &Oid) -> Option<(Arc<PackReader>, u64)> {
        if self.has_midx.load(Ordering::Acquire) {
            let midx_guard = self.midx.read().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = midx_guard.as_ref() {
                if let Some((pack_id, offset)) = m.index.lookup(oid)
                    && let Some(reader) = m.readers.get(pack_id as usize)
                {
                    return Some((Arc::clone(reader), offset));
                }
                for reader in &m.uncovered {
                    if let Some(offset) = reader.index().find_offset(oid) {
                        return Some((Arc::clone(reader), offset));
                    }
                }
                return None;
            }
        }
        let readers = self.pack_readers.read().unwrap_or_else(|e| e.into_inner());
        readers
            .iter()
            .find_map(|r| r.index().find_offset(oid).map(|off| (Arc::clone(r), off)))
    }

    /// Check presence of `oid` in loaded packs (MIDX + uncovered, or `pack_readers`).
    fn exists_in_packs(&self, oid: &Oid) -> bool {
        if self.has_midx.load(Ordering::Acquire) {
            let midx_guard = self.midx.read().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = midx_guard.as_ref() {
                if m.index.lookup(oid).is_some() {
                    return true;
                }
                return m
                    .uncovered
                    .iter()
                    .any(|r| r.index().find_offset(oid).is_some());
            }
        }
        self.pack_readers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|r| r.index().find_offset(oid).is_some())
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
        let pack = self.pack_objects.read().unwrap_or_else(|e| e.into_inner());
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
        self.get_shared_impl(oid, 3)
    }

    fn get_shared_impl(
        &self,
        oid: &Oid,
        retries_left: usize,
    ) -> Result<Arc<RawObject>, StoreError> {
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().unwrap_or_else(|e| e.into_inner());
            if let Some(obj) = pack.get(oid) {
                return Ok(Arc::clone(obj));
            }
        }
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            self.load_packs_if_needed()?;
        }
        let observed_gen = self.pack_generation.load(Ordering::Acquire);
        // Find matching (reader, offset) under read lock, then drop lock before
        // positional disk I/O and recursive REF_DELTA resolution.
        if let Some((reader, offset)) = self.find_in_packs(oid) {
            match reader.read_at_offset(offset, &|base| {
                self.get_shared_impl(base, retries_left.saturating_sub(1))
                    .ok()
            }) {
                Ok(obj) => return Ok(obj),
                Err(e) => {
                    if retries_left > 0 && self.reprepare_after_change(observed_gen) {
                        return self.get_shared_impl(oid, retries_left - 1);
                    }
                    return Err(StoreError::Io(e.to_string()));
                }
            }
        }
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().unwrap_or_else(|e| e.into_inner());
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
            match alt.get_shared(oid) {
                Ok(obj) => return Ok(obj),
                Err(StoreError::NotFound(_)) => {}
                Err(other) => return Err(other),
            }
        }
        if retries_left > 0 && self.reprepare_after_change(observed_gen) {
            return self.get_shared_impl(oid, retries_left - 1);
        }
        if let Some(obj) = self.fallback_recent_write(oid) {
            return Ok(obj);
        }
        Err(StoreError::NotFound(oid.to_hex()))
    }

    fn record_loose_object_presence(&self, oid: &Oid) {
        if let Some(mask) = self
            .loose_dir_mask
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            mask[oid.as_bytes()[0] as usize] = true;
        }
        if !self
            .loose_buckets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            let key = oid_bucket_key(oid);
            self.loose_buckets
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
        }
    }

    fn fallback_recent_write(&self, oid: &Oid) -> Option<Arc<RawObject>> {
        if !self.has_recent_writes.load(Ordering::Acquire) {
            return None;
        }
        let hit = self
            .recent_writes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(oid);
        let (format, obj) = hit?;
        if write_loose(&self.objects_dir, format, &obj).is_ok() {
            self.record_loose_object_presence(oid);
        }
        Some(obj)
    }

    /// Re-materialize any recently written objects reachable from `root`
    /// that a concurrent `git gc --prune=now` pruned before a ref pinned `root`.
    pub fn restore_reachable_recent_writes(&self, root: &Oid) -> Result<(), StoreError> {
        if !self.has_recent_writes.load(Ordering::Acquire) {
            return Ok(());
        }
        let snapshot = {
            let cache = self.recent_writes.read().unwrap_or_else(|e| e.into_inner());
            if !cache.entries.contains_key(root) {
                return Ok(());
            }
            cache.entries.clone()
        };
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        let mut ordered = Vec::new();
        seen.insert(*root);
        queue.push_back(*root);
        let push_if_cached = |hex_bytes: &[u8], seen: &mut HashSet<Oid>, q: &mut VecDeque<Oid>| {
            if let Ok(hex) = std::str::from_utf8(hex_bytes)
                && let Ok(dep_oid) = Oid::from_hex(hex.trim())
                && snapshot.contains_key(&dep_oid)
                && seen.insert(dep_oid)
            {
                q.push_back(dep_oid);
            }
        };
        while let Some(oid) = queue.pop_front() {
            let Some((format, obj)) = snapshot.get(&oid) else {
                continue;
            };
            ordered.push((oid, *format, Arc::clone(obj)));
            match obj.kind {
                ObjectKind::Commit => {
                    for line in obj.payload.split(|&b| b == b'\n') {
                        if line.is_empty() {
                            break;
                        }
                        if let Some(rest) = line.strip_prefix(b"tree ") {
                            push_if_cached(rest, &mut seen, &mut queue);
                        } else if let Some(rest) = line.strip_prefix(b"parent ") {
                            push_if_cached(rest, &mut seen, &mut queue);
                        }
                    }
                }
                ObjectKind::Tag => {
                    for line in obj.payload.split(|&b| b == b'\n') {
                        if line.is_empty() {
                            break;
                        }
                        if let Some(rest) = line.strip_prefix(b"object ") {
                            push_if_cached(rest, &mut seen, &mut queue);
                            break;
                        }
                    }
                }
                ObjectKind::Tree => {
                    let oid_kind = match format {
                        ObjectFormat::Sha1 => OidKind::Sha1,
                        ObjectFormat::Sha256 => OidKind::Sha256,
                    };
                    if let Ok(tree) = Tree::decode(&obj.payload, oid_kind) {
                        for entry in tree.entries {
                            if snapshot.contains_key(&entry.oid) && seen.insert(entry.oid) {
                                queue.push_back(entry.oid);
                            }
                        }
                    }
                }
                ObjectKind::Blob => {}
            }
        }
        for (oid, format, obj) in ordered.into_iter().rev() {
            if !self.loose_path(&oid).is_file() {
                write_loose(&self.objects_dir, format, &obj)?;
                self.record_loose_object_presence(&oid);
            }
        }
        Ok(())
    }

    /// Current `.pack` files of `objects/pack` that have a sibling `.idx`, sorted.
    /// Returns `None` on unexpected `read_dir` I/O failures so callers keep live readers.
    fn pack_names_on_disk(&self) -> Option<Vec<String>> {
        let pack_dir = self.objects_dir.join("pack");
        let rd = match fs::read_dir(&pack_dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
            Err(_) => return None,
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".pack") && pack_dir.join(n).with_extension("idx").is_file())
            .collect();
        names.sort();
        Some(names)
    }

    /// Reload packs in place without dropping live readers when the on-disk pack
    /// set changed since `observed_gen`, serialized under `packs_loaded` (#957).
    fn reprepare_after_change(&self, observed_gen: u64) -> bool {
        let mut loaded_flag = self.packs_loaded.write().unwrap_or_else(|e| e.into_inner());
        if self.pack_generation.load(Ordering::Acquire) != observed_gen && *loaded_flag {
            return true;
        }
        if !*loaded_flag {
            return self.load_packs_locked(&mut loaded_flag).is_ok();
        }
        let Some(on_disk) = self.pack_names_on_disk() else {
            return false;
        };
        if *self
            .loaded_pack_names
            .read()
            .unwrap_or_else(|e| e.into_inner())
            == on_disk
        {
            return false;
        }
        self.load_packs_locked(&mut loaded_flag).is_ok()
    }

    /// Visit an object's `(kind, payload)` without allocating a `Vec<u8>` or
    /// `Arc<RawObject>` when it is stored as an undeltified pack entry.
    pub fn visit_object<R>(
        &self,
        oid: &Oid,
        f: impl FnOnce(arks_object::ObjectKind, &[u8]) -> R,
    ) -> Result<R, StoreError> {
        self.visit_object_retry(oid, f, 3)
    }

    fn visit_object_retry<R>(
        &self,
        oid: &Oid,
        f: impl FnOnce(arks_object::ObjectKind, &[u8]) -> R,
        retries_left: usize,
    ) -> Result<R, StoreError> {
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().unwrap_or_else(|e| e.into_inner());
            if let Some(obj) = pack.get(oid) {
                return Ok(f(obj.kind, &obj.payload));
            }
        }
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            self.load_packs_if_needed()?;
        }
        let observed_gen = self.pack_generation.load(Ordering::Acquire);
        if let Some((reader, offset)) = self.find_in_packs(oid) {
            let mut slot = Some(f);
            let res = {
                reader.visit_at_offset(
                    offset,
                    &|base| {
                        self.get_shared_impl(base, retries_left.saturating_sub(1))
                            .ok()
                    },
                    |kind, payload| slot.take().expect("visit once")(kind, payload),
                )
            };
            match res {
                Ok(val) => return Ok(val),
                Err(e) => {
                    if let Some(rem) = slot
                        && retries_left > 0
                        && self.reprepare_after_change(observed_gen)
                    {
                        return self.visit_object_retry(oid, rem, retries_left - 1);
                    }
                    return Err(StoreError::Io(e.to_string()));
                }
            }
        }
        if self.has_pack_objects.load(Ordering::Acquire) {
            let pack = self.pack_objects.read().unwrap_or_else(|e| e.into_inner());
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
            match alt.get_shared(oid) {
                Ok(obj) => {
                    if let Some(func) = f_opt.take() {
                        return Ok(func(obj.kind, &obj.payload));
                    }
                }
                Err(StoreError::NotFound(_)) => {}
                Err(other) => return Err(other),
            }
        }
        if retries_left > 0
            && self.reprepare_after_change(observed_gen)
            && let Some(func) = f_opt.take()
        {
            return self.visit_object_retry(oid, func, retries_left - 1);
        }
        if let Some(func) = f_opt.take()
            && let Some(obj) = self.fallback_recent_write(oid)
        {
            return Ok(func(obj.kind, &obj.payload));
        }
        Err(StoreError::NotFound(oid.to_hex()))
    }

    /// Walk `steps` first-parent commits starting from `start`, acquiring the
    /// MIDX / pack-reader handles once instead of once per step.
    ///
    /// Returns `Ok(Some(oid))` after `steps` first-parent hops, `Ok(None)` if
    /// a commit has no parent before `steps` completes, or `Err` if any visited
    /// object is missing, corrupt, or not a commit.
    pub fn walk_first_parent_n(&self, start: Oid, steps: usize) -> Result<Option<Oid>, StoreError> {
        if steps == 0 {
            return Ok(Some(start));
        }
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            self.load_packs_if_needed()?;
        }
        let mut snap_gen = self.pack_generation.load(Ordering::Acquire);
        let mut midx_snap = if self.has_midx.load(Ordering::Acquire) {
            self.midx.read().unwrap_or_else(|e| e.into_inner()).clone()
        } else {
            None
        };
        let mut readers_snap: Vec<Arc<PackReader>> = if midx_snap.is_none() {
            self.pack_readers
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            Vec::new()
        };

        let mut cur = start;
        for _ in 0..steps {
            let cur_gen = self.pack_generation.load(Ordering::Acquire);
            if cur_gen != snap_gen {
                snap_gen = cur_gen;
                midx_snap = if self.has_midx.load(Ordering::Acquire) {
                    self.midx.read().unwrap_or_else(|e| e.into_inner()).clone()
                } else {
                    None
                };
                readers_snap = if midx_snap.is_none() {
                    self.pack_readers
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                } else {
                    Vec::new()
                };
            }
            let next = if self.has_pack_objects.load(Ordering::Acquire) {
                let cached = {
                    let pack = self.pack_objects.read().unwrap_or_else(|e| e.into_inner());
                    pack.get(&cur).cloned()
                };
                if let Some(obj) = cached {
                    parse_first_parent(&cur, obj.kind, &obj.payload)?
                } else {
                    self.first_parent_from_disk(
                        &cur,
                        snap_gen,
                        midx_snap.as_deref(),
                        &readers_snap,
                    )?
                }
            } else {
                self.first_parent_from_disk(&cur, snap_gen, midx_snap.as_deref(), &readers_snap)?
            };
            match next {
                Some(parent) => cur = parent,
                None => return Ok(None),
            }
        }
        Ok(Some(cur))
    }

    fn first_parent_from_disk(
        &self,
        oid: &Oid,
        snap_gen: u64,
        midx: Option<&LoadedMidx>,
        readers: &[Arc<PackReader>],
    ) -> Result<Option<Oid>, StoreError> {
        let hit: Option<(&PackReader, u64)> = if let Some(m) = midx {
            if let Some((pack_id, offset)) = m.index.lookup(oid) {
                m.readers
                    .get(pack_id as usize)
                    .map(|r| (r.as_ref(), offset))
            } else {
                m.uncovered
                    .iter()
                    .find_map(|r| r.index().find_offset(oid).map(|off| (r.as_ref(), off)))
            }
        } else {
            readers
                .iter()
                .find_map(|r| r.index().find_offset(oid).map(|off| (r.as_ref(), off)))
        };
        if let Some((reader, offset)) = hit {
            match reader.visit_at_offset(
                offset,
                &|base| self.get_shared_impl(base, 2).ok(),
                |kind, payload| parse_first_parent(oid, kind, payload),
            ) {
                Ok(res) => return res,
                Err(_) if self.reprepare_after_change(snap_gen) => {
                    return self.visit_object_retry(
                        oid,
                        |kind, payload| parse_first_parent(oid, kind, payload),
                        2,
                    )?;
                }
                Err(e) => return Err(StoreError::Io(e.to_string())),
            }
        }
        match read_loose_hot(&self.objects_dir, oid) {
            Ok(obj) => return parse_first_parent(oid, obj.kind, &obj.payload),
            Err(e) => match map_read_error(oid, e) {
                StoreError::NotFound(_) => {}
                other => return Err(other),
            },
        }
        for alt in self.alternate_stores() {
            match alt.visit_object(oid, |kind, payload| parse_first_parent(oid, kind, payload)) {
                Ok(res) => return res,
                Err(StoreError::NotFound(_)) => continue,
                Err(other) => return Err(other),
            }
        }
        // The pack snapshot of this walk may be stale; the store lookup re-scans (#957).
        if self.reprepare_after_change(snap_gen) {
            return self.visit_object_retry(
                oid,
                |kind, payload| parse_first_parent(oid, kind, payload),
                2,
            )?;
        }
        if let Some(obj) = self.fallback_recent_write(oid) {
            return parse_first_parent(oid, obj.kind, &obj.payload);
        }
        Err(StoreError::NotFound(oid.to_hex()))
    }

    /// Open a lock-amortized read session snapshotting loaded MIDX, pack
    /// readers, and the loose-object directory mask once for tight read loops
    /// (e.g. `log --oneline`).
    pub fn pack_session(&self) -> Result<PackSession<'_>, StoreError> {
        if !self.packs_loaded_fast.load(Ordering::Acquire) {
            self.load_packs_if_needed()?;
        }
        let generation = self.pack_generation.load(Ordering::Acquire);
        let midx = if self.has_midx.load(Ordering::Acquire) {
            self.midx.read().unwrap_or_else(|e| e.into_inner()).clone()
        } else {
            None
        };
        let readers = if midx.is_none() {
            self.pack_readers
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            Vec::new()
        };
        let has_pack_objects = self.has_pack_objects.load(Ordering::Acquire);
        let loose_mask = self.load_loose_dir_mask();
        let has_alternates = !self.alternate_stores().is_empty();
        Ok(PackSession {
            store: self,
            generation,
            midx,
            readers,
            has_pack_objects,
            loose_mask,
            has_alternates,
        })
    }

    fn load_loose_dir_mask(&self) -> [bool; 256] {
        if let Some(mask) = *self
            .loose_dir_mask
            .read()
            .unwrap_or_else(|e| e.into_inner())
        {
            return mask;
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
        *self
            .loose_dir_mask
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(mask);
        mask
    }

    /// Collect up to `limit` distinct OIDs matching `prefix_hex` (len >= 2)
    /// across packs (MIDX or `.idx` binary search), cached loose buckets, and alternates.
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
        let initial = hits.len();
        let _ = self.load_packs_if_needed();
        let observed_gen = self.pack_generation.load(Ordering::Acquire);
        self.find_oid_prefix_once(prefix_hex, &prefix, limit, hits);
        if hits.len() == initial && self.reprepare_after_change(observed_gen) {
            self.find_oid_prefix_once(prefix_hex, &prefix, limit, hits);
        }
    }

    fn find_oid_prefix_once(
        &self,
        prefix_hex: &str,
        prefix: &HexPrefix,
        limit: usize,
        hits: &mut Vec<Oid>,
    ) {
        let _ = self.load_packs_if_needed();
        let searched_midx = if self.has_midx.load(Ordering::Acquire) {
            let midx_guard = self.midx.read().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = midx_guard.as_ref() {
                m.index.find_prefix(prefix_hex, hits, limit);
                if hits.len() >= limit {
                    return;
                }
                for reader in &m.uncovered {
                    reader.index().find_prefix(prefix_hex, hits, limit);
                    if hits.len() >= limit {
                        return;
                    }
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if !searched_midx {
            let readers = self.pack_readers.read().unwrap_or_else(|e| e.into_inner());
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
        let mut total = readers
            .iter()
            .fold(0u64, |acc, r| acc.saturating_add(r.index().len() as u64));
        for alt in self.alternate_stores() {
            total = total.saturating_add(alt.loaded_packed_object_count()?);
        }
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
        let mut loaded_flag = self.packs_loaded.write().unwrap_or_else(|e| e.into_inner());
        if *loaded_flag {
            self.packs_loaded_fast.store(true, Ordering::Release);
            return Ok(());
        }
        self.load_packs_locked(&mut loaded_flag)
    }

    fn load_packs_locked(&self, loaded_flag: &mut bool) -> Result<(), StoreError> {
        let pack_dir = self.objects_dir.join("pack");
        let dir_entries = match fs::read_dir(&pack_dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.pack_readers
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                *self.midx.write().unwrap_or_else(|e| e.into_inner()) = None;
                self.has_midx.store(false, Ordering::Release);
                *self
                    .loose_dir_mask
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                self.loose_buckets
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                self.loaded_pack_names
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                *loaded_flag = true;
                self.packs_loaded_fast.store(true, Ordering::Release);
                self.pack_generation.fetch_add(1, Ordering::AcqRel);
                return Ok(());
            }
            Err(e) => return Err(StoreError::Io(e.to_string())),
        };
        let mut readers: Vec<Arc<PackReader>> = Vec::new();
        let mut readers_by_idx: HashMap<String, Arc<PackReader>> = HashMap::new();
        let mut orphan_objects: HashMap<Oid, Arc<RawObject>> = HashMap::new();
        let mut seen_pack_names: Vec<String> = Vec::new();
        for entry in dir_entries {
            let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.ends_with(".pack") {
                continue;
            }
            let pack_path = entry.path();
            let idx_path = pack_path.with_extension("idx");
            if idx_path.is_file() {
                match PackReader::open(&pack_path, &idx_path, ObjectFormat::Sha1)
                    .or_else(|_| PackReader::open(&pack_path, &idx_path, ObjectFormat::Sha256))
                {
                    Ok(reader) => {
                        let reader = Arc::new(reader);
                        seen_pack_names.push(name.to_string());
                        if let Some(idx_name) = idx_path.file_name().and_then(|n| n.to_str()) {
                            readers_by_idx.insert(idx_name.to_owned(), Arc::clone(&reader));
                        }
                        readers.push(reader);
                        continue;
                    }
                    Err(_) if !pack_path.exists() || !idx_path.exists() => {
                        // Retiring pack or index unlinked mid-scan by concurrent `git gc` (#957).
                        continue;
                    }
                    Err(_) => {
                        // Both files still exist (e.g. `.idx` v1 or corrupt `.idx`); record name
                        // so `reprepare_after_change` does not thrash, and attempt orphan decode.
                        seen_pack_names.push(name.to_string());
                        if let Ok(bytes) = fs::read(&pack_path)
                            && let Ok(decoded) = DecodedPack::decode(&bytes, ObjectFormat::Sha1)
                                .or_else(|_| DecodedPack::decode(&bytes, ObjectFormat::Sha256))
                        {
                            for resolved in decoded.objects {
                                orphan_objects.insert(resolved.oid, Arc::new(resolved.object));
                            }
                        }
                        continue;
                    }
                }
            }
            // Fallback for orphan `.pack` files lacking a sibling `.idx`.
            if idx_path.exists() {
                continue;
            }
            let bytes = match fs::read(&pack_path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(StoreError::Io(e.to_string())),
            };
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
        let loaded_midx = try_build_loaded_midx(&pack_dir, &readers_by_idx);
        let has_midx = loaded_midx.is_some();
        // Publish in reader-safe order: pack_readers before clearing has_midx, caches before gen.
        *self.pack_readers.write().unwrap_or_else(|e| e.into_inner()) = readers;
        *self.midx.write().unwrap_or_else(|e| e.into_inner()) = loaded_midx;
        self.has_midx.store(has_midx, Ordering::Release);
        if !orphan_objects.is_empty() {
            self.pack_objects
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .extend(orphan_objects);
            self.has_pack_objects.store(true, Ordering::Release);
        }
        *self
            .loose_dir_mask
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.loose_buckets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        seen_pack_names.sort();
        *self
            .loaded_pack_names
            .write()
            .unwrap_or_else(|e| e.into_inner()) = seen_pack_names;
        *loaded_flag = true;
        self.packs_loaded_fast.store(true, Ordering::Release);
        self.pack_generation.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

/// Lock-amortized object-store read session snapshotting MIDX, pack readers,
/// and loose-object directory presence once for tight sequential read loops.
#[derive(Debug)]
pub struct PackSession<'a> {
    store: &'a FilesystemGitStore,
    generation: u64,
    midx: Option<Arc<LoadedMidx>>,
    readers: Vec<Arc<PackReader>>,
    has_pack_objects: bool,
    loose_mask: [bool; 256],
    has_alternates: bool,
}

impl PackSession<'_> {
    /// Visit an object's `(kind, payload)` without per-call `RwLock` overhead.
    pub fn visit_object<R>(
        &self,
        oid: &Oid,
        f: impl FnOnce(arks_object::ObjectKind, &[u8]) -> R,
    ) -> Result<R, StoreError> {
        if self.has_pack_objects
            || self.generation != self.store.pack_generation.load(Ordering::Acquire)
        {
            return self.store.visit_object(oid, f);
        }
        let hit: Option<(&PackReader, u64)> = if let Some(m) = self.midx.as_deref() {
            if let Some((pack_id, offset)) = m.index.lookup(oid) {
                m.readers
                    .get(pack_id as usize)
                    .map(|r| (r.as_ref(), offset))
            } else {
                m.uncovered
                    .iter()
                    .find_map(|r| r.index().find_offset(oid).map(|off| (r.as_ref(), off)))
            }
        } else {
            self.readers
                .iter()
                .find_map(|r| r.index().find_offset(oid).map(|off| (r.as_ref(), off)))
        };
        if let Some((reader, offset)) = hit {
            let mut slot = Some(f);
            match reader.visit_at_offset(
                offset,
                &|base| self.store.get_shared_impl(base, 2).ok(),
                |kind, payload| slot.take().expect("visit once")(kind, payload),
            ) {
                Ok(val) => return Ok(val),
                Err(e) => {
                    if let Some(rem) = slot
                        && self.store.reprepare_after_change(self.generation)
                    {
                        return self.store.visit_object(oid, rem);
                    }
                    return Err(StoreError::Io(e.to_string()));
                }
            }
        }
        if self.loose_mask[oid.as_bytes()[0] as usize] {
            match read_loose_hot(&self.store.objects_dir, oid) {
                Ok(obj) => return Ok(f(obj.kind, &obj.payload)),
                Err(e) => match map_read_error(oid, e) {
                    StoreError::NotFound(_) => {}
                    other => return Err(other),
                },
            }
        }
        // This session's snapshot (packs, loose-directory mask) may be stale: the store
        // lookup reads the loose store directly, consults alternates, and re-scans the
        // packs on a miss (#957).
        self.store.visit_object(oid, f)
    }

    /// Write `oid`'s shortest unique hex prefix (`>= min`) into `hex_buf` and
    /// return its byte length without per-call `RwLock` or heap allocations.
    pub fn abbrev_hex_into(
        &self,
        oid: &Oid,
        min: usize,
        scratch: &mut Vec<Oid>,
        hex_buf: &mut [u8; 64],
    ) -> usize {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let raw = oid.as_bytes();
        let hex_len = raw.len() * 2;
        for (i, &b) in raw.iter().enumerate() {
            hex_buf[i * 2] = HEX[(b >> 4) as usize];
            hex_buf[i * 2 + 1] = HEX[(b & 0x0f) as usize];
        }
        let mut n = min.clamp(4, hex_len);
        let first_byte = raw[0] as usize;
        let need_fallback = self.has_pack_objects
            || self.loose_mask[first_byte]
            || self.has_alternates
            || self.generation != self.store.pack_generation.load(Ordering::Acquire);
        while n < hex_len {
            scratch.clear();
            let prefix_str = std::str::from_utf8(&hex_buf[..n]).unwrap_or("");
            if need_fallback {
                self.store.find_oid_prefix_into(prefix_str, 2, scratch);
            } else if let Some(m) = self.midx.as_deref() {
                m.index.find_prefix(prefix_str, scratch, 2);
                if scratch.len() < 2 {
                    for reader in &m.uncovered {
                        reader.index().find_prefix(prefix_str, scratch, 2);
                        if scratch.len() >= 2 {
                            break;
                        }
                    }
                }
            } else {
                for reader in &self.readers {
                    reader.index().find_prefix(prefix_str, scratch, 2);
                    if scratch.len() >= 2 {
                        break;
                    }
                }
            }
            if scratch.len() <= 1 {
                break;
            }
            n += 1;
        }
        n
    }
}

/// Open and validate `objects/pack/multi-pack-index`, failing closed to `None`
/// whenever the MIDX is absent, corrupt, empty, or references a missing or
/// format-mismatched packfile. Extra packs not listed in `midx.pack_names()`
/// are kept in `LoadedMidx::uncovered` for PACK-002/MAINT-006 race safety.
fn try_build_loaded_midx(
    pack_dir: &Path,
    readers_by_idx: &HashMap<String, Arc<PackReader>>,
) -> Option<Arc<LoadedMidx>> {
    let midx_path = pack_dir.join("multi-pack-index");
    if !midx_path.is_file() || readers_by_idx.is_empty() {
        return None;
    }
    let index = MultiPackIndex::open(&midx_path, ObjectFormat::Sha1)
        .or_else(|_| MultiPackIndex::open(&midx_path, ObjectFormat::Sha256))
        .ok()?;
    let pack_names = index.pack_names();
    if pack_names.is_empty() {
        return None;
    }
    let mut midx_readers = Vec::with_capacity(pack_names.len());
    let mut covered: HashSet<&str> = HashSet::with_capacity(pack_names.len());
    for name in pack_names {
        let reader = readers_by_idx.get(name)?;
        if reader.format() != index.format() {
            return None;
        }
        covered.insert(name.as_str());
        midx_readers.push(Arc::clone(reader));
    }
    let mut uncovered: Vec<Arc<PackReader>> = readers_by_idx
        .iter()
        .filter(|(name, _)| !covered.contains(name.as_str()))
        .map(|(_, reader)| Arc::clone(reader))
        .collect();
    uncovered.sort_by_key(|r| std::cmp::Reverse(r.index().len()));
    Some(Arc::new(LoadedMidx {
        index,
        readers: midx_readers,
        uncovered,
    }))
}

fn parse_first_parent(
    oid: &Oid,
    kind: arks_object::ObjectKind,
    payload: &[u8],
) -> Result<Option<Oid>, StoreError> {
    if kind != arks_object::ObjectKind::Commit {
        return Err(StoreError::Io(format!("{}: not a commit", oid.to_hex())));
    }
    for line in payload.split(|&b| b == b'\n') {
        if line.is_empty() || line.starts_with(b"author ") {
            break;
        }
        if let Some(rest) = line.strip_prefix(b"parent ") {
            let s = std::str::from_utf8(rest)
                .map_err(|_| StoreError::Io("invalid commit parent utf-8".into()))?;
            let parent = Oid::from_hex(s)
                .map_err(|e| StoreError::Io(format!("invalid commit parent oid: {e}")))?;
            return Ok(Some(parent));
        }
    }
    Ok(None)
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
        self.record_loose_object_presence(&oid);
        if obj.payload.len() <= MAX_SINGLE_RECENT_OBJECT_BYTES {
            self.recent_writes
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(oid, format, obj);
            self.has_recent_writes.store(true, Ordering::Release);
        }
        Ok(oid)
    }

    fn get(&self, oid: &Oid) -> Result<RawObject, Self::Error> {
        Ok((*self.get_shared(oid)?).clone())
    }

    fn exists(&self, oid: &Oid) -> Result<bool, Self::Error> {
        for attempt in 0..=3 {
            if self.has_pack_objects.load(Ordering::Acquire)
                && self
                    .pack_objects
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(oid)
            {
                return Ok(true);
            }
            if !self.packs_loaded_fast.load(Ordering::Acquire) {
                self.load_packs_if_needed()?;
            }
            let observed_gen = self.pack_generation.load(Ordering::Acquire);
            if self.exists_in_packs(oid) {
                return Ok(true);
            }
            if self.has_pack_objects.load(Ordering::Acquire)
                && self
                    .pack_objects
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(oid)
            {
                return Ok(true);
            }
            if self.loose_path(oid).is_file() {
                return Ok(true);
            }
            if self
                .alternate_stores()
                .iter()
                .any(|alt| alt.exists(oid).unwrap_or(false))
            {
                return Ok(true);
            }
            if attempt == 3 || !self.reprepare_after_change(observed_gen) {
                break;
            }
        }
        if self.fallback_recent_write(oid).is_some() {
            return Ok(true);
        }
        Ok(false)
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

    fn write_pack_pair(
        pack_dir: &Path,
        format: ObjectFormat,
        objects: &[RawObject],
    ) -> (String, PackIndex) {
        fs::create_dir_all(pack_dir).unwrap();
        let encoded = EncodedPack::from_undeltified(format, objects).unwrap();
        let idx = PackIndex::decode(&encoded.idx, format).unwrap();
        let hex = checksum_hex(&idx.pack_checksum);
        fs::write(pack_dir.join(format!("pack-{hex}.pack")), &encoded.pack).unwrap();
        fs::write(pack_dir.join(format!("pack-{hex}.idx")), &encoded.idx).unwrap();
        (format!("pack-{hex}.idx"), idx)
    }

    fn write_midx_file(pack_dir: &Path, format: ObjectFormat, packs: &[(String, PackIndex)]) {
        let mut pnam = Vec::new();
        for (name, _) in packs {
            pnam.extend_from_slice(name.as_bytes());
            pnam.push(0);
        }
        while pnam.len() % 4 != 0 {
            pnam.push(0);
        }

        let mut records: Vec<(Oid, u32, u64)> = Vec::new();
        let mut seen = HashSet::new();
        for (pi, (_, idx)) in packs.iter().enumerate() {
            for e in &idx.entries {
                if seen.insert(e.oid) {
                    records.push((e.oid, pi as u32, e.offset));
                }
            }
        }
        records.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

        let mut counts = [0u32; 256];
        for (oid, _, _) in &records {
            counts[usize::from(oid.as_bytes()[0])] += 1;
        }
        let mut oidf = Vec::with_capacity(1024);
        let mut acc = 0u32;
        for c in counts {
            acc += c;
            oidf.extend_from_slice(&acc.to_be_bytes());
        }

        let mut oidl = Vec::new();
        let mut ooff = Vec::new();
        for (oid, pi, off) in &records {
            oidl.extend_from_slice(oid.as_bytes());
            ooff.extend_from_slice(&pi.to_be_bytes());
            ooff.extend_from_slice(&(*off as u32).to_be_bytes());
        }

        let chunks: [([u8; 4], Vec<u8>); 4] = [
            (*b"PNAM", pnam),
            (*b"OIDF", oidf),
            (*b"OIDL", oidl),
            (*b"OOFF", ooff),
        ];

        let mut out = Vec::new();
        out.extend_from_slice(b"MIDX");
        out.push(1);
        out.push(match format {
            ObjectFormat::Sha1 => 1,
            ObjectFormat::Sha256 => 2,
        });
        out.push(chunks.len() as u8);
        out.push(0);
        out.extend_from_slice(&(packs.len() as u32).to_be_bytes());

        let mut off = (12 + (chunks.len() + 1) * 12) as u64;
        for (id, body) in &chunks {
            out.extend_from_slice(id);
            out.extend_from_slice(&off.to_be_bytes());
            off += body.len() as u64;
        }
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&off.to_be_bytes());
        for (_, body) in &chunks {
            out.extend_from_slice(body);
        }
        arks_pack::trailer(&mut out, format);
        fs::write(pack_dir.join("multi-pack-index"), &out).unwrap();
    }

    fn make_commit(tree: &Oid, parent: Option<&Oid>, msg: &str) -> RawObject {
        let mut body = format!("tree {}\n", tree.to_hex());
        if let Some(p) = parent {
            body.push_str(&format!("parent {}\n", p.to_hex()));
        }
        body.push_str(
            "author Test <test@example.invalid> 1700000000 +0000\n\
             committer Test <test@example.invalid> 1700000000 +0000\n\n",
        );
        body.push_str(msg);
        body.push('\n');
        RawObject::new(ObjectKind::Commit, body.into_bytes())
    }

    #[test]
    fn midx_lookup_resolves_objects_across_multiple_packs() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let b1 = RawObject::new(ObjectKind::Blob, b"midx-pack-one-blob");
        let b2 = RawObject::new(ObjectKind::Blob, b"midx-pack-two-blob");
        let o1 = b1.oid(ObjectFormat::Sha1).unwrap();
        let o2 = b2.oid(ObjectFormat::Sha1).unwrap();

        let p1 = write_pack_pair(&pack_dir, ObjectFormat::Sha1, std::slice::from_ref(&b1));
        let p2 = write_pack_pair(&pack_dir, ObjectFormat::Sha1, std::slice::from_ref(&b2));
        write_midx_file(&pack_dir, ObjectFormat::Sha1, &[p1, p2]);

        let reopened = FilesystemGitStore::open(store.objects_dir());
        assert!(reopened.exists(&o1).unwrap());
        assert!(reopened.exists(&o2).unwrap());
        assert!(reopened.midx.read().unwrap().is_some());
        assert_eq!(reopened.get(&o1).unwrap(), b1);
        assert_eq!(reopened.get(&o2).unwrap(), b2);
        let visited = reopened
            .visit_object(&o2, |k, payload| (k, payload.to_vec()))
            .unwrap();
        assert_eq!(visited, (ObjectKind::Blob, b"midx-pack-two-blob".to_vec()));
        assert_eq!(reopened.find_oid_prefix(&o1.to_hex()[..8], 4), vec![o1]);
        assert_eq!(reopened.find_oid_prefix(&o2.to_hex()[..8], 4), vec![o2]);

        // Clone preserves loaded MIDX; release_pack_readers clears it cleanly.
        let cloned = reopened.clone();
        assert!(cloned.midx.read().unwrap().is_some());
        assert_eq!(cloned.get(&o1).unwrap(), b1);
        reopened.release_pack_readers();
        assert!(reopened.midx.read().unwrap().is_none());
        assert_eq!(reopened.get(&o2).unwrap(), b2);
        assert!(reopened.midx.read().unwrap().is_some());
    }

    #[test]
    fn corrupt_midx_fails_closed_and_falls_back_to_idx_v2() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let b1 = RawObject::new(ObjectKind::Blob, b"corrupt-midx-fallback-1");
        let b2 = RawObject::new(ObjectKind::Blob, b"corrupt-midx-fallback-2");
        let o1 = b1.oid(ObjectFormat::Sha1).unwrap();
        let o2 = b2.oid(ObjectFormat::Sha1).unwrap();

        let p1 = write_pack_pair(&pack_dir, ObjectFormat::Sha1, std::slice::from_ref(&b1));
        let p2 = write_pack_pair(&pack_dir, ObjectFormat::Sha1, std::slice::from_ref(&b2));
        write_midx_file(&pack_dir, ObjectFormat::Sha1, &[p1, p2]);

        // Corrupt the MIDX trailer checksum.
        let midx_path = pack_dir.join("multi-pack-index");
        let mut raw = fs::read(&midx_path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        fs::write(&midx_path, &raw).unwrap();

        let reopened = FilesystemGitStore::open(store.objects_dir());
        assert_eq!(reopened.get(&o1).unwrap(), b1);
        assert_eq!(reopened.get(&o2).unwrap(), b2);
        assert!(reopened.exists(&o1).unwrap());
        assert_eq!(reopened.find_oid_prefix(&o2.to_hex()[..8], 4), vec![o2]);
        assert!(reopened.midx.read().unwrap().is_none());
        assert_eq!(reopened.pack_readers.read().unwrap().len(), 2);
    }

    #[test]
    fn midx_finds_newly_added_uncovered_pack_for_race_safety() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let covered_blob = RawObject::new(ObjectKind::Blob, b"covered-by-midx");
        let uncovered_blob = RawObject::new(ObjectKind::Blob, b"added-after-midx");
        let covered_oid = covered_blob.oid(ObjectFormat::Sha1).unwrap();
        let uncovered_oid = uncovered_blob.oid(ObjectFormat::Sha1).unwrap();

        let p1 = write_pack_pair(
            &pack_dir,
            ObjectFormat::Sha1,
            std::slice::from_ref(&covered_blob),
        );
        // Write MIDX covering only p1, then drop a second pack on disk.
        write_midx_file(&pack_dir, ObjectFormat::Sha1, &[p1]);
        let _p2 = write_pack_pair(
            &pack_dir,
            ObjectFormat::Sha1,
            std::slice::from_ref(&uncovered_blob),
        );

        let reopened = FilesystemGitStore::open(store.objects_dir());
        assert_eq!(reopened.get(&covered_oid).unwrap(), covered_blob);
        let midx_ref = reopened.midx.read().unwrap();
        let loaded = midx_ref.as_ref().expect("valid midx loaded");
        assert_eq!(loaded.readers.len(), 1);
        assert_eq!(loaded.uncovered.len(), 1);
        drop(midx_ref);

        assert!(reopened.exists(&uncovered_oid).unwrap());
        assert_eq!(reopened.get(&uncovered_oid).unwrap(), uncovered_blob);
        assert_eq!(
            reopened.find_oid_prefix(&uncovered_oid.to_hex()[..8], 4),
            vec![uncovered_oid]
        );
    }

    /// A pack written by another process after this store loaded its packs is found
    /// by re-scanning `objects/pack` on the miss (#957).
    #[test]
    fn lookup_miss_rescans_packs_written_after_load() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let first = RawObject::new(ObjectKind::Blob, b"in-the-first-pack");
        let first_oid = first.oid(ObjectFormat::Sha1).unwrap();
        write_pack_pair(&pack_dir, ObjectFormat::Sha1, std::slice::from_ref(&first));

        // Load the pack set, and open a session that snapshots it.
        assert_eq!(store.get(&first_oid).unwrap(), first);
        let session = store.pack_session().unwrap();

        // "gc" in another process: a loose object moves into a new pack.
        let moved = RawObject::new(ObjectKind::Blob, b"moved-into-a-new-pack");
        let moved_oid = moved.oid(ObjectFormat::Sha1).unwrap();
        let other = RawObject::new(ObjectKind::Blob, b"also-in-the-new-pack");
        let other_oid = other.oid(ObjectFormat::Sha1).unwrap();
        let third = RawObject::new(ObjectKind::Blob, b"third-in-the-new-pack");
        let third_oid = third.oid(ObjectFormat::Sha1).unwrap();
        write_pack_pair(
            &pack_dir,
            ObjectFormat::Sha1,
            &[moved.clone(), other.clone(), third.clone()],
        );

        assert_eq!(store.get(&moved_oid).unwrap(), moved);
        assert!(store.exists(&other_oid).unwrap());
        assert_eq!(
            session
                .visit_object(&third_oid, |_, payload| payload.to_vec())
                .unwrap(),
            third.payload
        );
        // The first pack is still readable after the reload.
        assert_eq!(store.get(&first_oid).unwrap(), first);
    }

    /// A miss with an unchanged pack set reports `NotFound` without reloading.
    #[test]
    fn lookup_miss_with_unchanged_packs_does_not_reload() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let blob = RawObject::new(ObjectKind::Blob, b"only-pack");
        let oid = blob.oid(ObjectFormat::Sha1).unwrap();
        write_pack_pair(&pack_dir, ObjectFormat::Sha1, std::slice::from_ref(&blob));
        assert_eq!(store.get(&oid).unwrap(), blob);

        let readers_before = Arc::as_ptr(&store.pack_readers.read().unwrap()[0]);
        let absent = RawObject::new(ObjectKind::Blob, b"never-written")
            .oid(ObjectFormat::Sha1)
            .unwrap();
        assert!(matches!(store.get(&absent), Err(StoreError::NotFound(_))));
        assert!(!store.exists(&absent).unwrap());
        let observed_gen = store.pack_generation.load(Ordering::Acquire);
        assert!(!store.reprepare_after_change(observed_gen));
        let readers_after = Arc::as_ptr(&store.pack_readers.read().unwrap()[0]);
        assert_eq!(readers_before, readers_after, "pack readers were kept");
    }

    #[test]
    fn walk_first_parent_n_matches_step_by_step_across_midx_packs_and_loose() {
        let (_dir, mut store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let empty_tree = RawObject::new(ObjectKind::Tree, Vec::new());
        let tree_oid = empty_tree.oid(ObjectFormat::Sha1).unwrap();

        // Build a 12-commit linear chain: c0..c3 in pack1, c4..c7 in pack2 (MIDX),
        // c8..c9 in uncovered pack3, c10..c11 as loose objects.
        let mut commits: Vec<(Oid, RawObject)> = Vec::new();
        let mut prev: Option<Oid> = None;
        for i in 0..12 {
            let obj = make_commit(&tree_oid, prev.as_ref(), &format!("commit {i}"));
            let oid = obj.oid(ObjectFormat::Sha1).unwrap();
            commits.push((oid, obj));
            prev = Some(oid);
        }

        let pack1_objs: Vec<RawObject> = std::iter::once(empty_tree.clone())
            .chain(commits[0..4].iter().map(|(_, o)| o.clone()))
            .collect();
        let pack2_objs: Vec<RawObject> = commits[4..8].iter().map(|(_, o)| o.clone()).collect();
        let pack3_objs: Vec<RawObject> = commits[8..10].iter().map(|(_, o)| o.clone()).collect();

        let p1 = write_pack_pair(&pack_dir, ObjectFormat::Sha1, &pack1_objs);
        let p2 = write_pack_pair(&pack_dir, ObjectFormat::Sha1, &pack2_objs);
        write_midx_file(&pack_dir, ObjectFormat::Sha1, &[p1, p2]);
        let _p3 = write_pack_pair(&pack_dir, ObjectFormat::Sha1, &pack3_objs);
        for (_, obj) in &commits[10..12] {
            store.put(ObjectFormat::Sha1, obj).unwrap();
        }

        let reopened = FilesystemGitStore::open(store.objects_dir());
        let tip = commits[11].0;

        // Verify every step count 0..=11 matches step-by-step walk and 12 returns Ok(None).
        for step in 0..commits.len() {
            let expected = commits[commits.len() - 1 - step].0;
            assert_eq!(
                reopened.walk_first_parent_n(tip, step).unwrap(),
                Some(expected),
                "step={step}"
            );
            // Compare against manual single-step walk.
            let mut cur = tip;
            for _ in 0..step {
                cur = reopened.walk_first_parent_n(cur, 1).unwrap().unwrap();
            }
            assert_eq!(cur, expected, "step-by-step mismatch at step={step}");
        }
        assert_eq!(
            reopened.walk_first_parent_n(tip, commits.len()).unwrap(),
            None
        );

        // Non-commit returns Err.
        assert!(reopened.walk_first_parent_n(tree_oid, 1).is_err());

        // Missing OID returns Err(NotFound).
        let missing = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
        assert!(matches!(
            reopened.walk_first_parent_n(missing, 1),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn reprepare_handles_orphan_and_repacked_pack_swap() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let b1 = RawObject::new(ObjectKind::Blob, b"pack-swap-one");
        let b2 = RawObject::new(ObjectKind::Blob, b"pack-swap-two");
        let o1 = b1.oid(ObjectFormat::Sha1).unwrap();
        let o2 = b2.oid(ObjectFormat::Sha1).unwrap();

        let (p1_name, _) =
            write_pack_pair(&pack_dir, ObjectFormat::Sha1, std::slice::from_ref(&b1));
        assert_eq!(store.get(&o1).unwrap(), b1);

        // Simulate `git repack -ad`: write combined new pack and remove old pack+idx.
        write_pack_pair(&pack_dir, ObjectFormat::Sha1, &[b1.clone(), b2.clone()]);
        let old_idx = pack_dir.join(&p1_name);
        let old_pack = old_idx.with_extension("pack");
        fs::remove_file(&old_idx).unwrap();
        fs::remove_file(&old_pack).unwrap();

        assert_eq!(store.get(&o2).unwrap(), b2);
        assert_eq!(store.get(&o1).unwrap(), b1);
        assert!(store.exists(&o2).unwrap());
        assert_eq!(store.find_oid_prefix(&o2.to_hex()[..8], 4), vec![o2]);
    }

    #[test]
    fn concurrent_readers_survive_multi_generation_pack_swaps() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let blobs: Vec<(Oid, RawObject)> = (0..6)
            .map(|i| {
                let obj = RawObject::new(
                    ObjectKind::Blob,
                    format!("concurrent-swap-{i}").into_bytes(),
                );
                let oid = obj.oid(ObjectFormat::Sha1).unwrap();
                (oid, obj)
            })
            .collect();
        let objs: Vec<RawObject> = blobs.iter().map(|(_, o)| o.clone()).collect();
        let (mut prev_idx, _) = write_pack_pair(&pack_dir, ObjectFormat::Sha1, &objs);
        assert_eq!(store.get(&blobs[0].0).unwrap(), blobs[0].1);

        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                for round in 0..8 {
                    let mut next_objs = objs.clone();
                    for i in 0..4 {
                        next_objs.push(RawObject::new(
                            ObjectKind::Blob,
                            format!("concurrent-swap-extra-{i}-{round}").into_bytes(),
                        ));
                    }
                    let (next_idx, _) = write_pack_pair(&pack_dir, ObjectFormat::Sha1, &next_objs);
                    let old_idx_path = pack_dir.join(&prev_idx);
                    let old_pack_path = old_idx_path.with_extension("pack");
                    let _ = fs::remove_file(&old_idx_path);
                    let _ = fs::remove_file(&old_pack_path);
                    prev_idx = next_idx;
                }
            });
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..40 {
                        for (oid, obj) in &blobs {
                            assert_eq!(&store.get(oid).unwrap(), obj);
                        }
                    }
                });
            }
            writer.join().unwrap();
        });
    }

    #[test]
    fn recent_write_cache_survives_external_loose_prune_and_restores_reachable() {
        use arks_object::{Commit, Signature, TreeEntry, TreeMode};
        let (_dir, mut store) = store_in_temp();
        let parent_blob = RawObject::new(ObjectKind::Blob, b"ephemeral-parent-blob".to_vec());
        let parent_blob_oid = store.put(ObjectFormat::Sha1, &parent_blob).unwrap();
        let parent_tree = Tree {
            entries: vec![TreeEntry {
                mode: TreeMode::File,
                name: "parent.txt".to_string(),
                oid: parent_blob_oid,
            }],
        };
        let parent_tree_oid = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, parent_tree.encode().unwrap()),
            )
            .unwrap();

        let sig = Signature {
            name: "test".to_string(),
            email: "test@example.invalid".to_string(),
            timestamp: 0,
            timezone: "+0000".to_string(),
        };
        let parent_commit = Commit {
            tree: parent_tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig.clone(),
            gpgsig: None,
            message: "parent-commit\n".to_string(),
        };
        let parent_commit_oid = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Commit, parent_commit.encode().unwrap()),
            )
            .unwrap();

        let blob = RawObject::new(ObjectKind::Blob, b"ephemeral-conflict-blob".to_vec());
        let blob_oid = store.put(ObjectFormat::Sha1, &blob).unwrap();

        let tree = Tree {
            entries: vec![TreeEntry {
                mode: TreeMode::File,
                name: "conflict.txt".to_string(),
                oid: blob_oid,
            }],
        };
        let tree_oid = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap();

        let commit = Commit {
            tree: tree_oid,
            parents: vec![parent_commit_oid],
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "pin-target\n".to_string(),
        };
        let commit_oid = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();

        // Simulate concurrent `git gc --prune=now` sweeping unreachable loose objects.
        let all_oids = [
            &parent_blob_oid,
            &parent_tree_oid,
            &parent_commit_oid,
            &blob_oid,
            &tree_oid,
            &commit_oid,
        ];
        for oid in all_oids {
            let p = store.loose_path(oid);
            if p.is_file() {
                fs::remove_file(p).unwrap();
            }
        }
        // Prime loose_buckets with a miss so we verify restoration invalidates the bucket cache.
        assert!(store.find_oid_prefix(&blob_oid.to_hex()[..8], 2).is_empty());

        assert!(store.exists(&blob_oid).unwrap());
        assert_eq!(store.get(&blob_oid).unwrap(), blob);
        assert_eq!(
            store.find_oid_prefix(&blob_oid.to_hex()[..8], 2),
            vec![blob_oid]
        );
        let visited = store
            .visit_object(&tree_oid, |kind, bytes| (kind, bytes.len()))
            .unwrap();
        assert_eq!(visited.0, ObjectKind::Tree);
        let sess_visited = store
            .pack_session()
            .unwrap()
            .visit_object(&commit_oid, |kind, bytes| (kind, bytes.len()))
            .unwrap();
        assert_eq!(sess_visited.0, ObjectKind::Commit);

        // Re-delete all loose files, prime bucket miss, then restore closure including parent chain.
        for oid in all_oids {
            let p = store.loose_path(oid);
            if p.is_file() {
                fs::remove_file(p).unwrap();
            }
        }
        assert!(
            store
                .find_oid_prefix(&parent_blob_oid.to_hex()[..8], 2)
                .is_empty()
        );
        store.restore_reachable_recent_writes(&commit_oid).unwrap();
        assert_eq!(
            store.find_oid_prefix(&parent_blob_oid.to_hex()[..8], 2),
            vec![parent_blob_oid]
        );

        let fresh = FilesystemGitStore::open(store.objects_dir());
        assert_eq!(fresh.get(&parent_blob_oid).unwrap(), parent_blob);
        assert_eq!(fresh.get(&parent_tree_oid).unwrap().kind, ObjectKind::Tree);
        assert_eq!(
            fresh.get(&parent_commit_oid).unwrap().kind,
            ObjectKind::Commit
        );
        assert_eq!(fresh.get(&blob_oid).unwrap(), blob);
        assert_eq!(fresh.get(&tree_oid).unwrap().kind, ObjectKind::Tree);
        assert_eq!(fresh.get(&commit_oid).unwrap().kind, ObjectKind::Commit);
    }

    #[test]
    fn recent_write_cache_enforces_size_and_entry_bounds() {
        let (_dir, mut store) = store_in_temp();
        let oversized = RawObject::new(
            ObjectKind::Blob,
            vec![b'x'; MAX_SINGLE_RECENT_OBJECT_BYTES + 1],
        );
        let oversized_oid = store.put(ObjectFormat::Sha1, &oversized).unwrap();
        fs::remove_file(store.loose_path(&oversized_oid)).unwrap();
        assert!(matches!(
            store.get(&oversized_oid),
            Err(StoreError::NotFound(_))
        ));

        for i in 0..(MAX_RECENT_WRITE_ENTRIES + 32) {
            let obj = RawObject::new(ObjectKind::Blob, format!("small-{i}").into_bytes());
            store.put(ObjectFormat::Sha1, &obj).unwrap();
        }
        {
            let cache = store.recent_writes.read().unwrap();
            assert!(cache.entries.len() <= MAX_RECENT_WRITE_ENTRIES);
            assert!(cache.total_bytes <= MAX_RECENT_WRITE_BYTES);
        }

        // Verify byte-cap eviction (> 8 MiB via 1 MiB blobs) and FIFO refresh on duplicate put.
        let mut large_oids = Vec::new();
        for i in 0..10u8 {
            let mut data = vec![b'a' + i; MAX_SINGLE_RECENT_OBJECT_BYTES];
            data[0] = i;
            let obj = RawObject::new(ObjectKind::Blob, data);
            large_oids.push((store.put(ObjectFormat::Sha1, &obj).unwrap(), obj));
            if i == 5 {
                // Re-insert large_oids[0] so it refreshes to back of FIFO queue.
                let _ = store.put(ObjectFormat::Sha1, &large_oids[0].1).unwrap();
            }
        }
        let cache = store.recent_writes.read().unwrap();
        assert!(cache.total_bytes <= MAX_RECENT_WRITE_BYTES);
        assert!(cache.entries.contains_key(&large_oids[0].0));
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

    #[test]
    fn corrupt_idx_does_not_thrash_reprepare() {
        let (_dir, store) = store_in_temp();
        let pack_dir = store.objects_dir().join("pack");
        let blob = RawObject::new(ObjectKind::Blob, b"thrash-guard-blob".to_vec());
        let oid = blob.oid(ObjectFormat::Sha1).unwrap();
        let encoded =
            EncodedPack::from_undeltified(ObjectFormat::Sha1, std::slice::from_ref(&blob)).unwrap();
        let idx_name = "pack-corruptidx.idx";
        let pack_name = "pack-corruptidx.pack";
        fs::create_dir_all(&pack_dir).unwrap();
        fs::write(pack_dir.join(pack_name), &encoded.pack).unwrap();
        fs::write(pack_dir.join(idx_name), b"not-a-valid-idx").unwrap();

        let _ = store.exists(&oid).unwrap();
        let gen_after_first = store.pack_generation.load(Ordering::Acquire);
        let absent = Oid::from_hex("ffffffffffffffffffffffffffffffffffffffff").unwrap();
        assert!(!store.exists(&absent).unwrap());
        assert_eq!(
            store.pack_generation.load(Ordering::Acquire),
            gen_after_first
        );
        assert_eq!(
            store.loaded_pack_names.read().unwrap().as_slice(),
            &[pack_name.to_string()]
        );
    }
}
