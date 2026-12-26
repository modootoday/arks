//! The paths that `git stash push [--] [<pathspec>...]` records.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`<pathspec>`).

use super::{PushOpts, Untracked};
use crate::cmd::pathspec::{Everything, Kind, Pathspec, Selection};
use crate::cmd::pathspec_args;
use crate::error::{CliError, CliResult};
use arks_index::Index;
use arks_repo::Repository;
use std::collections::BTreeMap;
use std::path::Path;

type Attributes<'a> = dyn Fn(&str) -> BTreeMap<String, crate::cmd::attr::AttrValue> + 'a;

/// What the path arguments select; everything when there are none.
pub(super) struct Selected<'a> {
    attributes: Box<Attributes<'a>>,
    spec: Option<Pathspec>,
}

impl<'a> Selected<'a> {
    /// Without `-u` and `-a` it is refused when an argument selects no path of the index.
    pub(super) fn new(
        repo: &'a Repository,
        work: &'a Path,
        index: &'a Index,
        o: &PushOpts,
    ) -> CliResult<Self> {
        let attributes: Box<Attributes<'a>> =
            Box::new(pathspec_args::attributes(repo, work, index));
        if o.pathspecs.is_empty() {
            return Ok(Selected {
                attributes,
                spec: None,
            });
        }
        let read = || pathspec_args::read(work, &o.pathspecs, Everything::WorkTree);
        if o.untracked == Untracked::None {
            let mut known = read()?.selection();
            for e in &index.entries {
                known.take(&e.path, kind(e.mode), &*attributes);
            }
            if let Some(unknown) = unknown_to_git(&known) {
                return Err(CliError::Exit(
                    128,
                    format!("{unknown}\nDid you forget to 'git add'?"),
                ));
            }
        }
        Ok(Selected {
            attributes,
            spec: Some(read()?),
        })
    }

    /// Without regard to case an argument can match more than one path. Then git records all
    /// of them (measured, 2.56.1).
    pub(super) fn has(&self, path: &str, kind: Kind) -> bool {
        let spec = self.spec.as_ref();
        spec.is_none_or(|spec| spec.matches(path, kind, &*self.attributes))
    }

    /// `path` ends with `/` when it is a repository.
    pub(super) fn has_untracked(&self, path: &str) -> bool {
        let (path, kind) = untracked_kind(path);
        self.has(path, kind)
    }
}

/// The message for the arguments that name no path, one line for each.
pub(super) fn unknown_to_git(known: &Selection) -> Option<String> {
    let line = |arg| format!("error: pathspec '{arg}' did not match any file(s) known to git");
    let lines: Vec<String> = known.without_a_path().into_iter().map(line).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The exit status with that message. Without the word `push` git 2.56.1 ends with 1, else with 128.
pub(super) fn status(args: &[String], why: CliError) -> CliError {
    let is_named = args.first().is_some_and(|word| word == "push");
    match why {
        CliError::Exit(_, text) if !is_named && text.starts_with("error: pathspec") => {
            CliError::Exit(1, text)
        }
        why => why,
    }
}

pub(super) fn kind(mode: u32) -> Kind {
    if mode == 0o160000 {
        Kind::Submodule
    } else {
        Kind::File
    }
}

pub(super) fn untracked_kind(path: &str) -> (&str, Kind) {
    match path.strip_suffix('/') {
        Some(repository) => (repository, Kind::Submodule),
        None => (path, Kind::File),
    }
}
