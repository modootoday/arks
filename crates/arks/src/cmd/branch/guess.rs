//! `checkout <name>` and `switch <name>` when only a remote has the branch: `--guess`.
//!
//! Primary: <https://git-scm.com/docs/git-checkout>, `--guess`, `checkout.guess` and
//! `checkout.defaultRemote`. The words are measured with git 2.56.1.

use super::SwitchOpts;
use super::for_branches::{refuse, refuse_path_options};
use crate::cmd::fetch::remote_names;
use crate::cmd::opt_parse::Parsed;
use crate::cmd::remote_local::parse_refspec;
use crate::cmd::rev_spellings::branch_or_rev;
use crate::error::{CliError, CliResult};
use arks_config::{ConfigSet, parse_bool};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// `checkout.guess`, which counts without an option. A value that is no truth value stops
/// `checkout`, `switch` and `restore` before anything else, also when a later one is right.
pub(crate) fn guess_config() -> CliResult<bool> {
    let config = ConfigSet::load_discovered(&crate::util::cwd()?);
    let mut guess = true;
    for value in config.get_all("checkout.guess") {
        guess = parse_bool(&value).ok_or_else(|| {
            let error = format!("bad boolean config value '{value}' for 'checkout.guess'");
            CliError::fatal(error)
        })?;
    }
    Ok(guess)
}

/// The remote-tracking branch for the only argument of `checkout`, if that is no revision here.
/// The name of a file is refused, as it can mean both; so is what does not go with a branch.
pub(super) fn guess_for_checkout(
    repo: &Repository,
    p: &Parsed,
    o: &SwitchOpts,
    picks_side: bool,
    dashdash: bool,
) -> CliResult<Option<String>> {
    let args = p.args();
    let [name] = args.as_slice() else {
        return Ok(None);
    };
    let is_new = ["-b", "-B", "orphan"]
        .iter()
        .any(|new| p.value(new).is_some());
    if !o.guess
        || is_new
        || o.track.is_some()
        || p.on("patch")
        || !p.after_dashdash().is_empty()
        || branch_or_rev(repo, name).is_ok()
    {
        return Ok(None);
    }
    let Some(remote) = guess_remote_branch(repo, name, false)? else {
        return Ok(None);
    };
    if !dashdash && fs::symlink_metadata(name).is_ok() {
        return refuse(format!(
            "'{name}' could be both a local file and a tracking branch.\n\
             Please use -- (and optionally --no-guess) to disambiguate"
        ));
    }
    if p.value("pathspec-from-file").is_some() {
        return refuse(format!(
            "Cannot update paths and switch to branch '{name}' at the same time."
        ));
    }
    refuse_path_options(p, picks_side, true)?;
    if o.detach {
        return refuse("'--detach' cannot be used with '-b/-B/--orphan'".into());
    }
    Ok(Some(remote))
}

/// The ref that a fetch writes for the branch `name` of a remote. Of several remotes with such a
/// branch, `checkout.defaultRemote` counts.
pub(super) fn guess_remote_branch(
    repo: &Repository,
    name: &str,
    is_switch: bool,
) -> CliResult<Option<String>> {
    let command = if is_switch { "switch" } else { "checkout" };
    branch_of_one_remote(
        repo,
        name,
        &format!(
            "hint: If you meant to check out a remote tracking branch on <remote>,\n\
             hint: you can do so by fully qualifying the name with the --track option:\n\
             hint:\n\
             hint:     git {command} --track <remote>/{name}\n\
             hint:\n\
             hint: If you'd like to always have checkouts of an ambiguous name prefer\n\
             hint: one remote, e.g. the 'origin' remote, consider setting\n\
             hint: checkout.defaultRemote=origin in your config.\n"
        ),
    )
}

/// The ref for the branch `name` of a remote. With several the command ends, and `advice` says
/// what to do.
fn branch_of_one_remote(repo: &Repository, name: &str, advice: &str) -> CliResult<Option<String>> {
    let config = crate::util::settings(repo);
    let mut found = branches_of_remotes(repo, &config, name);
    if found.len() > 1 {
        return Err(several(&config, name, &found, advice));
    }
    Ok(found.pop().map(|(_, full)| full))
}

/// The remotes with a branch `name`, each with the ref that a fetch writes for it; only the one of
/// `checkout.defaultRemote` if that is among them.
fn branches_of_remotes(repo: &Repository, config: &ConfigSet, name: &str) -> Vec<(String, String)> {
    let branch = format!("refs/heads/{name}");
    let written = |remote: &String| {
        let specs = config.get_all(&format!("remote.{remote}.fetch"));
        let mut refs = specs.iter().map(|spec| parse_refspec(spec));
        refs.find_map(|spec| {
            let full = spec.map_src(&branch).filter(|_| !spec.negative)?;
            repo.refs().resolve(&full).is_ok().then_some(full)
        })
    };
    let mut found: Vec<(String, String)> = remote_names(config)
        .into_iter()
        .filter_map(|remote| written(&remote).map(|full| (remote, full)))
        .collect();
    if found.len() > 1
        && let Some(chosen) = config.get("checkout.defaultremote")
        && let Some(at) = found.iter().position(|(remote, _)| *remote == chosen)
    {
        return vec![found.swap_remove(at)];
    }
    found
}

/// More than one remote has a branch `name`.
fn several(config: &ConfigSet, name: &str, found: &[(String, String)], advice: &str) -> CliError {
    let count = found.len();
    let error = format!("fatal: '{name}' matched multiple ({count}) remote tracking branches");
    if config.get_bool("advice.checkoutambiguousremotebranchname") == Some(false) {
        return CliError::Exit(128, error);
    }
    let remotes: String = found
        .iter()
        .map(|(remote, _)| format!("hint:   {remote}\n"))
        .collect();
    let first = format!("hint: Branch name '{name}' appears in multiple remotes:\n");
    CliError::Exit(128, format!("{first}{remotes}{advice}{error}"))
}

/// The new branch, and the branch of a remote that it starts at: of the name given as the
/// commit when nothing here has it, else of the last part of the path, with `--guess-remote` or
/// `worktree.guessRemote`. git 2.43.0 takes no branch when several remotes have it, 2.56.1 ends.
///
/// Cite: <https://git-scm.com/docs/git-worktree> (`add`, `--[no-]guess-remote`).
pub(crate) fn guess_for_worktree(
    repo: &Repository,
    path: &str,
    commit_ish: Option<&str>,
    option: Option<bool>,
) -> CliResult<Option<(String, String)>> {
    let last = Path::new(path).file_name().unwrap_or_default();
    let last = last.to_string_lossy();
    let asked = || {
        let config = crate::util::settings(repo);
        option.or_else(|| config.get_bool("worktree.guessremote")) == Some(true)
    };
    let is_new = || repo.refs().resolve(&format!("refs/heads/{last}")).is_err();
    let name = match commit_ish {
        Some(name) if branch_or_rev(repo, name).is_err() => name,
        None if asked() && is_new() => &last,
        _ => return Ok(None),
    };
    let advice = format!(
        "hint: If you meant to create a worktree from a remote tracking branch on\n\
         hint: <remote>, you can do so by:\n\
         hint:\n\
         hint:     git worktree add -b {name} {path} <remote>/{name}\n\
         hint:\n\
         hint: If you'd like to always prefer some remote, e.g. 'origin',\n\
         hint: consider setting checkout.defaultRemote=origin in your config.\n"
    );
    let start = branch_of_one_remote(repo, name, &advice)?;
    Ok(start.map(|start| (name.to_string(), start)))
}
