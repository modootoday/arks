//! What arks starts to work in another repository: the shell of `submodule foreach`, its own
//! `fetch`, `merge` and `rebase` in a submodule, and the command of `for-each-repo`. The
//! environment may name the repository that the command itself works on, as in a hook; that
//! one does not count there.
//! Cite: <https://git-scm.com/docs/git-rev-parse> (`--local-env-vars`).

use crate::error::{CliError, CliResult};
use std::path::Path;
use std::process::Command;

/// The variables of `git rev-parse --local-env-vars` that stay behind. The other two,
/// `GIT_CONFIG_PARAMETERS` and `GIT_CONFIG_COUNT`, are settings like `-c`: they count there
/// too.
const LOCAL_TO_A_REPOSITORY: [&str; 13] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// Start `program` in the other repository at `dir`.
pub(crate) fn work_in<'a>(program: &'a mut Command, dir: &Path) -> &'a mut Command {
    without_the_named_repository(program).current_dir(dir)
}

/// Let `program` find its repository where it works, not in the environment.
pub(crate) fn without_the_named_repository(program: &mut Command) -> &mut Command {
    for name in LOCAL_TO_A_REPOSITORY {
        program.env_remove(name);
    }
    if let Some(given) = crate::cmd::bridge::proc::config_parameters() {
        program.env("GIT_CONFIG_PARAMETERS", given);
    }
    program
}

/// Run the arks command `args` in the other repository at `dir`. It says itself what goes wrong.
pub(crate) fn run_in(dir: &Path, args: &[&str]) -> CliResult<()> {
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut arks = Command::new(std::env::current_exe()?);
    arks.args(args).env("ARKS_PERSONALITY", "git");
    let status = work_in(&mut arks, dir).status()?;
    if status.success() {
        return Ok(());
    }
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    Err(CliError::Exit(code.unwrap_or(128), String::new()))
}
