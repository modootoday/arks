//! Which paths belong to a sparse checkout, as `info/sparse-checkout` says.
//!
//! Primary: <https://git-scm.com/docs/git-sparse-checkout> ("INTERNALS - CONE PATTERN SET",
//! "INTERNALS - NON-CONE PROBLEMS"). What happens with other lines in cone mode, and without a
//! readable file, is measured with git 2.43.0 and 2.56.1.

use crate::cmd::ignore::Ignore;
use crate::cmd::sparse_settings::{is_cone, is_sparse, pattern_file};
use arks_repo::Repository;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(crate) struct SparseRules {
    form: Form,
    /// `core.ignoreCase`: the names are compared in small letters.
    ignore_case: bool,
}

enum Form {
    /// Every line has the form that `sparse-checkout set` writes in cone mode.
    Cone(Cone),
    /// Lines in the syntax of gitignore(5).
    Patterns(Box<RefCell<Patterns>>),
}

/// Whole directories, and directories with their own files only.
#[derive(Default)]
pub(crate) struct Cone {
    /// `/*` without `!/*/`: nothing is outside.
    pub(crate) all: bool,
    /// Directories with all that is below them.
    pub(crate) whole: HashSet<String>,
    /// Directories with their own files only.
    pub(crate) direct: HashSet<String>,
}

struct Patterns {
    lines: Ignore,
    /// What is known of the directories.
    dirs: HashMap<String, bool>,
}

impl SparseRules {
    /// The rules of this work tree. `None` when it is not sparse, or when its patterns cannot be
    /// read: then no path is taken for one outside.
    pub(crate) fn of(repo: &Repository) -> Option<Self> {
        if !is_sparse(repo) {
            return None;
        }
        Some(Self::read(repo, &pattern_file(repo)?, is_cone(repo)))
    }

    pub(crate) fn read(repo: &Repository, text: &str, cone: bool) -> Self {
        let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
        Self::parse(text, cone, config.get_bool("core.ignoreCase") == Some(true))
    }

    fn parse(text: &str, cone: bool, ignore_case: bool) -> Self {
        let small = text.to_lowercase();
        let text = if ignore_case { &small } else { text };
        let patterns = || {
            let mut lines = Ignore::explicit(Path::new(""));
            lines.add_patterns(text);
            let dirs = HashMap::new();
            Form::Patterns(Box::new(RefCell::new(Patterns { lines, dirs })))
        };
        let form = cone.then(|| Cone::parse(text)).flatten();
        Self {
            form: form.map_or_else(patterns, Form::Cone),
            ignore_case,
        }
    }

    pub(crate) fn includes(&self, path: &str) -> bool {
        let small;
        let path = if self.ignore_case {
            small = path.to_lowercase();
            &small
        } else {
            path
        };
        match &self.form {
            Form::Cone(cone) => cone.includes(path),
            Form::Patterns(patterns) => patterns.borrow_mut().includes(path, false),
        }
    }

    /// Whether the entry `path` is inside, with what is at its place below `work`: a pattern that
    /// ends with `/` matches it when a directory is there (measured, git 2.43.0 and 2.56.1).
    pub(crate) fn includes_at(&self, work: &Path, path: &str) -> bool {
        match &self.form {
            Form::Patterns(patterns) if is_directory(work, path) => {
                let small = self.ignore_case.then(|| path.to_lowercase());
                patterns
                    .borrow_mut()
                    .includes(small.as_deref().unwrap_or(path), true)
            }
            _ => self.includes(path),
        }
    }

    pub(crate) fn cone(&self) -> Option<&Cone> {
        match &self.form {
            Form::Cone(cone) => Some(cone),
            Form::Patterns(_) => None,
        }
    }
}

pub(crate) fn is_directory(work: &Path, path: &str) -> bool {
    (work.join(path).symlink_metadata()).is_ok_and(|meta| meta.is_dir())
}

impl Patterns {
    /// The last line that matches the path decides; without one, its directory does.
    fn includes(&mut self, path: &str, is_dir: bool) -> bool {
        if let Some(found) = self.dirs.get(path).filter(|_| is_dir) {
            return *found;
        }
        let included = match self.lines.matching(path, is_dir) {
            Some(line) => line.excluded,
            None => (path.rsplit_once('/')).is_some_and(|(dir, _)| self.includes(dir, true)),
        };
        if is_dir {
            self.dirs.insert(path.to_string(), included);
        }
        included
    }
}

