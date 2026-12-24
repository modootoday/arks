//! History selection helpers for `log`: `-L` line log, `--follow` rename
//! tracking, and `--source` tip attribution.

use super::options::LogOpts;
use crate::cmd::diffcore::{self, Content};
use crate::cmd::log_format::read_commit;
use crate::cmd::revwalk::{self, Walked};
use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_object::Commit;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};

/// `-L`: keep the commits that change the tracked ranges (newest first,
/// before `-n` / `--skip`) and return their patches (`\n` + text).
pub(super) fn line_log_select(
    repo: &Repository,
    opts: &LogOpts,
    paths: &[String],
    list: &mut Vec<Walked>,
) -> CliResult<HashMap<Oid, String>> {
    if !paths.is_empty() {
        return Err(CliError::fatal(
            "-L<range>:<file> cannot be used with pathspec",
        ));
    }
    let d = &opts.diff;
    if d.raw
        || d.name_only
        || d.name_status
        || d.numstat
        || d.stat
        || d.shortstat
        || d.dirstat.is_some()
        || d.summary
        || d.check
    {
        return Err(CliError::fatal(
            "-L does not yet support diff formats besides -p and -s",
        ));
    }
    let work = work_tree(repo)?;
    let specs = crate::cmd::line_log::parse_specs(&opts.line_ranges, &work)?;
    let tips = revwalk::resolve_tips(repo, &opts.rev, Some("HEAD"))?;
    let Some(tip) = tips.include.first().copied() else {
        list.clear();
        return Ok(HashMap::new());
    };
    let pairs: Vec<(Oid, Commit)> = list.iter().map(|w| (w.oid, w.commit.clone())).collect();
    let shown = crate::cmd::line_log::filter(repo, &pairs, tip, &specs, opts.rev.first_parent)?;
    let mut patches = HashMap::new();
    let mut keep = Vec::new();
    let mut all: Vec<Option<Walked>> = list.drain(..).map(Some).collect();
    for s in shown {
        if let Some(w) = all[s.index].take() {
            patches.insert(w.oid, format!("\n{}", s.patch.unwrap_or_default()));
            keep.push(w);
        }
    }
    *list = keep;
    Ok(patches)
}

pub(super) type FollowSpecs = HashMap<Oid, Vec<String>>;

