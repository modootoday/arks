//! The branches and tags of a `fast-import` stream: what a name in the stream stands for, and
//! the refs that are written at a `checkpoint` and at the end of the stream.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>, sections "from", "reset", "checkpoint" and
//! "Parallel Operation". What the page leaves open is in [[sot:root/cli-surface]].

use crate::cmd::plumbing_ext::RefOp;
use crate::cmd::shared::{ObjKind, is_ancestor, parse_git_date, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::reflog::{append_reflog, log_path_for_ref};
use arks_config::{ConfigSet, IdentRole};
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap};

struct Branch {
    name: String,
    /// `None`: named in the stream, without a commit so far.
    tip: Option<Oid>,
    /// `from` with the all-zero id: the ref goes when the refs are written.
    delete: bool,
}

/// The names that a stream has used. No ref changes before [`StreamRefs::write`].
#[derive(Default)]
pub(super) struct StreamRefs {
    branches: Vec<Branch>,
    /// Where a name is in `branches`.
    places: HashMap<String, usize>,
    tags: Vec<(String, Oid)>,
    /// `--force` or `feature force`: also branches that lose commits are written.
    pub(super) force: bool,
}

impl StreamRefs {
    /// The branch of a `commit` or `reset`. A name that the stream has not used before has no
    /// commit, also when there is such a ref.
    pub(super) fn open(&mut self, name: &str) -> CliResult<Option<Oid>> {
        if let Some(b) = self.known(name) {
            return Ok(b.tip);
        }
        if !arks_refs::is_valid_refname_allow_onelevel(name) {
            return Err(CliError::fatal(format!(
                "Branch name doesn't conform to GIT standards: {name}"
            )));
        }
        self.places.insert(name.to_string(), self.branches.len());
        self.branches.push(Branch {
            name: name.to_string(),
            tip: None,
            delete: false,
        });
        Ok(None)
    }

    /// Give the branch its commit; `None` with `delete` takes the ref away.
    pub(super) fn set(&mut self, name: &str, tip: Option<Oid>, delete: bool) {
        if let Some(&at) = self.places.get(name) {
            let b = &mut self.branches[at];
            b.tip = tip;
            b.delete = delete;
        }
    }

    pub(super) fn add_tag(&mut self, full_name: String, oid: Oid) {
        self.tags.push((full_name, oid));
    }

    fn known(&self, name: &str) -> Option<&Branch> {
        self.places.get(name).map(|&at| &self.branches[at])
    }

    /// `from <commit-ish>` of the branch `of`: its commit, or `None` for no ancestor.
    pub(super) fn from(
        &self,
        repo: &Repository,
        marks: &BTreeMap<u32, Oid>,
        of: &str,
        rev: &str,
    ) -> CliResult<Option<Oid>> {
        if rev == of {
            return Err(CliError::fatal(format!(
                "Can't create a branch from itself: {rev}"
            )));
        }
        if let Some(b) = self.known(rev) {
            return Ok(b.tip);
        }
        if rev.starts_with(':') {
            return marked_commit(repo, marks, rev).map(Some);
        }
        if is_null(rev) {
            return Ok(None);
        }
        let oid = expression(repo, rev)?;
        peel_to_kind(repo, &oid, ObjKind::Commit, rev)
            .map(Some)
            .map_err(|_| CliError::fatal(format!("Not a valid commit: {}", oid.to_hex())))
    }

    /// `merge <commit-ish>`. A branch without a commit gives the all-zero id, as it does in git.
    pub(super) fn merge(
        &self,
        repo: &Repository,
        marks: &BTreeMap<u32, Oid>,
        rev: &str,
    ) -> CliResult<Oid> {
        if let Some(b) = self.known(rev) {
            return match b.tip {
                Some(oid) => Ok(oid),
                None => Ok(Oid::from_hex(&"0".repeat(repo.oid_kind().hex_len()))?),
            };
        }
        if rev.starts_with(':') {
            return marked_commit(repo, marks, rev);
        }
        peel_to_kind(repo, &expression(repo, rev)?, ObjKind::Commit, rev)
            .map_err(|_| CliError::fatal(format!("Not a valid commit: {rev}")))
    }

