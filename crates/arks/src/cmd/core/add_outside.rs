//! What `add` leaves out in a sparse checkout.
//!
//! Primary: <https://git-scm.com/docs/git-add> (`--sparse`) and
//! <https://git-scm.com/docs/git-config> (`advice.updateSparsePath`). Which paths are named is
//! measured with git 2.43.0 and 2.56.1.

use crate::cmd::sparse_rules::SparseRules;
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;

/// A pathspec as it was given, and the paths that it selects.
pub(super) type Named<'a> = (&'a str, Box<dyn Fn(&str) -> bool + 'a>);

/// A pathspec that is a name from the top of the work tree.
pub(super) fn named(spec: &str, rel: String) -> Named<'_> {
    let below = format!("{rel}/");
    let selects = move |path: &str| rel.is_empty() || path == rel || path.starts_with(&below);
    (spec, Box::new(selects))
}

pub(super) struct Outside {
    /// `--sparse`: everything is added.
    all: bool,
    rules: Option<SparseRules>,
    has_advice: bool,
    refused: Vec<String>,
}

impl Outside {
    pub(super) fn of(repo: &arks_repo::Repository, all: bool) -> Self {
        let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
        Self {
            all,
            rules: SparseRules::of(repo),
            has_advice: config.get_bool("advice.updateSparsePath") != Some(false),
            refused: Vec::new(),
        }
    }

    fn has(&self, path: &str) -> bool {
        self.rules.as_ref().is_some_and(|r| !r.includes(path))
    }

    /// Take the entries and the new files outside of the sparse checkout from what is added.
    pub(super) fn leave_out(
        &mut self,
        entries: &[IndexEntry],
        named: &[Named<'_>],
        tracked: &mut Vec<usize>,
        new: &mut Vec<String>,
    ) {
        let is_whole = self.rules.is_none() && !entries.iter().any(IndexEntry::is_skip_worktree);
        if self.all || is_whole {
            return;
        }
        let is_out = |e: &IndexEntry| e.is_skip_worktree() || self.has(&e.path);
        let is_new = |path: &str| !crate::cmd::shared::index_contains_path(entries, path);
        let mut refused: Vec<String> = Vec::new();
        for (spec, selects) in named {
            let mut of = entries.iter().filter(|e| selects(&e.path)).peekable();
            let only_out = of.peek().is_some() && of.all(is_out);
            if only_out && !new.iter().any(|path| selects(path) && is_new(path)) {
                refused.push((*spec).to_string());
            }
        }
        tracked.retain(|&at| !is_out(&entries[at]));
        new.retain(|path| {
            let out = self.has(path);
            if out && is_new(path) {
                refused.push(path.trim_end_matches('/').to_string());
            }
            !out
        });
        refused.sort();
        refused.dedup();
        self.refused = refused;
    }

    /// The words of git-add(1) for paths that need `--sparse`; the others are added by now.
    pub(super) fn refuse(self) -> CliResult<()> {
        if self.refused.is_empty() {
            return Ok(());
        }
        let paths: Vec<&str> = self.refused.iter().map(String::as_str).collect();
        let mut words = crate::cmd::pathspec_args::sparse_path_message(&paths);
        if !self.has_advice {
            words.truncate(words.find("\nhint: ").unwrap_or(words.len()));
        }
        Err(CliError::Exit(1, words))
    }
}
