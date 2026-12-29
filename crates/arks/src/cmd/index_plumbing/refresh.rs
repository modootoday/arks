//! `update-index --refresh` and `--really-refresh`: the times of files whose content is the same.
//!
//! Cite: <https://git-scm.com/docs/git-update-index>, "Using --refresh".

use super::unread::Known;
use super::{CE_INTENT_TO_ADD, CE_SKIP_WORKTREE, Ui, entry_from_stat, has_ext};
use crate::cmd::attr::EolConfig;
use crate::cmd::shared::{TrustedModes, effective_file_mode};
use crate::cmd::submodule_state::open_submodule_repo;
use crate::cmd::switch_tree::worktree_clean;
use crate::error::CliResult;
use arks_index::{CE_VALID, IndexEntry};
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const SUBMODULE: u32 = 0o160000;

/// What the work tree has for an entry.
enum Found {
    Same,
    /// The same content with other times.
    Touched(IndexEntry),
    Missing,
    Other,
}

impl Ui<'_> {
    pub(super) fn refresh(&mut self, really: bool) -> CliResult<()> {
        let trusted = TrustedModes::of(self.repo);
        let eol_cfg = EolConfig::load(self.repo.common_dir());
        let mut lines = Vec::new();
        let mut unmerged = BTreeSet::new();
        for e in &mut self.index.entries {
            if e.stage() != 0 {
                if !self.st.unmerged && unmerged.insert(e.path.clone()) {
                    lines.push(format!("{}: needs merge\n", e.path));
                }
                continue;
            }
            let is_submodule = e.mode == SUBMODULE;
            let is_added = !has_ext(e, CE_INTENT_TO_ADD);
            // git writes such an entry again, also when it does not look at the file.
            self.st.changed |= is_added && !is_submodule && self.known.is_young(e);
            if has_ext(e, CE_SKIP_WORKTREE)
                || (!really && e.flags & CE_VALID != 0)
                || (is_submodule && self.st.ignore_submodules)
            {
                continue;
            }
            let found = if is_submodule {
                find_submodule(e, &self.work.join(&e.path))
            } else {
                find_file(self.repo, &self.work, &eol_cfg, self.known, trusted, e)
            };
            match found {
                Found::Same => continue,
                Found::Touched(fresh) => {
                    *e = fresh;
                    self.st.changed = true;
                    continue;
                }
                Found::Missing if self.st.ignore_missing => continue,
                Found::Missing => {}
                Found::Other if really => {
                    // The mark was wrong.
                    e.flags &= !CE_VALID;
                    self.st.changed = true;
                }
                Found::Other => {}
            }
            if !self.st.quiet {
                lines.push(format!("{}: needs update\n", e.path));
            }
        }
        // Options that follow do not change the result.
        self.st.needs_update |= !lines.is_empty();
        self.out.extend(lines);
        Ok(())
    }
}

/// A submodule is the same when it is at the commit of the entry or has none.
fn find_submodule(e: &IndexEntry, dir: &Path) -> Found {
    match fs::symlink_metadata(dir) {
        Err(_) => Found::Missing,
        Ok(meta) if !meta.is_dir() => Found::Other,
        Ok(_) => match open_submodule_repo(dir).and_then(|sub| sub.head_oid().ok()) {
            Some(head) if head != e.oid => Found::Other,
            _ => Found::Same,
        },
    }
}

fn find_file(
    repo: &Repository,
    work: &Path,
    eol_cfg: &EolConfig,
    known: Known,
    trusted: TrustedModes,
    e: &IndexEntry,
) -> Found {
    let Ok(meta) = fs::symlink_metadata(work.join(&e.path)) else {
        return Found::Missing;
    };
    if meta.is_dir() || has_ext(e, CE_INTENT_TO_ADD) {
        return Found::Other;
    }
    if known.is_unchanged(repo, e, &meta) {
        return Found::Same;
    }
    let mode = if meta.file_type().is_symlink() {
        0o120000
    } else {
        effective_file_mode(&meta, Some(e.mode), trusted, None)
    };
    // A file that cannot be read is not known to be the same.
    if mode != e.mode
        || !worktree_clean(repo, work, eol_cfg, known.records, &e.path, Some(e)).unwrap_or(false)
    {
        return Found::Other;
    }
    Found::Touched(IndexEntry {
        mode,
        flags: e.flags,
        flags_extended: e.flags_extended,
        ..entry_from_stat(&e.path, e.oid, &meta)
    })
}
