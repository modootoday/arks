//! The names that a mail takes from one file and gives to another.
//!
//! Cite: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-apply>.

use crate::cmd::replay::PathDelta;
use arks_object::FilePatch;
use arks_oid::Oid;
use std::collections::{HashMap, HashSet};

/// Two files can change their names with each other: a name that another file gets is not removed.
pub(super) fn keep_taken(deltas: &mut Vec<PathDelta>) {
    let made = deltas.iter().filter(|delta| delta.tip.is_some());
    let made: HashSet<String> = made.map(|delta| delta.path.clone()).collect();
    deltas.retain(|delta| delta.tip.is_some() || !made.contains(&delta.path));
}

/// The errors for the names in `files` that a file of `head` keeps, and for a file that the mail
/// removes after another one got its name. With `merges` the merge looks at the first of the two.
pub(super) fn errors(
    head: &HashMap<String, Oid>,
    files: &[FilePatch],
    merges: bool,
) -> Option<String> {
    let moved = files.iter().filter(|file| file.old_path != file.new_path);
    let freed: HashSet<&String> = moved.filter_map(|file| file.old_path.as_ref()).collect();
    let mut given = HashSet::new();
    let mut errors = Vec::new();
    for file in files {
        match (&file.old_path, &file.new_path) {
            (Some(old), Some(new)) if old != new => {
                let is_kept = head.contains_key(new) && !freed.contains(new);
                if is_kept && head.contains_key(old) && !merges {
                    errors.push(format!("error: {new}: already exists in index"));
                }
                given.insert(new);
            }
            (Some(old), None) if given.contains(old) => {
                errors.push(format!("error: {old}: patch does not apply"));
            }
            _ => {}
        }
    }
    (!errors.is_empty()).then(|| errors.join("\n"))
}
