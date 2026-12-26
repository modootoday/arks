//! Which paths `ls-files` lists, by its path arguments.
//!
//! Primary: git-ls-files(1) and "pathspec" in gitglossary(7). The manuals say little about
//! `--error-unmatch` and `--directory`; those rules come from runs of git 2.43.0 and 2.56.1.

use crate::cmd::ignore::Ignore;
use crate::cmd::pathspec::{AttributesOf, Everything, Kind, Pathspec, Selection};
use crate::cmd::pathspec_args;
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// The path arguments. Without any, everything below the current directory is listed.
pub(super) struct Selected<'a> {
    /// `None` at the top of the work tree without arguments.
    spec: Option<Pathspec>,
    /// With `--error-unmatch`: what each argument has found. Only a path that is listed counts,
    /// so with `-m` an unchanged file does not.
    found: Option<Selection>,
    /// The current directory, when it stands for the arguments that were not given.
    instead: Option<String>,
    attributes: &'a AttributesOf<'a>,
}

fn kind(entry: &IndexEntry) -> Kind {
    if entry.mode == 0o160000 {
        Kind::Submodule
    } else {
        Kind::File
    }
}

impl<'a> Selected<'a> {
    pub(super) fn new(
        work: &Path,
        prefix: &str,
        args: &[String],
        error_unmatch: bool,
        attributes: &'a AttributesOf<'a>,
    ) -> CliResult<Self> {
        let here = [".".to_string()];
        let instead = args.is_empty() && !prefix.is_empty();
        let args = if instead { &here[..] } else { args };
        let spec = match args {
            [] => None,
            args => Some(pathspec_args::read(work, args, Everything::Directory)?),
        };
        Ok(Selected {
            found: spec
                .clone()
                .filter(|_| error_unmatch)
                .map(Pathspec::selection),
            spec,
            instead: instead.then(|| format!("{prefix}/")),
            attributes,
        })
    }

    /// False when the entry is not listed whatever its state is.
    pub(super) fn may_have(&self, entry: &IndexEntry) -> bool {
        self.found.is_some() || self.matches(&entry.path, kind(entry))
    }

    /// Whether the entry is listed. To be called once for each line about it.
    pub(super) fn entry(&mut self, entry: &IndexEntry) -> bool {
        self.take(&entry.path, kind(entry))
    }

    /// Whether an untracked path is listed; that of a directory ends with a `/`.
    pub(super) fn untracked(&mut self, path: &str) -> bool {
        // A directory is there because an argument selects it, or is a repository of its own.
        self.take(path, Kind::File)
    }

    fn take(&mut self, path: &str, kind: Kind) -> bool {
        match &mut self.found {
            Some(found) => found.take(path, kind, self.attributes),
            None => self.matches(path, kind),
        }
    }

    fn matches(&self, path: &str, kind: Kind) -> bool {
        let spec = self.spec.as_ref();
        spec.is_none_or(|spec| spec.matches(path, kind, self.attributes))
    }

    /// With `--error-unmatch`: an error when an argument has found nothing.
    pub(super) fn check(&self) -> CliResult<()> {
        let outcomes = self.found.iter().flat_map(Selection::outcomes);
        let mut text = String::new();
        for (arg, _) in outcomes.filter(|(_, found)| found.is_none()) {
            let arg = self.instead.as_deref().unwrap_or(arg);
            text += &format!("error: pathspec '{arg}' did not match any file(s) known to git\n");
        }
        if text.is_empty() {
            return Ok(());
        }
        Err(CliError::Exit(1, text + "Did you forget to 'git add'?"))
    }
}

/// The untracked paths for `--directory`: a directory without tracked files is listed as one,
/// `dir/`, unless an argument selects only something in it.
pub(super) struct Directories<'a> {
    pub(super) work: &'a Path,
    /// The directories with tracked files.
    pub(super) tracked: &'a HashSet<String>,
    pub(super) indexed: &'a HashSet<String>,
    pub(super) rules: Option<&'a mut Ignore>,
    pub(super) only_ignored: bool,
    /// `--no-empty-directory`.
    pub(super) skip_empty: bool,
    pub(super) selected: &'a Selected<'a>,
    pub(super) found: Vec<String>,
}

impl Directories<'_> {
    /// Go through the directory `below`, empty for the top of the work tree.
    pub(super) fn visit(&mut self, below: &str) -> CliResult<()> {
        let mut entries: Vec<_> = fs::read_dir(self.work.join(below))?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            let path = match below {
                "" => name,
                below => format!("{below}/{name}"),
            };
            let directory = entry.path().is_dir() && !entry.path().is_symlink();
            if self.tracked.contains(&path) && directory {
                self.visit(&path)?;
                continue;
            }
            if self.indexed.contains(&path) {
                continue;
            }
            let rules = self.rules.as_mut();
            let ignored = rules.is_some_and(|rules| rules.is_ignored(&path, directory));
            if !directory {
                if ignored == self.only_ignored {
                    self.found.push(path);
                }
                continue;
            }
            if ignored && !self.only_ignored {
                continue;
            }
            if self.only_ignored && !ignored {
                self.visit(&path)?;
                continue;
            }
            self.untracked_directory(&entry.path(), path)?;
        }
        Ok(())
    }

    fn untracked_directory(&mut self, at: &Path, path: String) -> CliResult<()> {
        if let Some(spec) = &self.selected.spec {
            let on = spec.on_directory(&path, self.selected.attributes);
            if !(on.matches || on.covers) || on.excluded {
                if on.leads || on.leads_down {
                    self.visit(&path)?;
                }
                return Ok(());
            }
        }
        if !self.skip_empty || has_any_file(at) {
            self.found.push(path + "/");
        }
        Ok(())
    }
}

fn has_any_file(dir: &Path) -> bool {
    fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let p = e.path();
        if p.is_dir() { has_any_file(&p) } else { true }
    })
}
