//! Which paths `clean` deletes.
//!
//! An untracked directory goes as a whole, with everything in it, when the arguments select
//! it and nothing that is selected in it has to stay. Otherwise what goes in it is listed one
//! by one. Primary: git-clean(1), <https://git-scm.com/docs/git-clean>. The manual says
//! little about patterns and exclusions; those rules come from runs of git 2.43.0 and 2.56.1.

use super::{Entry, Kind, everything, holds_repository};
use crate::cmd::ignore::Ignore;
use crate::cmd::mail::plain_io;
use crate::cmd::pathspec::{AttributesOf, Kind as PathKind, OnDirectory, Pathspec};
use crate::error::CliResult;
use arks_index::IndexEntry;
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The options that select paths.
pub(crate) struct Selection<'a> {
    pub(crate) work: &'a Path,
    /// What an ignored file is; with `-x` only the `-e` patterns.
    pub(crate) rules: Ignore,
    /// `-X`: delete the ignored files and nothing else. Otherwise they stay.
    pub(crate) only_ignored: bool,
    /// `-d`, or any pathspec: untracked directories are deleted.
    pub(crate) directories: bool,
    /// `-ff`: nested repositories are deleted too.
    pub(crate) nested_repositories: bool,
    /// `core.ignoreCase`: a file or directory is tracked when the index has its name in any case.
    pub(crate) ignore_case: bool,
    /// The path arguments and the attributes they ask for; everything without them.
    pub(crate) paths: Option<(&'a Pathspec, &'a AttributesOf<'a>)>,
}

/// What was found for a path, or for all that is in a directory.
#[derive(Default)]
struct Found {
    /// Something ignored is selected.
    ignored: bool,
    /// Something is selected that is not ignored.
    plain: bool,
    /// The same, without the repositories that do not keep the directory they are in.
    plain_file: bool,
    /// It is a repository of its own that no argument names; one only leads into it.
    unnamed_repository: bool,
    /// It is a repository of its own that stays because `-f` was given once.
    skipped_repository: bool,
    /// Something is selected that is not such a repository.
    named: bool,
    /// There is a directory in it of which nothing is selected, and nothing beside it that is
    /// and that can go.
    only_others: bool,
    entries: Vec<Entry>,
}

impl Found {
    fn kind(ignored: bool) -> Self {
        Self {
            ignored,
            plain: !ignored,
            plain_file: !ignored,
            ..Self::default()
        }
    }

    fn with(mut self, entry: Option<Entry>) -> Self {
        self.entries.extend(entry);
        self
    }
}

/// The index, as `clean` asks about it.
struct Tracked<'a> {
    ignore_case: bool,
    /// The paths as the index has them.
    exact: HashSet<&'a str>,
    paths: HashSet<Cow<'a, str>>,
    directories: HashSet<Cow<'a, str>>,
    submodules: HashSet<Cow<'a, str>>,
}

impl<'a> Tracked<'a> {
    fn new(entries: &'a [IndexEntry], ignore_case: bool) -> Self {
        let mut tracked = Self {
            ignore_case,
            exact: HashSet::new(),
            paths: HashSet::new(),
            directories: HashSet::new(),
            submodules: HashSet::new(),
        };
        for e in entries {
            let path = e.path.as_str();
            tracked.exact.insert(path);
            tracked.paths.insert(tracked.name(path));
            if e.mode == 0o160000 {
                tracked.submodules.insert(tracked.name(path));
            }
            let mut end = path.len();
            while let Some(i) = path[..end].rfind('/') {
                if !tracked.directories.insert(tracked.name(&path[..i])) {
                    break;
                }
                end = i;
            }
        }
        tracked
    }

    /// `path` as it is compared. Only the letters of ASCII have two cases, as in git 2.43.0 and
    /// 2.56.1.
    fn name<'p>(&self, path: &'p str) -> Cow<'p, str> {
        match self.ignore_case {
            true => path.to_ascii_lowercase().into(),
            false => path.into(),
        }
    }

    fn has_file(&self, path: &str) -> bool {
        self.paths.contains(&self.name(path))
    }

    /// Whether something in `directory` is tracked.
    fn has_directory(&self, directory: &str) -> bool {
        self.directories.contains(&self.name(directory))
    }

    fn has_submodule(&self, directory: &str) -> bool {
        self.submodules.contains(&self.name(directory))
    }
}

