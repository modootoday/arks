//! The diffstat and the patch of a message, from the diff code all commands share.
//!
//! Primary: <https://git-scm.com/docs/git-format-patch>.

use crate::cmd::diffcore::options::{Args, DiffOptions, StatOpts};
use crate::cmd::diffcore::{self, Content, emit};
use crate::cmd::opt_parse::{Item, Parsed};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;

/// The width of the diffstat in a mail.
const STAT_WIDTH: usize = 72;

/// What to write about a change.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    /// The diffstat and the `--summary` lines.
    Stat,
    /// The patch; `binary`: with the contents of binary files.
    Patch { binary: bool },
}

/// The options on the command line that `git diff` has as well, in their order.
pub(super) fn options_of_diff(p: &Parsed) -> Vec<String> {
    let option = |item: &Item| {
        let Item::Opt { key, val, neg } = item else {
            return None;
        };
        match (*key, neg) {
            ("full-index", false) => Some("--full-index".into()),
            ("full-index", true) => Some("--no-full-index".into()),
            ("find-renames", _) => Some(format!("-M{}", val.as_deref().unwrap_or_default())),
            ("no-renames", _) => Some("--no-renames".into()),
            _ => None,
        }
    };
    p.items.iter().filter_map(option).collect()
}

/// `part` of the change from the tree `old` to the tree `new`, as bytes: a file in the patch
/// need not be UTF-8. `given` are those of [`options_of_diff`].
pub(super) fn change_text(
    repo: &Repository,
    old: Option<&Oid>,
    new: &Oid,
    part: Part,
    given: &[String],
) -> CliResult<Vec<u8>> {
    // The user's settings for finding the change; those for its look, such as `diff.noPrefix`
    // or `diff.submodule`, would keep `git am` from reading it.
    let mut set = DiffOptions::default();
    crate::cmd::diff_cmd::porcelain_defaults(Some(repo), &mut set)?;
    let mut o = DiffOptions {
        detect: set.detect,
        rename_limit: set.rename_limit,
        context: set.context,
        line: set.line,
        color: Some(false),
        ..Default::default()
    };
    let mut given = Args::new(given);
    while given.i < given.v.len() {
        o.take(&mut given)?;
        given.i += 1;
    }
    match part {
        Part::Stat => {
            (o.stat, o.summary) = (true, true);
            o.stat_opts = StatOpts {
                width: Some(STAT_WIDTH),
                ..Default::default()
            };
        }
        Part::Patch { binary } => (o.patch, o.binary) = (true, binary),
    }
    o.finish()?;
    let content = Content::new(repo);
    let mut pairs = diffcore::tree_pairs(repo, old, Some(new), true, false, &[])?;
    diffcore::transform(&content, &o, &mut pairs)?;
    let mut text = Vec::new();
    emit::emit(&mut text, &content, &o, Default::default(), &pairs)?;
    Ok(text)
}
