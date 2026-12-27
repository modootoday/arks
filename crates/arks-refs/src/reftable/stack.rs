//! Multi-table Git Reftable stack (`reftable/tables.list` + geometric factor-2 compaction).
//!
//! Primary reference: Git `Documentation/technical/reftable.txt`
//! (§Update transactions, §Compaction) and `reftable/stack.c`.

mod join;

use crate::RefsError;
use crate::lock::RefLock;
use crate::reftable::block::{LogRecord, RefRecord, RefValue};
use crate::reftable::table::{DEFAULT_BLOCK_SIZE, TableReader, write_table};
use crate::target::RefTarget;
use arks_oid::{Oid, OidKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Summary of a verified reftable stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackVerifyReport {
    pub table_count: usize,
    pub total_refs: usize,
    pub max_update_index: u64,
}

/// Manages a directory of immutable `.ref` tables listed in `tables.list`.
#[derive(Debug, Clone)]
pub struct ReftableStack {
    dir: PathBuf,
    oid_kind: OidKind,
}

impl ReftableStack {
    pub fn open(reftable_dir: impl AsRef<Path>, oid_kind: OidKind) -> Self {
        Self {
            dir: reftable_dir.as_ref().to_path_buf(),
            oid_kind,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn tables_list_path(&self) -> PathBuf {
        self.dir.join("tables.list")
    }

    pub fn is_initialized(&self) -> bool {
        is_there(&self.tables_list_path())
    }

    /// Initialize an empty `reftable/` directory with an empty `tables.list`.
    pub fn init(&self) -> Result<(), RefsError> {
        fs::create_dir_all(&self.dir)
            .map_err(|e| RefsError::Io(format!("create {}: {e}", self.dir.display())))?;
        let list = self.tables_list_path();
        if !list.exists() {
            fs::write(&list, "")
                .map_err(|e| RefsError::Io(format!("write {}: {e}", list.display())))?;
        }
        Ok(())
    }

    fn acquire_lock(&self) -> Result<RefLock, RefsError> {
        fs::create_dir_all(&self.dir)
            .map_err(|e| RefsError::Io(format!("create {}: {e}", self.dir.display())))?;
        // In a directory that is closed there is neither the list nor a place for its lock.
        let list = self.tables_list_path();
        if let Err(e) = read_list(&list)
            && e.kind() == ErrorKind::PermissionDenied
        {
            return Err(RefsError::unreadable_list(&list, &e));
        }
        RefLock::acquire_packed(&self.tables_list_path())
    }

    pub fn table_names(&self) -> Result<Vec<String>, RefsError> {
        let list_path = self.tables_list_path();
        let text = match read_list(&list_path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(RefsError::unreadable_list(&list_path, &e)),
        };
        Ok(text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect())
    }

    /// The tables of the list. When one cannot be read and the list is another by now, somebody
    /// has joined that table.
    fn load_tables(&self) -> Result<Vec<(String, TableReader)>, RefsError> {
        let mut names = self.table_names()?;
        'again: loop {
            let mut out = Vec::with_capacity(names.len());
            for name in &names {
                let path = self.dir.join(name);
                let bytes = match fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        let now = self.table_names()?;
                        if now != names {
                            names = now;
                            continue 'again;
                        }
                        return Err(RefsError::unreadable_table(&path, &e));
                    }
                };
                let table = TableReader::from_bytes(bytes)
                    .map_err(|why| RefsError::damaged_table(&path, &why))?;
                out.push((name.clone(), table));
            }
            return Ok(out);
        }
    }

    /// The tables for a command that only reads. As in git 2.56.1, a list or a table that cannot
    /// be read in the end gives no refs and no log entries; what writes uses `load_tables`, which
    /// is an error then.
    fn tables_to_read(&self) -> Vec<(String, TableReader)> {
        self.load_tables().unwrap_or_default()
    }

    /// An error when the list, or a table of it, cannot be read.
    pub fn check_readable(&self) -> Result<(), RefsError> {
        self.load_tables().map(|_| ())
    }

    /// Read a single ref by exact name (newest table wins; deletion tombstones return `NotFound`).
    pub fn read_ref(&self, name: &str) -> Result<RefTarget, RefsError> {
        let tables = self.tables_to_read();
        for (_tname, reader) in tables.iter().rev() {
            if let Some(rec) = reader.seek_ref(name)? {
                return match rec.value {
                    RefValue::Deletion => Err(RefsError::NotFound(name.to_string())),
                    RefValue::Direct(oid) | RefValue::Peeled { value: oid, .. } => {
                        Ok(RefTarget::Direct(oid))
                    }
                    RefValue::Symbolic(target) => Ok(RefTarget::Symbolic(target)),
                };
            }
        }
        Err(RefsError::NotFound(name.to_string()))
    }

    /// Merged live ref map across the entire stack (tombstones removed).
    pub fn merged_refs(&self) -> Result<BTreeMap<String, RefValue>, RefsError> {
        let tables = self.tables_to_read();
        let mut map: BTreeMap<String, RefValue> = BTreeMap::new();
        for (_tname, reader) in &tables {
            for rec in reader.all_refs()? {
                match rec.value {
                    RefValue::Deletion => {
                        map.remove(&rec.refname);
                    }
                    other => {
                        map.insert(rec.refname, other);
                    }
                }
            }
        }
        Ok(map)
    }

    /// List live direct refs matching `prefix`, sorted by refname.
    pub fn list_refs(&self, prefix: &str) -> Result<Vec<(String, Oid)>, RefsError> {
        let merged = self.merged_refs()?;
        let mut out = Vec::new();
        for (name, val) in &merged {
            if !name.starts_with(prefix) {
                continue;
            }
            if let Some(oid) = resolve_in_map(&merged, name, val) {
                out.push((name.clone(), oid));
            }
        }
        Ok(out)
    }

    fn read_ref_from_tables(
        tables: &[(String, TableReader)],
        name: &str,
    ) -> Result<RefTarget, RefsError> {
        for (_tname, reader) in tables.iter().rev() {
            if let Some(rec) = reader.seek_ref(name)? {
                return match rec.value {
                    RefValue::Deletion => Err(RefsError::NotFound(name.to_string())),
                    RefValue::Direct(oid) | RefValue::Peeled { value: oid, .. } => {
                        Ok(RefTarget::Direct(oid))
                    }
                    RefValue::Symbolic(target) => Ok(RefTarget::Symbolic(target)),
                };
            }
        }
        Err(RefsError::NotFound(name.to_string()))
    }

    fn check_expected_old(current: &RefTarget, old: Option<&Oid>) -> Result<(), RefsError> {
        let Some(expected) = old else {
            return Ok(());
        };
        match current {
            RefTarget::Direct(actual) if actual == expected => Ok(()),
            RefTarget::Direct(actual) => Err(RefsError::UpdateRejected {
                expected: expected.to_hex(),
                actual: actual.to_hex(),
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

    fn check_expected_target(
        current: &RefTarget,
        old_target: Option<&RefTarget>,
    ) -> Result<(), RefsError> {
        let Some(expected) = old_target else {
            return Ok(());
        };
        if current == expected {
            Ok(())
        } else {
            Err(RefsError::UpdateRejected {
                expected: Self::format_target(expected),
                actual: Self::format_target(current),
            })
        }
    }

    fn merged_live_from_tables(
        tables: &[(String, TableReader)],
    ) -> Result<BTreeMap<String, RefValue>, RefsError> {
        let mut map: BTreeMap<String, RefValue> = BTreeMap::new();
        for (_tname, reader) in tables {
            for rec in reader.all_refs()? {
                match rec.value {
                    RefValue::Deletion => {
                        map.remove(&rec.refname);
                    }
                    other => {
                        map.insert(rec.refname, other);
                    }
                }
            }
        }
        Ok(map)
    }

    fn check_df_conflict_tables(
        tables: &[(String, TableReader)],
        name: &str,
    ) -> Result<(), RefsError> {
        if name == "HEAD" {
            return Ok(());
        }
        let merged = Self::merged_live_from_tables(tables)?;
        for (idx, ch) in name.char_indices() {
            if ch == '/' {
                let prefix = &name[..idx];
                if prefix.contains('/') && merged.contains_key(prefix) {
                    return Err(RefsError::LockFailed(format!(
                        "directory/file conflict: `{prefix}` already exists and blocks `{name}`"
                    )));
                }
            }
        }
        let child_prefix = format!("{name}/");
        if merged.keys().any(|k| k.starts_with(&child_prefix)) {
            return Err(RefsError::LockFailed(format!(
                "directory/file conflict: descendants under `{child_prefix}` block `{name}`"
            )));
        }
        Ok(())
    }

    /// Atomically verify optional `old` CAS expectation under `tables.list.lock`
    /// and append a direct ref update transaction.
    pub fn update_checked(
        &self,
        name: &str,
        new: Oid,
        old: Option<&Oid>,
    ) -> Result<u64, RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        Self::check_df_conflict_tables(&tables, name)?;
        match Self::read_ref_from_tables(&tables, name) {
            Ok(current) => Self::check_expected_old(&current, old)?,
            Err(RefsError::NotFound(_)) => {
                if let Some(expected) = old {
                    return Err(RefsError::UpdateRejected {
                        expected: expected.to_hex(),
                        actual: "(missing)".into(),
                    });
                }
            }
            Err(e) => return Err(e),
        }
        self.append_transaction_locked(
            lock,
            tables,
            vec![(name.to_string(), RefValue::Direct(new))],
            vec![],
        )
    }

    /// Atomically create direct ref `name` only if absent under `tables.list.lock`.
    pub fn update_if_absent(&self, name: &str, new: Oid) -> Result<u64, RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        Self::check_df_conflict_tables(&tables, name)?;
        match Self::read_ref_from_tables(&tables, name) {
            Ok(current) => {
                return Err(RefsError::UpdateRejected {
                    expected: "(missing)".into(),
                    actual: Self::format_target(&current),
                });
            }
            Err(RefsError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        self.append_transaction_locked(
            lock,
            tables,
            vec![(name.to_string(), RefValue::Direct(new))],
            vec![],
        )
    }

    /// Atomically update direct ref `name` validating optional `old_target` (`Direct` or `Symbolic`).
    pub fn update_cas(
        &self,
        name: &str,
        new: Oid,
        old_target: Option<&RefTarget>,
    ) -> Result<u64, RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        Self::check_df_conflict_tables(&tables, name)?;
        match Self::read_ref_from_tables(&tables, name) {
            Ok(current) => Self::check_expected_target(&current, old_target)?,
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
        self.append_transaction_locked(
            lock,
            tables,
            vec![(name.to_string(), RefValue::Direct(new))],
            vec![],
        )
    }

    /// Atomically set symbolic ref `name` -> `target` with optional `old_target` CAS check.
    pub fn set_symbolic_checked(
        &self,
        name: &str,
        target: &str,
        old_target: Option<&RefTarget>,
    ) -> Result<u64, RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        Self::check_df_conflict_tables(&tables, name)?;
        match Self::read_ref_from_tables(&tables, name) {
            Ok(current) => Self::check_expected_target(&current, old_target)?,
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
        self.append_transaction_locked(
            lock,
            tables,
            vec![(name.to_string(), RefValue::Symbolic(target.to_string()))],
            vec![],
        )
    }

    /// Atomically create symbolic ref `name` -> `target` only if absent.
    pub fn set_symbolic_if_absent(&self, name: &str, target: &str) -> Result<u64, RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        Self::check_df_conflict_tables(&tables, name)?;
        match Self::read_ref_from_tables(&tables, name) {
            Ok(current) => {
                return Err(RefsError::UpdateRejected {
                    expected: "(missing)".into(),
                    actual: Self::format_target(&current),
                });
            }
            Err(RefsError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        self.append_transaction_locked(
            lock,
            tables,
            vec![(name.to_string(), RefValue::Symbolic(target.to_string()))],
            vec![],
        )
    }

    /// Atomically delete `name` checking optional `old_target` (`Direct` or `Symbolic`).
    pub fn delete_cas(&self, name: &str, old_target: Option<&RefTarget>) -> Result<u64, RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        match Self::read_ref_from_tables(&tables, name) {
            Ok(current) => {
                Self::check_expected_target(&current, old_target)?;
                self.append_transaction_locked(
                    lock,
                    tables,
                    vec![(name.to_string(), RefValue::Deletion)],
                    vec![],
                )
            }
            Err(RefsError::NotFound(_)) => {
                if old_target.is_some() {
                    Err(RefsError::NotFound(name.to_string()))
                } else {
                    Ok(0)
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Atomically verify optional `old` CAS expectation under `tables.list.lock`
    /// and append a ref deletion tombstone.
    pub fn delete_checked(&self, name: &str, old: Option<&Oid>) -> Result<u64, RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        match Self::read_ref_from_tables(&tables, name) {
            Ok(current) => {
                Self::check_expected_old(&current, old)?;
                self.append_transaction_locked(
                    lock,
                    tables,
                    vec![(name.to_string(), RefValue::Deletion)],
                    vec![],
                )
            }
            Err(RefsError::NotFound(_)) => {
                if old.is_some() {
                    Err(RefsError::NotFound(name.to_string()))
                } else {
                    Ok(0)
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Atomically append a batch of ref updates (and optional logs) as a new immutable `.ref`
    /// table, then run geometric factor-2 compaction if needed.
    pub fn append_transaction(
        &self,
        updates: Vec<(String, RefValue)>,
        logs: Vec<LogRecord>,
    ) -> Result<u64, RefsError> {
        if updates.is_empty() && logs.is_empty() {
            return Ok(0);
        }
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        self.append_transaction_locked(lock, tables, updates, logs)
    }

    /// The write is done when `tables.list` is renamed. That the tables cannot be joined after
    /// it is told and is no error: with a lock on one table git ends with 0, too (measured).
    fn append_transaction_locked(
        &self,
        list_lock: impl Sized,
        mut tables: Vec<(String, TableReader)>,
        mut updates: Vec<(String, RefValue)>,
        logs: Vec<LogRecord>,
    ) -> Result<u64, RefsError> {
        let next_idx = tables
            .iter()
            .map(|(_, t)| t.header().max_update_index)
            .max()
            .unwrap_or(0)
            + 1;

        updates.sort_by(|a, b| a.0.cmp(&b.0));
        updates.dedup_by(|a, b| a.0 == b.0);
        let ref_records: Vec<RefRecord> = updates
            .into_iter()
            .map(|(refname, value)| RefRecord {
                refname,
                update_index: next_idx,
                value,
            })
            .collect();

        let table_bytes = write_table(
            &ref_records,
            &logs,
            next_idx,
            next_idx,
            self.oid_kind,
            DEFAULT_BLOCK_SIZE,
        )?;
        // git refuses a ref that does not fit into a block of its own, before any change.
        let new_reader = TableReader::from_bytes(table_bytes.clone())?;
        if new_reader.header().block_size > DEFAULT_BLOCK_SIZE {
            return Err(RefsError::TooLarge);
        }
        let hash_suffix = crc32fast::hash(&table_bytes);
        let new_name = format!("0x{next_idx:012x}-0x{next_idx:012x}-{hash_suffix:08x}.ref");
        let new_path = self.dir.join(&new_name);
        write_atomic(&new_path, &table_bytes)?;

        tables.push((new_name, new_reader));

        // Update tables.list atomically.
        let names: Vec<String> = tables.iter().map(|(name, _)| name.clone()).collect();
        self.write_tables_list(&names)?;

        if let Err(why) = self.join_if_due(list_lock, &tables) {
            static TOLD: std::sync::Once = std::sync::Once::new();
            let why = match why {
                RefsError::NotJoined(_) => why,
                other => RefsError::NotJoined(other.to_string()),
            };
            TOLD.call_once(|| eprintln!("error: {why}"));
        }
        Ok(next_idx)
    }

    /// Force full compaction of all tables into one single immutable table.
    pub fn compact_all(&self) -> Result<(), RefsError> {
        let lock = self.acquire_lock()?;
        let tables = self.load_tables()?;
        let damaged = || tables.iter().any(|(_, table)| table.has_oversized_block());
        if tables.len() > 1 || damaged() {
            self.join_from(lock, &tables, 0)?;
        }
        Ok(())
    }

    fn write_tables_list(&self, names: &[String]) -> Result<(), RefsError> {
        let body = names.join("\n") + "\n";
        let tmp = self.dir.join("tables.list.tmp");
        write_atomic(&tmp, body.as_bytes())?;
        fs::rename(&tmp, self.tables_list_path())
            .map_err(|e| RefsError::Io(format!("rename tables.list: {e}")))?;
        Ok(())
    }

    /// The reflog of `name` in the tables, newest first.
    pub fn log_of(&self, name: &str) -> Result<Vec<LogRecord>, RefsError> {
        let logs = self.logs()?.into_iter();
        Ok(logs.filter(|log| log.refname == name).collect())
    }

    /// The entries of all reflogs in the tables; an error when a block after the first is damaged.
    pub fn logs(&self) -> Result<Vec<LogRecord>, RefsError> {
        let logs = join::merged_logs(&self.tables_to_read())?.into_values();
        Ok(logs.filter(|log| log.update.is_some()).collect())
    }

    /// The names whose reflog has an entry in the tables.
    pub fn names_with_logs(&self) -> Result<BTreeSet<String>, RefsError> {
        Ok(self.logs()?.into_iter().map(|log| log.refname).collect())
    }

    /// Strictly verify every table in the stack: CRC-32, ordering, and non-overlapping update indices.
    pub fn verify(&self) -> Result<StackVerifyReport, RefsError> {
        let tables = self.load_tables()?;
        let mut prev_max = 0u64;
        for (idx, (name, reader)) in tables.iter().enumerate() {
            reader.verify()?;
            let h = reader.header();
            if h.min_update_index > h.max_update_index {
                return Err(RefsError::Corrupt(format!(
                    "reftable {name}: min_update_index ({}) > max_update_index ({})",
                    h.min_update_index, h.max_update_index
                )));
            }
            if idx > 0 && h.min_update_index <= prev_max {
                return Err(RefsError::Corrupt(format!(
                    "reftable {name}: overlapping update_index ({} <= {prev_max})",
                    h.min_update_index
                )));
            }
            prev_max = h.max_update_index;
        }
        let live = self.merged_refs()?;
        Ok(StackVerifyReport {
            table_count: tables.len(),
            total_refs: live.len(),
            max_update_index: prev_max,
        })
    }
}

/// Whether `path` exists; also when nothing more can be learned about it.
pub(super) fn is_there(path: &Path) -> bool {
    use ErrorKind::{NotADirectory, NotFound};
    fs::metadata(path).map_or_else(|e| !matches!(e.kind(), NotFound | NotADirectory), |_| true)
}

/// The text of `tables.list`. Windows can refuse to open a file while another process renames a
/// new one over it.
fn read_list(path: &Path) -> io::Result<String> {
    let mut tries = if cfg!(windows) { 10 } else { 0 };
    loop {
        match fs::read_to_string(path) {
            Err(e) if e.kind() == ErrorKind::PermissionDenied && tries > 0 => tries -= 1,
            done => return done,
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Geometric factor-2 compaction heuristic (mirrors `suggest_compaction_segment` in `git/reftable/stack.c`).
fn suggest_compaction_start(tables: &[(String, TableReader)]) -> Option<usize> {
    if tables.len() <= 1 {
        return None;
    }
    let sizes: Vec<usize> = tables.iter().map(|(_, t)| t.len()).collect();
    let mut sum_tail = *sizes.last()?;
    let mut start = None;
    for i in (0..sizes.len() - 1).rev() {
        if sizes[i] < 2 * sum_tail {
            start = Some(i);
            sum_tail += sizes[i];
        } else {
            break;
        }
    }
    start
}

fn resolve_in_map(map: &BTreeMap<String, RefValue>, _name: &str, val: &RefValue) -> Option<Oid> {
    let mut cur = val;
    for _ in 0..32 {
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

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), RefsError> {
    let mut f = fs::File::create(path)
        .map_err(|e| RefsError::Io(format!("create {}: {e}", path.display())))?;
    f.write_all(bytes)
        .map_err(|e| RefsError::Io(format!("write {}: {e}", path.display())))?;
    f.sync_all()
        .map_err(|e| RefsError::Io(format!("sync {}: {e}", path.display())))?;
    Ok(())
}
