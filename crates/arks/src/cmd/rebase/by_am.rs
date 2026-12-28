//! `git am` with a rebase of the apply backend that has stopped.
//!
//! Both keep their state in `.git/rebase-apply`, and git takes the commands of `am` there too.
//! `--continue` and `--skip` go on with the commits that are left, by the steps of `rebase`, but
//! the rebase does not end: the branch stays where it was, `HEAD` stays detached, and `next` is
//! after `last`. Only `rebase --abort`, `rebase --quit` and `am --abort` lead out then. Measured
//! with git 2.43.0 and 2.56.1.
//!
//! Cite: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-rebase>.

use super::apply::{RESOLVE_BY_HAND, say_stopped};
use super::state::{read_oid, stopped_name};
use super::{
    Opts, changes, commit_and_go_on, from_git, leave_out_and_go_on, read_commit, read_opts,
};
use crate::cmd::am::clean_index::clean_index;
use crate::cmd::merge_options::needs_a_committer;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

const UNMERGED: &str = "You still have unmerged paths in your index.\nYou should 'git add' each file with resolved conflicts to mark them as such.\nYou might run `git rm` on a file to accept \"deleted by them\" for it.";
const HOW_TO_GO_ON: &str = "When you have resolved this problem, run \"git am --continue\".\nIf you prefer to skip this patch, run \"git am --skip\" instead.\nTo restore the original branch and stop patching, run \"git am --abort\".";

/// Which command goes on with the rebase.
#[derive(Clone, Copy, Default)]
pub(super) struct Caller {
    pub(super) is_am: bool,
    /// `am --quiet`: as in git only for the commit that has stopped, not for those after it.
    pub(super) quiet: bool,
}

/// What to do at a stop, in the words of the command that has stopped.
pub(super) fn how_to_go_on(o: &Opts) -> &'static str {
    if o.by_am {
        HOW_TO_GO_ON
    } else {
        RESOLVE_BY_HAND
    }
}

/// The same at a commit without a change, which `am` can take as it is.
pub(super) fn how_to_go_on_at_empty(o: &Opts) -> String {
    let restore = "To restore the original branch";
    let allow = "To record the empty patch as an empty commit, run \"git am --allow-empty\".";
    how_to_go_on(o).replace(restore, &format!("{allow}\n{restore}"))
}

/// The end of a stop that has told all.
pub(super) fn stop(o: &Opts) -> CliError {
    CliError::silent(if o.by_am { 128 } else { 1 })
}

/// Is there a rebase in `dir` that `am` can go on with? As in git `next` and `last` tell. arks
/// takes `next` away while a step runs, and leaves its own list.
pub(crate) fn is_open(dir: &Path) -> bool {
    let has = |name: &str| dir.join(name).exists();
    let is_in_a_step = has("git-rebase-todo") && !has(stopped_name(dir));
    has("head-name") && (has("next") && has("last") || is_in_a_step)
}

/// `am --continue`, `--resolved`, `--allow-empty` or `--skip`. `am` ends with 128 where `rebase`
/// ends with 1; only a hook that refuses ends it with 1, without a word of ours.
pub(crate) fn go_on(dir: &Path, action: &str, quiet: bool) -> CliResult<()> {
    // Before anything changes: commits are to be made.
    needs_a_committer()?;
    let caller = Caller { is_am: true, quiet };
    let gone_on = match action {
        "skip" => skip(dir, caller),
        _ => resume(dir, caller, action == "allow-empty"),
    };
    gone_on.map_err(|e| match e {
        CliError::Exit(1, text) if !text.is_empty() => CliError::Exit(128, text),
        e => e,
    })
}

/// Unlike `rebase --continue` this one takes what is staged beside edits that are not.
fn resume(dir: &Path, caller: Caller, allow_empty: bool) -> CliResult<()> {
    let repo = open_repo()?;
    let is_unmerged = read_index(&repo)?.entries.iter().any(|e| e.stage() != 0);
    // A refusal leaves the state as it is.
    if !is_unmerged || !from_git::is_whole(dir) {
        from_git::read(dir, false)?;
    }
    let mut o = read_opts(dir, caller);
    if is_unmerged {
        // `--quiet` of the rebase has lasted until this stop.
        o.quiet = caller.quiet;
        say_stopped(&repo, dir, &o)?;
        println!("{UNMERGED}\n{HOW_TO_GO_ON}");
        return Err(stop(&o));
    }
    let (_, staged) = changes::local_changes(&repo)?;
    commit_and_go_on(repo, dir, &o, staged, allow_empty)
}

/// Unlike `rebase --skip` this one keeps edits that are not staged.
fn skip(dir: &Path, caller: Caller) -> CliResult<()> {
    from_git::refuse_at_the_end(dir)?;
    let repo = open_repo()?;
    let (work, head) = (work_tree(&repo)?, repo.head_oid()?);
    clean_index(&repo, &work, &head)?;
    leave_out_and_go_on(repo, dir, caller)
}

/// `am --show-current-patch`: git shows the commit in every form.
pub(crate) fn show(dir: &Path, form: Option<&str>) -> CliResult<()> {
    if let Some(other) = form.filter(|form| !matches!(*form, "diff" | "raw")) {
        let why = format!("error: invalid value for '--show-current-patch': '{other}'");
        return Err(CliError::Exit(129, why));
    }
    let names = [stopped_name(dir), "stopped-sha"];
    let Some(oid) = names.iter().find_map(|name| read_oid(&dir.join(name))) else {
        let next = fs::read_to_string(dir.join("next")).unwrap_or_default();
        let next = next.trim().parse::<usize>().unwrap_or(0);
        let file = match form {
            Some("diff") => "patch".to_owned(),
            _ => format!("{next:04}"),
        };
        return Err(CliError::fatal(format!(
            "failed to read '.git/rebase-apply/{file}': No such file or directory"
        )));
    };
    crate::cmd::cmd_show(&[oid.to_hex()])
}

/// Does this commit have the files of its parent?
pub(super) fn is_empty_commit(repo: &Repository, oid: Option<&Oid>) -> CliResult<bool> {
    let Some(oid) = oid else {
        return Ok(false);
    };
    let c = read_commit(repo, oid)?;
    let Some(parent) = c.parents.first() else {
        return Ok(false);
    };
    Ok(read_commit(repo, parent)?.tree == c.tree)
}
