//! The `HEAD` of every other worktree, which `--all` means as well.
//!
//! Cite: <https://git-scm.com/docs/git-rev-list> (`--all`, `--single-worktree`),
//! <https://git-scm.com/docs/git-worktree> (REFS: `main-worktree/HEAD`, `worktrees/<id>/HEAD`).

use crate::cmd::branch_cmd::fnmatch;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::Path;

/// Name and object of the `HEAD` of every worktree but the current one, the main one first.
/// One that is on a branch without a commit, or that cannot be read, is left out, as in git.
pub(crate) fn heads_elsewhere(repo: &Repository) -> CliResult<Vec<(String, Oid)>> {
    let common = repo.common_dir();
    let mut heads = Vec::new();
    let mut add = |name: String, dir: &Path| {
        if !same(dir, repo.git_dir())
            && let Some(oid) = Repository::open(dir).ok().and_then(|r| r.head_oid().ok())
        {
            heads.push((name, oid));
        }
    };
    add("main-worktree/HEAD".into(), common);
    let records = match std::fs::read_dir(common.join("worktrees")) {
        Ok(records) => records,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(heads),
        Err(e) => return Err(e.into()),
    };
    let mut names = Vec::new();
    for record in records {
        names.push(record?.file_name());
    }
    names.sort();
    for name in names {
        let dir = common.join("worktrees").join(&name);
        add(format!("worktrees/{}/HEAD", name.to_string_lossy()), &dir);
    }
    Ok(heads)
}

/// The heads that the pseudo revision `code` of the walk stands for: those of `--all`, less what
/// an `--exclude` before it matches.
pub(crate) fn heads_for(repo: &Repository, code: &str) -> CliResult<Vec<(String, Oid)>> {
    let (what, patterns) = code.split_once('\u{2}').unwrap_or((code, ""));
    if what != "all" {
        return Ok(Vec::new());
    }
    let excluded = |name: &str| {
        let mut patterns = patterns.split('\u{3}').filter(|p| !p.is_empty());
        patterns.any(|p| fnmatch(p.as_bytes(), name.as_bytes()))
    };
    let mut heads = heads_elsewhere(repo)?;
    heads.retain(|(name, _)| !excluded(name));
    Ok(heads)
}

fn same(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}
