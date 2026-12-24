//! Names in the output of a diff.
//!
//! Primary: <https://git-scm.com/docs/diff-format>.

/// A name in a `---` or `+++` line: a tab ends one with a space, so that `patch` and `git
/// apply` read all of it.
pub(super) fn ended(name: &str) -> String {
    let tab = if name.contains(' ') { "\t" } else { "" };
    format!("{name}{tab}")
}
