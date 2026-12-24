//! The file of `log --follow`: which file it was made from, and how that is shown.
//!
//! Primary: <https://git-scm.com/docs/git-log> (`--follow`). The choice is measured with git
//! 2.43.0 and 2.56.1: the followed file is the only new one, and all files before the commit
//! can be its source, as with `-C --find-copies-harder`.

use crate::cmd::diffcore::options::{Detect, DiffOptions};
use crate::cmd::diffcore::{self, Content, Pair, rename, sources};
use crate::error::CliResult;
use arks_oid::Oid;

/// What happened to `path` between the two trees; for a created file with its source.
pub(super) fn pair_of(
    content: &Content<'_>,
    o: &DiffOptions,
    parent: Option<&Oid>,
    tree: &Oid,
    path: &str,
) -> CliResult<Option<Pair>> {
    let score = match o.detect {
        Detect::Copies => o.copy_score,
        _ => o.rename_score,
    };
    let search = DiffOptions {
        detect: Detect::Copies,
        find_copies_harder: true,
        rename_score: score,
        copy_score: score,
        rename_limit: Some(0),
        break_rewrites: None,
        ..o.clone()
    };
    let mut pairs = diffcore::tree_pairs(content.repo, parent, Some(tree), true, false, &[])?;
    let before = match parent {
        Some(tree) => sources::tree_sides(content.repo, tree)?
            .into_values()
            .collect(),
        None => Vec::new(),
    };
    rename::detect(content, &search, &mut pairs, &before, Some(path))?;
    Ok(pairs
        .into_iter()
        .find(|pair| pair.new.as_ref().is_some_and(|side| side.path == path)))
}
