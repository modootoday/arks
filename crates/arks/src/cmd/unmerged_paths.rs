//! Unmerged paths in the commands that copy files from the index to the work tree
//! (`checkout <path>`, `restore`).
//!
//! Primary: <https://git-scm.com/docs/git-checkout> (`--ours`, `--theirs`, `--merge`, `-f`),
//! <https://git-scm.com/docs/git-restore> (`--ignore-unmerged`).

use crate::cmd::opt_parse::{Item, Parsed};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_config::ConfigSet;
use arks_index::{Index, IndexEntry};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap};

/// What to do with a path that has no single version in the index.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unmerged {
    /// Stop before anything is written.
    Refuse,
    /// Leave the path as it is and go on with the others.
    Skip,
    /// Take the version of this stage: 2 is ours, 3 is theirs.
    Take(u16),
    /// Write both versions again, with conflict markers, and the base if `with_base`. With
    /// `count` the command tells how many paths these were.
    Merge { with_base: bool, count: bool },
}

impl Unmerged {
    /// What the options ask for. The last one of `--ours` and `--theirs` counts; `skip` is the
    /// option to go on.
    pub(crate) fn from_options(p: &Parsed, skip: bool) -> CliResult<Self> {
        let side = |item: &Item| match item {
            Item::Opt {
                key, neg: false, ..
            } => match *key {
                "ours" => Some(Self::Take(2)),
                "theirs" => Some(Self::Take(3)),
                _ => None,
            },
            _ => None,
        };
        if let Some(side) = p.items.iter().rev().find_map(side) {
            return Ok(side);
        }
        let style = match p.value("conflict") {
            Some(style) => style,
            None if p.on("merge") => ConfigSet::load(Some(open_repo()?.common_dir()))
                .get("merge.conflictStyle")
                .unwrap_or_default()
                .to_ascii_lowercase(),
            None if skip => return Ok(Self::Skip),
            None => return Ok(Self::Refuse),
        };
        Ok(Self::Merge {
            with_base: matches!(style.as_str(), "diff3" | "zdiff3"),
            count: false,
        })
    }

    pub(crate) fn picks_side(self) -> bool {
        matches!(self, Self::Take(_))
    }

    /// The same, and `--merge` tells how many paths it wrote.
    pub(crate) fn counted(self) -> Self {
        match self {
            Self::Merge { with_base, .. } => Self::Merge {
                with_base,
                count: true,
            },
            other => other,
        }
    }
}

/// Whether `restore` writes to the index and to the work tree: the last of each option and its
/// `--no-` form counts, and the work tree is the target when none of them is given.
pub(crate) fn targets_of_restore(p: &Parsed) -> (bool, bool) {
    let staged = p.flag("staged");
    let worktree = p.flag("worktree").unwrap_or(staged.is_none());
    (staged == Some(true), worktree)
}

/// Refuse options that exclude each other, before anything is written.
pub(crate) fn check_options(p: &Parsed, from_tree: bool) -> CliResult<()> {
    let side = p.on("ours") || p.on("theirs");
    let merge = p.on("merge") || p.value("conflict").is_some();
    let several = [side, merge, p.on("force")].iter().filter(|x| **x).count() > 1;
    let why = if merge && p.on("ignore-unmerged") {
        "options '--ignore-unmerged' and '-m' cannot be used together"
    } else if side && p.on("staged") {
        "'--ours' or '--theirs' cannot be used with --staged"
    } else if merge && p.on("staged") {
        "'--merge' or '--conflict' cannot be used with --staged"
    } else if targets_of_restore(p) == (false, false) {
        "neither '--staged' or '--worktree' is specified"
    } else if from_tree && (side || merge) {
        "'--merge', '--ours', or '--theirs' cannot be used when checking out of a tree"
    } else if several {
        "git checkout: --ours/--theirs, --force and --merge are incompatible when\nchecking out of the index."
    } else {
        return Ok(());
    };
    Err(CliError::fatal(why))
}

/// Unmerged paths of an index, those that a command cannot restore without a decision, and
/// the versions there are of each.
pub(crate) struct UnmergedPaths(BTreeMap<String, Vec<(u16, Oid, u32)>>);

