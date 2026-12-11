//! Lane base advancement onto landed commits and the checkout-behind guard.
//!
//! The composite projection is `HEAD + sum(lane.head - lane.base)`. Once part of a
//! lane's chain is contained in `HEAD`, the lane base has to follow it; otherwise the
//! lane's next commit is a three-way change against content `HEAD` already holds.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.8.

use crate::error::KineticError;
use crate::lanes::store::{
    acquire_lane_scoped_lock, acquire_worktree_lock, load_lane, load_lanes_map, save_lane,
};
use crate::lanes::{LaneRecord, lane_ref_name, worktree_id_for_repo};
use arks_object::Commit;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// Longest first-parent lane chain (`base..head`) inspected for landed commits.
const MAX_LANE_CHAIN: usize = 4096;
/// Commit budget for one bounded ancestry walk.
const MAX_ANCESTRY_WALK: usize = 100_000;
/// Tolerated committer clock skew when pruning an ancestry walk by commit time.
pub(crate) const CLOCK_SKEW_SECS: i64 = 86_400;

/// A lane whose landed base is no longer contained in the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutBehindLane {
    pub lane: String,
    pub lane_base_oid: String,
    pub head_oid: String,
}

impl CheckoutBehindLane {
    /// One-line diagnostic naming the lane, its base, and the current `HEAD`.
    pub fn message(&self) -> String {
        let short = |s: &str| s[..8.min(s.len())].to_string();
        format!(
            "checkout moved behind lane `{lane}` (lane base {base}, HEAD now {head}); move the checkout forward to include {base} again or delete the lane with `arks lane delete {lane} --force`",
            lane = self.lane,
            base = short(&self.lane_base_oid),
            head = short(&self.head_oid),
        )
    }
}

pub(crate) fn decode_commit(repo: &Repository, oid: &Oid) -> Option<Commit> {
    let raw = repo.get_object(oid).ok()?;
    Commit::decode(&raw.payload).ok()
}

