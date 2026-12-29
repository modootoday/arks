//! Filesystem ref store under a Git directory.

use crate::RefsError;
use crate::lock::{RefLock, ref_lock_path};
use crate::loose::{format_direct, format_symbolic, read_loose_at, ref_file_path};
use crate::packed::{filter_out_packed_ref, parse_packed_refs, read_packed_refs};
use crate::refname::{is_valid_refname, is_valid_refname_allow_onelevel};
use crate::target::RefTarget;
use arks_oid::Oid;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

mod delete_all;

const RESOLVE_MAX: usize = 32;

/// Refs rooted at `git_dir` (`HEAD`, `refs/`, `packed-refs`).
///
/// When `common_dir` is set (linked worktree / `$GIT_COMMON_DIR`), per-worktree
/// refs (`HEAD`, bisect/worktree rewritten namespaces) stay under `git_dir` while
/// shared refs and `packed-refs` live under `common_dir` — matching
/// gitrepository-layout.
#[derive(Debug, Clone)]
pub struct FilesystemRefStore {
    git_dir: PathBuf,
    common_dir: Option<PathBuf>,
}

impl FilesystemRefStore {
    pub fn open(git_dir: impl AsRef<Path>) -> Result<Self, RefsError> {
        Self::open_with_common(git_dir, None::<PathBuf>)
    }

    /// Open with an optional common directory for shared refs.
    pub fn open_with_common(
        git_dir: impl AsRef<Path>,
        common_dir: Option<impl AsRef<Path>>,
    ) -> Result<Self, RefsError> {
        let git_dir = git_dir.as_ref().to_path_buf();
        if !git_dir.is_dir() {
            return Err(RefsError::Io(format!(
                "git_dir is not a directory: {}",
                git_dir.display()
            )));
        }
        let common_dir = match common_dir {
            Some(p) => {
                let p = p.as_ref().to_path_buf();
                if !p.is_dir() {
                    return Err(RefsError::Io(format!(
                        "common_dir is not a directory: {}",
                        p.display()
                    )));
                }
                if p == git_dir { None } else { Some(p) }
            }
            None => None,
        };
        Ok(Self {
            git_dir,
            common_dir,
        })
    }

    fn require_valid(name: &str) -> Result<(), RefsError> {
        let ok = if name == "HEAD" || name.contains('/') {
            is_valid_refname(name)
        } else {
            is_valid_refname_allow_onelevel(name)
        };
        if !ok {
            return Err(RefsError::InvalidRefname(name.to_string()));
        }
        Ok(())
    }

    fn is_per_worktree_ref(name: &str) -> bool {
        matches!(
            name,
            "HEAD"
                | "FETCH_HEAD"
                | "ORIG_HEAD"
                | "MERGE_HEAD"
                | "CHERRY_PICK_HEAD"
                | "REVERT_HEAD"
                | "BISECT_LOG"
                | "BISECT_HEAD"
                | "AUTO_MERGE"
        ) || name.starts_with("refs/bisect/")
            || name.starts_with("refs/worktree/")
            || name.starts_with("refs/rewritten/")
    }

    fn shared_root(&self) -> &Path {
        self.common_dir.as_deref().unwrap_or(&self.git_dir)
    }

    fn is_linked_worktree(&self) -> bool {
        self.git_dir != self.shared_root()
    }

    fn ref_root_for(&self, name: &str) -> &Path {
        if Self::is_per_worktree_ref(name) {
            &self.git_dir
        } else {
            self.shared_root()
        }
    }

    fn ref_path(&self, name: &str) -> PathBuf {
        ref_file_path(self.ref_root_for(name), name)
    }

    fn packed_path(&self) -> PathBuf {
        self.shared_root().join("packed-refs")
    }

    fn read_packed_map(&self) -> Result<HashMap<String, Oid>, RefsError> {
        let path = self.packed_path();
        if path.is_file() {
            read_packed_refs(&path)
        } else {
            Ok(HashMap::new())
        }
    }

    /// Returns `true` when this repository uses the Git Reftable backend.
    pub fn is_reftable(&self) -> bool {
        crate::reftable::is_reftable_dir(self.shared_root())
    }

    /// Open the underlying `ReftableStack` for this repository's common dir.
    pub fn reftable_stack(&self) -> crate::reftable::ReftableStack {
        let oid_kind = crate::reftable::detect_oid_kind(self.shared_root());
        crate::reftable::ReftableStack::open(self.shared_root().join("reftable"), oid_kind)
    }

    /// Open the linked worktree's private `ReftableStack` (`$GIT_DIR/reftable`)
    /// if this store is a linked worktree and `$GIT_DIR/reftable` exists.
    pub fn worktree_reftable_stack(&self) -> Option<crate::reftable::ReftableStack> {
        if self.is_linked_worktree() && self.git_dir.join("reftable").is_dir() {
            let oid_kind = crate::reftable::detect_oid_kind(self.shared_root());
            Some(crate::reftable::ReftableStack::open(
                self.git_dir.join("reftable"),
                oid_kind,
            ))
        } else {
            None
        }
    }

    /// Select the reftable stack that owns `name`, or `None` when loose/packed
    /// storage should be used (either non-reftable repo, or a per-worktree ref
    /// in a linked worktree without `$GIT_DIR/reftable`).
    pub fn reftable_stack_for(&self, name: &str) -> Option<crate::reftable::ReftableStack> {
        if !self.is_reftable() {
            return None;
        }
        if self.is_linked_worktree() && Self::is_per_worktree_ref(name) {
            self.worktree_reftable_stack()
        } else {
            Some(self.reftable_stack())
        }
    }

    /// An error when `name` is kept in tables and these cannot be read. Without it, such a
    /// ref looks as if it did not exist.
    pub fn check_tables(&self, name: &str) -> Result<(), RefsError> {
        let stack = self.reftable_stack_for(name);
        stack.map_or(Ok(()), |stack| stack.check_readable())
    }

    fn read_loose_or_packed(&self, name: &str, path: &Path) -> Result<RefTarget, RefsError> {
        self.read_files(name, path, &mut || {})
    }

    /// `between` runs after each look at the loose ref, so that a test can do the work of
    /// another program there.
    fn read_files(
        &self,
        name: &str,
        path: &Path,
        between: &mut dyn FnMut(),
    ) -> Result<RefTarget, RefsError> {
        if let Some(t) = read_loose_at(path)? {
            return Ok(t);
        }
        between();
        // Per-worktree refs and reftable repositories never fall back to shared `packed-refs`.
        if !Self::is_per_worktree_ref(name) && !self.is_reftable() {
            let packed = self.read_packed_map()?;
            if let Some(oid) = packed.get(name) {
                return Ok(RefTarget::Direct(*oid));
            }
            // It can have become loose since the first look.
            if let Some(t) = read_loose_at(path)? {
                return Ok(t);
            }
        }
        Err(RefsError::NotFound(name.to_string()))
    }

    /// Read one hop (does not follow symbolic refs).
    pub fn read(&self, name: &str) -> Result<RefTarget, RefsError> {
        Self::require_valid(name)?;
        if let Some(stack) = self.reftable_stack_for(name) {
            return stack.read_ref(name);
        }
        let path = self.ref_path(name);
        self.read_loose_or_packed(name, &path)
    }

