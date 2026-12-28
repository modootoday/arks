//! A SHA-1 and a SHA-256 repository exchange nothing: an object has another name in each.
//! The refusals of git, given before anything is written.

use crate::cmd::remote_local::LocalPush;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

fn name(repo: &Repository) -> &'static str {
    match repo.oid_kind() {
        arks_oid::OidKind::Sha1 => "sha1",
        arks_oid::OidKind::Sha256 => "sha256",
    }
}

/// `rev-parse --show-object-format=<mode>`. Without a second format git prints an empty
/// line for `compat` (measured: stock git 2.56.1; 2.43.0 refuses it).
///
/// Cite: https://git-scm.com/docs/git-rev-parse
pub(crate) fn show(repo: &Repository, mode: &str) -> CliResult<()> {
    match mode {
        "storage" | "input" | "output" => println!("{}", name(repo)),
        "compat" => println!(
            "{}",
            match repo.compat_object_format() {
                Some(arks_store::ObjectFormat::Sha1) => "sha1",
                Some(arks_store::ObjectFormat::Sha256) => "sha256",
                None => "",
            }
        ),
        _ => {
            return Err(CliError::fatal(format!(
                "unknown mode for --show-object-format: {mode}"
            )));
        }
    }
    Ok(())
}

/// Refuse to fetch from a repository with another object format.
pub(crate) fn refuse_fetch(repo: &Repository, src: &Repository) -> CliResult<()> {
    if repo.oid_kind() == src.oid_kind() {
        return Ok(());
    }
    Err(CliError::fatal(format!(
        "mismatched algorithms: client {}; server {}",
        name(repo),
        name(src)
    )))
}

/// Copy what a fetch asked for, `tips` and the objects behind them.
pub(crate) fn copy_fetched(src: &Repository, repo: &mut Repository, tips: &[Oid]) -> CliResult<()> {
    if !tips.is_empty() {
        refuse_fetch(repo, src)?;
    }
    arks_remote::copy_objects(src, repo, tips).map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// Refuse to push to a repository with another object format.
pub(crate) fn refuse_push(
    repo: &Repository,
    dst: &Repository,
    updates: &[LocalPush],
) -> CliResult<()> {
    if updates.is_empty() || repo.oid_kind() == dst.oid_kind() {
        return Ok(());
    }
    Err(CliError::fatal(
        "the receiving end does not support this repository's hash algorithm\nfatal: the remote end hung up unexpectedly",
    ))
}

/// Refuse to record the submodule `sub` at `path`: the index has no room for a name of the
/// other object format. `existing` tells that the submodule was not cloned just now.
pub(crate) fn refuse_submodule(
    repo: &Repository,
    sub: &Repository,
    path: &str,
    existing: bool,
) -> CliResult<()> {
    if sub.oid_kind() == repo.oid_kind() {
        return Ok(());
    }
    if existing {
        return Err(CliError::fatal(format!(
            "'{path}' does not have a commit checked out"
        )));
    }
    eprintln!("error: '{path}/' does not have a commit checked out");
    eprintln!("fatal: adding files failed");
    Err(CliError::fatal(format!("Failed to add submodule '{path}'")))
}