    /// `from` of a `tag`: an object of any kind, an annotated tag as it is.
    pub(super) fn tagged(
        &self,
        repo: &Repository,
        marks: &BTreeMap<u32, Oid>,
        rev: &str,
    ) -> CliResult<Oid> {
        if let Some(b) = self.known(rev) {
            return b
                .tip
                .ok_or_else(|| CliError::fatal("Can't tag an empty branch."));
        }
        if rev.starts_with(':') {
            return mark(marks, rev);
        }
        expression(repo, rev)
    }

    /// Write every branch and then the tags. `false`: at least one was not written, which has
    /// been said on stderr; the others are written all the same.
    pub(super) fn write(&self, repo: &mut Repository) -> CliResult<bool> {
        let cfg = ConfigSet::load(Some(repo.git_dir()));
        let mut all = true;
        let mut late = None;
        // HEAD first, as in git: a branch that HEAD is on is then compared with what HEAD wrote.
        let mut branches: Vec<&Branch> = self.branches.iter().collect();
        branches.sort_by_key(|b| b.name != "HEAD");
        for b in branches {
            if b.tip.is_some() || b.delete {
                all &= self.write_branch(repo, &cfg, b, &mut late)?;
            }
        }
        if let Some(e) = late {
            return Err(e);
        }
        let mut names: Vec<&str> = self.tags.iter().map(|(name, _)| name.as_str()).collect();
        names.sort_unstable();
        if let Some(twice) = names.windows(2).find(|w| w[0] == w[1]) {
            let name = twice[0];
            eprintln!("error: multiple updates for ref '{name}' not allowed");
            return Ok(false);
        }
        if let Some(why) = blocked(repo, &names)? {
            eprintln!("error: {why}");
            return Ok(false);
        }
        for (name, oid) in &self.tags {
            all &= move_ref(repo, &cfg, name, Some(*oid), &mut None)?;
        }
        Ok(all)
    }

    fn write_branch(
        &self,
        repo: &mut Repository,
        cfg: &ConfigSet,
        b: &Branch,
        late: &mut Option<CliError>,
    ) -> CliResult<bool> {
        let old = repo.refs().resolve(&b.name).ok();
        if let (Some(old), Some(new), false) = (old, b.tip, self.force)
            && old != new
        {
            let Ok(old_commit) = peel_to_kind(repo, &old, ObjKind::Commit, &b.name) else {
                eprintln!("error: Branch {} is missing commits.", b.name);
                return Ok(false);
            };
            if !is_ancestor(repo, &old_commit, &new)? {
                eprintln!(
                    "warning: Not updating {} (new tip {} does not contain {})",
                    b.name,
                    new.to_hex(),
                    old.to_hex()
                );
                return Ok(false);
            }
        }
        move_ref(repo, cfg, &b.name, b.tip, late)
    }
}

/// Why one of `names` cannot be written: git writes the tags together or not at all.
fn blocked(repo: &Repository, names: &[&str]) -> CliResult<Option<String>> {
    if let Some(bad) = names
        .iter()
        .find(|n| !arks_refs::is_valid_refname_allow_onelevel(n))
    {
        return Ok(Some(format!(
            "refusing to update ref with bad name '{bad}'"
        )));
    }
    if names.is_empty() {
        return Ok(None);
    }
    let there = repo.refs().list_refs("refs/tags/")?;
    let there = || {
        there
            .iter()
            .map(|(n, _)| n.as_str())
            .chain(names.iter().copied())
    };
    let is_below = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'));
    for name in names {
        if let Some(other) = there().find(|other| is_below(name, other) || is_below(other, name)) {
            return Ok(Some(format!(
                "cannot lock ref '{name}': '{other}' exists; cannot create '{name}'"
            )));
        }
    }
    Ok(None)
}

