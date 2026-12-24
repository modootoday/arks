//! What the start of a rebase tells, and the way back when it is refused.

use crate::cmd::shared::abbrev_hex;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;

/// Nothing may have changed when a hook refuses the start: back to the branch or commit
/// where `rebase <upstream> <branch>` was called, if that was not `<branch>`, and the
/// edits that were set aside come back.
pub(super) fn go_back(repo: Repository, from: Option<String>, stashed: bool) -> CliResult<()> {
    drop(repo);
    if let Some(from) = from {
        let from = from.strip_prefix("refs/heads/").unwrap_or(&from).to_owned();
        crate::cmd::branch::checkout_inner(&["-q".into(), from])?;
    }
    if stashed {
        crate::cmd::stash::autostash_pop()?;
    }
    Ok(())
}

pub(super) fn tell_skipped(repo: &Repository, skipped: &[Oid]) {
    for c in skipped {
        eprintln!(
            "warning: skipped previously applied commit {}",
            abbrev_hex(repo, c, 7)
        );
    }
    if !skipped.is_empty() {
        eprintln!(
            "hint: use --reapply-cherry-picks to include skipped commits\nhint: Disable this message with \"git config advice.skippedCherryPicks false\""
        );
    }
}
