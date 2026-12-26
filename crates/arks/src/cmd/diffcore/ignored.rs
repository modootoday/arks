//! Changes that an option leaves out (`-w`, `-b`, `--ignore-blank-lines`, `-I` and the like).
//!
//! Primary: <https://git-scm.com/docs/diff-options>.

use super::emit::{is_funcname, pair_lines};
use super::options::DiffOptions;
use super::xdiff::{self, HunkOpts, Op};
use super::{Content, MODE_GITLINK, MODE_TREE, Pair};
use crate::error::CliResult;
use std::borrow::Cow;

/// The pairs that have something to show: a file is left out when all its changes are ones that
/// an option ignores (`-w`, `-b`, `--ignore-blank-lines`, `-I` and the like). `all` leaves every
/// pair in.
pub(super) fn left_over<'p>(
    c: &Content<'_>,
    o: &DiffOptions,
    pairs: &'p [Pair],
    all: bool,
) -> CliResult<Cow<'p, [Pair]>> {
    if all || !(o.line.ignore_blank_lines || o.line.compares_lines_loosely()) {
        return Ok(Cow::Borrowed(pairs));
    }
    let mut left = Vec::with_capacity(pairs.len());
    for p in pairs {
        if !all_changes_ignorable(c, o, p)? {
            left.push(p.clone());
        }
    }
    Ok(Cow::Owned(left))
}

fn all_changes_ignorable(c: &Content<'_>, o: &DiffOptions, p: &Pair) -> CliResult<bool> {
    let (Some(old), Some(new)) = (&p.old, &p.new) else {
        return Ok(false);
    };
    let other = [MODE_GITLINK, MODE_TREE].contains(&new.mode);
    if p.unmerged || p.is_rename_or_copy() || old.mode != new.mode || other {
        return Ok(false);
    }
    let (a, b, binary) = pair_lines(c, o, p)?;
    Ok(!binary && a != b && shown_counts(o, &a, &b) == (0, 0))
}

pub(super) fn hunk_options(o: &DiffOptions) -> HunkOpts {
    HunkOpts {
        context: o.context(),
        inter: o.inter_hunk,
        function_context: o.function_context,
    }
}

/// How many lines the patch adds and removes: those that are ignored count where another change
/// is near enough to show them.
pub(super) fn shown_counts(o: &DiffOptions, a: &[u8], b: &[u8]) -> (usize, usize) {
    if !o.line.ignore_blank_lines && o.line.ignore_regex.is_empty() {
        return xdiff::stat_counts(a, b, &o.line);
    }
    let (al, bl) = (xdiff::split_lines(a), xdiff::split_lines(b));
    let ops = xdiff::diff_lines(&al, &bl, &o.line);
    let ignorable = |s: usize, e: usize| run_ignorable(o, &ops, &al, &bl, s, e);
    let hunks = xdiff::hunks(&ops, &al, hunk_options(o), &ignorable, &is_funcname);
    let counts = hunks.iter().map(|h| xdiff::count(&ops[h.start..h.end]));
    counts.fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1))
}

pub(super) fn run_ignorable(
    o: &DiffOptions,
    ops: &[Op],
    al: &[&[u8]],
    bl: &[&[u8]],
    s: usize,
    e: usize,
) -> bool {
    if !o.line.ignore_blank_lines && o.line.ignore_regex.is_empty() {
        return false;
    }
    let pos = xdiff::positions(&ops[..e]);
    let changed = |i: usize| match (ops[i], pos[i]) {
        (Op::Del, (ai, _)) => Some(al[ai]),
        (Op::Ins, (_, bi)) => Some(bl[bi]),
        (Op::Eq, _) => None,
    };
    let lines = || (s..e).filter_map(changed);
    // One of the two has to cover the whole change.
    (o.line.ignore_blank_lines && lines().all(|line| o.line.is_blank(line)))
        || (!o.line.ignore_regex.is_empty() && lines().all(|line| o.line.is_ignored_text(line)))
}
