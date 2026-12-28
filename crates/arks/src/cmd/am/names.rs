//! The names that a mail takes from one file and gives to another.
//!
//! Cite: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-apply>.

use crate::cmd::replay::PathDelta;
use std::collections::HashSet;

/// Two files can change their names with each other: a name that another file gets is not removed.
pub(super) fn keep_taken(deltas: &mut Vec<PathDelta>) {
    let made = deltas.iter().filter(|delta| delta.tip.is_some());
    let made: HashSet<String> = made.map(|delta| delta.path.clone()).collect();
    deltas.retain(|delta| delta.tip.is_some() || !made.contains(&delta.path));
}
