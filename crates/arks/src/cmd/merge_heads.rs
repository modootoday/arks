//! `MERGE_HEAD`: the other sides of a merge that waits for its commit.
//!
//! Cite: gitrevisions(7), <https://git-scm.com/docs/gitrevisions>; git-merge(1),
//! <https://git-scm.com/docs/git-merge>.

use crate::cmd::log_format::read_commit;
use crate::cmd::mail::plain_io;
use crate::cmd::shared::{peel_tags, resolve_rev};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::io::ErrorKind;

/// `None` when no merge waits, otherwise its other sides, or why git ends there. Each line names
/// a commit as on a command line. One that does not must not be passed over: that side would be
/// lost without a word.
pub(crate) fn read(repo: &Repository) -> Result<Option<Vec<Oid>>, String> {
    let text = match fs::read(repo.git_dir().join("MERGE_HEAD")) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            let why = plain_io(&e);
            return Err(format!(
                "could not open '.git/MERGE_HEAD' for reading: {why}"
            ));
        }
    };
    let commit = |line: &[u8]| {
        let name = std::str::from_utf8(line).ok().filter(|n| !n.is_empty())?;
        let side = peel_tags(repo, &resolve_rev(repo, name).ok()?).ok()?;
        read_commit(repo, &side).is_ok().then_some(side)
    };
    text.split_inclusive(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\n").unwrap_or(line))
        .map(|line| {
            let line_text = || String::from_utf8_lossy(line);
            commit(line).ok_or_else(|| format!("Corrupt MERGE_HEAD file ({})", line_text()))
        })
        .collect::<Result<_, _>>()
        .map(Some)
}

/// The parents of the commit that ends the merge. Without `no-ff` in `MERGE_MODE` a commit that
/// another one of them contains is no parent, not even `head`.
pub(crate) fn parents(
    repo: &Repository,
    head: Option<Oid>,
    sides: Vec<Oid>,
) -> CliResult<Vec<Oid>> {
    let is_merge = !sides.is_empty();
    let all: Vec<Oid> = head.into_iter().chain(sides).collect();
    let mode = fs::read(repo.git_dir().join("MERGE_MODE"));
    if !is_merge || mode.is_ok_and(|mode| mode == b"no-ff") {
        return Ok(all);
    }
    let mut parents: Vec<Oid> = Vec::with_capacity(all.len());
    for oid in all {
        let mut is_contained = false;
        let mut kept = Vec::with_capacity(parents.len() + 1);
        for other in parents {
            let base = arks_repo::merge_base_oid(repo, &other, &oid)?;
            is_contained |= base == Some(oid);
            if other == oid || base != Some(other) {
                kept.push(other);
            }
        }
        if !is_contained {
            kept.push(oid);
        }
        parents = kept;
    }
    Ok(parents)
}
