//! The paths that `git stash push [--] [<pathspec>...]` stashes.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`<pathspec>`).

use super::{PushOpts, Untracked};
use crate::cmd::pathspec::{Kind, Selection};
use crate::cmd::pathspec_args;
use crate::error::{CliError, CliResult};
use arks_index::{Index, IndexEntry};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

type Attributes<'a> = dyn Fn(&str) -> BTreeMap<String, crate::cmd::attr::AttrValue> + 'a;

/// What the path arguments select; everything when there are none.
pub(super) struct Selected<'a> {
    attributes: Box<Attributes<'a>>,
    /// The selected paths of the index and of `HEAD`, and the search for more.
    found: Option<(Tracked, Selection)>,
}

/// Without regard to case an argument can match more than one path. Then git 2.56.1 records
/// all of them, and takes the edit of the first one out of the work tree.
struct Tracked {
    recorded: HashSet<String>,
    taken_out: HashSet<String>,
}

impl<'a> Selected<'a> {
    /// Without `-u` and `-a` it is refused when an argument selects no path of the index.
    pub(super) fn new(
        repo: &'a Repository,
        work: &'a Path,
        index: &'a Index,
        head: &HashMap<String, (Oid, u32)>,
        o: &PushOpts,
    ) -> CliResult<Self> {
        let attributes: Box<Attributes<'a>> =
            Box::new(pathspec_args::attributes(repo, work, index));
        if o.pathspecs.is_empty() {
            return Ok(Selected {
                attributes,
                found: None,
            });
        }
        if o.untracked == Untracked::None {
            let mut known = pathspec_args::read(work, &o.pathspecs)?.selection();
            for e in &index.entries {
                known.take(&e.path, kind(e.mode), &*attributes);
            }
            if let Some(arg) = known.first_without_a_path() {
                return Err(CliError::Exit(
                    128,
                    format!(
                        "error: pathspec '{arg}' did not match any file(s) known to git\nDid you forget to 'git add'?"
                    ),
                ));
            }
        }
        let spec = pathspec_args::read_again_at_top(work, &o.pathspecs)?;
        let mut paths: BTreeMap<&str, u32> = head.iter().map(|(p, e)| (p.as_str(), e.1)).collect();
        paths.extend(
            index
                .entries
                .iter()
                .map(|e: &IndexEntry| (e.path.as_str(), e.mode)),
        );
        let recorded = |(path, mode): &(&str, u32)| spec.matches(path, kind(*mode), &*attributes);
        let recorded: Vec<_> = paths.into_iter().filter(recorded).collect();
        let mut selection = spec.selection();
        let taken_out = recorded
            .iter()
            .filter(|(path, mode)| selection.take(path, kind(*mode), &*attributes))
            .map(|(path, _)| path.to_string())
            .collect();
        let tracked = Tracked {
            recorded: recorded.iter().map(|(p, _)| p.to_string()).collect(),
            taken_out,
        };
        Ok(Selected {
            attributes,
            found: Some((tracked, selection)),
        })
    }

    /// `path` ends with `/` when it is a repository.
    pub(super) fn untracked(&mut self, path: &str) -> bool {
        let Some((_, selection)) = &mut self.found else {
            return true;
        };
        match path.strip_suffix('/') {
            Some(repository) => selection.take(repository, Kind::Submodule, &*self.attributes),
            None => selection.take(path, Kind::File, &*self.attributes),
        }
    }

    /// To be called after the untracked files.
    pub(super) fn done(self) -> Chosen {
        let Some((tracked, selection)) = self.found else {
            return Chosen::default();
        };
        Chosen {
            names_nothing: selection.first_without_a_path().map(str::to_string),
            tracked: Some(tracked),
        }
    }
}

#[derive(Default)]
pub(super) struct Chosen {
    tracked: Option<Tracked>,
    /// An argument that has selected no path at all.
    pub(super) names_nothing: Option<String>,
}

impl Chosen {
    pub(super) fn recorded(&self, path: &str) -> bool {
        let tracked = self.tracked.as_ref();
        tracked.is_none_or(|tracked| tracked.recorded.contains(path))
    }

    pub(super) fn taken_out(&self, path: &str) -> bool {
        let tracked = self.tracked.as_ref();
        tracked.is_none_or(|tracked| tracked.taken_out.contains(path))
    }
}

fn kind(mode: u32) -> Kind {
    if mode == 0o160000 {
        Kind::Submodule
    } else {
        Kind::File
    }
}
