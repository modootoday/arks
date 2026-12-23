//! What the long status says about a cherry-pick or revert in progress.

use crate::error::CliResult;
use std::io::Write;

/// The commit `c` has stopped.
pub(super) fn one(
    out: &mut impl Write,
    doing: &str,
    command: &str,
    c: &str,
    fixed: bool,
) -> CliResult<()> {
    writeln!(out, "You are currently {doing} commit {c}.")?;
    let first = if fixed {
        "all conflicts fixed:"
    } else {
        "fix conflicts and"
    };
    writeln!(out, "  ({first} run \"git {command} --continue\")")?;
    skip_or_abort(out, command)
}

/// None has stopped, the rest of a list waits.
pub(super) fn list(out: &mut impl Write, what: &str, command: &str) -> CliResult<()> {
    writeln!(out, "{what} currently in progress.")?;
    writeln!(out, "  (run \"git {command} --continue\" to continue)")?;
    skip_or_abort(out, command)
}

fn skip_or_abort(out: &mut impl Write, command: &str) -> CliResult<()> {
    writeln!(out, "  (use \"git {command} --skip\" to skip this patch)")?;
    writeln!(
        out,
        "  (use \"git {command} --abort\" to cancel the {command} operation)"
    )?;
    Ok(writeln!(out)?)
}
