//! Renames in a three-way merge: which file of the base is which file of a side.
//!
//! Primary: <https://git-scm.com/docs/gitdiffcore> ("diffcore-rename"),
//! <https://git-scm.com/docs/git-config> (`merge.renameLimit`).

use super::Side;
use crate::cmd::diffcore::options::{Detect, DiffOptions};
use crate::cmd::diffcore::{self, Content, Pair, rename};
use crate::error::CliResult;
use arks_repo::Repository;
use std::collections::BTreeMap;

/// The default of `merge.renameLimit`.
const LIMIT: usize = 7000;

/// The files of `base` that `side` has under another name, by their old name. The pairs are
/// the ones that `diff -M` shows.
pub(super) fn renamed(
    repo: &Repository,
    base: &BTreeMap<String, Side>,
    side: &BTreeMap<String, Side>,
) -> CliResult<BTreeMap<String, String>> {
    let only_in = |here: &BTreeMap<String, Side>, there: &BTreeMap<String, Side>| {
        here.iter()
            .filter(|(path, own)| own.mode != 0o160000 && !there.contains_key(*path))
            .map(|(path, own)| diffcore::Side::blob(path, own.mode, own.oid))
            .collect::<Vec<_>>()
    };
    let (gone, new) = (only_in(base, side), only_in(side, base));
    if gone.is_empty() || new.is_empty() {
        return Ok(BTreeMap::new());
    }
    let gone = gone.into_iter().map(|old| Pair::new(Some(old), None));
    let new = new.into_iter().map(|new| Pair::new(None, Some(new)));
    let mut pairs: Vec<Pair> = gone.chain(new).collect();
    let options = DiffOptions {
        detect: Detect::Renames,
        rename_empty: false,
        rename_limit: Some(LIMIT),
        ..Default::default()
    };
    rename::detect(&Content::new(repo), &options, &mut pairs, &[], None)?;
    let names = pairs.iter().filter(|pair| pair.is_rename_or_copy());
    Ok(names
        .map(|p| (p.old_path().to_string(), p.path().to_string()))
        .collect())
}
