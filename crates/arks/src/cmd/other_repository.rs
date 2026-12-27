//! What arks starts to work in another repository: the shell of `submodule foreach`, its own
//! `fetch`, `merge` and `rebase` in a submodule, and the command of `for-each-repo`. The
//! environment may name the repository that the command itself works on, as in a hook; that
//! one does not count there.
//! Cite: <https://git-scm.com/docs/git-rev-parse> (`--local-env-vars`).

use crate::error::{CliError, CliResult};
use std::path::Path;
use std::process::Command;

/// The variables that `git rev-parse --local-env-vars` lists, in its order.
const LOCAL_TO_A_REPOSITORY: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    SETTINGS[0],
    SETTINGS[1],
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

/// Two of them are settings like `-c`, which count in the other repository too.
const SETTINGS: [&str; 2] = ["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"];

/// `rev-parse --local-env-vars`: what a hook has to unset before it works in another repository.
pub(crate) fn list_variables() {
    for name in LOCAL_TO_A_REPOSITORY {
        println!("{name}");
    }
}

/// `rev-parse --local-env-vars` in front of everything else, where it needs no repository.
/// Whether nothing else is asked for.
pub(crate) fn lists_variables_first(args: &mut &[String]) -> bool {
    let asked = args.iter().take_while(|a| *a == "--local-env-vars").count();
    (0..asked).for_each(|_| list_variables());
    *args = &args[asked..];
    asked > 0 && args.is_empty()
}

/// Start `program` in the submodule at `dir`. As in git, `GIT_DIR` keeps it there: it does not
/// go on in the superproject when the `.git` of the submodule goes away.
pub(crate) fn work_in_submodule<'a>(program: &'a mut Command, dir: &Path) -> &'a mut Command {
    without_the_named_repository(program)
        .env("GIT_DIR", ".git")
        .current_dir(dir)
}

/// Let `program` find its repository where it works, not in the environment.
pub(crate) fn without_the_named_repository(program: &mut Command) -> &mut Command {
    for name in LOCAL_TO_A_REPOSITORY {
        if !SETTINGS.contains(&name) {
            program.env_remove(name);
        }
    }
    if let Some(given) = crate::cmd::bridge::proc::config_parameters() {
        program.env("GIT_CONFIG_PARAMETERS", given);
    }
    program
}

/// Run the arks command `args` in the other repository at `dir`. It says itself what goes wrong.
pub(crate) fn run_in(dir: &Path, args: &[&str]) -> CliResult<()> {
    let mut arks = this_arks(args)?;
    finish(without_the_named_repository(&mut arks).current_dir(dir))
}

/// [`run_in`] for a submodule.
pub(crate) fn run_in_submodule(dir: &Path, args: &[&str]) -> CliResult<()> {
    let mut arks = this_arks(args)?;
    finish(work_in_submodule(&mut arks, dir))
}

/// This program, under the name that it was started with: `git` or `arks`.
fn this_arks(args: &[&str]) -> CliResult<Command> {
    let mut arks = Command::new(std::env::current_exe()?);
    let name = std::env::args_os().next();
    #[cfg(unix)]
    if let Some(name) = name {
        std::os::unix::process::CommandExt::arg0(&mut arks, name);
    }
    #[cfg(not(unix))]
    if let Ok(personality) = crate::factory::personality::resolve_personality(
        name.map(|name| name.to_string_lossy().into_owned())
            .as_deref(),
    ) {
        arks.env("ARKS_PERSONALITY", personality.as_str());
    }
    arks.args(args);
    Ok(arks)
}

fn finish(arks: &mut Command) -> CliResult<()> {
    use std::io::Write;
    std::io::stdout().flush()?;
    let status = arks.status()?;
    if status.success() {
        return Ok(());
    }
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    Err(CliError::Exit(code.unwrap_or(128), String::new()))
}
