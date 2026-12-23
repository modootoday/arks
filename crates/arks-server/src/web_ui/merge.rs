//! Pure-Rust Git object-store PR merge strategies (Fast-Forward, Squash, 3-Way Merge Commit)
//! and safe branch deletion for `arks serve` interactive Forge.

use super::load_commit;
use super::store::now_unix;
use crate::push_policy::Pusher;
use crate::ref_gate::{GateReject, GatedRefUpdate, apply_gated_ref_update};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::{PathEntries, PathMergeStop, Repository, merge_commit_paths};
use arks_store::ObjectStore;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStrategy {
    FastForward,
    Squash,
    MergeCommit,
}

impl MergeStrategy {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "squash" => Self::Squash,
            "merge" | "merge-commit" => Self::MergeCommit,
            _ => Self::FastForward,
        }
    }
}

#[derive(Debug)]
pub enum MergeError {
    NotFound(String),
    NonFastForward,
    Conflict(Vec<String>),
    Forbidden(String),
    PreconditionFailed(String),
    Failed(String),
}

impl From<GateReject> for MergeError {
    fn from(rej: GateReject) -> Self {
        match rej {
            GateReject::Forbidden(m) => Self::Forbidden(m),
            GateReject::PreconditionFailed(m) => Self::PreconditionFailed(m),
            GateReject::Conflict(m) | GateReject::Internal(m) => Self::Failed(m),
        }
    }
}

pub fn is_ancestor(repo: &Repository, ancestor: &Oid, tip: &Oid) -> bool {
    if ancestor == tip {
        return true;
    }
    let mut visited = HashSet::new();
    let mut stack = vec![*tip];
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        if cur == *ancestor {
            return true;
        }
        if let Some(c) = load_commit(repo, &cur) {
            for p in c.parents {
                stack.push(p);
            }
        }
    }
    false
}

/// The tree of the merge of `head_oid` into `base_oid`, written to the object store.
/// Paths that both sides changed in different ways end in [`MergeError::Conflict`].
fn build_merged_tree(
    repo: &mut Repository,
    base_oid: &Oid,
    head_oid: &Oid,
) -> Result<Oid, MergeError> {
    if is_ancestor(repo, base_oid, head_oid) {
        let head_commit = load_commit(repo, head_oid)
            .ok_or_else(|| MergeError::Failed("Unable to decode head commit".into()))?;
        return Ok(head_commit.tree);
    }
    let merged = merge_commit_paths(repo, base_oid, head_oid)
        .map_err(|e| MergeError::Failed(format!("merge error: {e}")))?
        .map_err(|stop| match stop {
            PathMergeStop::Conflicts(paths) => MergeError::Conflict(paths),
            PathMergeStop::Unrelated => MergeError::Failed(stop.to_string()),
        })?;
    write_nested_tree(repo, &merged)
}

#[derive(Default)]
struct DirNode {
    files: BTreeMap<String, (TreeMode, Oid)>,
    dirs: BTreeMap<String, DirNode>,
}

impl DirNode {
    fn insert(&mut self, parts: &[&str], mode: TreeMode, oid: Oid) {
        if parts.len() == 1 {
            self.files.insert(parts[0].to_string(), (mode, oid));
        } else if let Some((first, rest)) = parts.split_first() {
            self.dirs
                .entry((*first).to_string())
                .or_default()
                .insert(rest, mode, oid);
        }
    }

    fn write(self, repo: &mut Repository) -> Result<Oid, MergeError> {
        let mut entries = Vec::with_capacity(self.files.len() + self.dirs.len());
        for (name, (mode, oid)) in self.files {
            entries.push(TreeEntry { mode, name, oid });
        }
        for (name, child) in self.dirs {
            let sub_oid = child.write(repo)?;
            entries.push(TreeEntry {
                mode: TreeMode::Tree,
                name,
                oid: sub_oid,
            });
        }
        let tree =
            Tree::new(entries).map_err(|e| MergeError::Failed(format!("tree sort error: {e}")))?;
        let bytes = tree
            .encode()
            .map_err(|e| MergeError::Failed(format!("tree encode error: {e}")))?;
        let fmt = repo.object_format();
        let raw = RawObject {
            kind: ObjectKind::Tree,
            payload: bytes,
        };
        repo.store_mut()
            .put(fmt, &raw)
            .map_err(|e| MergeError::Failed(format!("tree write error: {e}")))
    }
}

pub(crate) fn write_nested_tree(
    repo: &mut Repository,
    files: &PathEntries,
) -> Result<Oid, MergeError> {
    let mut root = DirNode::default();
    for (path, (mode, oid)) in files {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if !parts.is_empty() {
            root.insert(&parts, *mode, *oid);
        }
    }
    root.write(repo)
}