/// Commits reachable from `tip` (inclusive), not expanding past commits older than
/// `min_time` and stopping after [`MAX_ANCESTRY_WALK`] commits.
///
/// Returns `None` when the budget is exhausted, so callers can fall back to
/// "unknown" instead of acting on a truncated set.
pub(crate) fn reachable_since(repo: &Repository, tip: &Oid, min_time: i64) -> Option<HashSet<Oid>> {
    let mut seen: HashSet<Oid> = HashSet::new();
    let mut queue: VecDeque<Oid> = VecDeque::new();
    seen.insert(*tip);
    queue.push_back(*tip);
    while let Some(oid) = queue.pop_front() {
        if seen.len() > MAX_ANCESTRY_WALK {
            return None;
        }
        let Some(commit) = decode_commit(repo, &oid) else {
            continue;
        };
        if commit.committer.timestamp < min_time {
            continue;
        }
        for parent in commit.parents {
            if seen.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    Some(seen)
}

/// First-parent chain from `head` down to, and excluding, `base`. `None` when
/// `base` is not on the chain within [`MAX_LANE_CHAIN`] commits.
fn lane_chain(repo: &Repository, head: &Oid, base: &Oid) -> Option<Vec<Oid>> {
    let mut chain = Vec::new();
    let mut cur = *head;
    while cur != *base {
        if chain.len() >= MAX_LANE_CHAIN {
            return None;
        }
        chain.push(cur);
        cur = *decode_commit(repo, &cur)?.parents.first()?;
    }
    Some(chain)
}

/// Newest commit of the lane's own chain that the checkout `HEAD` contains, when
/// it differs from the recorded base.
fn landed_base_for(repo: &Repository, lane: &LaneRecord, head: &Oid) -> Option<Oid> {
    let base = Oid::from_hex(&lane.base_commit_oid).ok()?;
    let lane_head = Oid::from_hex(&lane.head_commit_oid).ok()?;
    if base == lane_head {
        return None;
    }
    let chain = lane_chain(repo, &lane_head, &base)?;
    if chain.contains(head) {
        return Some(*head);
    }
    // Every chain commit descends from the lane base, so history older than the
    // base commit cannot contain one.
    let base_time = decode_commit(repo, &base)?.committer.timestamp;
    let reachable = reachable_since(repo, head, base_time.saturating_sub(CLOCK_SKEW_SECS))?;
    chain.into_iter().find(|c| reachable.contains(c))
}

/// `HEAD`, when `lane` was created on the checkout, has no commits of its own and
/// its base is an ancestor of `HEAD` that `HEAD` has moved past.
///
/// A lane created from another revision (`arks lane create --from <rev>`) keeps
/// the base it was given.
///
/// Such a lane contributes nothing to the projection (`head - base` is empty), so
/// its anchor can follow the checkout. Left behind, the lane's first commit is
/// projected onto the old base and an edit next to lines a newer commit added is
/// reported as a conflict with the lane base (#986).
fn empty_lane_anchor_for(repo: &Repository, lane: &LaneRecord, head: &Oid) -> Option<Oid> {
    if !lane.follows_checkout || lane.base_commit_oid != lane.head_commit_oid {
        return None;
    }
    let base = Oid::from_hex(&lane.base_commit_oid).ok()?;
    if base == *head {
        return None;
    }
    let base_time = decode_commit(repo, &base)?.committer.timestamp;
    let reachable = reachable_since(repo, head, base_time.saturating_sub(CLOCK_SKEW_SECS))?;
    reachable.contains(&base).then_some(*head)
}

fn advance_lanes(repo: &Repository, cur_wt: &str) -> Result<Vec<String>, KineticError> {
    let Ok(head) = repo.head_oid() else {
        return Ok(Vec::new());
    };
    let lanes = load_lanes_map(repo.common_dir())?;
    let mut advanced = Vec::new();
    for lane in lanes.values() {
        if !lane.is_applied_in(cur_wt) {
            continue;
        }
        let empty_anchor = empty_lane_anchor_for(repo, lane, &head);
        let Some(new_base) = empty_anchor.or_else(|| landed_base_for(repo, lane, &head)) else {
            continue;
        };
        let _lane_lock = acquire_lane_scoped_lock(repo.common_dir(), &lane.name, "lane anchor")?;
        // Re-read under the lane lock and re-check against the live record.
        let mut live = load_lane(repo.common_dir(), &lane.name)?;
        if live.base_commit_oid != lane.base_commit_oid
            || live.head_commit_oid != lane.head_commit_oid
        {
            continue;
        }
        live.base_commit_oid = new_base.to_hex();
        if empty_anchor.is_some() {
            // Still a lane without commits: base and head move together.
            live.head_commit_oid = new_base.to_hex();
        } else {
            live.base_landed = true;
        }
        save_lane(repo.common_dir(), &live)?;
        advanced.push(live.name);
    }
    Ok(advanced)
}

/// Advance the base of every lane applied in this worktree onto the newest commit
/// of its own chain that `HEAD` contains. Returns the names of the advanced lanes.
///
/// Takes the worktree lock; use [`reanchor_landed_lanes_locked`] when the caller
/// already holds it.
pub fn reanchor_landed_lanes(repo: &Repository) -> Result<Vec<String>, KineticError> {
    let cur_wt = worktree_id_for_repo(repo);
    let _wt_lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane anchor")?;
    advance_lanes(repo, &cur_wt)
}

/// [`reanchor_landed_lanes`] for a caller that already holds the worktree lock.
pub fn reanchor_landed_lanes_locked(repo: &Repository) -> Result<Vec<String>, KineticError> {
    let cur_wt = worktree_id_for_repo(repo);
    advance_lanes(repo, &cur_wt)
}

/// Report a lane whose landed base is no longer contained in the checkout because
/// `HEAD` is now a strict ancestor of it.
pub fn lane_checkout_behind(repo: &Repository, lane: &LaneRecord) -> Option<CheckoutBehindLane> {
    if !lane.base_landed {
        return None;
    }
    let head = repo.head_oid().ok()?;
    let base = Oid::from_hex(&lane.base_commit_oid).ok()?;
    if head == base {
        return None;
    }
    let head_time = decode_commit(repo, &head)?.committer.timestamp;
    let below_base = reachable_since(repo, &base, head_time.saturating_sub(CLOCK_SKEW_SECS))?;
    below_base.contains(&head).then(|| CheckoutBehindLane {
        lane: lane.name.clone(),
        lane_base_oid: lane.base_commit_oid.clone(),
        head_oid: head.to_hex(),
    })
}

/// Lane maps before and after [`repoint_integrated_lanes`], plus the re-pointed names.
pub type RepointedLanes = (
    BTreeMap<String, LaneRecord>,
    BTreeMap<String, LaneRecord>,
    Vec<String>,
);

/// Move every lane applied in this worktree whose head is an integrated source
/// commit onto the corresponding integration commit (head and base), when that
/// commit is contained in the checkout `HEAD`. Updates `refs/arks/lanes/<name>`.
pub fn repoint_integrated_lanes(
    repo: &mut Repository,
    source_to_integrated: &HashMap<Oid, Oid>,
) -> Result<RepointedLanes, KineticError> {
    let cur_wt = worktree_id_for_repo(repo);
    let _wt_lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "swarm integrate")?;
    let pre = load_lanes_map(repo.common_dir())?;
    let mut post = pre.clone();
    let mut repointed = Vec::new();
    let Ok(head) = repo.head_oid() else {
        return Ok((pre, post, repointed));
    };
    for lane in pre.values() {
        if !lane.is_applied_in(&cur_wt) {
            continue;
        }
        let Ok(lane_head) = Oid::from_hex(&lane.head_commit_oid) else {
            continue;
        };
        let Some(landed) = source_to_integrated.get(&lane_head).copied() else {
            continue;
        };
        let contained = landed == head
            || decode_commit(repo, &landed).is_some_and(|c| {
                reachable_since(
                    repo,
                    &head,
                    c.committer.timestamp.saturating_sub(CLOCK_SKEW_SECS),
                )
                .is_some_and(|set| set.contains(&landed))
            });
        if !contained {
            continue;
        }
        let landed_hex = landed.to_hex();
        if lane.head_commit_oid == landed_hex && lane.base_commit_oid == landed_hex {
            continue;
        }
        let _lane_lock =
            acquire_lane_scoped_lock(repo.common_dir(), &lane.name, "swarm integrate")?;
        let mut live = load_lane(repo.common_dir(), &lane.name)?;
        if live.head_commit_oid != lane.head_commit_oid {
            continue;
        }
        live.head_commit_oid = landed_hex.clone();
        live.base_commit_oid = landed_hex;
        live.base_landed = true;
        save_lane(repo.common_dir(), &live)?;
        repo.refs_mut()
            .update(&lane_ref_name(&live.name), &landed, None)?;
        repointed.push(live.name.clone());
        post.insert(live.name.clone(), live);
    }
    Ok((pre, post, repointed))
}

/// Tree handed to commit hooks as the index of a lane commit: the checked-out
/// `HEAD` tree with only the paths this commit changes taken from `preview_tree`.
///
/// A lane commit is built on the lane head, which lags `HEAD` once the branch has
/// moved on. An index holding the lane's own tree would make `git diff --cached`
/// inside a hook list every path that differs between the lane head and `HEAD`,
/// reversed. With this tree the staged set a hook computes is the commit's own
/// change (#978). Falls back to `preview_tree` on an unborn `HEAD`.
pub fn lane_commit_hook_tree(
    repo: &mut Repository,
    lane_head: &Oid,
    preview_tree: Oid,
) -> Result<Oid, KineticError> {
    let Ok(head) = repo.head_oid() else {
        return Ok(preview_tree);
    };
    let (Some(head_commit), Some(lane_commit)) =
        (decode_commit(repo, &head), decode_commit(repo, lane_head))
    else {
        return Ok(preview_tree);
    };
    if head_commit.tree == lane_commit.tree {
        return Ok(preview_tree);
    }
    let oid_kind = crate::lanes::projection::oid_kind_for(repo);
    let lane_flat = crate::absorb::flatten_tree_with_mode(repo, oid_kind, lane_commit.tree)?;
    let preview_flat = crate::absorb::flatten_tree_with_mode(repo, oid_kind, preview_tree)?;
    let mut hook_flat = crate::absorb::flatten_tree_with_mode(repo, oid_kind, head_commit.tree)?;
    let changed: Vec<&String> = lane_flat
        .keys()
        .chain(preview_flat.keys())
        .filter(|path| lane_flat.get(*path) != preview_flat.get(*path))
        .collect();
    for path in changed {
        match preview_flat.get(path) {
            Some(entry) => {
                hook_flat.insert(path.clone(), *entry);
            }
            None => {
                hook_flat.remove(path);
            }
        }
    }
    crate::absorb::write_flat_tree(repo, repo.object_format(), &hook_flat)
}
