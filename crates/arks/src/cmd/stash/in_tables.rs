//! Entries of the stash that only the tables of the reftable format have.

use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;

/// arks lists the stash from `.git/logs` alone. git keeps its entries in the tables, so
/// `refs/stash` can be moved or deleted here while git's entries hang on it. As long as the
/// tables name an entry that the file has not, nothing takes an entry away.
pub(super) fn refuse_to_lose_entries(repo: &Repository) -> CliResult<()> {
    if !repo.refs().is_reftable() {
        return Ok(());
    }
    let file = repo.common_dir().join("logs/refs/stash");
    let file = fs::read(file).unwrap_or_default();
    let file = String::from_utf8_lossy(&file);
    let new = |line: &str| Oid::from_hex(line.split(' ').nth(1)?).ok();
    let listed: Vec<Oid> = file.lines().filter_map(new).collect();
    let tables = repo.refs().reftable_stack().log_of("refs/stash")?;
    let entries = tables.iter().filter_map(|log| log.update.as_ref());
    let unseen = entries.filter(|e| !listed.contains(&e.new_oid)).count();
    if unseen == 0 {
        return Ok(());
    }
    Err(CliError::fatal(format!(
        "the stash has {unseen} more in the reftable tables than arks can list, and would lose \
         them here; nothing was changed\nhint: 'stash apply' brings back an entry and keeps all"
    )))
}