/// Execute a PR merge into `refs/heads/<base_branch>` through [`apply_gated_ref_update`]
/// with the authenticated [`Pusher`] identity.
pub fn execute_pr_merge_as(
    repo: &mut Repository,
    base_branch: &str,
    head_branch: &str,
    strategy: MergeStrategy,
    custom_message: Option<&str>,
    pusher: &Pusher,
) -> Result<Oid, MergeError> {
    if head_branch == base_branch {
        return Err(MergeError::Failed(
            "Cannot merge branch into itself.".into(),
        ));
    }
    let target_ref = format!("refs/heads/{base_branch}");
    let head_ref = format!("refs/heads/{head_branch}");
    let base_oid = repo
        .refs()
        .resolve(&target_ref)
        .map_err(|_| MergeError::NotFound(format!("Base branch '{base_branch}' not found")))?;
    let head_oid = repo
        .refs()
        .resolve(&head_ref)
        .map_err(|_| MergeError::NotFound(format!("Head branch '{head_branch}' not found")))?;

    if base_oid == head_oid {
        return Ok(base_oid);
    }

    let new_oid = match strategy {
        MergeStrategy::FastForward => {
            if !is_ancestor(repo, &base_oid, &head_oid) {
                return Err(MergeError::NonFastForward);
            }
            head_oid
        }
        MergeStrategy::Squash | MergeStrategy::MergeCommit => {
            let merged_tree = build_merged_tree(repo, &base_oid, &head_oid)?;
            let head_commit = load_commit(repo, &head_oid)
                .ok_or_else(|| MergeError::Failed("Unable to decode head commit".into()))?;
            let now = now_unix();
            let committer = Signature {
                name: "arks-forge".into(),
                email: "forge@example.com".into(),
                timestamp: now,
                timezone: "+0000".into(),
            };
            let author = head_commit.author.clone();
            let default_msg = match strategy {
                MergeStrategy::Squash => format!(
                    "Squash merge branch '{head_branch}' into {base_branch}\n\n{}",
                    head_commit.message.trim()
                ),
                MergeStrategy::MergeCommit => {
                    format!("Merge branch '{head_branch}' into {base_branch}\n")
                }
                MergeStrategy::FastForward => unreachable!(),
            };
            let msg = custom_message
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!("{s}\n"))
                .unwrap_or(default_msg);
            let parents = match strategy {
                MergeStrategy::Squash => vec![base_oid],
                MergeStrategy::MergeCommit => vec![base_oid, head_oid],
                MergeStrategy::FastForward => unreachable!(),
            };
            let commit = Commit {
                tree: merged_tree,
                parents,
                author,
                committer,
                gpgsig: None,
                message: msg,
            };
            let bytes = commit
                .encode()
                .map_err(|e| MergeError::Failed(format!("commit encode error: {e}")))?;
            let fmt = repo.object_format();
            let raw = RawObject {
                kind: ObjectKind::Commit,
                payload: bytes,
            };
            repo.store_mut()
                .put(fmt, &raw)
                .map_err(|e| MergeError::Failed(format!("commit write error: {e}")))?
        }
    };

    let upd = GatedRefUpdate {
        refname: target_ref,
        old_oid: Some(base_oid),
        new_oid: Some(new_oid),
        allow_non_ff: false,
        pusher: pusher.clone(),
        allow_internal_arks_ref: false,
        trigger_ci: true,
    };
    crate::ref_gate::apply_gated_ref_update_interactive(repo, &upd).map_err(MergeError::from)?;
    Ok(new_oid)
}

/// Execute a PR merge into `refs/heads/<default_branch>` with atomic CAS ref update.
#[allow(dead_code)]
pub fn execute_pr_merge(
    repo: &mut Repository,
    default_branch: &str,
    head_branch: &str,
    strategy: MergeStrategy,
    custom_message: Option<&str>,
) -> Result<Oid, MergeError> {
    execute_pr_merge_as(
        repo,
        default_branch,
        head_branch,
        strategy,
        custom_message,
        &Pusher::local(),
    )
}

/// Safely delete a non-default, non-HEAD branch (`refs/heads/<branch>`) through [`apply_gated_ref_update`].
pub fn delete_branch_as(
    repo: &mut Repository,
    default_branch: &str,
    branch: &str,
    pusher: &Pusher,
) -> Result<(), MergeError> {
    if branch == default_branch {
        return Err(MergeError::Failed(
            "Cannot delete the repository default branch.".into(),
        ));
    }
    let full_ref = format!("refs/heads/{branch}");
    if let Ok(RefTarget::Symbolic(sym)) = repo.head_target()
        && sym == full_ref
    {
        return Err(MergeError::Failed(
            "Cannot delete the branch currently referenced by HEAD.".into(),
        ));
    }
    let oid = repo
        .refs()
        .resolve(&full_ref)
        .map_err(|_| MergeError::NotFound(format!("Branch '{branch}' not found")))?;
    let upd = GatedRefUpdate {
        refname: full_ref,
        old_oid: Some(oid),
        new_oid: None,
        allow_non_ff: false,
        pusher: pusher.clone(),
        allow_internal_arks_ref: false,
        trigger_ci: false,
    };
    apply_gated_ref_update(repo, &upd).map_err(MergeError::from)
}

