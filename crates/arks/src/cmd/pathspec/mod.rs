//! Pathspecs: which tracked paths the path arguments of a command select.
//!
//! The rules come from gitglossary(7) "pathspec", gitignore(5) for the wildcards,
//! git(1) for the four `--*-pathspecs` options, and runs of stock git 2.43.0 and 2.56.1
//! where the manual is silent. Nothing here reads a file, the environment or a repository; the
//! caller passes these in ([`super::pathspec_args`] does so for a command).
//!
//! An argument selects a path in one of three ways ([`Found`]): it is the path, it is a
//! directory above it, or it has wildcards that match the whole path. A wildcard does not
//! select what lies below a directory it matches: `d?` does not select `dx/f`.
//!
//! An argument without wildcards selects no further path after the one that has its name.
//! That shows only without regard to case: of the files `F` and `f`, `:(icase)f` selects or
//! excludes the first (measured with `rm`, git 2.43.0 and 2.56.1). [`Selection`] keeps track
//! of it. With wildcards every match counts, as in 2.56.1: `s*r` selects `sar` also when
//! there is a file `s*r`. There 2.43.0 stopped at that file.

mod parse;
#[cfg(test)]
mod tests;
mod wildcard;

use super::attr::AttrValue;
use std::collections::BTreeMap;
use std::fmt;
use wildcard::Wildcard;

/// The options `--literal-pathspecs`, `--glob-pathspecs`, `--noglob-pathspecs` and
/// `--icase-pathspecs`, or their environment variables.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Settings {
    pub literal: bool,
    pub glob: bool,
    pub noglob: bool,
    pub icase: bool,
}

/// What a command selects from when all its arguments are exclusions (measured, git 2.43.0 and
/// 2.56.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Everything {
    /// The current directory: `rm`, `ls-files`, `grep`, `clean`.
    Directory,
    /// The whole work tree: `add`, `commit`, `checkout`, `restore`, `reset`, `stash push`.
    WorkTree,
}

/// Where the arguments are read from.
pub(crate) struct Place<'a> {
    pub everything: Everything,
    /// The current directory below the top of the work tree, `/` between the names;
    /// empty at the top.
    pub cwd: &'a str,
    /// The top of the work tree as an error message names it.
    pub top: &'a str,
    /// The part of an absolute path below the top; `None` for a path outside.
    pub below_top: &'a dyn Fn(&str) -> Option<String>,
}

/// What an entry of the index is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Submodule,
}

/// How an argument selects a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Found {
    /// It names a directory above the path.
    Below,
    /// Its wildcards match the path.
    Wildcard,
    /// It is the name of the path.
    Name,
}

/// The attributes of a path, asked for only by `:(attr:...)`.
pub(crate) type AttributesOf<'a> = dyn Fn(&str) -> BTreeMap<String, AttrValue> + 'a;

/// The text of a refusal, without `fatal: `.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathspecError(String);

impl fmt::Display for PathspecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The path arguments of one command, in their order.
#[derive(Debug, Clone)]
pub(crate) struct Pathspec {
    items: Vec<Item>,
}

/// One argument.
#[derive(Debug, Clone)]
struct Item {
    /// As typed, for messages.
    typed: String,
    /// The same argument for a command that runs at the top of the work tree.
    at_top: String,
    exclude: bool,
    /// The path below the top of the work tree; a trailing `/` asks for a directory, and
    /// the empty name is the top itself.
    name: String,
    /// The leading bytes of `name` that are compared as they are: the part of the current
    /// directory that the argument did not leave with `..`. It ends after a `/`.
    fixed: usize,
    icase: bool,
    /// Matches what follows the fixed part.
    wildcard: Option<Wildcard>,
    attributes: Vec<Requirement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Requirement {
    name: String,
    state: AttrValue,
}

impl Item {
    fn find(&self, path: &str, kind: Kind, attributes: &AttributesOf<'_>) -> Option<Found> {
        let found = self.find_name(path.as_bytes(), kind)?;
        if self.attributes.is_empty() {
            return Some(found);
        }
        let has = attributes(path);
        self.attributes
            .iter()
            .all(|r| has.get(&r.name).unwrap_or(&AttrValue::Unspecified) == &r.state)
            .then_some(found)
    }

