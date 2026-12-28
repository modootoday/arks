//! The files that hold the objects of a repository: its own object directory and
//! those that `objects/info/alternates` names.
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout> (`objects`,
//! `objects/info/alternates`) and, for what is listed and measured,
//! <https://git-scm.com/docs/git-cat-file> (`--batch-all-objects`,
//! `%(objectsize:disk)`).

use arks_oid::Oid;
use arks_pack::PackIndex;
use arks_repo::Repository;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The object directory of `repo`, then those of its alternates in the order in
/// which they are listed, each once.
fn directories(repo: &Repository) -> Vec<PathBuf> {
    let own = repo.store().objects_dir().to_path_buf();
    let mut seen = HashSet::from([own.clone()]);
    let mut found = vec![own];
    let mut stores: Vec<_> = repo.store().alternate_stores().iter().rev().collect();
    while let Some(store) = stores.pop() {
        if seen.insert(store.objects_dir().to_path_buf()) {
            found.push(store.objects_dir().to_path_buf());
            stores.extend(store.alternate_stores().iter().rev());
        }
    }
    found
}

/// The indexes of the packs of an object directory, by name.
fn indexes_in(objects: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(objects.join("pack")).into_iter().flatten();
    let paths = entries.flatten().map(|entry| entry.path());
    let mut found: Vec<_> = paths
        .filter(|path| path.extension().is_some_and(|x| x == "idx"))
        .collect();
    found.sort_unstable();
    found
}

/// The packs that have one of these indexes, if it can be read, the newest first.
fn packs_of(indexes: &[PathBuf], repo: &Repository) -> Vec<(PackIndex, u64)> {
    let mut files = Vec::new();
    for path in indexes {
        if let Ok(pack) = fs::metadata(path.with_extension("pack")) {
            files.push((Reverse(pack.modified().ok()), pack.len(), path));
        }
    }
    files.sort();
    files
        .into_iter()
        .filter_map(|(_, bytes, path)| {
            let index = PackIndex::decode(&fs::read(path).ok()?, repo.object_format()).ok()?;
            Some((index, bytes))
        })
        .collect()
}

/// Every object of the repository and its alternates, loose and packed, sorted by name.
pub(crate) fn all_objects(repo: &Repository) -> Vec<Oid> {
    let mut found: Vec<Oid> = Vec::new();
    for objects in directories(repo) {
        for dir in fs::read_dir(&objects).into_iter().flatten().flatten() {
            let start = dir.file_name().to_string_lossy().into_owned();
            if start.len() != 2 || !start.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            for file in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                let rest = file.file_name().to_string_lossy().into_owned();
                found.extend(Oid::from_hex(&format!("{start}{rest}")));
            }
        }
        for (index, _) in packs_of(&indexes_in(&objects), repo) {
            found.extend(index.entries.iter().map(|x| x.oid));
        }
    }
    found.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    found.dedup();
    found
}

/// Where the objects of a pack begin, by name and by place.
struct Places {
    by_name: Vec<(Oid, u64)>,
    /// With the end of the last object behind them.
    starts: Vec<u64>,
}

/// The space that objects take on the disk (`%(objectsize:disk)`, `--disk-usage`).
/// The indexes of the packs are read at the first question, and again only when there are new
/// packs.
pub(crate) struct DiskSizes<'a> {
    repo: &'a Repository,
    directories: Vec<PathBuf>,
    packs: RefCell<Option<Packs>>,
}

/// What was read, and from which indexes, for each object directory.
struct Packs {
    indexes: Vec<Vec<PathBuf>>,
    places: Vec<Places>,
}

impl<'a> DiskSizes<'a> {
    pub(crate) fn new(repo: &'a Repository) -> Self {
        Self {
            repo,
            directories: directories(repo),
            packs: RefCell::new(None),
        }
    }

    /// The bytes of the packed entry, else those of the loose file: git looks into the
    /// packs first, and an object may be in both.
    pub(crate) fn of(&self, oid: &Oid) -> u64 {
        if self.packs.borrow().is_none() {
            self.read_packs(self.indexes());
        }
        if let Some(bytes) = self.packed(oid).or_else(|| self.loose(oid)) {
            return bytes;
        }
        // `--batch-command` may ask for an object of a pack that was written meanwhile.
        let indexes = self.indexes();
        let read = |packs: &Packs| packs.indexes == indexes;
        if self.packs.borrow().as_ref().is_some_and(read) {
            return 0;
        }
        self.read_packs(indexes);
        self.packed(oid).unwrap_or(0)
    }

    fn indexes(&self) -> Vec<Vec<PathBuf>> {
        self.directories.iter().map(|dir| indexes_in(dir)).collect()
    }

    fn read_packs(&self, indexes: Vec<Vec<PathBuf>>) {
        let trailer = self.repo.object_format().digest_len() as u64;
        let places = |(index, bytes): (PackIndex, u64)| {
            let mut by_name: Vec<_> = index.entries.iter().map(|x| (x.oid, x.offset)).collect();
            by_name.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            let mut starts: Vec<_> = by_name.iter().map(|(_, start)| *start).collect();
            starts.push(bytes.saturating_sub(trailer));
            starts.sort_unstable();
            Places { by_name, starts }
        };
        let places = indexes
            .iter()
            .flat_map(|of_one| packs_of(of_one, self.repo))
            .map(places)
            .collect();
        *self.packs.borrow_mut() = Some(Packs { indexes, places });
    }

    fn packed(&self, oid: &Oid) -> Option<u64> {
        let packs = self.packs.borrow();
        packs.as_ref()?.places.iter().find_map(|pack| {
            let named = |(name, _): &(Oid, u64)| name.as_bytes().cmp(oid.as_bytes());
            let (_, start) = pack.by_name[pack.by_name.binary_search_by(named).ok()?];
            let next = pack.starts.partition_point(|other| *other <= start);
            Some(pack.starts.get(next)? - start)
        })
    }

    fn loose(&self, oid: &Oid) -> Option<u64> {
        let file = arks_object::loose_rel_path(oid);
        self.directories
            .iter()
            .find_map(|dir| fs::metadata(dir.join(&file)).ok())
            .map(|found| found.len())
    }
}
