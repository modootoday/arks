//! The rebase of `pull --rebase`: replays the local commits onto upstream.
//!
//! Cite: <https://git-scm.com/docs/git-pull> (`--rebase`),
//! <https://git-scm.com/docs/git-rebase>.

use crate::cmd::marked::{Marks, Refusal, look_at_present_files};
use crate::cmd::replay::{
    SequencerOp, apply_deltas, cherry_pick_oid, deltas_for_commit, ensure_applicable, ensure_clean,
    first_parent_set, read_commit, refuse_exclusive_sequencer_state, require_branch, tree_map,
};
use crate::cmd::replay_room::{Room, would_be_overwritten};
use crate::cmd::replay_undo::Before;
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;

/// Non-interactive rebase of `HEAD` onto `upstream_rev` (clean apply only).
///
/// As in Git, the branch moves last: the commits are replayed on a detached
/// `HEAD`. A replay that stops puts everything back.
pub(crate) fn rebase_onto(upstream_rev: &str) -> CliResult<()> {
    let repo = open_repo()?;
    refuse_exclusive_sequencer_state(&repo, SequencerOp::Rebase)?;
    let branch = require_branch(&repo)?;
    let head = repo.head_oid()?;
    let upstream = resolve_rev(&repo, upstream_rev)?;
    let _ = read_commit(&repo, &upstream)?;
    if head == upstream {
        println!("Already up to date.");
        return Ok(());
    }
    let commits = replay_list(&repo, head, upstream)?;
    // What lies untracked in the way of upstream, before anything moves.
    let head_map = tree_map(&repo, &head)?;
    let work = work_tree(&repo)?;
    let mut room = Room::new(&work, |p: &str| head_map.contains_key(p));
    let files = crate::cmd::switch_tree::commit_files(&repo, &upstream)?;
    let mut prior = read_index(&repo)?.entries;
    look_at_present_files(&repo, &work, &mut prior);
    let command = if commits.is_empty() {
        "merge"
    } else {
        "checkout"
    };
    let marks = Marks::before_reset(&repo, &work, &prior, &files, Refusal::Pull(command))?;
    let mut added: Vec<(String, bool)> = files
        .into_iter()
        .filter(|(path, _)| !head_map.contains_key(path))
        .map(|(path, f)| (path, f.mode == 0o160000))
        .collect();
    added.sort();
    for (path, submodule) in &added {
        if let Some(way) = room.untracked_in_the_way(path, *submodule) {
            return Err(would_be_overwritten(&way));
        }
    }
    if !commits.is_empty() {
        let _ = ensure_clean(&repo)?;
        ensure_replay_applies(&repo, upstream, &commits)?;
        if crate::cmd::hooks::run_sync_hook_with_args(
            &repo,
            false,
            "pre-rebase",
            &[upstream_rev],
            None,
        )
        .is_err()
        {
            return Err(CliError::Exit(
                1,
                "error: The pre-rebase hook refused to rebase.".into(),
            ));
        }
    }
    let mut tips = vec![upstream];
    tips.extend(&commits);
    let before = Before::new(&repo, branch.clone(), head, &tips)?;
    for (path, submodule) in &added {
        room.make(path, *submodule);
    }
    drop(repo);
    let done = if commits.is_empty() {
        fast_forward(&branch, head, upstream, &marks).map(|()| Replayed::OnBranch)
    } else {
        replay_detached(&branch, head, upstream, &commits, &marks)
    };
    match done {
        Ok(Replayed::OnBranch) => {}
        Ok(Replayed::BranchMoved(e)) => {
            return Err(CliError::Exit(
                1,
                format!(
                    "error: could not update {branch}: {e}\nhint: Another process moved it during the pull. HEAD is detached at your\nhint: replayed commits: keep them with `git branch <new-branch>`."
                ),
            ));
        }
        Err(e) => {
            let left = before.put_back();
            if !left.is_empty() {
                eprintln!("warning: not put back: {}", left.join(", "));
            }
            return Err(e);
        }
    }
    println!(
        "{}",
        if commits.is_empty() {
            "Fast-forward"
        } else {
            "Successfully rebased."
        }
    );
    Ok(())
}

fn checkout_files_of(commit: &Oid, marks: &Marks) -> CliResult<()> {
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    arks_remote::checkout_commit_except(&repo, &work, commit, &marks.leave)?;
    marks.put_back(&repo)
}