/// `--follow`: walk history following a single file across exact and
/// similarity-based renames (primary: <https://git-scm.com/docs/git-log>).
///
/// Returns `(kept_commits, per_commit_pathspecs)` so diff renderers (`-p`,
/// `--stat`, `--name-status`, etc.) inspect the active path at each commit
/// (or `[old_path, new_path]` on rename commits).
pub(super) fn follow_select(
    repo: &Repository,
    opts: &LogOpts,
    tips: &revwalk::Tips,
) -> CliResult<(Vec<Walked>, FollowSpecs)> {
    let mut base_rev = opts.rev.clone();
    base_rev.specs.clear();
    base_rev.max_count = None;
    base_rev.skip = 0;
    base_rev.reverse = false;
    // Defer body/date/parent filters until after rename propagation so an
    // intermediate rename commit excluded by e.g. `--author` still switches
    // the tracked path for older commits.
    base_rev.authors.clear();
    base_rev.committers.clear();
    base_rev.greps.clear();
    base_rev.since = None;
    base_rev.until = None;
    base_rev.min_parents = None;
    base_rev.max_parents = None;
    // Topological order guarantees every child is visited strictly before all
    // of its parents during path propagation, even under timestamp skew.
    base_rev.order = Some(revwalk::Order::Topo);

    let mut topo_list = revwalk::walk(repo, &base_rev, tips)?;
    let target_path = opts.rev.specs[0].clone();
    let content = Content::new(repo);
    let mut detect_opts = opts.diff.clone();
    detect_opts.rename_limit = Some(0);
    if detect_opts.detect == diffcore::options::Detect::Off {
        detect_opts.detect = diffcore::options::Detect::Renames;
    }

    let mut active_paths: HashMap<Oid, String> = HashMap::new();
    for tip in &tips.include {
        active_paths
            .entry(*tip)
            .or_insert_with(|| target_path.clone());
    }
    if opts.rev.no_walk.is_some() {
        for g in tips.named.iter().filter_map(|one| one.commit.as_ref()) {
            active_paths
                .entry(*g)
                .or_insert_with(|| target_path.clone());
        }
    }

    let mut tree_cache: HashMap<Oid, Oid> =
        topo_list.iter().map(|w| (w.oid, w.commit.tree)).collect();
    let mut commit_tree = |oid: &Oid| -> CliResult<Oid> {
        if let Some(&t) = tree_cache.get(oid) {
            return Ok(t);
        }
        let t = crate::cmd::shared::commit_tree_fast(repo, oid)?;
        tree_cache.insert(*oid, t);
        Ok(t)
    };

    let msg_keep = revwalk::message_filter(&opts.rev);
    let mut kept_oids: HashSet<Oid> = HashSet::new();
    let mut follow_specs: HashMap<Oid, Vec<String>> = HashMap::new();
    let mut simplified_parents: HashMap<Oid, Vec<Oid>> = HashMap::new();

    for w in &topo_list {
        if w.boundary {
            continue;
        }
        let Some(tracked) = active_paths.remove(&w.oid) else {
            continue;
        };
        let cur_entry = crate::cmd::shared::tree_entry_mode_at(repo, &w.commit.tree, &tracked);
        let eff_parents: Vec<Oid> = if opts.rev.first_parent {
            w.commit.parents.iter().take(1).copied().collect()
        } else {
            w.commit.parents.clone()
        };

        let mut shown = false;
        let mut commit_spec: Vec<String> = Vec::new();
        let next_parents: Vec<Oid>;

        if eff_parents.is_empty() {
            if cur_entry.is_some() {
                shown = true;
                commit_spec.push(tracked);
            }
            next_parents = Vec::new();
        } else if eff_parents.len() > 1 {
            let mut same_parent: Option<Oid> = None;
            let mut all_same = true;
            for &p in &eff_parents {
                let pt = commit_tree(&p)?;
                let pe = crate::cmd::shared::tree_entry_mode_at(repo, &pt, &tracked);
                if pe == cur_entry {
                    same_parent.get_or_insert(p);
                } else {
                    all_same = false;
                }
            }
            let first_same = same_parent.is_some() && same_parent == eff_parents.first().copied();
            if opts.rev.full_history {
                shown = !all_same || opts.rev.sparse || opts.rev.rewrite;
                commit_spec.push(tracked.clone());
                for &p in &eff_parents {
                    active_paths.entry(p).or_insert_with(|| tracked.clone());
                }
                next_parents = eff_parents;
            } else if let Some(p) = same_parent {
                shown = opts.rev.sparse || (opts.rev.show_pulls && !first_same);
                if shown {
                    commit_spec.push(tracked.clone());
                }
                active_paths.entry(p).or_insert(tracked);
                next_parents = vec![p];
            } else {
                // Merge differs from all parents; check rename against first parent if added.
                let p0 = eff_parents[0];
                let p0_tree = commit_tree(&p0)?;
                let p0_entry = crate::cmd::shared::tree_entry_mode_at(repo, &p0_tree, &tracked);
                let mut next_path = tracked.clone();
                if cur_entry.is_some() && p0_entry.is_none() {
                    let mut pairs = diffcore::tree_pairs(
                        repo,
                        Some(&p0_tree),
                        Some(&w.commit.tree),
                        true,
                        false,
                        &[],
                    )?;
                    diffcore::rename::detect(&content, &detect_opts, &mut pairs, &[])?;
                    if let Some(old_path) = pairs.iter().find_map(|pair| {
                        if pair.is_rename_or_copy()
                            && pair.new.as_ref().is_some_and(|s| s.path == tracked)
                        {
                            pair.old.as_ref().map(|s| s.path.clone())
                        } else {
                            None
                        }
                    }) {
                        commit_spec.push(old_path.clone());
                        next_path = old_path;
                    }
                }
                commit_spec.push(tracked);
                shown = true;
                for &p in &eff_parents {
                    active_paths.entry(p).or_insert_with(|| next_path.clone());
                }
                next_parents = eff_parents;
            }
        } else {
            let p = eff_parents[0];
            let pt = commit_tree(&p)?;
            let par_entry = crate::cmd::shared::tree_entry_mode_at(repo, &pt, &tracked);
            if cur_entry == par_entry {
                shown = opts.rev.sparse;
                if shown {
                    commit_spec.push(tracked.clone());
                }
                active_paths.entry(p).or_insert(tracked);
            } else if cur_entry.is_some() && par_entry.is_none() {
                let mut pairs =
                    diffcore::tree_pairs(repo, Some(&pt), Some(&w.commit.tree), true, false, &[])?;
                diffcore::rename::detect(&content, &detect_opts, &mut pairs, &[])?;
                let renamed_from = pairs.iter().find_map(|pair| {
                    if pair.is_rename_or_copy()
                        && pair.new.as_ref().is_some_and(|s| s.path == tracked)
                    {
                        pair.old.as_ref().map(|s| s.path.clone())
                    } else {
                        None
                    }
                });
                shown = true;
                if let Some(old_path) = renamed_from {
                    commit_spec.push(old_path.clone());
                    commit_spec.push(tracked);
                    active_paths.entry(p).or_insert(old_path);
                } else {
                    commit_spec.push(tracked.clone());
                    active_paths.entry(p).or_insert(tracked);
                }
            } else {
                shown = true;
                commit_spec.push(tracked.clone());
                active_paths.entry(p).or_insert(tracked);
            }
            next_parents = vec![p];
        }

        simplified_parents.insert(w.oid, next_parents);

        if shown {
            let ts = w.commit.committer.timestamp;
            let np = w.commit.parents.len();
            let passes = opts.rev.since.is_none_or(|t| ts >= t)
                && opts.rev.until.is_none_or(|t| ts <= t)
                && opts.rev.min_parents.is_none_or(|m| np >= m)
                && opts.rev.max_parents.is_none_or(|m| np <= m)
                && msg_keep(&w.commit);
            if passes {
                kept_oids.insert(w.oid);
                follow_specs.insert(w.oid, commit_spec);
            }
        }
    }

    // Rewrite simplified parents to nearest kept ancestors so `--parents`,
    // `--children`, and `--graph` connect commits cleanly across skipped ones.
    if opts.rev.rewrite {
        let mut nearest: HashMap<Oid, Vec<Oid>> = HashMap::new();
        for w in topo_list.iter().rev() {
            let ps = simplified_parents
                .get(&w.oid)
                .cloned()
                .unwrap_or_else(|| w.parents.clone());
            let mut resolved = Vec::new();
            for p in &ps {
                if kept_oids.contains(p) {
                    if !resolved.contains(p) {
                        resolved.push(*p);
                    }
                } else if let Some(ancs) = nearest.get(p) {
                    for a in ancs {
                        if !resolved.contains(a) {
                            resolved.push(*a);
                        }
                    }
                }
            }
            if kept_oids.contains(&w.oid) {
                nearest.insert(w.oid, vec![w.oid]);
            } else {
                nearest.insert(w.oid, resolved.clone());
            }
            simplified_parents.insert(w.oid, resolved);
        }
        for w in &mut topo_list {
            if let Some(ps) = simplified_parents.remove(&w.oid) {
                w.parents = ps;
            }
        }
    }

    let mut kept: Vec<Walked> = topo_list
        .into_iter()
        .filter(|w| kept_oids.contains(&w.oid))
        .collect();

    if let Some(ord @ (revwalk::Order::Date | revwalk::Order::AuthorDate)) = opts.rev.order {
        let shown_set: HashSet<Oid> = kept.iter().map(|w| w.oid).collect();
        let mut by: HashMap<Oid, Walked> = kept.into_iter().map(|w| (w.oid, w)).collect();
        let ids: Vec<Oid> = by.keys().copied().collect();
        let sorted = crate::cmd::log_format::child_first_order(
            &ids,
            |x| {
                by[x]
                    .parents
                    .iter()
                    .copied()
                    .filter(|p| shown_set.contains(p))
                    .collect()
            },
            |x| match ord {
                revwalk::Order::AuthorDate => by[x].commit.author.timestamp,
                _ => by[x].commit.committer.timestamp,
            },
            crate::cmd::log_format::ChildFirst::Date,
        );
        kept = sorted.into_iter().filter_map(|x| by.remove(&x)).collect();
    }

    Ok((kept, follow_specs))
}

