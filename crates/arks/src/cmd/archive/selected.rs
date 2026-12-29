//! Which paths of the tree an archive holds: those below the current directory that the path
//! arguments select.
//!
//! Cite: <https://git-scm.com/docs/git-archive> (`<path>`). Messages and choices are those of
//! git 2.43.0 and 2.56.1.

use crate::cmd::attr::{AttrValue, Attributes};
use crate::cmd::diff_cmd::cwd_prefix;
use crate::cmd::diffcore::{flat_tree, tree_level};
use crate::cmd::pathspec::{Everything, Kind};
use crate::cmd::pathspec_args;
use crate::cmd::shared::tree_entry_mode_at;
use crate::error::{CliError, CliResult};
use crate::util::{cwd, read_index};
use arks_object::TreeMode;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeMap;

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
    /// These files and directories, each with whether an argument selects it itself, and not
    /// only something below it.
    Paths(BTreeMap<String, bool>),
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
            Choice::Names(named_paths(repo, tree, args)?)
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
                let mut selection = spec.clone().selection();
                let taken: Vec<&String> = files
                    .iter()
                    .filter(|(path, (mode, _))| selection.take(path, kind(*mode), &attributes))
                    .map(|(path, _)| path)
                    .collect();
                Ok((spec, selection, taken))
            };
            let (spec, selection, taken) = read(args)?;
            for (arg, found) in selection.outcomes() {
                if found.is_none() {
                    let text = format!("pathspec '{arg}' did not match any files");
                    return Err(CliError::fatal(text));
                }
                let (_, _, alone) = read(&[arg.to_string()])?;
                if alone.iter().any(|path| !path.starts_with(&start)) {
                    let text =
                        format!("pathspec '{arg}' matches files outside the current directory");
                    return Err(CliError::fatal(text));
                }
            }
            let mut paths = BTreeMap::new();
            for path in taken {
                for (at, _) in path.match_indices('/') {
                    paths.entry(path[..at].to_string()).or_insert_with(|| {
                        let on = spec.on_directory(&path[..at], &attributes);
                        (on.covers || on.matches) && !on.excluded
                    });
                }
                paths.insert(path.clone(), true);
            }
            Choice::Paths(paths)
        };
        Ok(Self { start, choice })
    }

    /// The tree of the current directory and its path; `None` when `tree` has no such one, or
    /// when it lies in a directory with `export-ignore` or has that itself.
    pub(super) fn tree(
        &self,
        repo: &Repository,
        tree: &Oid,
        attrs: &Attributes,
    ) -> CliResult<Option<(Oid, String)>> {
        let base = self.start.trim_end_matches('/');
        let mut at = *tree;
        for (start, _) in self.start.match_indices('/') {
            let path = &base[..start];
            let name = path.rsplit('/').next().unwrap_or(path);
            match tree_level(repo, Some(&at))?.get(name) {
                Some((0o040_000, oid)) => at = *oid,
                _ => return Ok(None),
            }
            if is_left_out(&attrs.for_directory(path)) {
                return Ok(None);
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
            Choice::Paths(paths) => paths.contains_key(path),
            Choice::Names(names) => {
                names.is_empty()
                    || names.iter().any(|s| {
                        path == s
                            || path.starts_with(&format!("{s}/"))
                            || is_dir && s.starts_with(&format!("{path}/"))
                    })
            }
        }
    }

    /// Whether an argument selects `path` itself, and not only something below it.
    pub(super) fn takes(&self, path: &str) -> bool {
        match &self.choice {
            Choice::Paths(paths) => paths.get(path) == Some(&true),
            Choice::Names(names) => {
                names.is_empty()
                    || names.iter().any(|s| {
                        path.strip_prefix(s)
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                    })
            }
        }
    }
}

/// Whether a path with these attributes is left out of the archive.
pub(super) fn is_left_out(states: &BTreeMap<String, AttrValue>) -> bool {
    matches!(states.get("export-ignore"), Some(AttrValue::Set))
}

/// The names of the command line without `.` and doubled slashes, none for the whole tree. Each
/// one is in `tree`; one that `export-ignore` leaves out is there all the same.
fn named_paths(repo: &Repository, tree: &Oid, args: &[String]) -> CliResult<Vec<String>> {
    let mut names = Vec::new();
    for arg in args {
        let parts = arg.split('/').filter(|part| !matches!(*part, "" | "."));
        let name = parts.collect::<Vec<_>>().join("/");
        let found = tree_entry_mode_at(repo, tree, &name);
        let is_directory = |mode: TreeMode| mode.is_tree() || mode == TreeMode::Gitlink;
        let is_there = found.is_some_and(|(mode, _)| is_directory(mode) || !arg.ends_with('/'));
        if !is_there || arg.is_empty() || arg.starts_with('/') {
            return Err(CliError::fatal(format!(
                "pathspec '{arg}' did not match any files"
            )));
        }
        names.push(name);
    }
    if names.iter().any(String::is_empty) {
        names.clear();
    }
    Ok(names)
}