    fn find_name(&self, path: &[u8], kind: Kind) -> Option<Found> {
        let (fixed, name) = self.name.as_bytes().split_at(self.fixed);
        let path = path.strip_prefix(fixed)?;
        if name.is_empty() {
            return Some(Found::Below);
        }
        let same = |a: &[u8], b: &[u8]| {
            if self.icase {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        let directory = name.strip_suffix(b"/").unwrap_or(name);
        if same(name, path) || (kind == Kind::Submodule && same(directory, path)) {
            return Some(Found::Name);
        }
        if path.get(directory.len()) == Some(&b'/') && same(directory, &path[..directory.len()]) {
            return Some(Found::Below);
        }
        self.wildcard
            .as_ref()
            .is_some_and(|w| w.matches(path))
            .then_some(Found::Wildcard)
    }
}

impl Pathspec {
    /// Read the arguments. A command without any argument does not come here: the
    /// commands differ in what that means.
    pub(crate) fn parse(
        args: &[String],
        place: &Place<'_>,
        settings: &Settings,
    ) -> Result<Pathspec, PathspecError> {
        parse::pathspec(args, place, settings)
    }

    /// Whether `path` is selected when every match counts, also after the name of an argument
    /// was found.
    pub(crate) fn matches(&self, path: &str, kind: Kind, attributes: &AttributesOf<'_>) -> bool {
        let any = |exclude| {
            let mut items = self.items.iter().filter(|item| item.exclude == exclude);
            items.any(|item| item.find(path, kind, attributes).is_some())
        };
        any(false) && !any(true)
    }

    /// Begin to choose among the paths of an index.
    pub(crate) fn selection(self) -> Selection {
        Selection {
            seen: vec![None; self.items.len()],
            items: self.items,
        }
    }
}

/// The choice among the paths of an index, with what each argument has found so far.
pub(crate) struct Selection {
    items: Vec<Item>,
    /// For each argument the last of [`Found`] that applied to a path.
    seen: Vec<Option<Found>>,
}

impl Selection {
    /// Whether `path` is selected. To be called once for each path, in the order of the
    /// index.
    pub(crate) fn take(&mut self, path: &str, kind: Kind, attributes: &AttributesOf<'_>) -> bool {
        self.find(false, path, kind, attributes) && !self.find(true, path, kind, attributes)
    }

    /// Whether an argument that selects, or one that excludes, applies to `path`.
    fn find(
        &mut self,
        exclude: bool,
        path: &str,
        kind: Kind,
        attributes: &AttributesOf<'_>,
    ) -> bool {
        let mut any = false;
        for (item, seen) in self.items.iter().zip(&mut self.seen) {
            let done = item.wildcard.is_none() && *seen == Some(Found::Name);
            if item.exclude != exclude || done {
                continue;
            }
            let found = item.find(path, kind, attributes);
            any |= found.is_some();
            *seen = found.max(*seen);
        }
        any
    }

    /// Count an argument that has found nothing as one that has found something when `there`
    /// says so of its name, a path below the top of the work tree.
    pub(crate) fn accept(&mut self, there: impl Fn(&str) -> bool) {
        for (item, seen) in self.items.iter().zip(&mut self.seen) {
            if seen.is_none() && !item.exclude && there(&item.name) {
                *seen = Some(Found::Below);
            }
        }
    }

    /// The arguments that have found nothing, as a message of stock git lists them: an exclusion
    /// only when no argument found anything. They are written for a command at the top of the
    /// work tree, `:(icase,prefix:2)d/x` for `:(icase)x` in `d`: that is what `git stash`
    /// 2.56.1 prints.
    pub(crate) fn without_a_path(&self) -> Vec<&str> {
        let all = self.items.iter().zip(&self.seen);
        let nothing = all
            .clone()
            .all(|(item, seen)| item.exclude || seen.is_none());
        all.filter(|(item, seen)| seen.is_none() && (nothing || !item.exclude))
            .map(|(item, _)| item.at_top.as_str())
            .collect()
    }

    /// The arguments as typed (`.` when there are only exclusions), with what each found
    /// before the exclusions; `Below` when it found paths in a directory and no others. An
    /// exclusion is in the list, with nothing found, only when no argument found anything:
    /// stock git then names it in its message as well.
    pub(crate) fn outcomes(&self) -> impl Iterator<Item = (&str, Option<Found>)> {
        let all = self.items.iter().zip(&self.seen);
        let nothing = all
            .clone()
            .all(|(item, seen)| item.exclude || seen.is_none());
        all.filter(move |(item, _)| nothing || !item.exclude)
            .map(|(item, seen)| (item.typed.as_str(), *seen))
    }
}