/// `--source`: the tip name each shown commit was first reached from
/// (tips walked newest first, as the walk visits them).
pub(super) fn sources(
    repo: &Repository,
    tips: &revwalk::Tips,
    list: &[Walked],
) -> CliResult<HashMap<Oid, String>> {
    let mut m: HashMap<Oid, String> = HashMap::new();
    let wanted: HashSet<Oid> = list.iter().map(|w| w.oid).collect();
    // Date-ordered propagation from the tips.
    let mut heap: std::collections::BinaryHeap<(i64, u64)> = std::collections::BinaryHeap::new();
    let mut by: HashMap<u64, Oid> = HashMap::new();
    let mut seq = u64::MAX;
    let mut seen = HashSet::new();
    for t in &tips.include {
        if seen.insert(*t) {
            let name = tips.names.get(t).cloned().unwrap_or_else(|| t.to_hex());
            m.entry(*t).or_insert(name);
            heap.push((read_commit(repo, t)?.committer.timestamp, seq));
            by.insert(seq, *t);
            seq -= 1;
        }
    }
    while let Some((_, k)) = heap.pop() {
        let oid = by[&k];
        let name = m.get(&oid).cloned().unwrap_or_default();
        for p in read_commit(repo, &oid)?.parents {
            m.entry(p).or_insert_with(|| name.clone());
            if seen.insert(p) && (wanted.contains(&p) || m.len() < 100_000) {
                heap.push((read_commit(repo, &p)?.committer.timestamp, seq));
                by.insert(seq, p);
                seq -= 1;
            }
        }
    }
    m.retain(|k, _| wanted.contains(k));
    Ok(m)
}