    /// Follow symbolic refs to a direct OID.
    pub fn resolve(&self, name: &str) -> Result<Oid, RefsError> {
        let mut current = name.to_string();
        for depth in 0..RESOLVE_MAX {
            match self.read(&current)? {
                RefTarget::Direct(oid) => return Ok(oid),
                RefTarget::Symbolic(next) => {
                    if depth + 1 >= RESOLVE_MAX {
                        return Err(RefsError::SymbolicLoop(current));
                    }
                    current = next;
                }
            }
        }
        Err(RefsError::SymbolicLoop(name.to_string()))
    }

    fn check_old(actual: &RefTarget, old: Option<&Oid>) -> Result<(), RefsError> {
        let Some(expected) = old else {
            return Ok(());
        };
        match actual {
            RefTarget::Direct(oid) if oid == expected => Ok(()),
            RefTarget::Direct(oid) => Err(RefsError::UpdateRejected {
                expected: expected.to_hex(),
                actual: oid.to_hex(),
            }),
            RefTarget::Symbolic(sym) => Err(RefsError::UpdateRejected {
                expected: expected.to_hex(),
                actual: format!("ref: {sym}"),
            }),
        }
    }

    fn format_target(target: &RefTarget) -> String {
        match target {
            RefTarget::Direct(oid) => oid.to_hex(),
            RefTarget::Symbolic(sym) => format!("ref: {sym}"),
        }
    }

    fn check_old_target(actual: &RefTarget, old: Option<&RefTarget>) -> Result<(), RefsError> {
        let Some(expected) = old else {
            return Ok(());
        };
        if actual == expected {
            Ok(())
        } else {
            Err(RefsError::UpdateRejected {
                expected: Self::format_target(expected),
                actual: Self::format_target(actual),
            })
        }
    }

