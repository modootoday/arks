//! Paths that a merge result does not have.

use super::WorkOp;
use crate::cmd::start_directory::remove_empty_parents;
use crate::cmd::submodule_state::{any_below, remove_gitlink_dir};
use arks_index::Index;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Remove the paths that leave, and give back the other operations. The directory of a submodule
/// of the index `before` goes only when it is empty.
pub(super) fn remove(work: &Path, ops: Vec<WorkOp>, before: &Index) -> Vec<WorkOp> {
    let (leaving, rest): (Vec<_>, Vec<_>) = ops
        .into_iter()
        .partition(|op| matches!(op, WorkOp::Remove(_)));
    let written: Vec<&String> = rest.iter().filter_map(path_written).collect();
    let submodules: HashSet<&str> = before
        .entries
        .iter()
        .filter(|e| e.mode == 0o160000)
        .map(|e| e.path.as_str())
        .collect();
    for op in &leaving {
        let WorkOp::Remove(path) = op else { continue };
        if !submodules.contains(path.as_str()) {
            let file = work.join(path);
            if fs::remove_file(&file).is_ok() {
                remove_empty_parents(work, &file);
            }
        } else if remove_gitlink_dir(work, path, any_below(path, written.iter().copied())) {
            remove_empty_parents(work, &work.join(path));
        }
    }
    rest
}

fn path_written(op: &WorkOp) -> Option<&String> {
    match op {
        WorkOp::Remove(_) => None,
        WorkOp::Write { path, .. }
        | WorkOp::Merged { path, .. }
        | WorkOp::ConflictText { path, .. }
        | WorkOp::Conflict { path, .. } => Some(path),
    }
}
