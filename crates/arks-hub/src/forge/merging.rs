//! Merging a pull request: first the objects, then the base branch, then the record.
//!
//! A pull request is recorded as merged only when the base branch holds the merge. A
//! repository that cannot be read is an error and never the answer "no such branch" (#1556).

use super::git::{self, GitRepo};
use super::pulls::{approvals, head_of};
use crate::store::{HubStore, Pull, now_secs};
use arks_oid::Oid;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) struct Tips {
    base_dir: PathBuf,
    pub base: Option<Oid>,
    pub head: Option<Oid>,
}

/// The commits of the two branches; `None` stands for one that is not there. Without a Git
/// directory there are no branches at all.
pub(super) fn tips(st: &HubStore, p: &Pull) -> Result<Option<Tips>, String> {
    let Some(base_dir) = st.git_dir(&p.owner, &p.repo) else {
        return Ok(None);
    };
    let g = GitRepo::open(&base_dir)?;
    let (owner, repo, branch) = head_of(p);
    let head = if owner == p.owner {
        g.branch_tip(&branch)?
    } else if let Some(dir) = st.git_dir(&owner, &repo) {
        GitRepo::open(&dir)?.branch_tip(&branch)?
    } else {
        None
    };
    let base = g.branch_tip(&p.base)?;
    Ok(Some(Tips {
        base_dir,
        base,
        head,
    }))
}

/// Ensure a fork head's objects are present in the base repository.
fn import_head(st: &HubStore, p: &Pull, base_dir: &Path) -> Result<(), String> {
    let (owner, repo, _) = head_of(p);
    if owner != p.owner
        && let Some(dir) = st.git_dir(&owner, &repo)
    {
        git::union_objects(&dir, base_dir)?;
    }
    Ok(())
}

/// The base repository with the objects of both branches, and the commits of base and head;
/// `None` when a branch is not there.
pub(super) fn both_tips(st: &HubStore, p: &Pull) -> Result<Option<(GitRepo, Oid, Oid)>, String> {
    let Some(Tips {
        base_dir,
        base: Some(base),
        head: Some(head),
    }) = tips(st, p)?
    else {
        return Ok(None);
    };
    import_head(st, p, &base_dir)?;
    Ok(Some((GitRepo::open(&base_dir)?, base, head)))
}

/// The commits of `head` that `base` does not have, made again on top of `base`; `None` when
/// one of them conflicts.
pub(super) fn replay(g: &mut GitRepo, base: &Oid, head: &Oid) -> Result<Option<Oid>, String> {
    let mut tip = *base;
    let mut files = g.flatten(base)?;
    for (oid, commit) in g.whole_range(base, head)? {
        let parent = commit.parents.first().map(|parent| g.flatten(parent));
        let parent = parent.transpose()?.unwrap_or_default();
        let Ok(next) = git::merge_flat(&parent, &files, &g.flatten(&oid)?) else {
            return Ok(None);
        };
        let tree = g.write_flat(&next)?;
        let author = &commit.author;
        tip = g.write_commit(
            tree,
            vec![tip],
            &commit.message,
            &author.name,
            author.timestamp,
        )?;
        files = next;
    }
    Ok(Some(tip))
}

/// What a client asks for.
pub(super) struct Merge<'a> {
    pub method: &'a str,
    pub title: Option<&'a str>,
    pub message: Option<&'a str>,
    pub admin: bool,
    /// The head that the client has seen.
    pub expect: Option<&'a str>,
}

impl Merge<'_> {
    fn commit_message(&self, p: &Pull) -> String {
        let subject = match (self.title, self.method) {
            (Some(title), _) => title.to_string(),
            (None, "squash") => format!("{} (#{})", p.title, p.number),
            _ => format!("Merge pull request #{} from {}", p.number, p.head),
        };
        let body = match self.message {
            Some(message) => message,
            None if self.method == "merge" => &p.title,
            None => "",
        };
        if body.is_empty() {
            subject
        } else {
            format!("{subject}\n\n{body}")
        }
    }
}

