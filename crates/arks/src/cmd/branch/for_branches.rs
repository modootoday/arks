//! `checkout` with an option for branches: it takes no paths.
//!
//! `-b`, `-B`, `--orphan`, `--detach`, `--track` and `-l` go before the form with paths, which
//! writes over the files that it names. Primary: <https://git-scm.com/docs/git-checkout>. The
//! words are measured with git 2.56.1; 2.43.0 has others for `<commit>:<file>`.

use super::{SwitchOpts, branch_ref};
use crate::cmd::opt_parse::Parsed;
use crate::cmd::rev_spellings::branch_or_rev;
use crate::cmd::shared::{ObjKind, peel_to_kind};
use crate::error::{CliError, CliResult};
use arks_repo::Repository;

/// Whether there is an option for branches, so that no argument is a path. A path that is there
/// all the same, and what cannot be together, is refused here, before a file is written.
pub(super) fn is_for_branches(
    repo: &Repository,
    p: &Parsed,
    o: &SwitchOpts,
    picks_side: bool,
) -> CliResult<bool> {
    let args = p.args();
    let start = args.first().map(String::as_str);
    let has_track = o.track.is_some();
    let new = new_branch(p, start, has_track)?;
    if new.is_none() && !o.detach && !p.on("-l") {
        return Ok(false);
    }
    let after = p.after_dashdash();
    let start = Start::of(repo, start, !after.is_empty())?;
    let first_path = usize::from(start != Start::Path);
    let paths: Vec<&String> = args.iter().skip(first_path).chain(&after).collect();
    let from_file = p.value("pathspec-from-file").is_some();
    if let Some(path) = paths.first() {
        if o.detach && new.is_none() {
            return refuse(format!(
                "git checkout: --detach does not take a path argument '{path}'"
            ));
        }
        if let Some((_, name)) = &new
            && paths.len() == 1
            && !from_file
            && matches!(start, Start::Path | Start::None)
        {
            return refuse(format!(
                "'{path}' is not a commit and a branch '{name}' cannot be created from it"
            ));
        }
    }
    if !paths.is_empty() || from_file || p.on("patch") {
        return refuse(match new {
            None if from_file && o.detach => {
                "options '--pathspec-from-file' and '--detach' cannot be used together".into()
            }
            _ if has_track => "'--track' cannot be used with updating paths".into(),
            _ if p.on("-l") => "'-l' cannot be used with updating paths".into(),
            None => "'--detach' cannot be used with updating paths".into(),
            Some((option, name))
                if option != "-B" && repo.refs().resolve(&branch_ref(&name)).is_ok() =>
            {
                format!("a branch named '{name}' already exists")
            }
            Some((_, name)) => {
                format!("Cannot update paths and switch to branch '{name}' at the same time.")
            }
        });
    }
    refuse_path_options(p, picks_side, true)?;
    if o.detach && new.is_some() {
        return refuse("'--detach' cannot be used with '-b/-B/--orphan'".into());
    }
    if has_track && matches!(new, Some(("orphan", _))) {
        return refuse("'--orphan' cannot be used with '-t'".into());
    }
    if start == Start::Tree {
        return refuse(format!(
            "Cannot switch branch to a non-commit '{}'",
            args[0]
        ));
    }
    Ok(true)
}

/// In front of `--` stands one commit or tree, or nothing. `is_for_branches` has said no.
pub(super) fn refuse_no_commit(repo: &Repository, p: &Parsed) -> CliResult<()> {
    let args = p.args();
    if args.len() > 1 {
        return refuse(format!(
            "only one reference expected, {} given.",
            args.len()
        ));
    }
    let Some(name) = args.first() else {
        return Ok(());
    };
    let name = if name == "-" { "@{-1}" } else { name };
    match super::expand_previous(name) {
        Ok(name) => Start::of(repo, Some(&name), true).map(drop),
        Err(_) => refuse(format!("invalid reference: {name}")),
    }
}

