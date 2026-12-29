//! What `add` would take from a workspace directory, for `sandbox commit`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md`, `arks sandbox commit`.

use super::{colocated, ws_directory};
use crate::cmd::attr::EolConfig;
use crate::cmd::ignore::Ignore;
use crate::error::{CliError, CliResult};
use arks_kinetic::{InMemoryWorkspace, OverlayEdit, WorkspaceRecord};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(super) struct AddRules {
    root: PathBuf,
    line_ends: EolConfig,
    ignore: Ignore,
    /// The files of the index, or of the parent commit without an index, and those that
    /// `ws exec` or `sandbox write` was given by name.
    tracked: BTreeSet<String>,
}

impl AddRules {
    pub(super) fn new<'a>(
        repo: &Repository,
        id: &str,
        root: &Path,
        in_parent: impl Iterator<Item = &'a String>,
        overlay: Option<&InMemoryWorkspace>,
    ) -> CliResult<Self> {
        let mut tracked: BTreeSet<String> = match ws_directory::entries(repo, id)? {
            Some(entries) => entries.into_iter().map(|entry| entry.path).collect(),
            None => in_parent.cloned().collect(),
        };
        let edits = overlay.into_iter().flat_map(|mem| &mem.overlay);
        let written = edits.filter(|(_, edit)| **edit != OverlayEdit::Delete);
        tracked.extend(written.map(|(path, _)| path.clone()));
        // The settings that `add` has in the directory.
        let own = colocated::linked_worktree_admin_dir(repo, id);
        let settings = match own.exists() {
            true => own,
            false => repo.git_dir().to_path_buf(),
        };
        Ok(Self {
            root: root.to_path_buf(),
            line_ends: EolConfig::load(&settings),
            ignore: Ignore::new(root),
            tracked,
        })
    }

    /// Whether `.gitignore` keeps the file or the directory `path` out of the commit. It does not
    /// for a tracked file, nor for a directory with one.
    pub(super) fn leave_out(&mut self, path: &str, is_dir: bool) -> bool {
        let below = format!("{path}/");
        let mut after = self.tracked.range(below.clone()..);
        if self.tracked.contains(path)
            || is_dir && after.next().is_some_and(|next| next.starts_with(&below))
        {
            return false;
        }
        let rule = self.ignore.matching_with_parents(path, is_dir);
        rule.is_some_and(|rule| rule.excluded)
    }

    /// The content `bytes` of the file `path` with the line ends that `add` stores. `old` is the
    /// blob of the parent commit.
    pub(super) fn stored(
        &self,
        repo: &Repository,
        path: &str,
        old: Option<&Oid>,
        bytes: Vec<u8>,
    ) -> Vec<u8> {
        let (root, ends) = (&self.root, &self.line_ends);
        let stored = ends.normalize_checkin_eol_for_entry(repo, root, path, old, &bytes);
        stored.into_owned()
    }

    /// The error when rules could not be read. To be asked before anything is committed.
    pub(super) fn check(&self) -> CliResult<()> {
        self.ignore.check()
    }
}

/// `sandbox write` gives the name `path` of a file in the directory `root`. When its commit would
/// leave the file out, the workspace gets the record of writes that `ws exec` makes.
pub(crate) fn note_written(
    repo: &Repository,
    rec: &mut WorkspaceRecord,
    path: &str,
) -> CliResult<()> {
    let (None, Some(root)) = (&rec.in_memory, rec.directory()) else {
        return Ok(());
    };
    let id = &rec.workspace_id;
    let rule = Ignore::new(root).matching_with_parents(path, false);
    if !rule.is_some_and(|rule| rule.excluded) {
        return Ok(());
    }
    let base = match ws_directory::head(repo, id) {
        Some(head) => head,
        None => Oid::from_hex(&rec.current_commit_oid)?,
    };
    let mem = InMemoryWorkspace::spawn(repo, id, base);
    rec.in_memory = Some(mem.map_err(|e| CliError::Msg(e.to_string()))?);
    Ok(())
}