impl Selection<'_> {
    /// The paths to delete, sorted by name.
    pub(crate) fn entries(mut self, index: &[IndexEntry]) -> CliResult<Vec<Entry>> {
        let tracked = Tracked::new(index, self.ignore_case);
        self.warn_about_start(&tracked);
        let mut entries = self.visit(&tracked, self.work, "", false).entries;
        self.rules.check()?;
        entries.sort_by_cached_key(|e| e.name(self.work));
        Ok(entries)
    }

    /// Git begins in the directory that all arguments lie in, and says so when it cannot be
    /// opened. It says nothing when already its first name is no directory, and nothing for
    /// a directory in an ignored one without tracked files.
    fn warn_about_start(&mut self, tracked: &Tracked<'_>) {
        let Some(start) = self
            .paths
            .and_then(|(spec, _)| spec.start().strip_suffix('/'))
        else {
            return;
        };
        let above = |i: usize| &start[..i];
        let mut parents = start.match_indices('/').map(|(i, _)| above(i));
        let first = start.split('/').next().unwrap_or(start);
        if !self.work.join(first).is_dir()
            || (self.work.join(start).exists() && self.rules.is_ignored(start, true))
            || parents
                .any(|parent| !tracked.has_directory(parent) && self.rules.is_ignored(parent, true))
        {
            return;
        }
        if let Err(e) = fs::read_dir(self.work.join(start)) {
            eprintln!(
                "warning: could not open directory '{start}/': {}",
                plain_io(&e)
            );
        }
    }

    fn selects(&self, file: &str) -> bool {
        self.paths
            .is_none_or(|(spec, attributes)| spec.matches(file, PathKind::File, attributes))
    }

    fn on(&self, directory: &str) -> OnDirectory {
        match self.paths {
            Some((spec, attributes)) => spec.on_directory(directory, attributes),
            None => OnDirectory::covered(),
        }
    }

    /// Decide about the paths in the directory `rel`; `ignored` when a rule
    /// excludes the directory.
    fn visit(&mut self, tracked: &Tracked<'_>, path: &Path, rel: &str, ignored: bool) -> Found {
        let mut found = Found::default();
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(e) => {
                eprintln!(
                    "warning: could not open directory '{rel}/': {}",
                    plain_io(&e)
                );
                return found;
            }
        };
        let (mut any, mut beside, mut others) = (false, false, false);
        for entry in entries {
            let Ok((name, kind)) = entry.and_then(|e| Ok((e.file_name(), e.file_type()?))) else {
                continue;
            };
            if name == ".git" {
                continue;
            }
            let path = path.join(&name);
            let name = name.to_string_lossy();
            let rel = if rel.is_empty() {
                name.into_owned()
            } else {
                format!("{rel}/{name}")
            };
            let ignored = ignored || self.rules.is_ignored(&rel, kind.is_dir());
            let one = if kind.is_dir() {
                let one = self.visit_directory(tracked, path, &rel, ignored);
                others |= one.is_none();
                one.unwrap_or_default()
            } else if tracked.has_file(&rel) || !self.selects(&rel) {
                continue;
            } else if !kind.is_file() && !kind.is_symlink() {
                // Git does not list a socket or a pipe by itself.
                continue;
            } else {
                let goes = ignored == self.only_ignored;
                Found::kind(ignored).with(goes.then(|| Entry::new(path, Kind::File)))
            };
            let named = one.ignored || (one.plain && !one.unnamed_repository);
            any |= named;
            beside |= named && !one.skipped_repository;
            found.ignored |= one.ignored;
            found.plain |= one.plain;
            found.plain_file |= one.plain_file;
            found.entries.extend(one.entries);
        }
        found.named = any;
        found.only_others = others && !beside;
        found
    }

    /// What goes in the directory `path`; `None` when nothing in it is selected.
    fn visit_directory(
        &mut self,
        tracked: &Tracked<'_>,
        path: PathBuf,
        rel: &str,
        ignored: bool,
    ) -> Option<Found> {
        if tracked.has_submodule(rel) {
            return None;
        }
        let on = self.on(rel);
        let holds_tracked = tracked.has_directory(rel);
        // With `-X` an ignored directory goes as a whole also when it is above the current one,
        // whatever the argument names, and when the argument only begins like it: `r2` takes
        // the directory `r`, and `r` takes `r2` (git 2.43.0 and 2.56.1).
        let whole = ignored && self.only_ignored && !holds_tracked;
        let leads =
            on.leads || (on.leads_down && (holds_tracked || whole)) || (on.begins_alike && whole);
        let selected = on.matches || on.covers || leads;
        // What only an exclusion names is looked at too when it is ignored; see `-X` below.
        if !selected && !(on.exclusion && (ignored || holds_tracked)) {
            return None;
        }
        let mut found;
        if holds_tracked {
            found = self.visit(tracked, &path, rel, ignored);
        } else {
            // A directory in the place of a tracked file does not go as a whole. A name in
            // another case is no such place.
            let may_go = self.directories && !tracked.exact.contains(rel);
            let whole = |kind| may_go.then(|| Entry::new(path.clone(), kind));
            let takes = on.matches || (on.covers && !on.leads);
            if holds_repository(&path) {
                let goes = self.nested_repositories
                    && ignored == self.only_ignored
                    && (ignored || (takes && !on.excluded));
                let mut found = Found::kind(ignored);
                found.unnamed_repository = !takes;
                found.skipped_repository = !self.nested_repositories;
                // With `-X` a repository that an argument selects keeps the directory it is in,
                // but only with `-ff`. Otherwise the directory goes and the repository is
                // skipped there.
                found.plain_file = !ignored
                    && self.nested_repositories
                    && !found.unnamed_repository
                    && !on.excluded;
                return Some(found.with(match goes {
                    true => whole(Kind::Repository),
                    false => None,
                }));
            }
            if ignored {
                // With `-X` it goes when an argument names something in it, or an exclusion.
                return Some(Found::kind(true).with(match self.only_ignored {
                    true => whole(everything(&path, self.nested_repositories)),
                    false => None,
                }));
            }
            if !self.directories && !self.only_ignored {
                return None;
            }
            if on.excluded {
                return Some(Found::default());
            }
            found = self.visit(tracked, &path, rel, ignored);
            let stays = match self.only_ignored {
                true => found.plain_file,
                false => found.ignored,
            };
            let takes = (on.covers && !on.leads) || (on.matches && !found.only_others);
            if takes && !stays {
                found.plain |= !found.ignored;
                found.plain_file |= !found.ignored;
                if self.only_ignored == found.ignored {
                    found.entries.clear();
                    found = found.with(whole(everything(&path, self.nested_repositories)));
                }
            } else if !takes && !found.named && found.entries.is_empty() {
                // With no more than repositories that no argument names, it counts as a
                // directory of which nothing is selected.
                return None;
            }
        }
        (found.ignored || found.plain).then_some(found)
    }
}
