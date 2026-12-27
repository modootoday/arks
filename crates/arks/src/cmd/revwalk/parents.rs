//! Revision arguments that name the parents of a commit or leave something out.
//!
//! Cite: <https://git-scm.com/docs/gitrevisions>.

use super::{NOT_RANGE, int, peel_commit};
use crate::cmd::log_format::read_commit;
use crate::cmd::rev_path;
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

/// Whether a revision argument leaves something out and so asks for a walk.
pub(super) fn is_limiting(rev: &str) -> bool {
    let parent_left_out = rev
        .rsplit_once("^-")
        .is_some_and(|(_, n)| n.bytes().all(|b| b.is_ascii_digit()));
    rev.starts_with('^') || is_range(rev) || rev.ends_with("^!") || parent_left_out
}

/// Whether the dots of `rev` make a range, and do not belong to a path or a search.
fn is_range(rev: &str) -> bool {
    let one_object = || {
        let repo = crate::util::open_repo().ok();
        repo.is_some_and(|repo| rev_path::range(&repo, rev).is_none())
    };
    let may_be_one = rev.contains([':', '{']) && !rev.starts_with(NOT_RANGE);
    rev.contains("..") && !(may_be_one && one_object())
}

/// `<rev>`, what is shown, and what is left out with its history.
pub(super) type WithParents<'a> = (&'a str, Vec<Oid>, Vec<Oid>);

/// The parts of `<rev>^@`, `<rev>^!` and `<rev>^-<n>`; `None` for any other text.
pub(super) fn with_parents<'a>(
    repo: &Repository,
    text: &'a str,
) -> CliResult<Option<WithParents<'a>>> {
    let Some((base, form)) = text.rsplit_once('^') else {
        return Ok(None);
    };
    let nth = form.strip_prefix('-');
    let nth = nth.filter(|n| n.bytes().all(|b| b.is_ascii_digit()));
    if !matches!(form, "@" | "!") && nth.is_none() {
        return Ok(None);
    }
    let oid = resolve_rev(repo, if base.is_empty() { "HEAD" } else { base })?;
    let commit =
        peel_commit(repo, &oid)?.ok_or_else(|| CliError::fatal(format!("{text}: not a commit")))?;
    let parents = read_commit(repo, &commit)?.parents;
    let (shown, left_out) = match (form, nth) {
        ("@", _) => (parents, Vec::new()),
        (_, None) => (vec![commit], parents),
        (_, Some(n)) => {
            let n = if n.is_empty() { 1 } else { int(n)? };
            let parent = n.checked_sub(1).and_then(|n| parents.get(n));
            let parent = parent.ok_or_else(|| CliError::fatal(format!("bad revision '{text}'")))?;
            (vec![commit], vec![*parent])
        }
    };
    Ok(Some((base, shown, left_out)))
}
