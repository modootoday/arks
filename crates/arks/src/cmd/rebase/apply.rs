//! How the apply backend stops and reports, in the words of `am`.

use super::by_am::{how_to_go_on, how_to_go_on_at_empty, stop};
use super::state::{line_commit, read_lines, read_oid, record_stopped, stopped_name};
use super::{Kind, Opts, from_git, read_commit, tree_map, with_line};
use crate::cmd::patch_hooks;
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::Path;

pub(super) const RESOLVE_BY_HAND: &str = "Resolve all conflicts manually, mark them as resolved with\n\"git add/rm <conflicted_files>\", then run \"git rebase --continue\".\nYou can instead skip this commit: run \"git rebase --skip\".\nTo abort and get back to the state before \"git rebase\", run \"git rebase --abort\".";

/// How the apply backend stops at a patch.
pub(super) fn patch_failed(dir: &Path, c: &Commit, o: &Opts) -> CliError {
    let n = read_lines(&dir.join("done")).len();
    let subject = super::commit::patch_subject(dir, c);
    println!("Patch failed at {n:04} {subject}\n{}", how_to_go_on(o));
    CliError::Exit(
        1,
        "error: Failed to merge in the changes.\nhint: Use 'git am --show-current-patch=diff' to see the failed patch".into(),
    )
}

/// Stop at a commit that changes nothing: the apply backend makes a patch of each commit, and
/// this one has none. `--skip` leaves the commit out.
///
/// Cite: git-rebase(1), <https://git-scm.com/docs/git-rebase#_behavioral_differences>.
pub(super) fn stop_at_empty(
    repo: &mut Repository,
    dir: &Path,
    oid: &Oid,
    c: &Commit,
    o: &Opts,
) -> CliResult<()> {
    let before = match c.parents.first() {
        Some(p) => read_commit(repo, p)?.tree,
        None => super::put(repo, ObjectKind::Tree, Vec::new())?,
    };
    if c.tree != before {
        return Ok(());
    }
    // No hook of this patch has run; what is there belongs to the one before.
    patch_hooks::forget(dir);
    record_stopped(repo.git_dir(), dir, oid, c, Kind::Pick);
    println!("Patch is empty.\n{}", how_to_go_on_at_empty(o));
    Err(stop(o))
}

/// The new base holds the whole branch: there is nothing to apply, and the branch moves to it.
/// git says so with `--quiet` too.
pub(super) fn fast_forwarded(head_name: &str, named: Option<String>, onto: &Oid) {
    let branch = match head_name.strip_prefix("refs/") {
        Some(name) => name.strip_prefix("heads/").unwrap_or(head_name),
        None => "HEAD",
    };
    let onto = named.unwrap_or_else(|| onto.to_hex());
    println!("Fast-forwarded {branch} to {onto}.");
}

/// The apply backend does not run a refused step again: like `am`, it waits
/// for the result to be staged.
pub(super) fn stop_refused_patch(dir: &Path, line: &str, e: CliError, o: &Opts) -> CliError {
    let stop = || -> CliResult<CliError> {
        let repo = open_repo()?;
        let oid = resolve_rev(&repo, line_commit(line).unwrap_or_default())?;
        let c = read_commit(&repo, &oid)?;
        record_stopped(repo.git_dir(), dir, &oid, &c, Kind::Pick);
        println!(
            "Using index info to reconstruct a base tree...\nFalling back to patching base and 3-way merge..."
        );
        Ok(patch_failed(dir, &c, o))
    };
    match stop() {
        Ok(CliError::Exit(_, text)) => with_line(e, &text),
        _ => from_git::no_commit(dir, line),
    }
}

/// The apply backend tells how it found that a patch changes nothing: the
/// paths of the patch whose old version HEAD does not have, then the verdict.
pub(super) fn say_already_applied(
    repo: &Repository,
    base: &Oid,
    theirs: &Oid,
    head: &Oid,
) -> CliResult<()> {
    let (base, theirs, head) = (
        tree_map(repo, base)?,
        tree_map(repo, theirs)?,
        tree_map(repo, head)?,
    );
    println!("Using index info to reconstruct a base tree...");
    let mut paths: Vec<&String> = base.keys().collect();
    paths.sort();
    for p in paths {
        let old = base.get(p);
        if theirs.get(p) == old {
            continue;
        }
        match head.get(p) {
            None => println!("A\t{p}"),
            now if now != old => println!("M\t{p}"),
            _ => {}
        }
    }
    println!(
        "Falling back to patching base and 3-way merge...\nNo changes -- Patch already applied."
    );
    Ok(())
}

/// `--apply` names the patch that has stopped before it goes on.
pub(super) fn say_stopped(repo: &Repository, dir: &Path, o: &Opts) -> CliResult<()> {
    if let Some(oid) = read_oid(&dir.join(stopped_name(dir))).filter(|_| !o.quiet) {
        let c = read_commit(repo, &oid)?;
        println!("Applying: {}", super::commit::patch_subject(dir, &c));
    }
    Ok(())
}
