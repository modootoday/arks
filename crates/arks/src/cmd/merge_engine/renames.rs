//! Renames in a three-way merge: which file of the base is which file of a side.
//!
//! Primary: <https://git-scm.com/docs/git-config> (`merge.renames`, `merge.renameLimit`),
//! <https://git-scm.com/docs/merge-strategies> (`no-renames`, `find-renames`),
//! <https://git-scm.com/docs/gitdiffcore> ("diffcore-rename").

use super::{Files, Side};
use crate::cmd::diffcore::options::{Detect, DiffOptions, MAX_SCORE, parse_score};
use crate::cmd::diffcore::{self, Content, Pair, rename};
use crate::error::CliResult;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// `-X no-renames` and `-X find-renames[=<n>]`; without them the configuration decides.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Renames {
    is_on: Option<bool>,
    score: Option<u32>,
}

impl Renames {
    /// Apply a strategy option; `false` when it says nothing about renames.
    pub(crate) fn apply(&mut self, option: &str) -> bool {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        match name {
            "no-renames" => self.is_on = Some(false),
            "find-renames" | "rename-threshold" => {
                self.is_on = Some(true);
                self.score = parse_score(value).filter(|_| !value.is_empty());
            }
            _ => return false,
        }
        true
    }

    /// The options that give this back.
    pub(crate) fn to_options(self) -> Vec<String> {
        match (self.is_on, self.score) {
            (Some(false), _) => vec!["no-renames".to_string()],
            (Some(true), None) => vec!["find-renames".to_string()],
            (Some(true), Some(score)) => {
                let share = f64::from(score) * 100.0 / f64::from(MAX_SCORE);
                vec![format!("find-renames={share}%")]
            }
            (None, _) => Vec::new(),
        }
    }

    /// How renames are looked for, or `None` when they are not.
    pub(super) fn search(self, repo: &Repository) -> Option<DiffOptions> {
        let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
        let configured = ["merge.renames", "diff.renames"].iter().find_map(|name| {
            let value = config.get(name)?;
            let is_copies = ["copies", "copy"].contains(&value.to_ascii_lowercase().as_str());
            Some(is_copies || config.get_bool(name).unwrap_or(true))
        });
        if !self.is_on.or(configured).unwrap_or(true) {
            return None;
        }
        let limit = ["merge.renameLimit", "diff.renameLimit"]
            .iter()
            .find_map(|name| config.get(name)?.trim().parse().ok());
        let mut options = DiffOptions {
            detect: Detect::Renames,
            rename_empty: false,
            rename_limit: Some(limit.filter(|&n: &usize| n > 0).unwrap_or(7000)),
            ..Default::default()
        };
        if let Some(score) = self.score {
            options.rename_score = score;
        }
        Some(options)
    }
}

/// The type of an entry: a file, a link or a submodule.
pub(super) fn kind(side: &Side) -> u32 {
    side.mode & 0o170000
}

/// The files of `base` that `side` has under another name, by their old name.
///
/// A name that is still there, now as a link, is not gone, and one that was a link is not new.
///
/// A file with the same content is found first. After that only the files that `other` changed
/// are looked for: where it left a file alone, the result is the same without the rename. This
/// is measured with git 2.43.0 and 2.56.1. It decides which old file belongs to a new one when
/// several are like it, and how many files count for the limit.
pub(super) fn renamed(
    repo: &Repository,
    search: &DiffOptions,
    base: &Files,
    side: &Files,
    other: &Files,
) -> CliResult<BTreeMap<String, String>> {
    let only_in = |here: &Files, there: &Files| -> Vec<diffcore::Side> {
        here.iter()
            .filter(|(path, own)| !there.contains_key(*path) && kind(own) != 0o160000)
            .map(|(path, own)| diffcore::Side::blob(path, own.mode, own.oid))
            .collect()
    };
    let (mut gone, mut new) = (only_in(base, side), only_in(side, base));
    let look = |gone: &[diffcore::Side], new: &[diffcore::Side], options: &DiffOptions| {
        if gone.is_empty() || new.is_empty() {
            return Ok(BTreeMap::new());
        }
        let gone = gone.iter().map(|old| Pair::new(Some(old.clone()), None));
        let new = new.iter().map(|new| Pair::new(None, Some(new.clone())));
        let mut pairs: Vec<Pair> = gone.chain(new).collect();
        rename::detect(&Content::new(repo), options, &mut pairs, &[], None)?;
        let found = pairs.iter().filter(|pair| pair.is_rename_or_copy());
        let names = found.map(|p| (p.old_path().to_string(), p.path().to_string()));
        CliResult::Ok(names.collect::<BTreeMap<String, String>>())
    };
    let contents =
        |files: &[diffcore::Side]| -> HashSet<_> { files.iter().map(|f| f.oid).collect() };
    let (old_contents, new_contents) = (contents(&gone), contents(&new));
    let same = |files: &[diffcore::Side], there: &HashSet<_>| -> Vec<diffcore::Side> {
        files
            .iter()
            .filter(|f| there.contains(&f.oid))
            .cloned()
            .collect()
    };
    let exact = DiffOptions {
        rename_score: MAX_SCORE,
        ..search.clone()
    };
    let mut names = look(
        &same(&gone, &new_contents),
        &same(&new, &old_contents),
        &exact,
    )?;
    let taken: BTreeSet<String> = names.values().cloned().collect();
    gone.retain(|old| {
        !names.contains_key(&old.path) && base.get(&old.path) != other.get(&old.path)
    });
    new.retain(|new| !taken.contains(&new.path));
    names.extend(look(&gone, &new, search)?);
    Ok(names)
}
