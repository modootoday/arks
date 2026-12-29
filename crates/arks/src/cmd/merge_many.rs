//! `git merge <commit> <commit>...`: merging several heads at once.
//!
//! Cite: <https://git-scm.com/docs/git-merge> ("Merging more than two
//! branches" defaults to the octopus strategy; `-s ours` takes the current
//! tree). Heads that are already contained in `HEAD` or in another head are
//! dropped first, as stock git does; one remaining head goes back to the
//! two-head merge, none means "Already up to date.".
//! The `resolve`, `recursive`, `ort` and `subtree` strategies refuse more
//! than one head (`Merge with strategy <s> failed.`, exit 2).

use crate::cmd::attr::EolConfig;
use crate::cmd::commit_cleanup;
use crate::cmd::hook_points;
use crate::cmd::merge_helpers::{checkout_side, entry_for, tree_sides};
use crate::cmd::merge_message::{MessageRules, leave_open, message_of_merge};
use crate::cmd::merge_options::{Ff, cannot_fast_forward};
use crate::cmd::merge_strategies::{OctopusRemote, index_tree, octopus, tree_of};
use crate::cmd::merge_tree::commit_to_merge;
use crate::cmd::shared::is_ancestor;
use crate::cmd::squash_message;
use crate::cmd::start_directory::remove_empty_parents;
use crate::cmd::switch_tree::verify_no_symlink_ancestors;
use crate::cmd::trailers::Cleanup;
use crate::cmd::written_file::entry_of_written;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use arks_index::{IndexEntry, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::path::PathBuf;

/// The `git merge` options a several-head merge honours.
#[derive(Clone)]
pub(crate) struct ManyOpts {
    pub strategy: Option<String>,
    pub quiet: bool,
    pub stat: bool,
    pub message: Option<String>,
    pub commit: bool,
    pub squash: bool,
    pub ff: Ff,
    pub into_name: Option<String>,
    pub log: Option<usize>,
    pub autostash: bool,
    pub rules: MessageRules,
    pub allow_unrelated: bool,
}

/// Whether a single-head merge is "really trivial" (no path changed on both
/// sides), which is all `git merge -s octopus <one-head>` can do.
pub(crate) fn trivially_mergeable(
    repo: &mut Repository,
    head: &Oid,
    theirs: &Oid,
) -> CliResult<bool> {
    let Some(base) = arks_repo::merge_base_oid(repo, head, theirs)? else {
        return Ok(false);
    };
    let (b, o, t) = (
        tree_of(repo, &base)?,
        tree_of(repo, head)?,
        tree_of(repo, theirs)?,
    );
    let probe = crate::cmd::merge_engine::merge_trees_in_memory(repo, &b, &o, &t)?;
    Ok(probe.auto_merged.is_empty() && probe.conflicts.is_empty())
}

/// What the front end should do next.
pub(crate) enum ManyOutcome {
    /// Merged (or stopped as requested); nothing left to do.
    Done,
    /// Only this head is left: run the two-head merge on it.
    Single(String),
}

fn label_line(repo: &Repository, name: &str, oid: &Oid) -> String {
    let label = crate::cmd::merge_options::label(repo, name);
    let desc = match label.strip_prefix("commit ") {
        Some(plain) => plain.to_string(),
        None if label.ends_with(" (early part)") => format!("'{name}'"),
        None => label,
    };
    format!("{}\t\t{desc} of .\n", oid.to_hex())
}

/// The heads that no other of them contains, each once.
pub(super) fn without_contained(
    repo: &Repository,
    heads: &[(String, Oid)],
) -> CliResult<Vec<(String, Oid)>> {
    let mut kept: Vec<(String, Oid)> = Vec::new();
    for (name, oid) in heads {
        let mut covered = kept.iter().any(|(_, k)| k == oid);
        for (_, other) in heads {
            covered = covered || other != oid && is_ancestor(repo, oid, other)?;
        }
        if !covered {
            kept.push((name.clone(), *oid));
        }
    }
    Ok(kept)
}

/// Whether some commit is in the history of each of `heads` and of `head`.
fn have_a_common_commit(repo: &Repository, head: &Oid, heads: &[(String, Oid)]) -> CliResult<bool> {
    let mut base = Some(*head);
    for (_, oid) in heads {
        base = match base {
            Some(base) => arks_repo::merge_base_oid(repo, &base, oid)?,
            None => None,
        };
    }
    if base.is_some() {
        return Ok(true);
    }
    // Two commits can have several bases, and only one of them was looked at.
    let mut common = arks_repo::ancestor_set(repo, *head)?;
    for (_, oid) in heads {
        let theirs = arks_repo::ancestor_set(repo, *oid)?;
        common.retain(|commit| theirs.contains(commit));
    }
    Ok(!common.is_empty())
}

/// Point the branch, or a detached `HEAD`, at the merge.
fn move_head(repo: &mut Repository, head: &Oid, coid: &Oid, reflog: &str) -> CliResult<()> {
    match repo.head_target()? {
        RefTarget::Symbolic(branch) => {
            repo.refs_mut().update(&branch, coid, Some(head))?;
            let _ = crate::reflog::append_head_and_branch(repo, &branch, Some(head), coid, reflog);
        }
        RefTarget::Direct(_) => {
            repo.refs_mut().update("HEAD", coid, Some(head))?;
            let _ = crate::reflog::append_reflog(repo, "HEAD", Some(head), coid, reflog);
        }
    }
    Ok(())
}

/// Merge every head in `names` into `HEAD`.
pub(crate) fn merge_heads(names: &[String], o: &ManyOpts) -> CliResult<ManyOutcome> {
    let mut repo = open_repo()?;
    let head = repo.head_oid()?;
    let mut heads: Vec<(String, Oid)> = Vec::new();
    for n in names {
        let oid = commit_to_merge(&repo, n, "merge")?;
        heads.push((n.clone(), oid));
    }
    let mut kept = Vec::new();
    for (n, oid) in without_contained(&repo, &heads)? {
        if oid != head && !is_ancestor(&repo, &oid, &head)? {
            kept.push((n, oid));
        }
    }
    match kept.len() {
        0 => {
            if !o.quiet {
                let squash = if o.squash { " (nothing to squash)" } else { "" };
                println!("Already up to date.{squash}");
            }
            return Ok(ManyOutcome::Done);
        }
        1 => return Ok(ManyOutcome::Single(kept[0].0.clone())),
        _ => {}
    }
    if !o.allow_unrelated && !have_a_common_commit(&repo, &head, &kept)? {
        let _ = repo.refs_mut().update("ORIG_HEAD", &head, None);
        return Err(CliError::fatal("refusing to merge unrelated histories"));
    }
    let strategy = o.strategy.clone().unwrap_or_else(|| "octopus".to_string());
    if o.ff == Ff::Only {
        let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
        return Err(cannot_fast_forward(&config));
    }
    if o.autostash {
        drop(repo);
        let mut plain = o.clone();
        plain.autostash = false;
        let merge = || merge_heads(names, &plain).map(|_| ());
        crate::cmd::merge_autostash::around(o.squash, merge)?;
        return Ok(ManyOutcome::Done);
    }
    let _ = repo.refs_mut().update("ORIG_HEAD", &head, None);
    if o.commit && !o.squash {
        crate::cmd::merge_options::needs_a_committer()?;
    }
    let (tree, head_ff) = merged_tree(&mut repo, &strategy, &head, &kept, o)?;
    let msg = message_for(&repo, &kept, o)?;
    let heads: Vec<Oid> = kept.iter().map(|(_, oid)| *oid).collect();
    if o.squash {
        squash_message::write(&repo, &head, &heads)?;
        hook_points::end_of_squash(&repo);
        eprintln!("Automatic merge went well; stopped before committing as requested");
        return Ok(ManyOutcome::Done);
    }
    if !o.commit {
        leave_open(&repo, &msg, &heads, o.rules.no_ff)?;
        eprintln!("Automatic merge went well; stopped before committing as requested");
        return Ok(ManyOutcome::Done);
    }
    let msg = message_of_merge(&repo, &msg, &heads, o.rules)?;
    let author = match crate::cmd::shared::commit_signature() {
        Ok(author) => author,
        Err(e) => {
            leave_open(&repo, &msg, &heads, o.rules.no_ff)?;
            return Err(crate::cmd::merge_options::unknown(e));
        }
    };
    let mut parents = Vec::new();
    if !head_ff || o.rules.no_ff {
        parents.push(head);
    }
    parents.extend(heads);
    let commit = Commit {
        tree,
        parents,
        author,
        committer: crate::cmd::shared::committer_signature()?,
        gpgsig: None,
        message: msg,
    };
    let format = repo.object_format();
    let coid = repo.store_mut().put(
        format,
        &RawObject::new(ObjectKind::Commit, commit.encode()?),
    )?;
    let made = format!("Merge made by the '{strategy}' strategy.");
    let reflog = format!("merge {}: {made}", names.join(" "));
    move_head(&mut repo, &head, &coid, &reflog)?;
    if !o.quiet {
        println!("{made}");
        if o.stat {
            crate::cmd::merge::print_merge_diffstat(&repo, &head, &coid)?;
        }
    }
    hook_points::post_merge(&repo, false);
    Ok(ManyOutcome::Done)
}

/// The tree that `strategy` makes of `HEAD` and the heads, and whether `HEAD` was behind the
/// first of them. A conflict leaves its state in the repository.
fn merged_tree(
    repo: &mut Repository,
    strategy: &str,
    head: &Oid,
    kept: &[(String, Oid)],
    o: &ManyOpts,
) -> CliResult<(Oid, bool)> {
    let lock = crate::cmd::merge::hold_to_merge(repo)?;
    match strategy {
        "octopus" => {
            // git merge hands the strategy full object names.
            let remotes: Vec<OctopusRemote> = kept
                .iter()
                .map(|(n, oid)| OctopusRemote {
                    arg: oid.to_hex(),
                    name: n.clone(),
                    oid: *oid,
                })
                .collect();
            let deleted = deleted_files(repo)?;
            let outcome = octopus(repo, head, &remotes)?;
            match outcome.code {
                0 => {}
                1 => {
                    let heads: Vec<Oid> = kept.iter().map(|(_, oid)| *oid).collect();
                    if o.squash {
                        squash_message::write(repo, head, &heads)?;
                        let conflicts = conflicts_text(repo, o)?;
                        std::fs::write(repo.git_dir().join("MERGE_MSG"), conflicts)?;
                        drop(lock);
                        hook_points::end_of_squash(repo);
                    } else {
                        let msg = message_for(repo, kept, o)? + &conflicts_text(repo, o)?;
                        leave_open(repo, &msg, &heads, o.rules.no_ff)?;
                    }
                    println!("Automatic merge failed; fix conflicts and then commit the result.");
                    return Err(CliError::silent(1));
                }
                _ => {
                    if outcome.left_in_between {
                        back_to_head(repo, head)?;
                        for file in deleted {
                            let _ = std::fs::remove_file(file);
                        }
                    }
                    return Err(CliError::Exit(
                        2,
                        "Merge with strategy octopus failed.".into(),
                    ));
                }
            }
            let tree = index_tree(repo)?
                .ok_or_else(|| CliError::Msg("merge: unmerged index after octopus".into()))?;
            Ok((tree, outcome.head_fast_forwarded))
        }
        "ours" => Ok((tree_of(repo, head)?, false)),
        "resolve" => Err(CliError::Exit(
            2,
            "Merge with strategy resolve failed.".into(),
        )),
        other => Err(CliError::Exit(
            2,
            format!(
                "error: Not handling anything other than two heads merge.\nMerge with strategy {other} failed."
            ),
        )),
    }
}

/// Put back what the heads have changed so far, in the index and in the work tree. An entry that is
/// as in `head` stays, and so does its file with an edit.
fn back_to_head(repo: &Repository, head: &Oid) -> CliResult<()> {
    let mut before = tree_sides(repo, &tree_of(repo, head)?)?;
    let work = work_tree(repo)?;
    let line_ends = EolConfig::load(repo.common_dir());
    let _lock = crate::index_lock::hold(repo)?;
    let mut index = read_index(repo)?;
    let unchanged = |entry: &IndexEntry| {
        let side = before.get(&entry.path);
        entry.stage() == 0 && side.is_some_and(|s| (s.mode, s.oid) == (entry.mode, entry.oid))
    };
    let is_below = |path: &str| verify_no_symlink_ancestors(&work, path).is_ok();
    let (kept, changed): (Vec<_>, Vec<_>) = index.entries.into_iter().partition(unchanged);
    for entry in changed.iter().filter(|e| !before.contains_key(&e.path)) {
        let file = work.join(&entry.path);
        if is_below(&entry.path) && std::fs::remove_file(&file).is_ok() {
            remove_empty_parents(&work, &file);
        }
    }
    before.retain(|path, _| kept.binary_search_by(|e| e.path.cmp(path)).is_err());
    index.entries = kept;
    for (path, side) in &before {
        index.entries.push(if is_below(path) {
            checkout_side(repo, &work, &line_ends, path, side)?;
            entry_of_written(&work, path, side.oid, side.mode)?
        } else {
            entry_for(path, side, 0)
        });
    }
    sort_entries(&mut index.entries);
    write_index(repo, &index)
}

/// The files of the index that are not in the work tree.
fn deleted_files(repo: &Repository) -> CliResult<Vec<PathBuf>> {
    let work = work_tree(repo)?;
    let entries = read_index(repo)?.entries;
    let files = entries.iter().map(|entry| work.join(&entry.path));
    Ok(files.filter(|f| f.symlink_metadata().is_err()).collect())
}

fn message_for(repo: &Repository, kept: &[(String, Oid)], o: &ManyOpts) -> CliResult<String> {
    if let Some(m) = &o.message {
        return Ok(format!("{m}\n"));
    }
    let input: String = kept
        .iter()
        .map(|(n, oid)| label_line(repo, n, oid))
        .collect();
    crate::cmd::plumbing_ext::fmt_merge_msg(repo, &input, None, o.into_name.as_deref(), o.log)
}

/// What `MERGE_MSG` says of the files with a conflict.
fn conflicts_text(repo: &Repository, o: &ManyOpts) -> CliResult<String> {
    let index = read_index(repo)?;
    let unmerged = index.entries.iter().filter(|e| e.stage() > 0);
    let mut paths: Vec<&str> = unmerged.map(|e| e.path.as_str()).collect();
    paths.dedup();
    let is_cut = o.rules.cleanup == Cleanup::Scissors;
    Ok(commit_cleanup::conflicts(paths, is_cut))
}
