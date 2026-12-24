//! The lines of the long status that say how things stand: no commit yet, nothing to commit.

use super::{StatusData, Untracked};
use crate::error::CliResult;
use std::io::Write;

/// There is no commit to compare with.
pub(super) fn no_commit(amend: bool) -> &'static str {
    if amend {
        "Initial commit"
    } else {
        "No commits yet"
    }
}

pub(super) fn last_line(out: &mut impl Write, d: &StatusData, mode: Untracked) -> CliResult<()> {
    if !d.staged.is_empty() && mode == Untracked::No {
        writeln!(
            out,
            "Untracked files not listed (use -u option to show untracked files)"
        )?;
    }
    if d.staged.is_empty() {
        if d.amend {
            writeln!(out, "No changes")?;
        } else if !d.unstaged.is_empty() || !d.unmerged.is_empty() {
            writeln!(
                out,
                "no changes added to commit (use \"git add\" and/or \"git commit -a\")"
            )?;
        } else if !d.untracked.is_empty() {
            writeln!(
                out,
                "nothing added to commit but untracked files present (use \"git add\" to track)"
            )?;
        } else if d.initial {
            writeln!(
                out,
                "nothing to commit (create/copy files and use \"git add\" to track)"
            )?;
        } else if mode == Untracked::No {
            writeln!(out, "nothing to commit (use -u to show untracked files)")?;
        } else {
            writeln!(out, "nothing to commit, working tree clean")?;
        }
    }
    Ok(())
}
