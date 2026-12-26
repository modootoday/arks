//! Write the refs of a fetch: a ref that cannot be written does not keep the others back, and
//! with `--atomic` it keeps all of them back.
//!
//! Cite: <https://git-scm.com/docs/git-fetch> (`--atomic`) and
//! runs of git 2.43.0 and 2.56.1.

use crate::cmd::delete_ref::{delete_ref_and_log, delete_stale_ref};
use crate::cmd::fetch_report::{Entry, Outcome};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_remote::MoveRef;
use arks_repo::Repository;
use std::collections::{BTreeSet, HashMap};

/// Why refs could not be written, by their names.
pub(crate) type Failed = HashMap<String, String>;

/// The updates and deletions of one fetch.
pub(crate) struct Updates<'a> {
    pub plan: &'a [Entry],
    pub outcomes: &'a [Outcome],
    pub pruned: &'a [(String, Oid)],
}

impl Updates<'_> {
    /// The refs to write: from the ref of the remote, to the own one.
    fn moves(&self) -> impl Iterator<Item = (&Entry, &str, Option<Oid>)> {
        let all = self.plan.iter().zip(self.outcomes);
        all.filter_map(|(entry, outcome)| {
            let old = match outcome {
                Outcome::New => None,
                Outcome::FastForward(old) | Outcome::Forced(old) | Outcome::TagUpdate(old) => {
                    Some(*old)
                }
                Outcome::FetchHeadOnly | Outcome::UpToDate | Outcome::Rejected(..) => return None,
            };
            Some((entry, entry.dst.as_deref()?, old))
        })
    }

    /// Delete and write every ref that can be.
    pub(crate) fn apply(&self, repo: &mut Repository, by: &MoveRef) -> CliResult<Failed> {
        for (name, _) in self.pruned {
            delete_stale_ref(repo, name)?;
        }
        let mut failed = Failed::new();
        for (entry, name, _) in self.moves() {
            if let Err(e) = by.store(repo, &entry.src, name, &entry.oid) {
                let why = match names(repo)?.in_the_way(name) {
                    Some(other) => cannot_create(name, other),
                    None => e.to_string(),
                };
                failed.insert(name.to_string(), why);
            }
        }
        Ok(failed)
    }

    /// Delete and write all refs, or leave every one as it was and tell why.
    pub(crate) fn apply_all(
        &self,
        repo: &mut Repository,
        by: &MoveRef,
    ) -> CliResult<Result<(), CliError>> {
        // A ref that `--prune` deletes is in the way all the same.
        let names = names(repo)?;
        let mut new = Names(BTreeSet::new());
        for (_, name, _) in self.moves().filter(|(_, _, old)| old.is_none()) {
            if let Some(other) = names.in_the_way(name) {
                let why = format!("error: {}", cannot_create(name, other));
                return Ok(Err(CliError::Exit(255, why)));
            }
            if let Some(other) = new.in_the_way(name) {
                let why = format!(
                    "error: cannot lock ref '{other}': cannot process '{other}' and '{name}' \
                     at the same time"
                );
                return Ok(Err(CliError::Exit(254, why)));
            }
            new.0.insert(name.to_string());
        }
        for (name, _) in self.pruned {
            delete_stale_ref(repo, name)?;
        }
        let mut done = Vec::new();
        for (entry, name, old) in self.moves() {
            if let Err(e) = by.store(repo, &entry.src, name, &entry.oid) {
                self.take_back(repo, &done)?;
                return Ok(Err(CliError::Exit(254, format!("error: {e}"))));
            }
            done.push((name, old));
        }
        Ok(Ok(()))
    }

    fn take_back(&self, repo: &mut Repository, done: &[(&str, Option<Oid>)]) -> CliResult<()> {
        for (name, old) in done.iter().rev() {
            match old {
                Some(old) => repo.refs_mut().update(name, old, None)?,
                None => delete_ref_and_log(repo, name)?,
            }
        }
        for (name, old) in self.pruned {
            repo.refs_mut().update(name, old, None)?;
        }
        Ok(())
    }
}

/// The names of all refs.
struct Names(BTreeSet<String>);

fn names(repo: &Repository) -> CliResult<Names> {
    let refs = repo.refs().list_refs("refs/")?;
    Ok(Names(refs.into_iter().map(|(name, _)| name).collect()))
}

fn cannot_create(name: &str, other: &str) -> String {
    format!("cannot lock ref '{name}': '{other}' exists; cannot create '{name}'")
}

impl Names {
    /// The ref that is a directory of `name`, or has `name` as a directory.
    fn in_the_way(&self, name: &str) -> Option<&str> {
        let above = name.match_indices('/').map(|(at, _)| &name[..at]);
        let above = above.filter_map(|dir| self.0.get(dir)).next();
        let dir = format!("{name}/");
        let below = || self.0.range(dir.clone()..).next();
        let other = above.or_else(|| below().filter(|other| other.starts_with(&dir)));
        other.map(String::as_str)
    }
}
