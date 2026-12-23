//! What `filter.<name>.required` asks of a clean filter (gitattributes(5),
//! "filter").

use crate::error::{CliError, CliResult};

/// `filtered`, the outcome of the clean filter `name` for `rel`. A required
/// filter has to have a command, and that has to work: otherwise the command
/// ends with 128, as in Git.
///
/// Not yet as in Git: a filter that is not required and fails ends the command
/// too, where Git reports it and takes the unfiltered content; and the program
/// of `filter.<name>.process` is not run.
pub(super) fn check(
    config: &arks_config::ConfigSet,
    name: &str,
    rel: &str,
    filtered: impl FnOnce() -> CliResult<Option<Vec<u8>>>,
) -> CliResult<Option<Vec<u8>>> {
    let value = config.get(&format!("filter.{name}.required"));
    if !arks_remote::filter_required(name, value.as_deref())? {
        return filtered();
    }
    match filtered() {
        Ok(Some(content)) => return Ok(Some(content)),
        Ok(None) => {
            let process = config.get(&format!("filter.{name}.process"));
            if process.is_some_and(|program| !program.is_empty()) {
                eprintln!("error: arks does not run process filters yet (filter.{name}.process)");
            }
        }
        Err(e) => eprintln!("error: {e}"),
    }
    Err(CliError::fatal(format!(
        "{rel}: clean filter '{name}' failed"
    )))
}

/// The file that holds the command of the filter.
pub(super) fn own_config(repo: &arks_repo::Repository) -> arks_config::ConfigSet {
    let mut config = arks_config::ConfigSet::new();
    let path = repo.git_dir().join("config");
    let _ = config.add_file(&path, arks_config::ConfigScope::Local);
    config
}
