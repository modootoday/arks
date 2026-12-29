//! What the `diff` attribute says about the files of a diff: binary or not, and the program that
//! makes text of one. Git behaviour: gitattributes(5)
//! <https://git-scm.com/docs/gitattributes#_generating_diff_text>.

use super::{Content, Pair, Side, xdiff};

impl Content<'_> {
    /// Whether `path` is shown as binary: its attributes decide, else the content.
    pub(crate) fn is_binary(&self, path: &str, contents: &[&[u8]]) -> bool {
        let by_content = || contents.iter().any(|content| xdiff::is_binary(content));
        self.kinds.binary(path).unwrap_or_else(by_content)
    }

    /// Whether a side of `pair` is binary, each by the attributes of its own path.
    pub(crate) fn pair_is_binary(&self, pair: &Pair, old: &[u8], new: &[u8]) -> bool {
        let is_binary = |side: &Option<Side>, content: &[u8]| {
            side.as_ref()
                .is_some_and(|side| self.is_binary(&side.path, &[content]))
        };
        is_binary(&pair.old, old) || is_binary(&pair.new, new)
    }

    /// The program that makes text of `path`, if its driver names one.
    pub(crate) fn textconv_of(&self, path: &str) -> Option<String> {
        self.kinds.driver(path).textconv
    }
}