/// Why the pull request itself does not let `method` go on.
fn not_open_for(st: &HubStore, p: &Pull, method: &str) -> Option<String> {
    if p.state != "open" || p.merged {
        return Some("Pull Request is not open".into());
    }
    if p.draft {
        return Some("Pull Request is still a draft".into());
    }
    let r = st.find_repo(&p.owner, &p.repo)?;
    let allowed = match method {
        "merge" => r.allow_merge_commit,
        "squash" => r.allow_squash_merge,
        "rebase" => r.allow_rebase_merge,
        _ => return Some(format!("invalid merge method {method:?}")),
    };
    (!allowed).then(|| format!("{method} merges are not allowed on this repository"))
}

/// Why the head that is there may not be merged, before its content is looked at.
fn refusal(
    st: &HubStore,
    p: &Pull,
    how: &Merge<'_>,
    head: Option<Oid>,
) -> Result<Option<String>, String> {
    if let (Some(want), Some(have)) = (how.expect, head.map(|o| o.to_hex()))
        && want != have
    {
        return Ok(Some(format!(
            "Head branch was modified. Review and try the merge again ({have})"
        )));
    }
    if how.admin {
        return Ok(None);
    }
    let sha = match head {
        Some(head) => head.to_hex(),
        None => super::status::key(st, &p.owner, &p.repo, &p.head)?,
    };
    let latest = super::status::latest(st, &p.owner, &p.repo, &sha);
    let ok = |ctx: &str| {
        let mut all = latest.iter();
        all.any(|s| s.context == ctx && s.state == "success")
    };
    let given = approvals(st, p);
    let why = super::rules::merge_blockers(st, &p.owner, &p.repo, &p.base, given, &ok, how.method);
    let broken = !why.is_empty();
    Ok(broken.then(|| format!("Repository rule violations found\n{}", why.join("\n"))))
}

/// Write the objects of the merge; no ref moves. The answer is the new tip of the base.
fn write_merge(
    g: &mut GitRepo,
    (base, head): (&Oid, &Oid),
    p: &Pull,
    how: &Merge<'_>,
    who: &str,
) -> Result<Result<Oid, String>, String> {
    let merged = match g.merge_commits(base, head)? {
        Ok(merged) => merged,
        Err(stop) => return Ok(Err(format!("Pull Request is not mergeable: {stop}"))),
    };
    let parents = match how.method {
        "merge" => vec![*base, *head],
        "squash" => vec![*base],
        _ => {
            let conflict = "Pull Request is not mergeable (rebase conflict)";
            return Ok(replay(g, base, head)?.ok_or_else(|| conflict.to_string()));
        }
    };
    let tree = g.write_flat(&merged)?;
    let message = how.commit_message(p);
    let tip = g.write_commit(tree, parents, &message, who, now_secs() as i64)?;
    Ok(Ok(tip))
}

/// Name the coming tip of the base in the pull request, which stays open. [`settle`] knows by
/// it that the base moved when the record does not come.
fn announce(st: &mut HubStore, idx: usize, tip: Option<&Oid>) -> Result<(), String> {
    let actor = st.actor.clone();
    let pm = &mut st.db.pulls[idx];
    pm.merge_commit_sha = tip.map(Oid::to_hex);
    pm.merged_by = tip.map(|_| actor);
    st.save()
}

fn record(st: &mut HubStore, idx: usize) {
    let now = now_secs();
    let pm = &mut st.db.pulls[idx];
    pm.merged = true;
    pm.state = "closed".into();
    pm.merged_at = Some(now);
    pm.closed_at = Some(now);
    pm.updated_at = now;
    pm.auto_merge = None;
}

/// Record a merge that moved the base branch and was stopped before its record.
pub(super) fn settle(st: &mut HubStore, idx: usize) -> Result<(), String> {
    let p = &st.db.pulls[idx];
    if p.merged || p.state != "open" {
        return Ok(());
    }
    let tip = p.merge_commit_sha.as_deref();
    let Some(tip) = tip.and_then(|sha| Oid::from_hex(sha).ok()) else {
        return Ok(());
    };
    let Some(dir) = st.git_dir(&p.owner, &p.repo) else {
        return Ok(());
    };
    let g = GitRepo::open(&dir)?;
    if let Some(base) = g.branch_tip(&p.base)?
        && g.is_ancestor(&tip, &base)?
    {
        record(st, idx);
        st.save()?;
    }
    Ok(())
}

