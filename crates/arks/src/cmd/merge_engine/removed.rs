//! Paths that a merge result does not have.

use super::WorkOp;
use crate::cmd::start_directory::remove_empty_parents;
use crate::cmd::submodule_state::{any_below, remove_gitlink_dir};
use crate::error::CliResult;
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

/// Make the places free where `ops` write. The names `outside` of the sparse patterns are not
/// written; one that takes the place of a submodule leaves the list when a directory stays there.
pub(super) fn make_places(
    work: &Path,
    ops: &[WorkOp],
    keep: bool,
    before: &Index,
    outside: &mut HashSet<String>,
) -> CliResult<()> {
    use crate::cmd::submodule_state::{clear_place, give_place_to_file, leave_place_to_file};
    let submodules = crate::cmd::submodule_state::gitlink_paths(&before.entries);
    outside.retain(|path| !submodules.contains(path) || leave_place_to_file(work, path));
    let mut room = crate::cmd::replay_room::Room::new(work, |_: &str| false);
    for op in ops {
        let (path, is_link) = match op {
            WorkOp::Merged { path, .. }
            | WorkOp::ConflictText { path, .. }
            | WorkOp::Conflict { path, .. } => (path, false),
            WorkOp::Write { path, side, ours } if !(keep && *ours) => {
                let is_link = side.mode == 0o160000;
                match (is_link, submodules.contains(path)) {
                    // A file of the user would have been refused.
                    (true, false) => _ = clear_place(work, path),
                    (false, true) => give_place_to_file(work, path)?,
                    _ => {}
                }
                (path, is_link)
            }
            _ => continue,
        };
        room.make(path, is_link);
        crate::cmd::switch_tree::verify_no_symlink_ancestors(work, path)?;
    }
    Ok(())
}