/// Safely delete a non-default, non-HEAD branch (`refs/heads/<branch>`).
#[allow(dead_code)]
pub fn delete_branch(
    repo: &mut Repository,
    default_branch: &str,
    branch: &str,
) -> Result<(), MergeError> {
    delete_branch_as(repo, default_branch, branch, &Pusher::local())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use TreeMode::{Executable, File, Gitlink, Symlink};

    /// A bare repository with `main` as its branch.
    pub(in crate::web_ui) fn repository() -> (tempfile::TempDir, Repository) {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "r", "").unwrap();
        let repo = Repository::open(&bare).unwrap();
        (dir, repo)
    }

    pub(in crate::web_ui) fn entry(
        repo: &mut Repository,
        mode: TreeMode,
        text: &str,
    ) -> (TreeMode, Oid) {
        let blob = RawObject::new(ObjectKind::Blob, text);
        let format = repo.object_format();
        (mode, repo.store_mut().put(format, &blob).unwrap())
    }

    pub(in crate::web_ui) fn commit(
        repo: &mut Repository,
        parents: &[Oid],
        entries: &[(&str, (TreeMode, Oid))],
    ) -> Oid {
        let entries = entries.iter().map(|(path, e)| (path.to_string(), *e));
        let tree = write_nested_tree(repo, &entries.collect()).unwrap();
        let who = Signature {
            name: "T".into(),
            email: "t@example.com".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree,
            parents: parents.to_vec(),
            author: who.clone(),
            committer: who,
            gpgsig: None,
            message: "c\n".into(),
        };
        let format = repo.object_format();
        let commit = RawObject::new(ObjectKind::Commit, commit.encode().unwrap());
        repo.store_mut().put(format, &commit).unwrap()
    }

    fn merge(repo: &mut Repository, main: Oid, topic: Oid) -> Result<PathEntries, MergeError> {
        for (name, tip) in [("main", main), ("topic", topic)] {
            let name = format!("refs/heads/{name}");
            repo.refs_mut().update(&name, &tip, None).unwrap();
        }
        let squash = execute_pr_merge(repo, "main", "topic", MergeStrategy::Squash, None);
        repo.refs_mut()
            .update("refs/heads/main", &main, None)
            .unwrap();
        let merged = execute_pr_merge(repo, "main", "topic", MergeStrategy::MergeCommit, None);
        let [squash, merged] = [squash, merged].map(|tip| {
            let tip = tip?;
            Ok::<_, MergeError>(arks_repo::commit_entries(repo, &tip).unwrap())
        });
        assert_eq!(squash.as_ref().ok(), merged.as_ref().ok());
        merged
    }

    #[test]
    fn a_merge_keeps_modes_links_and_submodules() {
        let (_dir, mut repo) = repository();
        let link = entry(&mut repo, Symlink, "run");
        let run = entry(&mut repo, Executable, "x\n");
        let sub = (Gitlink, Oid::from_hex(&"1".repeat(40)).unwrap());
        let text = entry(&mut repo, File, "t\n");
        let all = [
            ("l", link),
            ("run", run),
            ("sub", sub),
            ("main", text),
            ("topic", text),
        ];
        let start = commit(&mut repo, &[], &all[..3]);
        let main = commit(&mut repo, &[start], &all[..4]);
        let topic = [all[0], all[1], all[2], all[4]];
        let topic = commit(&mut repo, &[start], &topic);
        let merged = merge(&mut repo, main, topic).unwrap();
        let all = all.map(|(path, entry)| (path.to_string(), entry));
        assert_eq!(merged, PathEntries::from(all));
    }

    #[test]
    fn unrelated_histories_are_not_merged() {
        let (_dir, mut repo) = repository();
        let text = entry(&mut repo, File, "t\n");
        let [main, topic] = ["main", "topic"].map(|path| commit(&mut repo, &[], &[(path, text)]));
        let stop = merge(&mut repo, main, topic).unwrap_err();
        assert!(matches!(stop, MergeError::Failed(why) if why.contains("unrelated histories")));
    }

    /// `main` and `topic` have merged each other, then `topic` took the change of `f` back.
    /// The two merge bases have different versions of `f`, so neither is taken for granted.
    #[test]
    fn a_merge_does_not_choose_between_two_merge_bases() {
        let (_dir, mut repo) = repository();
        let [a, b] = ["A\n", "B\n"].map(|text| entry(&mut repo, File, text));
        let start = commit(&mut repo, &[], &[("f", a)]);
        let one = commit(&mut repo, &[start], &[("f", b)]);
        let two = commit(&mut repo, &[start], &[("f", a), ("t", a)]);
        let both = [("f", b), ("t", a)];
        let main = commit(&mut repo, &[one, two], &[both[0], both[1], ("m", a)]);
        let topic = commit(&mut repo, &[two, one], &both);
        let topic = commit(&mut repo, &[topic], &[("f", a), ("t", a)]);
        for (main, topic) in [(main, topic), (topic, main)] {
            let conflict = merge(&mut repo, main, topic).unwrap_err();
            assert!(matches!(&conflict, MergeError::Conflict(paths) if paths == &["f"]));
        }
    }
}
