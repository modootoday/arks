//! Joining the tables of a stack, step by step as <https://git-scm.com/docs/reftable> has it
//! under "Compaction".

use super::{ReftableStack, suggest_compaction_start, write_atomic};
use crate::RefsError;
use crate::reftable::block::{LogRecord, RefRecord, RefValue};
use crate::reftable::table::{DEFAULT_BLOCK_SIZE, TableReader, write_table};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often `tables.list.lock` is asked for again, 10 ms apart.
const TRIES: u32 = 10;

fn not_joined(why: impl std::fmt::Display) -> RefsError {
    RefsError::NotJoined(why.to_string())
}

/// Files that go away with this value.
struct Files(Vec<PathBuf>);

impl Drop for Files {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// `<table>.lock` for each table. Who holds one is joining that table, however long it takes:
/// nothing waits for it and nobody takes it away.
fn lock_tables(dir: &Path, names: &[String]) -> Result<Files, RefsError> {
    let mut held = Files(Vec::new());
    for name in names {
        let path = dir.join(format!("{name}.lock"));
        let made = OpenOptions::new().write(true).create_new(true).open(&path);
        made.map_err(|_| not_joined("data is locked"))?;
        held.0.push(path);
    }
    Ok(held)
}

/// The log records of all tables, by name and newest first. Of two with the same key the newer
/// table has the word, and a deletion stays as a record.
pub(super) fn merged_logs(
    tables: &[(String, TableReader)],
) -> Result<BTreeMap<(String, u64), LogRecord>, RefsError> {
    let mut all = BTreeMap::new();
    for (_, table) in tables {
        for log in table.all_logs()? {
            all.insert((log.refname.clone(), !log.update_index), log);
        }
    }
    Ok(all)
}

impl ReftableStack {
    /// After a write, while its lock is still held: join what is due. A table that git cannot
    /// read, because a block is longer than its header says, is always due.
    pub(super) fn join_if_due(
        &self,
        list_lock: impl Sized,
        tables: &[(String, TableReader)],
    ) -> Result<(), RefsError> {
        let damaged = tables.iter().position(|(_, t)| t.has_oversized_block());
        let due = suggest_compaction_start(tables);
        match damaged.into_iter().chain(due).min() {
            Some(first) => self.join_from(list_lock, tables, first),
            None => Ok(()),
        }
    }

    /// Join the tables from `first` on into one. The lock of the list is given back while the
    /// new table is written, so that others can add tables; the locks of the tables stay.
    pub(super) fn join_from(
        &self,
        list_lock: impl Sized,
        tables: &[(String, TableReader)],
        first: usize,
    ) -> Result<(), RefsError> {
        let part = &tables[first..];
        let names: Vec<String> = part.iter().map(|(name, _)| name.clone()).collect();
        let locks = lock_tables(&self.dir, &names)?;
        drop(list_lock);

        // What an older table may still hold needs its deletion record.
        let (span, bytes) = self.joined(part, first > 0)?;
        let new = format!("{span}-{:08x}.ref", crc32fast::hash(&bytes));
        let unfinished = self.dir.join(format!("{span}_{}", std::process::id()));
        let _unfinished = Files(vec![unfinished.clone()]);
        write_atomic(&unfinished, &bytes)?;

        let mut tries = 0;
        let list_lock = loop {
            match self.acquire_lock() {
                Ok(lock) => break lock,
                Err(RefsError::LockFailed(_)) if tries < TRIES => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(why) => return Err(not_joined(why)),
            }
        };
        let mut list = self.table_names()?;
        let at = list.windows(names.len()).position(|w| w == names);
        let at = at.filter(|at| (*at > 0) == (first > 0));
        let at = at.ok_or_else(|| not_joined("the tables have changed"))?;
        fs::rename(&unfinished, self.dir.join(&new))
            .map_err(|why| not_joined(format!("rename {new}: {why}")))?;
        list.splice(at..at + names.len(), [new.clone()]);
        self.write_tables_list(&list)?;
        drop(list_lock);

        // The new table can have the name of an old one. A file that a reader has open can stay.
        for old in names.iter().filter(|old| **old != new) {
            let _ = fs::remove_file(self.dir.join(old));
        }
        drop(locks);
        Ok(())
    }

    /// The table that says what `part` says, with the update indexes for its name.
    fn joined(
        &self,
        part: &[(String, TableReader)],
        keep_deletions: bool,
    ) -> Result<(String, Vec<u8>), RefsError> {
        let headers = part.iter().map(|(_, table)| table.header());
        let min = headers.clone().map(|h| h.min_update_index).min();
        let max = headers.clone().map(|h| h.max_update_index).max();
        let (min, max) = (min.unwrap_or(1), max.unwrap_or(1));
        // A table made with a larger `reftable.blockSize` can hold a ref that needs it.
        let block_size = headers.map(|h| h.block_size).max().unwrap_or(0);
        let block_size = block_size.max(DEFAULT_BLOCK_SIZE);

        let mut refs: BTreeMap<String, RefRecord> = BTreeMap::new();
        for (_, table) in part {
            for record in table.all_refs()? {
                refs.insert(record.refname.clone(), record);
            }
        }
        let refs = refs.into_values();
        let refs: Vec<_> = refs
            .filter(|r| keep_deletions || r.value != RefValue::Deletion)
            .collect();
        let logs = merged_logs(part)?.into_values();
        let logs: Vec<_> = logs
            .filter(|l| keep_deletions || l.update.is_some())
            .collect();
        let bytes = write_table(&refs, &logs, min, max, self.oid_kind, block_size)?;
        Ok((format!("0x{min:012x}-0x{max:012x}"), bytes))
    }
}
