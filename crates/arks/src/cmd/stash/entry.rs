//! The stash entry that a command names.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`<stash>`).

use super::stash_entries;
use crate::cmd::log_format::read_commit;
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

/// A selected stash entry: its position, the reflog name git reports when
/// it is out of range, and how `drop` names it.
pub(super) struct Sel {
    pub n: usize,
    pub log: &'static str,
    pub shown: String,
}

/// The entry that `names` select: none for the latest one, else `stash@{<n>}` or `<n>`.
pub(super) fn entry_index(repo: &Repository, names: &[String]) -> CliResult<Sel> {
    if names.len() > 1 {
        let all: String = names.iter().map(|a| format!(" '{a}'")).collect();
        let text = format!("Too many revisions specified:{all}");
        return Err(CliError::Exit(1, text));
    }
    let name = names.first().map_or("stash", String::as_str);
    if name == "stash" || name == "refs/stash" {
        return Ok(Sel {
            n: 0,
            log: "refs/stash",
            shown: "refs/stash@{0}".into(),
        });
    }
    let (inner, log, shown) = if let Some(r) = name.strip_prefix("stash@{") {
        (r.strip_suffix('}'), "stash", name.to_string())
    } else if let Some(r) = name.strip_prefix("refs/stash@{") {
        (r.strip_suffix('}'), "refs/stash", name.to_string())
    } else {
        (Some(name), "refs/stash", format!("refs/stash@{{{name}}}"))
    };
    if let Some(n) = inner.and_then(|x| x.parse().ok()) {
        return Ok(Sel { n, log, shown });
    }
    let commit = resolve_rev(repo, name)
        .ok()
        .and_then(|oid| read_commit(repo, &oid).ok());
    if commit.is_some_and(|c| c.parents.len() < 2) {
        return Err(CliError::fatal(format!(
            "'{name}' is not a stash-like commit"
        )));
    }
    let text = format!("error: {name} is not a valid reference");
    Err(CliError::Exit(1, text))
}

pub(super) fn entry(repo: &Repository, sel: &Sel) -> CliResult<Oid> {
    let entries = stash_entries(repo);
    if entries.is_empty() {
        return Err(CliError::Exit(1, "No stash entries found.".into()));
    }
    entries.get(sel.n).map(|(o, _)| *o).ok_or_else(|| {
        CliError::fatal(format!(
            "log for '{}' only has {} entries",
            sel.log,
            entries.len()
        ))
    })
}
