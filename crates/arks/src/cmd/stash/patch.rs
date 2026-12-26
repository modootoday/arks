//! `stash -p`: ask about each part of the changes.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`--patch`).

use super::{PushOpts, lock};
use crate::cmd::interactive_patch::cmd_stash_patch;
use crate::cmd::opt_parse::Parsed;
use crate::error::CliResult;
use crate::util::open_repo;

pub(super) fn stash_patch(o: &PushOpts, p: &Parsed) -> CliResult<()> {
    // git looks for a lock before it asks, and holds none while it asks.
    drop(lock::hold(&open_repo()?, o.refused())?);
    let mut a = vec!["-p".to_string()];
    if let Some(m) = p.value("message") {
        a.extend(["-m".to_string(), m]);
    }
    if p.on("quiet") {
        a.push("-q".to_string());
    }
    a.push("--".to_string());
    a.extend(p.args());
    a.extend(p.after_dashdash());
    cmd_stash_patch(&a)
}
