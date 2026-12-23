//! `git add` over an untracked repository in the work tree.
//!
//! It is recorded as the commit it has checked out, like a submodule, and its files are not
//! staged. A repository without a commit cannot be added.
//! Cite: <https://git-scm.com/docs/git-add> (`--no-warn-embedded-repo`) and
//! <https://git-scm.com/docs/gitsubmodules>.

use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

#[derive(Default)]
pub(super) struct Repositories {
    /// The entries that record them.
    pub(super) entries: Vec<IndexEntry>,
    /// The first one that has no commit, with the `/`.
    pub(super) without_commit: Option<String>,
}

impl Repositories {
    /// The paths as `--dry-run` and `--verbose` name them.
    pub(super) fn shown(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|e| format!("{}/", e.path))
            .collect()
    }
}

/// Take the untracked repositories, each listed with a `/` at its end, out of `paths`. With
/// `intent` (`-N`) the entry does not name a commit, so the repository needs none.
pub(super) fn entries(
    repo: &Repository,
    work: &Path,
    paths: &mut Vec<String>,
    warn: bool,
    intent: bool,
) -> CliResult<Repositories> {
    let mut found = Repositories::default();
    for path in paths.iter().filter(|p| p.ends_with('/')) {
        let dir = work.join(path);
        let commit = crate::cmd::submodule_state::open_submodule_repo(&dir)
            .and_then(|repository| repository.head_oid().ok());
        let commit = match (intent, commit) {
            // Like the entry of a file, which has no content yet.
            (true, _) => RawObject::new(ObjectKind::Blob, Vec::new()).oid(repo.object_format())?,
            (false, Some(commit)) => commit,
            (false, None) => {
                found.without_commit.get_or_insert_with(|| path.clone());
                continue;
            }
        };
        let path = path.trim_end_matches('/');
        if warn {
            eprintln!("warning: adding embedded git repository: {path}");
            if found.entries.is_empty() && wants_advice(repo) {
                eprintln!("{}", advice(path));
            }
        }
        let meta = fs::symlink_metadata(&dir)?;
        let mut entry = crate::cmd::working_tree::stat_entry(path, commit, &meta);
        entry.mode = 0o160000;
        if intent {
            entry.size = 0;
            entry.flags |= arks_index::CE_EXTENDED;
            entry.flags_extended = Some(super::add::INTENT_TO_ADD);
        }
        found.entries.push(entry);
    }
    paths.retain(|p| !p.ends_with('/'));
    Ok(found)
}

/// The end of an `add` that has met a repository without a commit. It `stops` there, or with
/// `--ignore-errors` has staged the rest.
pub(super) fn refuse(without_commit: Option<&str>, stops: bool) -> CliResult<()> {
    let Some(path) = without_commit else {
        return Ok(());
    };
    let why = format!("error: '{path}' does not have a commit checked out");
    Err(match stops {
        true => CliError::Exit(128, format!("{why}\nfatal: adding files failed")),
        false => CliError::Exit(1, why),
    })
}

fn wants_advice(repo: &Repository) -> bool {
    let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
    config.get_bool("advice.addembeddedrepo").unwrap_or(true)
}

fn advice(path: &str) -> String {
    format!(
        "hint: The outer repository records only a commit of this one, not its files, and a\n\
         hint: clone will not get them. For a submodule, use:\n\
         hint: \tgit submodule add <url> {path}\n\
         hint: To take it out of the index again, use:\n\
         hint: \tgit rm --cached {path}\n\
         hint: Disable this message with \"git config advice.addEmbeddedRepo false\""
    )
}
