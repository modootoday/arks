//! The mark of a commit in a walk: `<`, `>`, `=`, `+` or `-`.
//!
//! Primary: <https://git-scm.com/docs/git-rev-list> (`--left-right`, `--cherry-mark`,
//! `--boundary`), <https://git-scm.com/docs/pretty-formats> (`%m`).

use super::revwalk::{RevOpts, Walked};

impl Walked {
    /// `%m`: every commit has one, also where no option asks for marks.
    pub(crate) fn mark(&self) -> char {
        match (self.boundary, self.same, self.side) {
            (true, ..) => '-',
            (_, true, _) => '=',
            (.., Some('<')) => '<',
            _ => '>',
        }
    }

    /// The mark in front of the id, where an option asks for it.
    pub(crate) fn shown_mark(&self, o: &RevOpts) -> Option<char> {
        if self.boundary || self.same || o.left_right {
            return Some(self.mark());
        }
        o.cherry_mark.then_some('+')
    }

    /// The commit in the lanes of `--graph`.
    pub(crate) fn graph_mark(&self, o: &RevOpts) -> char {
        match self.shown_mark(o) {
            Some('-') => 'o',
            Some('+') | None => '*',
            Some(mark) => mark,
        }
    }
}
