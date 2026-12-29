//! Options of `checkout`, `restore` and `reset` for the paths and for `--patch`, and which of them
//! exclude each other.
//!
//! Primary: <https://git-scm.com/docs/git-checkout>, <https://git-scm.com/docs/git-restore> and
//! <https://git-scm.com/docs/git-reset>. The messages and their order are those of stock git
//! 2.43.0 and 2.56.1.

use super::opt_parse::{Parsed, read_pathspec_file};
use super::reset_head;
use super::unmerged_paths::check_options;
use crate::error::{CliError, CliResult};

const NUL_ALONE: &str = "the option '--pathspec-file-nul' requires '--pathspec-from-file'";
const FILE_AND_PATHS: &str =
    "'--pathspec-from-file' and pathspec arguments cannot be used together";
const FILE_AND_PATCH: &str = "options '--pathspec-from-file' and '--patch' cannot be used together";

/// The paths of the command line, or those that `--pathspec-from-file` names.
pub(super) fn pathspecs_from(p: &Parsed, paths: Vec<String>) -> CliResult<Vec<String>> {
    match p.value("pathspec-from-file") {
        Some(_) if !paths.is_empty() => Err(CliError::fatal(FILE_AND_PATHS)),
        Some(file) => read_pathspec_file(&file, p.on("pathspec-file-nul")),
        None if p.on("pathspec-file-nul") => Err(CliError::fatal(NUL_ALONE)),
        None => Ok(paths),
    }
}

/// Refuse what `checkout --patch` and `restore --patch` cannot do. `with_paths` tells that the
/// command line names paths, `from_tree` that it names a tree.
pub(super) fn check_patch(p: &Parsed, with_paths: bool, from_tree: bool) -> CliResult<()> {
    let from_file = p.value("pathspec-from-file").is_some();
    let side = p.on("ours") || p.on("theirs");
    let merge = p.on("merge") || p.value("conflict").is_some();
    let force = p.on("force");
    let why = if from_file && with_paths {
        FILE_AND_PATHS
    } else if p.on("overlay") {
        "options '-p' and '--overlay' cannot be used together"
    } else if from_file {
        FILE_AND_PATCH
    } else if p.on("pathspec-file-nul") {
        NUL_ALONE
    } else if force && !side && !merge {
        "'--force' cannot be used with updating paths"
    } else if p.on("ignore-unmerged") {
        "'--ignore-unmerged' cannot be used with updating paths"
    } else if merge && !side && !force {
        "options '--merge' and '--patch' cannot be used together"
    } else {
        return check_options(p, from_tree);
    };
    Err(CliError::fatal(why))
}

/// Refuse what `reset --patch` cannot do.
pub(super) fn check_reset_patch(p: &Parsed) -> CliResult<()> {
    let why = if p.value("pathspec-from-file").is_some() {
        FILE_AND_PATCH
    } else if p.on("pathspec-file-nul") {
        NUL_ALONE
    } else if reset_head::named_mode(p).is_some() {
        "options '--patch' and '--{hard,mixed,soft}' cannot be used together"
    } else {
        return Ok(());
    };
    Err(CliError::fatal(why))
}

/// `reset -N` changes the index alone, so no other mode goes with it.
pub(super) fn check_intent_to_add(p: &Parsed, mode: &str) -> CliResult<()> {
    if p.on("intent-to-add") && mode != "mixed" {
        return Err(CliError::fatal("the option '-N' requires '--mixed'"));
    }
    Ok(())
}