impl Cone {
    /// The whole directories, sorted.
    pub(crate) fn dirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> = self.whole.iter().cloned().collect();
        dirs.sort();
        dirs
    }

    /// `None` when a line has another form.
    pub(super) fn parse(text: &str) -> Option<Self> {
        let mut cone = Self::default();
        for given in text.lines() {
            let line = given.trim_end();
            match line {
                "" if given.trim_end_matches('\r').is_empty() => {}
                "/*" => cone.all = true,
                "!/*/" => cone.all = false,
                _ if line.starts_with('#') => {}
                _ => match line.strip_prefix("!/") {
                    // The files of a directory without its directories.
                    Some(rest) => {
                        let dir = plain_name(rest.strip_suffix("/*/")?)?;
                        cone.whole.remove(&dir).then_some(())?;
                        // Without a line for the directory above, nothing leads to this one.
                        let above = dir.rsplit_once('/').map(|(above, _)| above);
                        if above.is_none_or(|d| cone.whole.contains(d) || cone.direct.contains(d)) {
                            cone.direct.insert(dir);
                        }
                    }
                    None => {
                        let rest = line.strip_prefix('/')?;
                        cone.whole.insert(plain_name(rest.strip_suffix('/')?)?);
                    }
                },
            }
        }
        Some(cone)
    }

    fn includes(&self, path: &str) -> bool {
        let Some((dir, _)) = path.rsplit_once('/') else {
            return true;
        };
        let mut above = path.match_indices('/').map(|(end, _)| &path[..end]);
        self.all || self.direct.contains(dir) || above.any(|dir| self.whole.contains(dir))
    }
}

/// The name of a directory in a cone pattern; `None` when it is a glob or no plain path.
fn plain_name(pattern: &str) -> Option<String> {
    let mut name = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.push(chars.next().filter(|c| "\\*?[".contains(*c))?),
            '*' | '?' | '[' => return None,
            _ => name.push(c),
        }
    }
    (!name.is_empty() && !name.starts_with('/') && !name.ends_with('/')).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inside(text: &str) -> Vec<&'static str> {
        let rules = SparseRules::parse(text, true, false);
        let paths = ["top", "in/a", "in/sub/b", "out/c", "out/d/e"];
        paths.into_iter().filter(|p| rules.includes(p)).collect()
    }

    #[test]
    fn cone_lines_are_read_as_cone() {
        assert_eq!(inside("/*\n!/*/\n"), ["top"]);
        assert_eq!(inside("/*\n!/*/\n/in/\n"), ["top", "in/a", "in/sub/b"]);
        assert_eq!(inside("/*\n!/*/\n/out/\n!/out/*/\n"), ["top", "out/c"]);
        assert_eq!(inside("/*\n!/*/\n/out/d/\n"), ["top", "out/d/e"]);
        assert_eq!(inside("/*\n!/*/\n/out/d/\n!/out/d/*/\n"), ["top"]);
        // A line of blanks is no cone line, and matches nothing.
        assert!(inside(" \n").is_empty());
        assert_eq!(inside("/*\n").len(), 5);
    }

    #[test]
    fn other_lines_are_read_as_patterns() {
        assert_eq!(inside("in/\n"), ["in/a", "in/sub/b"]);
        assert_eq!(inside("/in\n"), ["in/a", "in/sub/b"]);
        assert_eq!(inside("top\n"), ["top"]);
        let below = "/*\n!/*/\n/out/\n!/out/d/\n";
        assert_eq!(inside(below), ["top", "out/c"]);
        assert_eq!(inside("//in/\n"), [""; 0]);
        assert_eq!(inside(" /in/\n"), [""; 0]);
        // The nearest name with a line for it decides.
        assert_eq!(inside("/out/c\n!out/\n"), ["out/c"]);
        assert_eq!(inside("[io]n/\n"), ["in/a", "in/sub/b"]);
    }

    #[test]
    fn small_and_capital_letters() {
        for cone in [true, false] {
            let text = "/*\n!/*/\n/IN/\n";
            assert!(SparseRules::parse(text, cone, true).includes("in/a"));
            assert!(!SparseRules::parse(text, cone, false).includes("in/a"));
        }
    }

    #[test]
    fn an_empty_file_is_not_a_missing_one() {
        assert_eq!(inside("# x\n"), ["top"]);
        assert!(!SparseRules::parse("", false, false).includes("top"));
    }
}
