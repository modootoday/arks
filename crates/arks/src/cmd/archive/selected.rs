//! Which paths of the tree an archive holds: those below the current directory that the path
//! arguments select.
//!
//! Cite: <https://git-scm.com/docs/git-archive> (`<path>`). Messages and choices are those of
//! git 2.43.0 and 2.56.1.

use crate::cmd::diff_cmd::cwd_prefix;
use crate::cmd::diffcore::{flat_tree, tree_level};
use crate::cmd::pathspec::{Everything, Kind};
use crate::cmd::pathspec_args;
use crate::error::{CliError, CliResult};
use crate::util::{cwd, read_index};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeSet;

/// Where the path arguments count from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// The current directory, whose files are the ones meant.
    Here,
    /// The top of the repository that `--remote` names.
    Top,
    /// The top, for `upload-archive`: names only, no patterns.
    Served,
}

enum Choice {
    /// Everything, or what these names (from the top) hold.
    Names(Vec<String>),
    /// These files and directories.
    Paths(BTreeSet<String>),
}

pub(super) struct Selected {
    /// The current directory below the top of the work tree, with `/` at the end; empty at
    /// the top. The names in the archive start behind it.
    start: String,
    choice: Choice,
}

impl Selected {
    pub(super) fn read(
        repo: &Repository,
        tree: &Oid,
        args: &[String],
        place: Place,
    ) -> CliResult<Self> {
        let work = match repo.work_tree() {
            Some(top) => top.to_path_buf(),
            None if place == Place::Here => cwd()?,
            None => repo.git_dir().to_path_buf(),
        };
        let mut start = String::new();
        if place == Place::Here {
            start = cwd_prefix(&work);
            if !start.is_empty() {
                start.push('/');
            }
        }
        let choice = if args.is_empty() || place == Place::Served {
            Choice::Names(args.to_vec())
        } else {
            let index = read_index(repo)?;
            let attributes = pathspec_args::attributes(repo, &work, &index);
            let files = flat_tree(repo, tree)?;
            let kind = |mode| match mode {
                0o160_000 => Kind::Submodule,
                _ => Kind::File,
            };
            let read = |args: &[String]| -> CliResult<_> {
                let spec = match place {
                    Place::Here => pathspec_args::read(&work, args, Everything::Directory)?,
                    _ => pathspec_args::read_at_top(&work, args, Everything::Directory)?,
                };
                let mut selection = spec.selection();
                let taken: Vec<&String> = files
                    .iter()
                    .filter(|(path, (mode, _))| selection.take(path, kind(*mode), &attributes))
                    .map(|(path, _)| path)
                    .collect();
                Ok((selection, taken))
            };
            let (selection, taken) = read(args)?;
            for (arg, found) in selection.outcomes() {
                if found.is_none() {
                    let text = format!("pathspec '{arg}' did not match any files");
                    return Err(CliError::fatal(text));
                }
                let (_, alone) = read(&[arg.to_string()])?;
                if alone.iter().any(|path| !path.starts_with(&start)) {
                    let text =
                        format!("pathspec '{arg}' matches files outside the current directory");
                    return Err(CliError::fatal(text));
                }
            }
            let mut paths = BTreeSet::new();
            for path in taken {
                paths.extend(
                    path.match_indices('/')
                        .map(|(at, _)| path[..at].to_string()),
                );
                paths.insert(path.clone());
            }
            Choice::Paths(paths)
        };
        Ok(Self { start, choice })
    }

    /// The tree of the current directory and its path; `None` when `tree` has no such one.
    pub(super) fn tree(&self, repo: &Repository, tree: &Oid) -> CliResult<Option<(Oid, String)>> {
        let base = self.start.trim_end_matches('/');
        let mut at = *tree;
        for name in base.split('/').filter(|name| !name.is_empty()) {
            match tree_level(repo, Some(&at))?.get(name) {
                Some((0o040_000, oid)) => at = *oid,
                _ => return Ok(None),
            }
        }
        Ok(Some((at, base.to_string())))
    }

    /// The name of `path` in the archive, without the prefix.
    pub(super) fn name<'a>(&self, path: &'a str) -> &'a str {
        path.strip_prefix(&self.start).unwrap_or(path)
    }

    pub(super) fn has(&self, path: &str, is_dir: bool) -> bool {
        match &self.choice {
            Choice::Paths(paths) => paths.contains(path),
            Choice::Names(names) => {
                names.is_empty()
                    || names.iter().map(|s| s.trim_end_matches('/')).any(|s| {
                        path == s
                            || path.starts_with(&format!("{s}/"))
                            || is_dir && s.starts_with(&format!("{path}/"))
                    })
            }
        }
    }

    /// Whether the names were compared as they are; then the caller looks for those without a
    /// path.
    pub(super) fn names(&self) -> &[String] {
        match &self.choice {
            Choice::Names(names) => names,
            Choice::Paths(_) => &[],
        }
    }
}