/// The options for paths that do not go with a branch, and with nothing at all. `switches`: the
/// command names a branch, or has an option for one.
pub(super) fn refuse_path_options(p: &Parsed, picks_side: bool, switches: bool) -> CliResult<()> {
    if p.flag("overlay").is_some() {
        return refuse("'--[no]-overlay' cannot be used with switching branches".into());
    }
    match picks_side {
        true if switches => {
            refuse("'--ours/--theirs' cannot be used with switching branches".into())
        }
        true => refuse("'--ours/--theirs' needs the paths to check out".into()),
        false => refuse_merge_with_force(p),
    }
}

/// Edits are given up or merged into the branch, not both.
pub(super) fn refuse_merge_with_force(p: &Parsed) -> CliResult<()> {
    if !p.on("merge") && p.value("conflict").is_none() {
        return Ok(());
    }
    if p.on("force") {
        return refuse("'-f' cannot be used with '-m'".into());
    }
    match p.on("discard-changes") {
        true => refuse("'--discard-changes' cannot be used with '--merge'".into()),
        false => Ok(()),
    }
}

/// The options for paths where there is no path: the only argument names a branch or a commit, or
/// there is none.
pub(super) fn refuse_without_paths(
    repo: &Repository,
    p: &Parsed,
    picks_side: bool,
    dashdash: bool,
) -> CliResult<()> {
    let args = p.args();
    let is_known = |name: String| branch_or_rev(repo, &name).is_ok();
    let switches = match args.as_slice() {
        [name] => dashdash || super::expand_previous(name).is_ok_and(is_known),
        _ => false,
    };
    match switches || args.is_empty() {
        true => refuse_path_options(p, picks_side, switches),
        false => Ok(()),
    }
}

pub(super) fn refuse<T>(why: String) -> CliResult<T> {
    Err(CliError::fatal(why))
}

/// The option that makes a branch, and the name of the branch. `--track <remote>/<branch>`
/// names it too.
fn new_branch(
    p: &Parsed,
    start: Option<&str>,
    has_track: bool,
) -> CliResult<Option<(&'static str, String)>> {
    let mut new: Vec<(&str, String)> = ["-b", "-B", "orphan"]
        .into_iter()
        .filter_map(|option| Some((option, p.value(option)?)))
        .collect();
    if new.len() > 1 {
        return refuse("options '-b', '-B', and '--orphan' cannot be used together".into());
    }
    if new.is_empty() && has_track {
        let Some(start) = start else {
            return refuse("--track needs a branch name".into());
        };
        match super::branch_after_remote(start) {
            Some(name) => new.push(("track", name.to_string())),
            None => return refuse("missing branch name; try -b".into()),
        }
    }
    Ok(new.pop())
}

/// What the first argument is.
#[derive(Clone, Copy, PartialEq)]
enum Start {
    /// There is no argument in front of `--`.
    None,
    Commit,
    Tree,
    Path,
}

impl Start {
    /// `has_paths` says that there are paths after `--`, so that this must be a commit.
    fn of(repo: &Repository, start: Option<&str>, has_paths: bool) -> CliResult<Self> {
        let Some(start) = start else {
            return Ok(Self::None);
        };
        match branch_or_rev(repo, start) {
            Ok(oid) if peel_to_kind(repo, &oid, ObjKind::Commit, start).is_ok() => Ok(Self::Commit),
            Ok(oid) if peel_to_kind(repo, &oid, ObjKind::Tree, start).is_ok() => Ok(Self::Tree),
            Ok(oid) => refuse(format!("unable to read tree ({oid})")),
            // This says already that there is no upstream, or that the log is too short.
            Err(e @ CliError::Exit(128, _)) if start.contains("@{") => Err(e),
            Err(_) if has_paths => refuse(format!("invalid reference: {start}")),
            Err(_) => {
                crate::cmd::core::refuse_empty_pathspec(start)?;
                Ok(Self::Path)
            }
        }
    }
}
