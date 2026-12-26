//! The stash entry that a command names.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`<stash>`): `stash@{<n>}`, `<n>`, or for
//! `apply`, `show` and `branch` any commit that looks like an entry.

use super::list::entries;
use crate::cmd::log_format::read_commit;
use crate::cmd::shared::{peel_tags, resolve_rev};
use crate::error::{CliError, CliResult};
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_repo::Repository;

/// What `stash_apply` prints when it succeeds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Says {
    All,
    /// `--quiet`: still that there was nothing to merge, as git.
    Little,
    Nothing,
}

impl Says {
    pub fn unless(quiet: bool) -> Self {
        if quiet { Self::Little } else { Self::All }
    }
}

/// A named entry: its commit, and the revision that git shows for it.
pub(super) struct Entry {
    pub commit: Oid,
    pub shown: String,
}

/// The entry that `names` select: none for the latest one, `<n>` for `stash@{<n>}`, else a
/// revision. A commit counts when it has the parents of an entry.
pub(super) fn entry(repo: &Repository, names: &[String]) -> CliResult<Entry> {
    let shown = match names {
        [] if repo.refs().resolve("refs/stash").is_err() => {
            return Err(CliError::Exit(128, "No stash entries found.".into()));
        }
        [] => "refs/stash@{0}".to_string(),
        [n] if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
            format!("refs/stash@{{{n}}}")
        }
        [name] => name.clone(),
        _ => {
            let all: String = names.iter().map(|a| format!(" '{a}'")).collect();
            let text = format!("Too many revisions specified:{all}");
            return Err(CliError::Exit(128, text));
        }
    };
    let entries = entries(repo);
    let commit = match position(&shown) {
        // A reflog without its ref names nothing.
        Some(_) if repo.refs().resolve("refs/stash").is_err() => {
            let text = format!("error: {shown} is not a valid reference");
            return Err(CliError::Exit(128, text));
        }
        Some((n, exact)) if n < entries.len() && exact => entries[n].0,
        Some((n, _)) if n >= entries.len() && !entries.is_empty() => {
            let log = shown.split('@').next().unwrap_or_default();
            let text = format!("log for '{log}' only has {} entries", entries.len());
            return Err(CliError::fatal(text));
        }
        _ => resolve_rev(repo, &shown).map_err(|_| {
            let text = format!("error: {shown} is not a valid reference");
            CliError::Exit(128, text)
        })?,
    };
    let commit = require_entry(repo, &commit, &shown)?;
    Ok(Entry { commit, shown })
}

/// `stash@{<n>}`: `n`, and whether nothing follows it.
fn position(name: &str) -> Option<(usize, bool)> {
    let (_, selector) = name.split_once("@{").filter(|(log, _)| is_log(log))?;
    let (n, rest) = selector.split_once('}')?;
    Some((n.parse().ok()?, rest.is_empty()))
}

fn is_log(name: &str) -> bool {
    name == "stash" || name == "refs/stash"
}

impl Entry {
    /// Does the name say a place in the list? Only such an entry can be dropped.
    pub fn listed(&self) -> bool {
        is_log(self.shown.split('@').next().unwrap_or_default())
    }

    /// `drop` and `pop` refuse another commit before anything happens.
    pub fn refuse_unlisted(&self) -> CliResult<()> {
        if self.listed() {
            return Ok(());
        }
        let text = format!("error: '{}' is not a stash reference", self.shown);
        Err(CliError::Exit(128, text))
    }

    /// The place in the list that goes. `stash` alone names the latest entry, but no place.
    pub fn place(&self, repo: &Repository) -> CliResult<usize> {
        let entries = entries(repo);
        let by_date = || entries.iter().position(|(o, _)| *o == self.commit);
        let place = position(&self.shown).map(|(n, _)| n).or_else(by_date);
        place.filter(|_| self.shown.contains('@')).ok_or_else(|| {
            let name = &self.shown;
            let text =
                format!("error: not a reflog: {name}\nerror: {name}: Could not drop stash entry");
            CliError::Exit(128, text)
        })
    }
}

/// The commit that `store` records. No name counts from the top of the list here.
pub(super) fn to_store(repo: &Repository, name: &str) -> CliResult<Oid> {
    let exact = position(name).is_some_and(|(_, exact)| exact);
    if exact && !entries(repo).is_empty() {
        return Ok(entry(repo, &[name.to_string()])?.commit);
    }
    let found = resolve_rev(repo, name)
        .map_err(|_| CliError::Exit(128, format!("Cannot update refs/stash with {name}")))?;
    let shown = found.to_hex();
    let peeled = peel_tags(repo, &found)?;
    let kind = repo.get_object(&peeled)?.kind;
    if kind != ObjectKind::Commit {
        eprintln!(
            "error: object {} is a {}, not a commit",
            peeled.to_hex(),
            kind.as_str()
        );
    }
    require_entry(repo, &peeled, &shown)?;
    Ok(found)
}

/// An entry is a commit with the parents that `stash` gives it: `HEAD` and the index.
/// A tag may lead to it.
fn require_entry(repo: &Repository, named: &Oid, shown: &str) -> CliResult<Oid> {
    let commit = peel_tags(repo, named)?;
    if read_commit(repo, &commit).map_or(0, |c| c.parents.len()) < 2 {
        let text = format!("'{shown}' is not a stash-like commit");
        return Err(CliError::fatal(text));
    }
    Ok(commit)
}