impl UnmergedPaths {
    /// With the index as the source that is every one. A tree has one version of a path, so only
    /// the paths matter that it does not have (`in_tree`), and these only when a path that is
    /// missing there is removed, without `overlay`.
    pub(crate) fn of(
        index: &Index,
        in_tree: Option<&HashMap<String, (Oid, u32)>>,
        overlay: bool,
    ) -> Self {
        let mut paths: BTreeMap<String, Vec<(u16, Oid, u32)>> = BTreeMap::new();
        let open = |e: &&IndexEntry| {
            e.stage() != 0 && in_tree.is_none_or(|tree| !overlay && !tree.contains_key(&e.path))
        };
        for e in index.entries.iter().filter(open) {
            let versions = paths.entry(e.path.clone()).or_default();
            versions.push((e.stage(), e.oid, e.mode));
        }
        Self(paths)
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    /// Decide on every unmerged path among `matched`: it gets its version in `source`, is taken
    /// out of `matched`, or the command ends here. A path without the version that is asked for
    /// is an error with `overlay`, and is deleted without it. A path that is taken out
    /// leaves `index`, the one a tree is copied to; its file stays.
    pub(crate) fn settle(
        &self,
        repo: &Repository,
        how: Unmerged,
        overlay: bool,
        matched: &mut Vec<String>,
        source: &mut HashMap<String, (Oid, u32)>,
        index: Option<&mut Index>,
    ) -> CliResult<()> {
        let mut refused = false;
        let mut skipped = Vec::new();
        for (path, versions) in self.0.iter().filter(|(p, _)| matched.contains(p)) {
            match how {
                Unmerged::Refuse => {
                    eprintln!("error: path '{path}' is unmerged");
                    refused = true;
                }
                Unmerged::Skip => {
                    eprintln!("warning: path '{path}' is unmerged");
                    skipped.push(path.clone());
                }
                Unmerged::Merge { .. } => {
                    if [2, 3]
                        .iter()
                        .any(|n| !versions.iter().any(|(s, ..)| s == n))
                    {
                        eprintln!("error: path '{path}' does not have all necessary versions");
                        refused = true;
                    }
                    skipped.push(path.clone());
                }
                Unmerged::Take(stage) => {
                    if let Some((_, oid, mode)) = versions.iter().find(|(s, ..)| *s == stage) {
                        source.insert(path.clone(), (*oid, *mode));
                    } else if overlay {
                        let whose = if stage == 2 { "our" } else { "their" };
                        eprintln!("error: path '{path}' does not have {whose} version");
                        refused = true;
                    }
                }
            }
        }
        if refused {
            return Err(CliError::silent(1));
        }
        if let Unmerged::Merge { with_base, count } = how {
            self.merge_again(repo, &skipped, with_base)?;
            if count && !skipped.is_empty() {
                let s = if skipped.len() == 1 { "" } else { "s" };
                eprintln!("Recreated {} merge conflict{s}", skipped.len());
            }
        }
        matched.retain(|m| !skipped.contains(m));
        if let Some(index) = index {
            index.entries.retain(|e| !skipped.contains(&e.path));
        }
        Ok(())
    }

    /// Write the three-way merge of each of `paths` to the work tree, conflict markers included.
    /// The index is left alone.
    fn merge_again(&self, repo: &Repository, paths: &[String], with_base: bool) -> CliResult<()> {
        let work = work_tree(repo)?;
        let labels = crate::cmd::merge_engine::MergeLabels {
            ours: "ours".into(),
            base: "base".into(),
            theirs: "theirs".into(),
            diff3: with_base,
            favor: Default::default(),
            renames: Default::default(),
            ..Default::default()
        };
        let eol = crate::cmd::attr::EolConfig::load(repo.common_dir());
        for path in paths {
            let version = |stage: u16| -> CliResult<Option<Vec<u8>>> {
                let of_stage = self.0[path].iter().find(|(s, ..)| *s == stage);
                Ok(match of_stage {
                    Some((_, oid, _)) => Some(repo.get_object(oid)?.payload),
                    None => None,
                })
            };
            let merged = crate::cmd::merge_driver::merge_content(
                repo,
                path,
                version(1)?.as_deref(),
                &version(2)?.unwrap_or_default(),
                &version(3)?.unwrap_or_default(),
                &labels,
            )?;
            crate::cmd::merge_driver::warn_binary(path, &merged, &labels);
            let file = work.join(path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let bytes = eol.normalize_checkout(&work, repo.common_dir(), path, &merged.bytes);
            std::fs::write(&file, bytes.as_ref())?;
        }
        Ok(())
    }
}
