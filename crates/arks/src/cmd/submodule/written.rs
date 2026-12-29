//! How `submodule` changes `config` and `.gitmodules`.

use super::{Module, Super, cfg_set};
use crate::cmd::config::{Change, shared_config, then};
use crate::error::{CliError, CliResult};
use arks_config::ConfigFile;
use std::path::Path;

/// Changes the `config` of the repository or of a submodule. Under the lock of another process
/// nothing is written, and the error is git's first line with the exit code 255.
pub(super) fn edit_settings(file: &ConfigFile, f: impl FnOnce(&str) -> String) -> CliResult<()> {
    let change = Change::of_settings(file)?;
    let text = f(change.text());
    change.save_by_rename(&text, true)
}

/// Changes `.gitmodules` in the same way.
pub(super) fn edit_gitmodules(path: &Path, f: impl FnOnce(&str) -> String) -> CliResult<()> {
    let change = Change::of_named(&ConfigFile {
        path: path.to_path_buf(),
        shown: ".gitmodules".into(),
    })?;
    let text = f(change.text());
    change.save_by_rename(&text, true)
}

/// How git ends a command that could not set `submodule.<name>.<key>` in `.gitmodules`.
pub(super) fn not_in_gitmodules(why: CliError, section: &str, key: &str) -> CliError {
    let next = format!("warning: Could not update .gitmodules entry {section}.{key}");
    then(why, 1, &next)
}

/// Measured: git writes the resolved url, then `.gitmodules`, then that the submodule is active.
/// When `config` is locked, it says so and goes on.
pub(super) fn register_added(
    sp: &Super,
    module: &Module,
    path: &str,
    real: &str,
    given: &str,
) -> CliResult<()> {
    let sec = format!("submodule.{}", module.name);
    let config = shared_config(&sp.repo);
    let or_say = |written: CliResult<()>| match written {
        Err(CliError::Exit(255, why)) => {
            eprintln!("{why}");
            Ok(())
        }
        written => written,
    };
    or_say(edit_settings(&config, |t| cfg_set(t, &sec, "url", real)))?;
    // .gitmodules: path, url (as given), branch.
    edit_gitmodules(&sp.gitmodules_path(), |t| {
        let t = cfg_set(t, &sec, "path", path);
        let t = cfg_set(&t, &sec, "url", given);
        match &module.branch {
            Some(b) => cfg_set(&t, &sec, "branch", b),
            None => t,
        }
    })
    .map_err(|why| match not_in_gitmodules(why, &sec, "path") {
        CliError::Exit(1, words) => {
            let next = format!("fatal: Failed to register submodule '{path}'");
            CliError::Exit(128, format!("{words}\n{next}"))
        }
        other => other,
    })?;
    or_say(edit_settings(&config, |t| {
        cfg_set(t, &sec, "active", "true")
    }))
}
