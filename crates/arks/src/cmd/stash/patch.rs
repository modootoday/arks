//! `stash -p`: ask about each part of the changes.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`--patch`).

use super::{PushOpts, head_entry_map, list, lock, not_saved, put, tree_from_map, tree_of};
use crate::cmd::interactive_patch::cmd_stash_patch;
use crate::cmd::opt_parse::Parsed;
use crate::cmd::shared::{abbrev_hex, commit_signature, committer_signature};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index};
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_refs::RefTarget;

pub(super) fn stash_patch(o: &PushOpts, p: &Parsed) -> CliResult<()> {
    // git looks for a lock before it asks, and holds none while it asks.
    drop(lock::hold(&open_repo()?, o.refused())?);
    let mut a = vec!["-p".to_string()];
    if let Some(m) = p.value("message") {
        a.extend(["-m".to_string(), m]);
    }
    if p.on("quiet") {
        a.push("-q".to_string());
    }
    a.push("--".to_string());
    a.extend(p.args());
    a.extend(p.after_dashdash());
    cmd_stash_patch(&a, o.refused())
}

/// `stash push -p`: record a stash whose index is the current index and
/// whose work tree is HEAD with `selected` (path, mode and content, `None`
/// for a deletion) applied, then print git's "Saved ..." line.
/// `refused` is the status when the entry cannot be stored.
pub(crate) fn push_patch_stash(
    selected: &[(String, crate::cmd::add_patch::Side)],
    message: Option<&str>,
    quiet: bool,
    refused: u8,
) -> CliResult<()> {
    let mut repo = open_repo()?;
    let head = repo
        .head_oid()
        .map_err(|_| CliError::fatal("You do not have the initial commit yet"))?;
    let index = read_index(&repo)?;
    let i_tree = tree_of(&mut repo, &index.entries)?;
    let h_commit = crate::cmd::log_format::read_commit(&repo, &head)?;
    let mut map = head_entry_map(&repo, &h_commit.tree)?;
    for (path, side) in selected {
        match side {
            Some((mode, bytes)) => {
                let oid = put(&mut repo, ObjectKind::Blob, bytes.clone())?;
                map.insert(path.clone(), (oid, *mode));
            }
            None => {
                map.remove(path);
            }
        }
    }
    let w_tree = tree_from_map(&mut repo, &map)?;
    let branch = match repo.head_target()? {
        RefTarget::Symbolic(s) => s.strip_prefix("refs/heads/").unwrap_or(&s).to_string(),
        RefTarget::Direct(_) => "(no branch)".to_string(),
    };
    let base = format!(
        "{branch}: {} {}",
        abbrev_hex(&repo, &head, 7),
        crate::cmd::log_format::subject_line(&h_commit.message)
    );
    let author = commit_signature()?;
    let committer = committer_signature()?;
    let mut commit = |tree: Oid, parents: Vec<Oid>, msg: String| -> CliResult<Oid> {
        let c = Commit {
            tree,
            parents,
            author: author.clone(),
            committer: committer.clone(),
            gpgsig: None,
            message: msg,
        };
        let payload = c.encode()?;
        put(&mut repo, ObjectKind::Commit, payload)
    };
    let i_commit = commit(i_tree, vec![head], format!("index on {base}\n"))?;
    let w_msg = match message {
        Some(m) => format!("On {branch}: {m}"),
        None => format!("WIP on {base}"),
    };
    let w_commit = commit(w_tree, vec![head, i_commit], w_msg.clone())?;
    let repo = open_repo()?;
    list::add(&repo, &w_commit, &w_msg, &list::saver()?)
        .map_err(|why| not_saved(why, refused, quiet))?;
    if !quiet {
        println!("Saved working directory and index state {w_msg}");
    }
    Ok(())
}