    fn dir_has_non_lock_entries(dir: &Path) -> Result<bool, RefsError> {
        let entries = match std::fs::read_dir(dir) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(RefsError::Io(e.to_string())),
        };
        for entry in entries {
            let entry = entry.map_err(|e| RefsError::Io(e.to_string()))?;
            let fname = entry.file_name();
            let lossy = fname.to_string_lossy();
            if lossy.ends_with(".lock") || lossy.starts_with(".reflock.") {
                continue;
            }
            let ft = entry
                .file_type()
                .map_err(|e| RefsError::Io(e.to_string()))?;
            if ft.is_dir() {
                if Self::dir_has_non_lock_entries(&entry.path())? {
                    return Ok(true);
                }
            } else {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn check_df_conflict(&self, name: &str) -> Result<(), RefsError> {
        if name == "HEAD" || self.reftable_stack_for(name).is_some() {
            return Ok(());
        }
        let check_packed = !Self::is_per_worktree_ref(name) && !self.is_reftable();
        let packed = if check_packed {
            self.read_packed_map()?
        } else {
            HashMap::new()
        };

        for (idx, ch) in name.char_indices() {
            if ch == '/' {
                let prefix = &name[..idx];
                if !prefix.contains('/') {
                    continue;
                }
                let anc_path = self.ref_path(prefix);
                if let Ok(meta) = std::fs::symlink_metadata(&anc_path)
                    && !meta.is_dir()
                {
                    return Err(RefsError::LockFailed(format!(
                        "directory/file conflict: `{prefix}` already exists and blocks `{name}`"
                    )));
                }
                if packed.contains_key(prefix) {
                    return Err(RefsError::LockFailed(format!(
                        "directory/file conflict: packed ref `{prefix}` blocks `{name}`"
                    )));
                }
            }
        }

        let self_path = self.ref_path(name);
        if self_path.is_dir() && Self::dir_has_non_lock_entries(&self_path)? {
            return Err(RefsError::LockFailed(format!(
                "directory/file conflict: descendants under `{name}/` block `{name}`"
            )));
        }
        let child_prefix = format!("{name}/");
        if packed.keys().any(|k| k.starts_with(&child_prefix)) {
            return Err(RefsError::LockFailed(format!(
                "directory/file conflict: packed refs under `{child_prefix}` block `{name}`"
            )));
        }
        Ok(())
    }

    fn prune_empty_ref_parents(&self, name: &str, path: &Path) {
        let stop_root = self.ref_root_for(name).join("refs");
        let keep_heads = stop_root.join("heads");
        let keep_tags = stop_root.join("tags");
        let mut cur = path.parent();
        while let Some(dir) = cur {
            if dir == stop_root
                || dir == keep_heads
                || dir == keep_tags
                || !dir.starts_with(&stop_root)
            {
                break;
            }
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
            cur = dir.parent();
        }
    }

    pub fn update(&mut self, name: &str, new: &Oid, old: Option<&Oid>) -> Result<(), RefsError> {
        self.update_with(name, new, old, |_| Ok(()))
    }

    /// The same. `first` gets the value that the ref has, with the lock of the ref held and after
    /// all checks, before the ref moves; when it fails, the ref stays. In a reftable repository
    /// it runs before the lock is taken and `old` is compared.
    pub fn update_with(
        &mut self,
        name: &str,
        new: &Oid,
        old: Option<&Oid>,
        first: impl FnOnce(Option<&RefTarget>) -> Result<(), RefsError>,
    ) -> Result<(), RefsError> {
        Self::require_valid(name)?;
        if let Some(stack) = self.reftable_stack_for(name) {
            first(self.read(name).ok().as_ref())?;
            stack.update_checked(name, *new, old)?;
            return Ok(());
        }
        self.check_df_conflict(name)?;
        // Acquire `.lock` FIRST, then re-read current value (loose or packed) and
        // run CAS check while holding `.lock` to prevent TOCTOU lost updates.
        // Durability matches stock Git 2.39 when `core.fsync` is unset (sync = false).
        let path = self.ref_path(name);
        let lock = RefLock::acquire(&path)?;
        self.check_df_conflict(name)?;
        let current = match self.read_loose_or_packed(name, &path) {
            Ok(current) => Some(current),
            Err(RefsError::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        match (&current, old) {
            (Some(current), _) => Self::check_old(current, old)?,
            (None, Some(expected)) => {
                return Err(RefsError::UpdateRejected {
                    expected: expected.to_hex(),
                    actual: "(missing)".into(),
                });
            }
            (None, None) => {}
        }
        first(current.as_ref())?;
        let payload = format_direct(new);
        lock.commit(payload.as_bytes(), false)
    }

    /// Create direct ref `name` only if absent (`expect_missing` CAS).
    pub fn update_if_absent(&mut self, name: &str, new: &Oid) -> Result<(), RefsError> {
        Self::require_valid(name)?;
        if let Some(stack) = self.reftable_stack_for(name) {
            stack.update_if_absent(name, *new)?;
            return Ok(());
        }
        self.check_df_conflict(name)?;
        let path = self.ref_path(name);
        let lock = RefLock::acquire(&path)?;
        self.check_df_conflict(name)?;
        match self.read_loose_or_packed(name, &path) {
            Ok(current) => {
                return Err(RefsError::UpdateRejected {
                    expected: "(missing)".into(),
                    actual: Self::format_target(&current),
                });
            }
            Err(RefsError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        let payload = format_direct(new);
        lock.commit(payload.as_bytes(), false)
    }

    /// Update direct ref `name` checking optional `old_target` (`Direct` or `Symbolic`).
    pub fn update_cas(
        &mut self,
        name: &str,
        new: &Oid,
        old_target: Option<&RefTarget>,
    ) -> Result<(), RefsError> {
        Self::require_valid(name)?;
        if let Some(stack) = self.reftable_stack_for(name) {
            stack.update_cas(name, *new, old_target)?;
            return Ok(());
        }
        self.check_df_conflict(name)?;
        let path = self.ref_path(name);
        let lock = RefLock::acquire(&path)?;
        self.check_df_conflict(name)?;
        match self.read_loose_or_packed(name, &path) {
            Ok(current) => Self::check_old_target(&current, old_target)?,
            Err(RefsError::NotFound(_)) => {
                if let Some(expected) = old_target {
                    return Err(RefsError::UpdateRejected {
                        expected: Self::format_target(expected),
                        actual: "(missing)".into(),
                    });
                }
            }
            Err(e) => return Err(e),
        }
        let payload = format_direct(new);
        lock.commit(payload.as_bytes(), false)
    }

    pub fn delete(&mut self, name: &str, old: Option<&Oid>) -> Result<(), RefsError> {
        let old_target = old.copied().map(RefTarget::Direct);
        self.delete_cas(name, old_target.as_ref())
    }

    /// The same. `first` runs with the lock of the ref held and after all checks, before the ref
    /// goes; when it fails, the ref stays. It does not run when there is no such ref. In a
    /// reftable repository it always runs, before the lock is taken and `old` is compared.
    pub fn delete_with(
        &mut self,
        name: &str,
        old: Option<&Oid>,
        first: impl FnOnce() -> Result<(), RefsError>,
    ) -> Result<(), RefsError> {
        let old_target = old.copied().map(RefTarget::Direct);
        self.delete_cas_with(name, old_target.as_ref(), first)
    }

    /// Delete `name` verifying optional `old_target` (`Direct` or `Symbolic`).
    pub fn delete_cas(
        &mut self,
        name: &str,
        old_target: Option<&RefTarget>,
    ) -> Result<(), RefsError> {
        self.delete_cas_with(name, old_target, || Ok(()))
    }

    fn delete_cas_with(
        &mut self,
        name: &str,
        old_target: Option<&RefTarget>,
        first: impl FnOnce() -> Result<(), RefsError>,
    ) -> Result<(), RefsError> {
        Self::require_valid(name)?;
        if let Some(stack) = self.reftable_stack_for(name) {
            first()?;
            stack.delete_cas(name, old_target)?;
            return Ok(());
        }

        let path = self.ref_path(name);
        // Acquire loose `.lock` FIRST to serialize against concurrent updates/deletes
        // and block `pack_refs_all()` from packing this ref while deletion is in flight.
        let loose_lock = RefLock::acquire(&path)?;
        let loose_target = read_loose_at(&path)?;

        let packed_path = self.packed_path();
        let check_packed = !Self::is_per_worktree_ref(name) && !self.is_reftable();

        // Acquire `packed-refs.lock` unconditionally for shared refs so a concurrent
        // `pack_refs_all()` cannot pack `name` between our check and loose unlink.
        let mut packed_lock_opt: Option<RefLock> = None;
        let mut packed_raw_opt: Option<String> = None;
        let mut packed_oid: Option<Oid> = None;
        if check_packed {
            let packed_lock = RefLock::acquire_packed(&packed_path)?;
            match std::fs::read_to_string(&packed_path) {
                Ok(raw) => {
                    let map = parse_packed_refs(&raw)?;
                    packed_oid = map.get(name).copied();
                    packed_raw_opt = Some(raw);
                    packed_lock_opt = Some(packed_lock);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    packed_lock_opt = Some(packed_lock);
                }
                Err(e) => return Err(RefsError::Io(e.to_string())),
            }
        }

        // Effective current target under locks (loose wins over packed).
        let current = loose_target
            .clone()
            .or_else(|| packed_oid.map(RefTarget::Direct));

        let Some(current_target) = current else {
            if let Some(packed_lock) = packed_lock_opt {
                packed_lock.release()?;
            }
            loose_lock.release()?;
            self.prune_empty_ref_parents(name, &path);
            return if old_target.is_some() {
                Err(RefsError::NotFound(name.to_string()))
            } else {
                Ok(())
            };
        };

        Self::check_old_target(&current_target, old_target)?;
        first()?;

        // Rewrite `packed-refs` atomically FIRST so removing the loose file can
        // never resurrect the older packed OID for concurrent readers.
        if packed_oid.is_some()
            && let (Some(packed_lock), Some(raw)) = (packed_lock_opt.take(), packed_raw_opt.take())
        {
            let (new_body, removed) = filter_out_packed_ref(&raw, name)?;
            if removed {
                packed_lock.commit(new_body.as_bytes(), true)?;
            } else {
                packed_lock.release()?;
            }
        }

        // Remove loose ref if present while still holding `loose_lock` (and
        // `packed_lock_opt` if `packed-refs` was unchanged).
        if loose_target.is_some() {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(RefsError::Io(e.to_string())),
            }
        }

        if let Some(packed_lock) = packed_lock_opt {
            packed_lock.release()?;
        }
        loose_lock.release()?;
        self.prune_empty_ref_parents(name, &path);
        Ok(())
    }

    pub fn set_symbolic(&mut self, name: &str, target: &str) -> Result<(), RefsError> {
        self.set_symbolic_cas(name, target, None)
    }

    /// Set symbolic ref `name` -> `target` with optional `old_target` CAS check.
    pub fn set_symbolic_cas(
        &mut self,
        name: &str,
        target: &str,
        old_target: Option<&RefTarget>,
    ) -> Result<(), RefsError> {
        Self::require_valid(name)?;
        if !is_valid_refname(target) && target != "HEAD" {
            return Err(RefsError::InvalidRefname(target.to_string()));
        }
        if let Some(stack) = self.reftable_stack_for(name) {
            stack.set_symbolic_checked(name, target, old_target)?;
            return Ok(());
        }
        self.check_df_conflict(name)?;
        let path = self.ref_path(name);
        let lock = RefLock::acquire(&path)?;
        self.check_df_conflict(name)?;
        match self.read_loose_or_packed(name, &path) {
            Ok(current) => Self::check_old_target(&current, old_target)?,
            Err(RefsError::NotFound(_)) => {
                if let Some(expected) = old_target {
                    return Err(RefsError::UpdateRejected {
                        expected: Self::format_target(expected),
                        actual: "(missing)".into(),
                    });
                }
            }
            Err(e) => return Err(e),
        }
        let payload = format_symbolic(target);
        lock.commit(payload.as_bytes(), false)
    }

    /// Create symbolic ref `name` -> `target` only if absent (`expect_missing` CAS).
    pub fn set_symbolic_if_absent(&mut self, name: &str, target: &str) -> Result<(), RefsError> {
        Self::require_valid(name)?;
        if !is_valid_refname(target) && target != "HEAD" {
            return Err(RefsError::InvalidRefname(target.to_string()));
        }
        if let Some(stack) = self.reftable_stack_for(name) {
            stack.set_symbolic_if_absent(name, target)?;
            return Ok(());
        }
        self.check_df_conflict(name)?;
        let path = self.ref_path(name);
        let lock = RefLock::acquire(&path)?;
        self.check_df_conflict(name)?;
        match self.read_loose_or_packed(name, &path) {
            Ok(current) => {
                return Err(RefsError::UpdateRejected {
                    expected: "(missing)".into(),
                    actual: Self::format_target(&current),
                });
            }
            Err(RefsError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        let payload = format_symbolic(target);
        lock.commit(payload.as_bytes(), false)
    }

    fn list_loose_under(
        &self,
        prefix: &str,
        base: &Path,
        rel: &str,
    ) -> Result<Vec<(String, Oid)>, RefsError> {
        let refs = self.loose_under(prefix, base, rel)?;
        Ok(refs
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect())
    }

    /// The loose refs below `base`. A symbolic ref whose target does not exist has no value.
    fn loose_under(
        &self,
        prefix: &str,
        base: &Path,
        rel: &str,
    ) -> Result<Vec<(String, Option<Oid>)>, RefsError> {
        let mut out = Vec::new();
        let read_dir = match std::fs::read_dir(base) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(RefsError::Io(e.to_string())),
        };
        for entry in read_dir {
            let entry = entry.map_err(|e| RefsError::Io(e.to_string()))?;
            let ft = entry
                .file_type()
                .map_err(|e| RefsError::Io(e.to_string()))?;
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if name.ends_with(".lock") || name.starts_with(".reflock.") {
                continue;
            }
            let full = if rel.is_empty() {
                name.to_string()
            } else {
                format!("{rel}/{name}")
            };
            if ft.is_dir() {
                out.extend(self.loose_under(prefix, &entry.path(), &full)?);
            } else if ft.is_file() {
                if !full.starts_with(prefix) {
                    continue;
                }
                let oid = match read_loose_at(&entry.path())? {
                    Some(RefTarget::Direct(oid)) => Some(oid),
                    Some(RefTarget::Symbolic(_)) => match self.resolve(&full) {
                        Err(RefsError::NotFound(_)) => None,
                        value => Some(value?),
                    },
                    // `pack-refs` or a deletion was faster.
                    None => continue,
                };
                out.push((full, oid));
            }
        }
        Ok(out)
    }

    fn list_reftable_linked(&self, prefix: &str) -> Result<Vec<(String, Oid)>, RefsError> {
        use crate::reftable::RefValue;

        // Shared refs from `$GIT_COMMON_DIR/reftable`, excluding the main worktree's
        // per-worktree refs.
        let mut combined: BTreeMap<String, RefValue> = self
            .reftable_stack()
            .merged_refs()?
            .into_iter()
            .filter(|(k, _)| !Self::is_per_worktree_ref(k))
            .collect();

        if let Some(wt_stack) = self.worktree_reftable_stack() {
            for (k, v) in wt_stack.merged_refs()? {
                if Self::is_per_worktree_ref(&k) {
                    combined.insert(k, v);
                }
            }
        } else {
            let head_path = self.git_dir.join("HEAD");
            if let Some(t) = read_loose_at(&head_path)? {
                let val = match t {
                    RefTarget::Direct(oid) => RefValue::Direct(oid),
                    RefTarget::Symbolic(sym) => RefValue::Symbolic(sym),
                };
                combined.insert("HEAD".into(), val);
            }
            let private_refs = self.git_dir.join("refs");
            if private_refs.is_dir() {
                for (name, oid) in self.list_loose_under(prefix, &private_refs, "refs")? {
                    if Self::is_per_worktree_ref(&name) {
                        combined.insert(name, RefValue::Direct(oid));
                    }
                }
            }
        }

        let mut out = Vec::new();
        for (name, val) in &combined {
            if !name.starts_with(prefix) {
                continue;
            }
            if let Some(oid) = resolve_reftable_value(&combined, val) {
                out.push((name.clone(), oid));
            }
        }
        Ok(out)
    }

    /// The symbolic refs below `refs/` whose target does not exist, by name. `list_refs`
    /// leaves them out.
    pub fn symbolic_refs_to_nothing(&self) -> Result<Vec<String>, RefsError> {
        let mut names: Vec<String> = Vec::new();
        if self.is_reftable() {
            let all = self.reftable_stack().merged_refs()?;
            for (name, value) in &all {
                let symbolic = matches!(value, crate::reftable::RefValue::Symbolic(_));
                if symbolic && name != "HEAD" && resolve_reftable_value(&all, value).is_none() {
                    names.push(name.clone());
                }
            }
            return Ok(names);
        }
        let mut refs = self.loose_under("refs/", &self.shared_root().join("refs"), "refs")?;
        if self.common_dir.is_some() {
            let private = self.loose_under("refs/", &self.git_dir.join("refs"), "refs")?;
            refs.extend(private);
        }
        names.extend(refs.into_iter().filter(|r| r.1.is_none()).map(|r| r.0));
        names.sort();
        Ok(names)
    }

    /// List resolved direct OIDs for refs matching `prefix` (loose overrides packed).
    pub fn list_refs(&self, prefix: &str) -> Result<Vec<(String, Oid)>, RefsError> {
        if self.is_reftable() {
            if self.is_linked_worktree() {
                return self.list_reftable_linked(prefix);
            }
            return self.reftable_stack().list_refs(prefix);
        }
        self.list_files(prefix, &mut || {})
    }

    /// The loose refs come first. `pack-refs` writes a ref to `packed-refs` before it removes
    /// the loose file, so in this order a ref is found in one place or in both (#1527).
    /// Cite: <https://git-scm.com/docs/git-pack-refs>.
    ///
    /// `between` runs between the two readings, so that a test can do the work of another
    /// program there.
    fn list_files(
        &self,
        prefix: &str,
        between: &mut dyn FnMut(),
    ) -> Result<Vec<(String, Oid)>, RefsError> {
        let shared_refs = self.shared_root().join("refs");
        let mut loose = self.list_loose_under(prefix, &shared_refs, "refs")?;
        // Per-worktree ref namespaces under private git_dir (when linked).
        if self.common_dir.is_some() {
            let private_refs = self.git_dir.join("refs");
            let private = self.list_loose_under(prefix, &private_refs, "refs")?;
            loose.extend(
                private
                    .into_iter()
                    .filter(|(name, _)| Self::is_per_worktree_ref(name)),
            );
        }
        between();
        let mut map: HashMap<String, Oid> = self.read_packed_map()?;
        // A loose ref is newer than its packed value.
        map.extend(loose);
        let head_path = self.git_dir.join("HEAD");
        if (prefix.is_empty() || "HEAD".starts_with(prefix))
            && head_path.is_file()
            && let Ok(oid) = self.resolve("HEAD")
        {
            map.insert("HEAD".into(), oid);
        }
        let mut pairs: Vec<_> = map
            .into_iter()
            .filter(|(name, _)| name.starts_with(prefix))
            .collect();
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(pairs)
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn common_dir(&self) -> &Path {
        self.shared_root()
    }

    /// Pack all `refs/**` into `packed-refs` and remove matching loose files.
    ///
    /// Cite: <https://git-scm.com/docs/git-pack-refs> (`--all`). HEAD is not packed.
    pub fn pack_refs_all(&mut self) -> Result<usize, RefsError> {
        if self.is_reftable() {
            let stack = self.reftable_stack();
            stack.compact_all()?;
            if let Some(wt_stack) = self.worktree_reftable_stack() {
                wt_stack.compact_all()?;
            }
            return Ok(stack.merged_refs()?.len());
        }
        let packed = self.packed_path();
        let packed_lock = RefLock::acquire_packed(&packed)?;

        let mut merged: BTreeMap<String, Oid> = self.read_packed_map()?.into_iter().collect();
        let mut packed_loose: Vec<(String, Oid)> = Vec::new();
        let shared_refs = self.shared_root().join("refs");
        if shared_refs.is_dir() {
            for (name, oid) in self.list_loose_under("refs/", &shared_refs, "refs")? {
                if !name.starts_with("refs/") || Self::is_per_worktree_ref(&name) {
                    continue;
                }
                let loose_path = self.ref_path(&name);
                // Skip any loose ref actively locked by a concurrent update/delete so we
                // neither resurrect a deletion nor deadlock against `loose -> packed`.
                if ref_lock_path(&loose_path).exists() {
                    continue;
                }
                merged.insert(name.clone(), oid);
                packed_loose.push((name, oid));
            }
        }

        let mut body = String::from("# pack-refs with: peeled\n");
        for (name, oid) in &merged {
            body.push_str(&format!("{} {}\n", oid.to_hex(), name));
        }
        packed_lock.commit(body.as_bytes(), true)?;

        // Remove loose copies only under a non-blocking `.lock` after confirming
        // the loose OID still matches what was written to `packed-refs`.
        for (name, packed_oid) in &packed_loose {
            let path = self.ref_path(name);
            let Ok(Some(loose_lock)) = RefLock::try_acquire(&path) else {
                continue;
            };
            if let Ok(Some(RefTarget::Direct(cur_oid))) = read_loose_at(&path)
                && cur_oid == *packed_oid
            {
                let _ = std::fs::remove_file(&path);
            }
            let _ = loose_lock.release();
        }
        Ok(merged.len())
    }
}

fn resolve_reftable_value(
    map: &BTreeMap<String, crate::reftable::RefValue>,
    val: &crate::reftable::RefValue,
) -> Option<Oid> {
    use crate::reftable::RefValue;
    let mut cur = val;
    for _ in 0..RESOLVE_MAX {
        match cur {
            RefValue::Direct(oid) | RefValue::Peeled { value: oid, .. } => return Some(*oid),
            RefValue::Symbolic(target) => {
                cur = map.get(target)?;
            }
            RefValue::Deletion => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn oid(n: u8) -> Oid {
        let hex = format!("{n:040x}");
        Oid::from_hex(&hex).unwrap()
    }

    fn init_repo(dir: &Path) -> FilesystemRefStore {
        std::fs::create_dir_all(dir.join("refs/heads")).unwrap();
        FilesystemRefStore::open(dir).unwrap()
    }

    #[test]
    fn update_read_delete_with_lock() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/main";
        let o1 = oid(1);
        let o2 = oid(2);
        store.update(name, &o1, None).unwrap();
        assert_eq!(store.read(name).unwrap(), RefTarget::Direct(o1));
        store.update(name, &o2, Some(&o1)).unwrap();
        assert_eq!(store.resolve(name).unwrap(), o2);
        store.delete(name, Some(&o2)).unwrap();
        assert!(matches!(store.read(name), Err(RefsError::NotFound(_))));
    }

    #[test]
    fn head_symref_resolve() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let target = "refs/heads/main";
        let o = oid(9);
        store.update(target, &o, None).unwrap();
        store.set_symbolic("HEAD", target).unwrap();
        assert_eq!(
            store.read("HEAD").unwrap(),
            RefTarget::Symbolic(target.into())
        );
        assert_eq!(store.resolve("HEAD").unwrap(), o);
    }

    #[test]
    fn empty_directories_in_the_place_of_a_ref_make_room() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/topic";
        std::fs::write(
            tmp.path().join("packed-refs"),
            format!("{} {name}\n", oid(1)),
        )
        .unwrap();
        let place = tmp.path().join(name);
        std::fs::create_dir_all(place.join("a/b")).unwrap();
        assert_eq!(store.resolve(name).unwrap(), oid(1));
        store.update(name, &oid(2), Some(&oid(1))).unwrap();
        assert_eq!(store.resolve(name).unwrap(), oid(2));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_directory_in_the_place_of_a_ref_stays() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let folders = tmp.path().join("folders");
        std::fs::create_dir_all(folders.join("a/b")).unwrap();
        let place = tmp.path().join("refs/heads/topic");
        std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&folders, &place).unwrap();
        assert!(store.update("refs/heads/topic", &oid(2), None).is_err());
        assert!(place.is_symlink() && folders.join("a/b").is_dir());
        assert!(!tmp.path().join("refs/heads/topic.lock").exists());
    }

    #[test]
    fn a_directory_with_a_file_stays_and_no_lock_is_left() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let place = tmp.path().join("refs/heads/topic");
        std::fs::create_dir_all(place.join("empty")).unwrap();
        // The lock of another program: no ref, and no empty directory either.
        std::fs::write(place.join("x.lock"), "").unwrap();
        assert!(store.update("refs/heads/topic", &oid(2), None).is_err());
        assert!(place.join("x.lock").exists());
        assert!(!tmp.path().join("refs/heads/topic.lock").exists());
    }

    #[test]
    fn a_symbolic_ref_to_nothing_is_not_listed() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        store.update("refs/heads/main", &oid(1), None).unwrap();
        for (name, target) in [("nothing", "refs/heads/gone"), ("main", "refs/heads/main")] {
            let name = format!("refs/remotes/origin/{name}");
            store.set_symbolic(&name, target).unwrap();
        }
        let refs = store.list_refs("refs/").unwrap();
        let names: Vec<_> = refs.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["refs/heads/main", "refs/remotes/origin/main"]);
        let nothing = store.symbolic_refs_to_nothing().unwrap();
        assert_eq!(nothing, ["refs/remotes/origin/nothing"]);
        // Only a missing target is passed over: what cannot be read is an error.
        for (name, text) in [("loop", "ref: refs/heads/loop"), ("broken", "nonsense")] {
            let target = tmp.path().join("refs/heads").join(name);
            store
                .set_symbolic("refs/remotes/origin/nothing", &format!("refs/heads/{name}"))
                .unwrap();
            std::fs::write(&target, text).unwrap();
            assert!(store.list_refs("refs/remotes/").is_err(), "{name}");
            std::fs::remove_file(target).unwrap();
        }
    }

    #[test]
    fn loose_wins_over_packed() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/main";
        let loose = oid(3);
        let packed = oid(4);
        let mut packed_file = std::fs::File::create(tmp.path().join("packed-refs")).unwrap();
        writeln!(packed_file, "{packed} {name}").unwrap();
        store.update(name, &loose, None).unwrap();
        assert_eq!(store.resolve(name).unwrap(), loose);
    }

    #[test]
    fn missing_trailing_newline_still_parses() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("refs/heads/x");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, oid(5).to_hex()).unwrap();
        let store = init_repo(tmp.path());
        assert_eq!(store.resolve("refs/heads/x").unwrap(), oid(5));
    }

    #[test]
    fn concurrent_lock_fails() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/main";
        let ref_path = tmp.path().join(name);
        std::fs::create_dir_all(ref_path.parent().unwrap()).unwrap();
        std::fs::write(ref_path.with_extension("lock"), b"").unwrap();
        assert!(matches!(
            store.update(name, &oid(1), None),
            Err(RefsError::LockFailed(_))
        ));
    }

    #[test]
    fn invalid_refname_rejected() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        assert!(matches!(
            store.update("refs/heads/../etc", &oid(1), None),
            Err(RefsError::InvalidRefname(_))
        ));
    }

    #[test]
    fn update_rejects_wrong_old() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/main";
        store.update(name, &oid(1), None).unwrap();
        assert!(matches!(
            store.update(name, &oid(2), Some(&oid(9))),
            Err(RefsError::UpdateRejected { .. })
        ));
    }

    #[test]
    fn update_packed_only_honors_old_and_writes_loose() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/main";
        let packed = oid(4);
        let neu = oid(5);
        let mut packed_file = std::fs::File::create(tmp.path().join("packed-refs")).unwrap();
        writeln!(packed_file, "{packed} {name}").unwrap();
        assert!(matches!(
            store.update(name, &neu, Some(&oid(9))),
            Err(RefsError::UpdateRejected { .. })
        ));
        store.update(name, &neu, Some(&packed)).unwrap();
        assert_eq!(store.resolve(name).unwrap(), neu);
        assert!(tmp.path().join(name).is_file());
    }

    #[test]
    fn delete_packed_only_succeeds_and_removes_peeled_line() {
        let tmp = TempDir::new().unwrap();
        let _init = init_repo(tmp.path());
        let packed_main = oid(4);
        let tag_v1 = oid(5);
        let tag_v1_peeled = oid(6);
        let tag_v2 = oid(7);
        let tag_v2_peeled = oid(8);

        let packed_path = tmp.path().join("packed-refs");
        std::fs::write(
            &packed_path,
            format!(
                "# pack-refs with: peeled fully-peeled sorted \n\
                 {packed_main} refs/heads/main\n\
                 {tag_v1} refs/tags/v1\n\
                 ^{tag_v1_peeled}\n\
                 {tag_v2} refs/tags/v2\n\
                 ^{tag_v2_peeled}\n"
            ),
        )
        .unwrap();

        let mut store = FilesystemRefStore::open(tmp.path()).unwrap();
        // Wrong expected old OID must fail closed without mutating packed-refs.
        assert!(matches!(
            store.delete("refs/tags/v1", Some(&oid(99))),
            Err(RefsError::UpdateRejected { .. })
        ));
        assert_eq!(store.resolve("refs/tags/v1").unwrap(), tag_v1);

        // Delete packed-only annotated tag: drops both tag line and following ^peeled line.
        store.delete("refs/tags/v1", Some(&tag_v1)).unwrap();
        assert!(matches!(
            store.read("refs/tags/v1"),
            Err(RefsError::NotFound(_))
        ));
        let body = std::fs::read_to_string(&packed_path).unwrap();
        assert!(body.starts_with("# pack-refs with: peeled fully-peeled sorted \n"));
        assert!(!body.contains("refs/tags/v1"));
        assert!(!body.contains(&format!("^{tag_v1_peeled}")));
        assert!(body.contains("refs/heads/main"));
        assert!(body.contains(&format!("^{tag_v2_peeled}")));
        assert!(!tmp.path().join("packed-refs.lock").exists());

        // Delete packed-only branch too.
        store.delete("refs/heads/main", Some(&packed_main)).unwrap();
        assert!(matches!(
            store.read("refs/heads/main"),
            Err(RefsError::NotFound(_))
        ));
        assert_eq!(store.resolve("refs/tags/v2").unwrap(), tag_v2);
    }

    #[test]
    fn delete_loose_over_packed_never_resurrects_packed_oid() {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/main";
        let packed_oid = oid(10);
        let loose_oid = oid(11);
        let other_oid = oid(12);

        let packed_path = tmp.path().join("packed-refs");
        std::fs::write(
            &packed_path,
            format!(
                "# pack-refs with: peeled\n\
                 {packed_oid} {name}\n\
                 {other_oid} refs/heads/other\n"
            ),
        )
        .unwrap();
        store.update(name, &loose_oid, Some(&packed_oid)).unwrap();
        assert_eq!(store.resolve(name).unwrap(), loose_oid);

        // Wrong expected old (stale packed OID) must be rejected without resurrection.
        assert!(matches!(
            store.delete(name, Some(&packed_oid)),
            Err(RefsError::UpdateRejected { .. })
        ));
        assert_eq!(store.resolve(name).unwrap(), loose_oid);

        // Correct expected old deletes BOTH loose file and packed-refs entry.
        store.delete(name, Some(&loose_oid)).unwrap();
        assert!(matches!(store.read(name), Err(RefsError::NotFound(_))));
        assert!(!tmp.path().join(name).exists());
        let body = std::fs::read_to_string(&packed_path).unwrap();
        assert!(!body.contains(name));
        assert!(body.contains("refs/heads/other"));
        assert_eq!(store.resolve("refs/heads/other").unwrap(), other_oid);
        assert!(!tmp.path().join("packed-refs.lock").exists());
    }

    #[test]
    fn concurrent_cas_update_prevents_lost_updates() {
        use std::sync::{Arc, Barrier};

        fn oid_u32(n: u32) -> Oid {
            Oid::from_hex(&format!("{n:040x}")).unwrap()
        }

        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        let name = "refs/heads/contended";
        let initial = oid_u32(1);
        store.update(name, &initial, None).unwrap();

        // Phase 1: 8 threads race with the exact same expected old OID -> exactly 1 winner.
        let threads = 8usize;
        let barrier = Arc::new(Barrier::new(threads));
        let root = Arc::new(tmp.path().to_path_buf());
        let mut handles = Vec::with_capacity(threads);
        for tid in 0..threads {
            let b = Arc::clone(&barrier);
            let r = Arc::clone(&root);
            handles.push(std::thread::spawn(move || {
                let mut s = FilesystemRefStore::open(r.as_path()).unwrap();
                let next = oid_u32(100 + tid as u32);
                b.wait();
                s.update(name, &next, Some(&initial))
            }));
        }
        let mut wins = 0usize;
        let mut rejected = 0usize;
        for h in handles {
            match h.join().unwrap() {
                Ok(()) => wins += 1,
                Err(RefsError::UpdateRejected { .. }) => rejected += 1,
                Err(other) => panic!("unexpected CAS error: {other:?}"),
            }
        }
        assert_eq!(wins, 1, "exactly one concurrent CAS writer must win");
        assert_eq!(
            rejected,
            threads - 1,
            "all other writers must see UpdateRejected"
        );

        // Phase 2: 6 threads each advance the ref 5 times via CAS loop -> all 30 transitions land.
        let workers = 6u32;
        let iters = 5u32;
        let barrier2 = Arc::new(Barrier::new(workers as usize));
        let mut handles2 = Vec::new();
        for w in 0..workers {
            let b = Arc::clone(&barrier2);
            let r = Arc::clone(&root);
            handles2.push(std::thread::spawn(move || {
                let mut s = FilesystemRefStore::open(r.as_path()).unwrap();
                b.wait();
                let mut committed = 0u32;
                for step in 0..iters {
                    let target = oid_u32(1000 + w * 100 + step);
                    loop {
                        let cur = s.resolve(name).unwrap();
                        match s.update(name, &target, Some(&cur)) {
                            Ok(()) => {
                                committed += 1;
                                break;
                            }
                            Err(RefsError::UpdateRejected { .. })
                            | Err(RefsError::LockFailed(_)) => continue,
                            Err(e) => panic!("unexpected error in CAS loop: {e:?}"),
                        }
                    }
                }
                committed
            }));
        }
        let total_committed: u32 = handles2.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(total_committed, workers * iters);
        assert!(!crate::lock::ref_lock_path(&tmp.path().join(name)).exists());
    }

    #[test]
    fn linked_worktree_reftable_head_isolation() {
        use arks_oid::OidKind;

        let tmp = TempDir::new().unwrap();
        let common_dir = tmp.path().join("common.git");
        let wt1_dir = common_dir.join("worktrees/wt1");
        let wt2_dir = common_dir.join("worktrees/wt2");
        std::fs::create_dir_all(&common_dir).unwrap();
        std::fs::create_dir_all(&wt1_dir).unwrap();
        std::fs::create_dir_all(&wt2_dir).unwrap();

        // Initialize shared reftable stack in common_dir.
        let shared_stack =
            crate::reftable::ReftableStack::open(common_dir.join("reftable"), OidKind::Sha1);
        shared_stack.init().unwrap();
        let mut main_store = FilesystemRefStore::open(&common_dir).unwrap();
        assert!(main_store.is_reftable());

        let o_main = oid(1);
        let o_feat = oid(2);
        let o_wt_ref = oid(3);
        let o_fetch = oid(4);
        let o_shared_new = oid(5);
        main_store.update("refs/heads/main", &o_main, None).unwrap();
        main_store
            .update("refs/heads/feature", &o_feat, None)
            .unwrap();
        main_store.set_symbolic("HEAD", "refs/heads/main").unwrap();

        // Case A: linked worktree with its own `$GIT_DIR/reftable`.
        let wt1_stack =
            crate::reftable::ReftableStack::open(wt1_dir.join("reftable"), OidKind::Sha1);
        wt1_stack.init().unwrap();
        let mut wt1 = FilesystemRefStore::open_with_common(&wt1_dir, Some(&common_dir)).unwrap();
        wt1.set_symbolic("HEAD", "refs/heads/feature").unwrap();
        wt1.update("refs/worktree/private", &o_wt_ref, None)
            .unwrap();

        assert_eq!(
            wt1.read("HEAD").unwrap(),
            RefTarget::Symbolic("refs/heads/feature".into())
        );
        assert_eq!(wt1.resolve("HEAD").unwrap(), o_feat);
        assert_eq!(
            wt1.read("refs/worktree/private").unwrap(),
            RefTarget::Direct(o_wt_ref)
        );
        // Main worktree HEAD and shared reftable MUST remain untouched.
        assert_eq!(
            main_store.read("HEAD").unwrap(),
            RefTarget::Symbolic("refs/heads/main".into())
        );
        assert_eq!(main_store.resolve("HEAD").unwrap(), o_main);
        assert!(matches!(
            main_store.read("refs/worktree/private"),
            Err(RefsError::NotFound(_))
        ));
        // Linked worktree list_refs reports its own HEAD, not main's HEAD.
        let wt1_list = wt1.list_refs("").unwrap();
        assert!(wt1_list.contains(&("HEAD".into(), o_feat)));
        assert!(wt1_list.contains(&("refs/heads/main".into(), o_main)));
        assert!(wt1_list.contains(&("refs/worktree/private".into(), o_wt_ref)));

        wt1.delete("refs/worktree/private", Some(&o_wt_ref))
            .unwrap();
        assert!(matches!(
            wt1.read("refs/worktree/private"),
            Err(RefsError::NotFound(_))
        ));

        // Case B: linked worktree WITHOUT `$GIT_DIR/reftable` falls back to per-worktree loose refs.
        let mut wt2 = FilesystemRefStore::open_with_common(&wt2_dir, Some(&common_dir)).unwrap();
        wt2.set_symbolic("HEAD", "refs/heads/feature").unwrap();
        wt2.update("FETCH_HEAD", &o_fetch, None).unwrap();
        assert!(wt2_dir.join("HEAD").is_file());
        assert_eq!(
            wt2.read("HEAD").unwrap(),
            RefTarget::Symbolic("refs/heads/feature".into())
        );
        assert_eq!(wt2.resolve("HEAD").unwrap(), o_feat);
        assert_eq!(wt2.read("FETCH_HEAD").unwrap(), RefTarget::Direct(o_fetch));
        assert_eq!(
            main_store.read("HEAD").unwrap(),
            RefTarget::Symbolic("refs/heads/main".into())
        );
        assert!(matches!(
            main_store.read("FETCH_HEAD"),
            Err(RefsError::NotFound(_))
        ));
        wt2.delete("FETCH_HEAD", Some(&o_fetch)).unwrap();
        assert!(matches!(
            wt2.read("FETCH_HEAD"),
            Err(RefsError::NotFound(_))
        ));

        // Shared branch writes from a linked worktree still update `$GIT_COMMON_DIR/reftable`.
        wt2.update("refs/heads/from-wt2", &o_shared_new, None)
            .unwrap();
        assert_eq!(
            main_store.resolve("refs/heads/from-wt2").unwrap(),
            o_shared_new
        );
    }

    #[test]
    fn ref_lock_metadata_isolation_and_clean_commit() {
        let tmp = TempDir::new().unwrap();
        let ref_path = tmp.path().join("refs/heads/meta");
        std::fs::create_dir_all(ref_path.parent().unwrap()).unwrap();

        let lock = RefLock::acquire(&ref_path).unwrap();
        let lock_bytes = std::fs::read(ref_lock_path(&ref_path)).unwrap();
        let (pid, host, ts_ms, token) = crate::lock::parse_lock_meta(&lock_bytes);
        assert_eq!(pid, Some(std::process::id()));
        assert!(host.is_some());
        assert!(ts_ms.is_some());
        assert!(token.is_some());

        let payload = format!("{}\n", oid(3).to_hex());
        lock.commit(payload.as_bytes(), false).unwrap();
        assert!(!ref_lock_path(&ref_path).exists());
        assert_eq!(std::fs::read_to_string(&ref_path).unwrap(), payload);
    }

    #[test]
    fn ref_lock_linux_dead_pid_reclaim_live_pid_and_foreign_host_preserved() {
        use std::time::Duration;

        let tmp = TempDir::new().unwrap();
        let ref_path = tmp.path().join("refs/heads/stale");
        std::fs::create_dir_all(ref_path.parent().unwrap()).unwrap();
        let lock_path = ref_lock_path(&ref_path);
        let cur_host = crate::lock::lock_hostname();

        // Live local PID with ts_ms=0 must NEVER be stolen even if timeout is tiny.
        std::fs::write(
            &lock_path,
            format!(
                "pid={}\nhost={cur_host}\nts_ms=0\ntoken=11\n",
                std::process::id()
            ),
        )
        .unwrap();
        assert!(matches!(
            RefLock::acquire_with_timeout_and_stale(
                &ref_path,
                Duration::from_millis(20),
                Duration::from_millis(1)
            ),
            Err(RefsError::LockFailed(_))
        ));
        let _ = std::fs::remove_file(&lock_path);

        // Fresh foreign-host lock must NOT be reclaimed before stale_age.
        std::fs::write(
            &lock_path,
            "pid=999999999\nhost=foreign.example.invalid\ntoken=12\n",
        )
        .unwrap();
        assert!(matches!(
            RefLock::acquire_with_timeout_and_stale(
                &ref_path,
                Duration::from_millis(15),
                Duration::from_secs(30)
            ),
            Err(RefsError::LockFailed(_))
        ));
        let _ = std::fs::remove_file(&lock_path);

        #[cfg(target_os = "linux")]
        {
            use std::sync::{Arc, Barrier};
            // Dead local PID is reclaimed immediately (<50ms) even with huge stale_age, and 6 concurrent reclaimers yield 1 clean lock lifecycle.
            std::fs::write(
                &lock_path,
                format!("pid=999999999\nhost={cur_host}\nts_ms=9999999999999\ntoken=13\n"),
            )
            .unwrap();
            let guard = RefLock::acquire_with_timeout_and_stale(
                &ref_path,
                Duration::from_millis(80),
                Duration::from_secs(300),
            )
            .unwrap();
            guard.release().unwrap();

            std::fs::write(
                &lock_path,
                format!("pid=999999999\nhost={cur_host}\nts_ms=9999999999999\ntoken=14\n"),
            )
            .unwrap();
            let shared = Arc::new(ref_path.clone());
            let barrier = Arc::new(Barrier::new(6));
            let mut handles = Vec::new();
            for _ in 0..6 {
                let p = Arc::clone(&shared);
                let b = Arc::clone(&barrier);
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    match RefLock::acquire_with_timeout_and_stale(
                        &p,
                        Duration::from_millis(150),
                        Duration::from_secs(300),
                    ) {
                        Ok(g) => {
                            let _ = g.release();
                            1usize
                        }
                        Err(_) => 0usize,
                    }
                }));
            }
            let wins: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
            assert!(wins >= 1);
            assert!(!lock_path.exists());
            let mut reclaim_s = ref_path.as_os_str().to_os_string();
            reclaim_s.push(".reclaim.lock");
            assert!(!PathBuf::from(reclaim_s).exists());
        }
    }

    #[test]
    fn update_if_absent_and_set_symbolic_cas_concurrent() {
        use std::sync::{Arc, Barrier};

        let tmp = TempDir::new().unwrap();
        let path = Arc::new(tmp.path().to_path_buf());
        let _init = init_repo(&path);

        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8u8 {
            let p = Arc::clone(&path);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let mut st = FilesystemRefStore::open(&*p).unwrap();
                b.wait();
                st.update_if_absent("refs/heads/once", &oid(i + 1))
            }));
        }
        let mut ok_count = 0usize;
        let mut rejected = 0usize;
        for h in handles {
            match h.join().unwrap() {
                Ok(()) => ok_count += 1,
                Err(RefsError::UpdateRejected { .. }) => rejected += 1,
                Err(e) => panic!("unexpected update_if_absent err: {e:?}"),
            }
        }
        assert_eq!(ok_count, 1);
        assert_eq!(rejected, 7);

        let mut store = FilesystemRefStore::open(&*path).unwrap();
        store.update_if_absent("refs/heads/main", &oid(1)).unwrap();
        store
            .set_symbolic_if_absent("refs/heads/sym", "refs/heads/main")
            .unwrap();
        assert!(matches!(
            store.set_symbolic_if_absent("refs/heads/sym", "refs/heads/once"),
            Err(RefsError::UpdateRejected { .. })
        ));
        assert!(matches!(
            store.set_symbolic_cas(
                "refs/heads/sym",
                "refs/heads/once",
                Some(&RefTarget::Symbolic("refs/heads/wrong".into()))
            ),
            Err(RefsError::UpdateRejected { .. })
        ));
        store
            .set_symbolic_cas(
                "refs/heads/sym",
                "refs/heads/once",
                Some(&RefTarget::Symbolic("refs/heads/main".into())),
            )
            .unwrap();
        assert!(matches!(
            store.update_cas("refs/heads/sym", &oid(2), Some(&RefTarget::Direct(oid(1)))),
            Err(RefsError::UpdateRejected { .. })
        ));
        store
            .update_cas(
                "refs/heads/sym",
                &oid(2),
                Some(&RefTarget::Symbolic("refs/heads/once".into())),
            )
            .unwrap();
        assert_eq!(
            store.read("refs/heads/sym").unwrap(),
            RefTarget::Direct(oid(2))
        );
    }

    #[test]
    fn df_conflict_precheck_blocks_loose_packed_and_reftable() {
        // 1. Loose refs
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        store.update("refs/heads/a", &oid(1), None).unwrap();
        assert!(matches!(
            store.update("refs/heads/a/b", &oid(2), None),
            Err(RefsError::LockFailed(_))
        ));
        store.delete("refs/heads/a", Some(&oid(1))).unwrap();

        store.update("refs/heads/x/y", &oid(3), None).unwrap();
        assert!(matches!(
            store.update("refs/heads/x", &oid(4), None),
            Err(RefsError::LockFailed(_))
        ));
        // Deleting child prunes empty dir `refs/heads/x/` so parent branch `x` can now be created.
        store.delete("refs/heads/x/y", Some(&oid(3))).unwrap();
        store.update("refs/heads/x", &oid(5), None).unwrap();

        // 2. Packed-refs only D/F check
        let tmp_p = TempDir::new().unwrap();
        let mut pstore = init_repo(tmp_p.path());
        std::fs::write(
            tmp_p.path().join("packed-refs"),
            format!("{} refs/heads/p\n", oid(6).to_hex()),
        )
        .unwrap();
        assert!(matches!(
            pstore.update("refs/heads/p/sub", &oid(7), None),
            Err(RefsError::LockFailed(_))
        ));

        // 3. Reftable D/F check + CAS
        let tmp_r = TempDir::new().unwrap();
        let rdir = tmp_r.path();
        std::fs::create_dir_all(rdir.join("refs/heads")).unwrap();
        std::fs::write(rdir.join("HEAD"), "ref: refs/heads/.invalid\n").unwrap();
        let stack =
            crate::reftable::ReftableStack::open(rdir.join("reftable"), arks_oid::OidKind::Sha1);
        stack.init().unwrap();
        std::fs::write(
            rdir.join("config"),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\trefstorage = reftable\n",
        )
        .unwrap();
        let mut rstore = FilesystemRefStore::open(rdir).unwrap();
        assert!(rstore.is_reftable());
        rstore.update_if_absent("refs/heads/r", &oid(8)).unwrap();
        assert!(matches!(
            rstore.update_if_absent("refs/heads/r/child", &oid(9)),
            Err(RefsError::LockFailed(_))
        ));
    }

    /// Another program packs all refs, or deletes one, between the two readings.
    fn beside(
        work: impl Fn(&mut FilesystemRefStore),
        check: impl Fn(&FilesystemRefStore, &mut dyn FnMut()),
    ) {
        let tmp = TempDir::new().unwrap();
        let mut store = init_repo(tmp.path());
        for (name, n) in [
            ("refs/heads/a", 1),
            ("refs/tags/deep/b", 2),
            ("refs/tags/c", 3),
        ] {
            store.update(name, &oid(n), None).unwrap();
        }
        let mut other = init_repo(tmp.path());
        check(&store, &mut || work(&mut other));
    }

    #[test]
    fn a_ref_that_is_packed_meanwhile_is_listed_and_read() {
        let pack = |other: &mut FilesystemRefStore| {
            assert_eq!(other.pack_refs_all().unwrap(), 3);
            assert!(!other.git_dir().join("refs/tags/c").exists());
        };
        beside(pack, |store, between| {
            let refs = store.list_files("refs/", between).unwrap();
            let want = [
                ("refs/heads/a", 1),
                ("refs/tags/c", 3),
                ("refs/tags/deep/b", 2),
            ];
            assert_eq!(refs, want.map(|(name, n)| (name.to_string(), oid(n))));
        });
        // It is made between the look at the loose ref and the one at `packed-refs`.
        beside(
            |other| other.update("refs/tags/new", &oid(4), None).unwrap(),
            |store, between| {
                let path = store.ref_path("refs/tags/new");
                let read = store.read_files("refs/tags/new", &path, between);
                assert_eq!(read.unwrap(), RefTarget::Direct(oid(4)));
            },
        );
    }

    #[test]
    fn a_ref_that_is_deleted_meanwhile_has_no_older_value() {
        let delete = |other: &mut FilesystemRefStore| {
            other.pack_refs_all().unwrap();
            other.update("refs/tags/c", &oid(9), None).unwrap();
            other.delete("refs/tags/c", None).unwrap();
        };
        beside(delete, |store, between| {
            let refs = store.list_files("refs/tags/c", between).unwrap();
            // The value from before the deletion, which was there at the first reading.
            assert_eq!(refs, [("refs/tags/c".to_string(), oid(3))]);
            assert_eq!(store.list_refs("refs/tags/c").unwrap(), []);
        });
    }
}