fn fast_forward(branch: &str, head: Oid, upstream: Oid, marks: &Marks) -> CliResult<()> {
    checkout_files_of(&upstream, marks)?;
    let mut repo = open_repo()?;
    repo.refs_mut().update(branch, &upstream, Some(&head))?;
    let _ = repo.refs_mut().update("ORIG_HEAD", &head, None);
    let _ = crate::reflog::append_head_and_branch(
        &repo,
        branch,
        Some(&head),
        &upstream,
        "pull --rebase: Fast-forward",
    );
    Ok(())
}

enum Replayed {
    OnBranch,
    /// The commits are on a detached `HEAD`: the branch no longer stood where
    /// it stood at the start.
    BranchMoved(arks_refs::RefsError),
}

fn replay_detached(
    branch: &str,
    head: Oid,
    upstream: Oid,
    commits: &[Oid],
    marks: &Marks,
) -> CliResult<Replayed> {
    checkout_files_of(&upstream, marks)?;
    let mut repo = open_repo()?;
    repo.refs_mut().update("HEAD", &upstream, None)?;
    let onto = upstream.to_hex();
    let _ = crate::reflog::append_reflog(
        &repo,
        "HEAD",
        Some(&head),
        &upstream,
        &format!("pull --rebase (start): checkout {onto}"),
    );
    drop(repo);
    crate::cmd::hooks::run_post_checkout_best_effort(&open_repo()?, &head, &upstream);
    let mut rewritten: Vec<(Oid, Oid)> = Vec::new();
    for oid in commits {
        let before = open_repo()?.head_oid()?;
        cherry_pick_oid(oid, false)?;
        let new = open_repo()?.head_oid()?;
        if new != before {
            rewritten.push((*oid, new));
        }
    }
    let mut repo = open_repo()?;
    let new = repo.head_oid()?;
    if let Err(e) = repo.refs_mut().update(branch, &new, Some(&head)) {
        if repo.refs().resolve(branch).ok() == Some(head) {
            return Err(e.into());
        }
        return Ok(Replayed::BranchMoved(e));
    }
    let _ = crate::reflog::append_reflog(
        &repo,
        branch,
        Some(&head),
        &new,
        &format!("pull --rebase (finish): {branch} onto {onto}"),
    );
    let _ = repo.refs_mut().update("ORIG_HEAD", &head, None);
    // The branch has the commits now, so an error from here on undoes nothing.
    if let Err(e) = repo.refs_mut().set_symbolic("HEAD", branch) {
        eprintln!("warning: HEAD is detached, {branch} is up to date: {e}");
        return Ok(Replayed::OnBranch);
    }
    let _ = crate::reflog::append_reflog(
        &repo,
        "HEAD",
        Some(&new),
        &new,
        &format!("pull --rebase (finish): returning to {branch}"),
    );
    crate::cmd::hooks::run_post_rewrite_best_effort(&repo, "rebase", &rewritten);
    Ok(Replayed::OnBranch)
}

fn replay_list(repo: &Repository, head: Oid, upstream: Oid) -> CliResult<Vec<Oid>> {
    let stop = first_parent_set(repo, upstream)?;
    let mut newest = Vec::new();
    let mut oid = head;
    loop {
        if stop.contains(&oid) {
            break;
        }
        let commit = read_commit(repo, &oid)?;
        if commit.parents.len() > 1 {
            return Err(CliError::NotImplemented(
                "rebase of merge commits is not claimed".into(),
            ));
        }
        newest.push(oid);
        match commit.parents.first() {
            Some(parent) => oid = *parent,
            None => break,
        }
    }
    newest.reverse();
    Ok(newest)
}

fn ensure_replay_applies(repo: &Repository, upstream: Oid, commits: &[Oid]) -> CliResult<()> {
    let mut head_map = tree_map(repo, &upstream)?;
    for oid in commits {
        let commit = read_commit(repo, oid)?;
        if commit.parents.len() > 1 {
            return Err(CliError::NotImplemented(
                "rebase of merge commits is not claimed".into(),
            ));
        }
        let deltas = deltas_for_commit(repo, &commit)?;
        ensure_applicable(&head_map, &deltas)?;
        head_map = apply_deltas(&head_map, &deltas);
    }
    Ok(())
}
