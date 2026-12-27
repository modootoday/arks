//! The places where `checkout`, `merge`, `rebase` and `commit` run a hook of the user.
//!
//! Cite: <https://git-scm.com/docs/githooks>.

use crate::cmd::hook_env::HookPlace;
use crate::cmd::hooks::{
    run_commit_msg_hook, run_post_commit_hook_best_effort, run_prepare_commit_msg_hook_with_env,
    run_sync_hook_with_args, status_of_hook, status_of_hook_at,
};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set while a `checkout` works in path mode (`checkout [<tree-ish>] -- <paths>`).
static CHECKOUT_PATH_MODE: AtomicBool = AtomicBool::new(false);

/// The `checkout` that runs takes files, not a branch.
pub(super) fn checks_out_paths() {
    CHECKOUT_PATH_MODE.store(true, Ordering::Relaxed);
}

/// HEAD as `post-checkout` wants it: the commit id, or all zeros when unborn.
fn head_for_post_checkout() -> String {
    match open_repo() {
        Ok(repo) => match repo.head_oid() {
            Ok(oid) => oid.to_hex(),
            Err(_) => "0".repeat(repo.oid_kind().hex_len()),
        },
        Err(_) => "0".repeat(40),
    }
}

/// Run `inner`, then `post-checkout <old-head> <new-head> <flag>` when it
/// succeeded: flag 1 for a branch checkout, 0 for a path checkout. The hook's
/// exit status becomes the command's (githooks(5)); after a branch checkout it is 1.
pub(super) fn with_post_checkout(inner: impl FnOnce() -> CliResult<()>) -> CliResult<()> {
    let old = head_for_post_checkout();
    CHECKOUT_PATH_MODE.store(false, Ordering::Relaxed);
    inner()?;
    let paths = CHECKOUT_PATH_MODE.swap(false, Ordering::Relaxed);
    let flag = if paths { "0" } else { "1" };
    let new = head_for_post_checkout();
    let repo = open_repo()?;
    let args = [old.as_str(), new.as_str(), flag];
    match status_of_hook(&repo, "post-checkout", &args)? {
        0 => Ok(()),
        code if paths => Err(CliError::silent(code.clamp(1, 255) as u8)),
        _ => Err(CliError::silent(1)),
    }
}

/// `post-checkout` in the new work tree `top`, whose old commit is all zeros. Its exit status
/// becomes the one of `worktree add`.
pub(super) fn after_worktree_add(linked: &Repository, top: &Path, new: &Oid) -> CliResult<()> {
    let zeros = "0".repeat(linked.oid_kind().hex_len());
    let args = [zeros.as_str(), &new.to_hex(), "1"];
    let place = HookPlace::of_new_work_tree(top);
    // A relative `core.hooksPath` counts from where the command works.
    let caller = open_repo()?;
    match status_of_hook_at(&place, &caller, linked, "post-checkout", &args)? {
        0 => Ok(()),
        code => Err(CliError::silent(code.clamp(1, 255) as u8)),
    }
}

/// `pre-merge-commit` gates the merge commit (skipped by `--no-verify`);
/// `prepare-commit-msg` then sees the message with the source `merge`. When either
/// refuses, the merge stays in progress, as in git.
pub(super) fn before_merge_commit(
    repo: &Repository,
    no_verify: bool,
    msg: &mut String,
    theirs: &Oid,
    no_ff: bool,
) -> CliResult<()> {
    let hooks = run_sync_hook_with_args(repo, no_verify, "pre-merge-commit", &[], None)
        .and_then(|()| run_prepare_commit_msg_hook_with_env(repo, false, msg, "merge", None, &[]));
    stay_in_merge_when(hooks, repo, msg, theirs, no_ff)
}

/// `commit-msg` for the message of a merge commit. The merge stays in progress when it refuses.
pub(super) fn message_of_merge(
    repo: &Repository,
    no_verify: bool,
    msg: &mut String,
    theirs: &Oid,
    no_ff: bool,
) -> CliResult<()> {
    let hook = run_commit_msg_hook(repo, no_verify, msg);
    stay_in_merge_when(hook, repo, msg, theirs, no_ff)
}

fn stay_in_merge_when(
    hooks: CliResult<()>,
    repo: &Repository,
    msg: &str,
    theirs: &Oid,
    no_ff: bool,
) -> CliResult<()> {
    if hooks.is_err() {
        fs::write(
            repo.git_dir().join("MERGE_HEAD"),
            format!("{}\n", theirs.to_hex()),
        )?;
        fs::write(repo.git_dir().join("MERGE_MSG"), msg)?;
        fs::write(
            repo.git_dir().join("MERGE_MODE"),
            if no_ff { "no-ff" } else { "" },
        )?;
        return Err(CliError::Exit(
            1,
            "Not committing merge; use 'git commit' to complete the merge.".into(),
        ));
    }
    Ok(())
}

/// `post-merge <squash>`: after a merge that updated the work tree; its exit
/// status does not affect the merge (githooks(5)).
pub(super) fn post_merge(repo: &Repository, squash: bool) {
    let _ = run_sync_hook_with_args(
        repo,
        false,
        "post-merge",
        &[if squash { "1" } else { "0" }],
        None,
    );
}

/// `pre-rebase <upstream> [<branch>]`, before anything is touched. `false`: it refuses.
pub(super) fn pre_rebase_agrees(
    repo: &Repository,
    no_verify: bool,
    upstream: Option<&str>,
    root: bool,
    branch: Option<&str>,
) -> bool {
    let upstream = upstream.unwrap_or(if root { "--root" } else { "@{upstream}" });
    let args: Vec<&str> = [Some(upstream), branch].into_iter().flatten().collect();
    run_sync_hook_with_args(repo, no_verify, "pre-rebase", &args, None).is_ok()
}

/// `post-commit`, and `post-rewrite` for the commit that was amended. They cannot affect
/// the commit and are not skipped by `--no-verify`.
pub(super) fn after_commit(repo: &Repository, amended: Option<&Oid>, made: &Oid) {
    run_post_commit_hook_best_effort(repo, false, &[]);
    if let Some(old) = amended {
        let line = format!("{} {}\n", old.to_hex(), made.to_hex());
        let _ = run_sync_hook_with_args(
            repo,
            false,
            "post-rewrite",
            &["amend"],
            Some(line.as_bytes()),
        );
    }
}
