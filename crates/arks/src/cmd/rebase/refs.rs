//! The branches a rebase moves: the one it rebases, and those of
//! `--update-refs`. As git, the merge backend gives up when one of them has
//! moved since the start, and `--abort` puts the rebased one back.
//!
//! Cite: git-rebase(1), <https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---update-refs>.

use super::state::{read_lines, write_state};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::Path;

/// `<ref> <commit>` for the branches of `--update-refs` at the start.
const BEFORE: &str = "refs-before";
/// `<ref> <new commit> <old commit>` for each `update-ref` that ran.
const MOVED: &str = "update-refs";

/// Move `name` from `old` to `new`, or say as git why not.
fn move_ref(repo: &mut Repository, name: &str, old: Option<&Oid>, new: &Oid) -> Result<(), String> {
    let now = repo.refs().resolve(name).ok();
    let why = match (&now, old) {
        _ if now.as_ref() == old => match repo.refs_mut().update(name, new, old) {
            Ok(()) => return Ok(()),
            Err(e) => e.to_string(),
        },
        (Some(now), Some(old)) => {
            format!("is at {} but expected {}", now.to_hex(), old.to_hex())
        }
        (None, _) => format!("unable to resolve reference '{name}'"),
        (Some(_), None) => "reference already exists".into(),
    };
    Err(format!(
        "error: update_ref failed for ref '{name}': cannot lock ref '{name}': {why}"
    ))
}

/// Move the rebased branch to `head`; `orig` is where it was.
pub(super) fn finish_branch(
    repo: &mut Repository,
    name: &str,
    orig: &Oid,
    head: &Oid,
    onto: &str,
    apply: bool,
) -> CliResult<()> {
    // The apply backend of git does not look. The others find the branch moved when an earlier
    // `--continue` ended at a branch of `--update-refs`: only `--abort` and `--quit` are left.
    let old = if apply {
        repo.refs().resolve(name).ok()
    } else {
        Some(*orig)
    };
    if apply && old.as_ref() == Some(head) {
        return Ok(());
    }
    move_ref(repo, name, old.as_ref(), head)
        .map_err(|e| CliError::Exit(1, format!("{e}\nerror: could not update {name}")))?;
    let _ = crate::reflog::append_reflog(
        repo,
        name,
        old.as_ref(),
        head,
        &format!("rebase (finish): {name} onto {onto}"),
    );
    Ok(())
}

/// `--abort`: the branch goes back to `orig`.
pub(super) fn restore_branch(repo: &mut Repository, name: &str, orig: &Oid) -> CliResult<()> {
    let now = repo.refs().resolve(name).ok();
    if now.as_ref() == Some(orig) {
        return Ok(());
    }
    repo.refs_mut().update(name, orig, now.as_ref())?;
    let said = format!("rebase (abort): returning to {name}");
    let _ = crate::reflog::append_reflog(repo, name, now.as_ref(), orig, &said);
    Ok(())
}

/// Note where the branches of `--update-refs` are.
pub(super) fn record_before(dir: &Path, refs: &[(String, Oid)]) -> CliResult<()> {
    let text: String = refs
        .iter()
        .map(|(name, oid)| format!("{name} {}\n", oid.to_hex()))
        .collect();
    write_state(dir, BEFORE, &text)
}

/// An `update-ref` step: `name` gets the present HEAD at the end.
pub(super) fn record_move(repo: &Repository, dir: &Path, name: &str) -> CliResult<()> {
    let before = read_lines(&dir.join(BEFORE));
    let old = before
        .iter()
        .filter_map(|l| l.split_once(' '))
        .find(|(n, _)| *n == name)
        .map(|(_, hex)| hex.to_string())
        .or_else(|| repo.refs().resolve(name).ok().map(|o| o.to_hex()))
        .unwrap_or_default();
    let mut lines = read_lines(&dir.join(MOVED));
    lines.push(format!("{name} {} {old}", repo.head_oid()?.to_hex()));
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    write_state(dir, MOVED, &text)
}

/// Move the branches of `--update-refs` that have not moved since. Returns
/// what to say about them.
pub(super) fn move_others(repo: &mut Repository, dir: &Path) -> CliResult<String> {
    let (mut moved, mut left, mut why) = (String::new(), String::new(), String::new());
    for line in read_lines(&dir.join(MOVED)) {
        let mut words = line.split(' ');
        let (Some(name), Some(Ok(new))) = (words.next(), words.next().map(Oid::from_hex)) else {
            continue;
        };
        let old = words.next().and_then(|hex| Oid::from_hex(hex).ok());
        if repo.refs().resolve(name).ok() == Some(new) {
            continue;
        }
        match move_ref(repo, name, old.as_ref(), &new) {
            Ok(()) => {
                let said = "rewritten during rebase";
                let _ = crate::reflog::append_reflog(repo, name, old.as_ref(), &new, said);
                moved.push_str(&format!("\n\t{name}"));
            }
            Err(e) => {
                why.push_str(&format!("{e}\n"));
                left.push_str(&format!("\n\t{name}"));
            }
        }
    }
    let head = "Updated the following refs with --update-refs:";
    if !left.is_empty() {
        return Err(CliError::Exit(
            1,
            format!(
                "{why}{head}{moved}\nFailed to update the following refs with --update-refs:{left}"
            ),
        ));
    }
    if moved.is_empty() {
        return Ok(moved);
    }
    Ok(format!("{head}{moved}"))
}
