//! `checkout --orphan` and `switch --orphan`: a branch without a commit.
//!
//! Primary: <https://git-scm.com/docs/git-checkout> and <https://git-scm.com/docs/git-switch>.

use super::{SwitchOpts, branch_ref, may_leave, move_files};
use crate::cmd::marked::Refusal;
use crate::cmd::operation;
use crate::cmd::reset_head::on_unborn_branch;
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// `checkout --orphan <new-branch> [<start-point>]`.
///
/// Points `HEAD` at an unborn branch (symbolic ref with no tip yet), and leaves
/// the index/worktree populated from `<start-point>` (default `HEAD`) so the
/// first commit has no parents. Cite: git-checkout(1) 2.39.0 `--orphan`.
pub(super) fn checkout_orphan(
    name: &str,
    start_point: Option<&str>,
    o: &SwitchOpts,
) -> CliResult<()> {
    let mut repo = open_repo()?;
    let head = repo.head_oid().ok();
    // Before the first commit there is nothing to move to.
    let start = match start_point {
        Some(start) => Some(resolve_rev(&repo, start)?),
        None if head.is_some() || on_unborn_branch(&repo)? => head,
        None => return Err(CliError::fatal("You are on a branch yet to be born")),
    };
    let full = branch_ref(name);
    if repo.refs().read(&full).is_ok() {
        return Err(CliError::fatal(format!(
            "a branch named '{name}' already exists"
        )));
    }
    // The index and work tree move to <start-point> like a branch switch.
    let work = work_tree(&repo)?;
    let _lock = may_leave(&repo, o)?;
    let carried = match start {
        Some(start) if o.force => {
            crate::cmd::working_tree::hard_reset_tree(&repo, &work, &start, Refusal::First)?;
            Vec::new()
        }
        Some(start) => move_files(&repo, &work, head.as_ref(), &start, o.keeps_ignored)?,
        None => Vec::new(),
    };
    // Unborn branch: symbolic HEAD only — do not create refs/heads/<name> yet.
    repo.refs_mut().set_symbolic("HEAD", &full)?;
    if !crate::util::quiet() {
        for l in &carried {
            println!("{l}");
        }
        eprintln!("Switched to a new branch '{name}'");
    }
    operation::end(&repo, !o.quiet)
}

pub(super) fn switch_orphan(name: &str) -> CliResult<()> {
    // git-switch --orphan: unborn branch; the HEAD tree's files leave the index
    // and work tree (refused when they carry local changes), others stay.
    let mut repo = open_repo()?;
    let full = branch_ref(name);
    if repo.refs().read(&full).is_ok() {
        return Err(CliError::fatal(format!(
            "a branch named '{name}' already exists"
        )));
    }
    operation::refuse_switch(&repo)?;
    let _lock = crate::index_lock::hold(&repo)?;
    operation::refuse_unmerged(&repo)?;
    let work = work_tree(&repo)?;
    let head_files = match repo.head_oid() {
        Ok(h) => crate::cmd::switch_tree::commit_files(&repo, &h)?,
        Err(_) => HashMap::new(),
    };
    let mut index = read_index(&repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let mut conflicts = Vec::new();
    let mut paths: Vec<&String> = head_files.keys().collect();
    paths.sort();
    for p in paths {
        let f = &head_files[p];
        let entry = index
            .entries
            .iter()
            .find(|e| e.path == *p && e.stage() == 0);
        let clean = match entry {
            Some(e) if e.oid == f.oid => fs::read(work.join(p)).ok().is_some_and(|b| {
                eol_cfg
                    .worktree_blob_oid(&repo, &work, p, Some(&e.oid), &b)
                    .ok()
                    == Some(f.oid)
            }),
            _ => false,
        };
        if !clean {
            conflicts.push(p.clone());
        }
    }
    if !conflicts.is_empty() {
        let mut msg = String::from(
            "error: Your local changes to the following files would be overwritten by checkout:\n",
        );
        for c in &conflicts {
            msg.push_str(&format!("\t{c}\n"));
        }
        msg.push_str(
            "Please commit your changes or stash them before you switch branches.\nAborting",
        );
        return Err(CliError::Exit(1, msg));
    }
    for p in head_files.keys() {
        let abs = work.join(p);
        if abs.is_file() || abs.is_symlink() {
            let _ = fs::remove_file(&abs);
            // Directories emptied by the removal go as well, as in Git;
            // `remove_dir` leaves one that still holds other files (#1014).
            // The directory that the command was started in stays too.
            let mut dir = abs.parent();
            while let Some(d) = dir {
                if d == work || is_start(d) || fs::remove_dir(d).is_err() {
                    break;
                }
                dir = d.parent();
            }
        }
    }
    index.entries.retain(|e| !head_files.contains_key(&e.path));
    write_index(&repo, &index)?;
    repo.refs_mut().set_symbolic("HEAD", &full)?;
    if !crate::util::quiet() {
        eprintln!("Switched to a new branch '{name}'");
    }
    operation::end(&repo, !crate::util::quiet())
}

/// Whether `dir` is the directory that the command was started in.
fn is_start(dir: &Path) -> bool {
    crate::util::cwd().is_ok_and(|start| {
        start == dir
            || matches!((start.canonicalize(), dir.canonicalize()), (Ok(a), Ok(b)) if a == b)
    })
}