/// [`settle`] for the pull requests of a repository. One that cannot be looked at now stays
/// open, and the next request asks again.
pub(super) fn settle_all(st: &mut HubStore, owner: &str, repo: &str) {
    for idx in 0..st.db.pulls.len() {
        let p = &st.db.pulls[idx];
        if p.owner == owner && p.repo == repo {
            let _ = settle(st, idx);
        }
    }
}

/// Merge a pull request; `Ok(Err(why))` is a refused merge (HTTP 405).
pub(super) fn merge(
    st: &mut HubStore,
    idx: usize,
    how: &Merge<'_>,
) -> Result<Result<Value, String>, String> {
    settle(st, idx)?;
    let p = st.db.pulls[idx].clone();
    if let Some(why) = not_open_for(st, &p, how.method) {
        return Ok(Err(why));
    }
    let seen = tips(st, &p)?;
    if let Some(why) = refusal(st, &p, how, seen.as_ref().and_then(|t| t.head))? {
        return Ok(Err(why));
    }
    let Some(Tips {
        base_dir,
        base: Some(base),
        head: Some(head),
    }) = seen
    else {
        let why = "Pull Request is not mergeable: a branch of it is not there";
        return Ok(Err(why.into()));
    };
    import_head(st, &p, &base_dir)?;
    let mut g = GitRepo::open(&base_dir)?;
    let who = st.actor.clone();
    let tip = match write_merge(&mut g, (&base, &head), &p, how, &who)? {
        Ok(tip) => tip,
        Err(why) => return Ok(Err(why)),
    };
    if !land(st, idx, &mut g, &base, &tip)? {
        let why = "Base branch was modified. Review and try the merge again.";
        return Ok(Err(why.into()));
    }
    let (owner, _, branch) = head_of(&p);
    let delete = st
        .find_repo(&p.owner, &p.repo)
        .is_some_and(|r| r.delete_branch_on_merge);
    if delete && owner == p.owner && branch != p.base {
        let _ = g.delete_branch_at(&branch, &head);
    }
    Ok(Ok(json!({
        "sha": tip.to_hex(),
        "merged": true,
        "message": "Pull Request successfully merged",
        "number": p.number,
        "state": "closed",
        "merge_method": how.method,
    })))
}

/// Move the base from `base` to `tip`, then record it. `false`: the base has moved since it
/// was read; nothing is recorded.
fn land(
    st: &mut HubStore,
    idx: usize,
    g: &mut GitRepo,
    base: &Oid,
    tip: &Oid,
) -> Result<bool, String> {
    if let Err(e) = announce(st, idx, Some(tip)) {
        let pm = &mut st.db.pulls[idx];
        (pm.merge_commit_sha, pm.merged_by) = (None, None);
        return Err(e);
    }
    let branch = st.db.pulls[idx].base.clone();
    if !g.move_branch(&branch, tip, Some(base))? {
        announce(st, idx, None)?;
        return Ok(false);
    }
    record(st, idx);
    st.save()?;
    Ok(true)
}

/// Merge every open pull request of `owner/repo` with auto-merge enabled whose requirements
/// now pass (called after reviews change). One that fails stays open, and the others go on.
pub(super) fn try_auto_merge(st: &mut HubStore, owner: &str, repo: &str) {
    let pulls = st.db.pulls.iter().enumerate();
    let pending: Vec<(usize, String)> = pulls
        .filter(|(_, p)| p.owner == owner && p.repo == repo && p.state == "open")
        .filter_map(|(i, p)| p.auto_merge.clone().map(|m| (i, m)))
        .collect();
    for (idx, method) in pending {
        let how = Merge {
            method: &method,
            title: None,
            message: None,
            admin: false,
            expect: None,
        };
        if let Err(e) = merge(st, idx, &how) {
            let number = st.db.pulls[idx].number;
            eprintln!("arks forge API: {owner}/{repo}#{number}: auto-merge: {e}");
        }
    }
}

#[cfg(test)]
#[path = "tests_merging.rs"]
mod tests;