/// Move the ref `name` stands for, through a symbolic ref such as `HEAD`, or delete it.
/// `false`: it was not written, which has been said on stderr. `late`: the ref moved, and what
/// kept `HEAD` from noting it ends the import after the last branch.
fn move_ref(
    repo: &mut Repository,
    cfg: &ConfigSet,
    name: &str,
    new: Option<Oid>,
    late: &mut Option<CliError>,
) -> CliResult<bool> {
    let op = RefOp {
        name: name.to_string(),
        new: Some(new),
        old: None,
        no_deref: false,
        verify: false,
    };
    let target = op.target(repo);
    let on_head = target != "HEAD"
        && matches!(repo.refs().read("HEAD"), Ok(RefTarget::Symbolic(t)) if t == target);
    let old = repo.refs().resolve(&target).ok();
    let moves = new.is_none() || new != old;
    let mut logs = Vec::new();
    if new.is_some() {
        // When nothing moves, git notes it for the HEAD on that branch, and only there.
        logs.extend(moves.then_some(target.as_str()));
        logs.extend(on_head.then_some("HEAD"));
        logs.retain(|name| is_logged(repo, cfg, name));
        if !logs.is_empty() {
            match has_committer(cfg) {
                Ok(true) => {}
                Ok(false) => logs.clear(),
                Err(e) if name != "HEAD" && logs == ["HEAD"] => {
                    logs.clear();
                    late.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(said((|| {
        if moves {
            op.write(repo, &target)?;
        }
        let Some(new) = new else { return Ok(()) };
        for log in logs {
            append_reflog(repo, log, old.as_ref(), &new, "fast-import")?;
        }
        Ok(())
    })()))
}

/// Whether a move of the ref `name` is noted: `core.logAllRefUpdates` of git-config(1).
fn is_logged(repo: &Repository, cfg: &ConfigSet, name: &str) -> bool {
    let set = cfg.get("core.logallrefupdates");
    if set
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("always"))
    {
        return true;
    }
    let kinds = ["refs/heads/", "refs/remotes/", "refs/notes/"];
    let set_or_not_bare = cfg
        .get_bool("core.logallrefupdates")
        .unwrap_or_else(|| !repo.is_bare_with(cfg.get_bool("core.bare")));
    let ordinary = name == "HEAD" || kinds.iter().any(|kind| name.starts_with(kind));
    ordinary && set_or_not_bare || log_path_for_ref(repo, name).is_file()
}

/// Whether there is a name and an address for a reflog entry; without them the refs are written
/// and the entry is not. An invalid date ends the command before the ref moves, as in git.
fn has_committer(cfg: &ConfigSet) -> CliResult<bool> {
    if let Ok(date) = std::env::var("GIT_COMMITTER_DATE")
        && !date.trim().is_empty()
        && parse_git_date(&date).is_none()
    {
        return Err(CliError::fatal(format!("invalid date format: {date}")));
    }
    Ok(arks_config::resolve_ident(cfg, IdentRole::Committer).is_ok())
}

/// Print what went wrong with one ref, and whether it was written.
fn said(done: CliResult<()>) -> bool {
    let Err(e) = done else { return true };
    let text = e.to_string();
    let text = text.strip_prefix("fatal: ").unwrap_or(&text);
    eprintln!("error: {}", text.strip_prefix("error: ").unwrap_or(text));
    false
}

pub(super) fn is_null(rev: &str) -> bool {
    rev.len() >= 40 && rev.bytes().all(|b| b == b'0')
}

fn expression(repo: &Repository, rev: &str) -> CliResult<Oid> {
    resolve_rev(repo, rev)
        .map_err(|_| CliError::fatal(format!("Invalid ref name or SHA1 expression: {rev}")))
}

fn mark(marks: &BTreeMap<u32, Oid>, rev: &str) -> CliResult<Oid> {
    let number = rev[1..].parse::<u32>().ok();
    number
        .and_then(|n| marks.get(&n).copied())
        .ok_or_else(|| CliError::fatal(format!("mark {rev} not declared")))
}

fn marked_commit(repo: &Repository, marks: &BTreeMap<u32, Oid>, rev: &str) -> CliResult<Oid> {
    let oid = mark(marks, rev)?;
    if repo.get_object(&oid)?.kind != ObjectKind::Commit {
        return Err(CliError::fatal(format!("Mark {rev} not a commit")));
    }
    Ok(oid)
}
