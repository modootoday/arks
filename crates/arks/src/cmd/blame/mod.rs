//! `blame` / `annotate` / `pickaxe`: per-line origin commits.
//!
//! The final file's lines start as one entry per `-L` range, owned by the
//! starting commit (or a fake "Not Committed Yet" / `--contents` commit
//! whose parent is HEAD or the given revision). Commits are processed
//! newest committer date first; each passes the parts of its entries that a
//! line diff against a parent leaves unchanged to that parent (an identical
//! blob takes everything), following whole-file renames. `-M` and `-C`
//! additionally look for moved / copied blocks in the parent's file and in
//! other files (`-C -C` / `-C -C -C` widen the search); `--ignore-rev`
//! commits hand changed lines to the nearest parent line; `--reverse`
//! walks children instead of parents; `-S` reads parents from a graft file.
//! Whatever no parent takes is blamed on the commit. Range bottoms, roots
//! (without `--root`) and commits older than `--since` are boundaries.
//! Output: default, `-c` (annotate), `-s`, `-e`, `-f`, `-n`, `-l`, `-t`,
//! `-b`, `--abbrev`, `--date`, `--score-debug`, `--color-lines`,
//! `--color-by-age`, `--porcelain`, `--line-porcelain`, `--incremental` and
//! `--show-stats`.
//! Primary: <https://git-scm.com/docs/git-blame>, <https://git-scm.com/docs/git-annotate>.
//!
//! Partial: `--show-stats` counts are an estimate of git's internal
//! counters, `--progress` prints nothing, `--encoding` does not re-encode.

mod ancestry;
mod engine;
mod lines;
mod options;
mod output;
mod start;
#[cfg(test)]
mod tests;

use crate::cmd::diffcore::xdiff::{Algo, LineOpts};
use crate::cmd::file_kind::FileKinds;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use ancestry::split_path_components;
use arks_oid::Oid;
use arks_repo::Repository;
use engine::{Engine, Entry, merge_adjacent};
use options::{Request, USAGE};
use start::Range;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

pub fn cmd_blame(args: &[String]) -> CliResult<()> {
    run(args, false, &mut std::io::stdout().lock())
}

pub fn cmd_annotate(args: &[String]) -> CliResult<()> {
    run(args, true, &mut std::io::stdout().lock())
}

/// `git blame` with its output written to `out` (terminal viewers capture it).
pub fn blame_to(args: &[String], out: &mut dyn Write) -> CliResult<()> {
    run(args, false, out)
}

fn run(args: &[String], annotate: bool, sink: &mut dyn Write) -> CliResult<()> {
    run_inner(None, args, annotate, sink)
}

#[cfg(test)]
fn run_in_repo(
    repo: &Repository,
    work: &Path,
    args: &[String],
    annotate: bool,
    sink: &mut dyn Write,
) -> CliResult<()> {
    run_inner(Some((repo, work)), args, annotate, sink)
}

fn run_inner(
    repo_override: Option<(&Repository, &Path)>,
    args: &[String],
    annotate: bool,
    sink: &mut dyn Write,
) -> CliResult<()> {
    let request = Request::read(args, annotate)?;
    let st = &request.form;
    let owned_repo: Option<(Repository, std::path::PathBuf)> = match repo_override {
        Some(_) => None,
        None => {
            let r = open_repo()?;
            let w = work_tree(&r)?;
            Some((r, w))
        }
    };
    let (repo, work): (&Repository, &Path) = match (repo_override, owned_repo.as_ref()) {
        (Some((r, w)), _) => (r, w),
        (None, Some((r, w))) => (r, w.as_path()),
        (None, None) => return Err(CliError::fatal("failed to open repository")),
    };
    let (revs, path_arg) = start::revisions_and_file(repo, work, &request)?;
    let path = crate::cmd::core::path_rel(work, &path_arg)?;
    let range = Range::of(repo, &revs)?;

    let mut eng = engine_for(repo, &path, &request);
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
    start::read_ignored(&mut eng, work, &cfg, &request)?;
    if let Some(g) = &request.graft_file {
        start::read_grafts(&mut eng, g)?;
    }
    for n in &range.negative {
        eng.uninteresting.extend(arks_repo::ancestor_set(repo, *n)?);
    }

    // The final file and its owner.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let final_origin = start::first_origin(&mut eng, work, &request, &range, &revs, now)?;
    let final_lines = eng.origins[final_origin].lines.clone();
    let total = final_lines.len();
    let plain: Vec<&[u8]> = (0..total)
        .map(|idx| {
            let l = final_lines.line(idx);
            l.strip_suffix(b"\n").unwrap_or(l)
        })
        .collect();
    let spans = if request.ranges.is_empty() {
        vec![(1, total)]
    } else {
        crate::cmd::line_range::parse_all(&request.ranges, &plain, &path)
            .map_err(|e| e.into_cli(USAGE.trim_end()))?
    };
    let mut start_entries = Vec::new();
    for (b, e) in spans {
        if total == 0 || b > e {
            continue;
        }
        start_entries.push(Entry {
            lno: b - 1,
            s_lno: b - 1,
            num: e - b + 1,
            origin: final_origin,
            ignored: false,
        });
    }

    let mailmap = crate::cmd::mailmap::Mailmap::load(repo, &cfg);
    let mut out = std::io::BufWriter::new(sink);
    if st.incremental {
        let mut told: HashSet<Oid> = HashSet::new();
        walk(&mut eng, final_origin, start_entries, |eng, e| {
            output::write_incremental(&mut out, eng, e, &mailmap, &mut told)
        })?;
        out.flush()?;
        return Ok(());
    }
    let ents = merge_adjacent(walk(&mut eng, final_origin, start_entries, |_, _| Ok(()))?);
    if st.porcelain {
        output::write_porcelain(&mut out, &mut eng, st, &ents, &plain, &mailmap)?;
    } else {
        let text = (&final_lines, plain.as_slice());
        output::write_text(&mut out, &mut eng, st, &ents, text, &mailmap, (&cfg, now))?;
    }
    if st.show_stats {
        output::write_stats(&mut out, &eng)?;
    }
    out.flush()?;
    Ok(())
}

fn engine_for<'a>(repo: &'a Repository, path: &str, request: &Request) -> Engine<'a> {
    Engine {
        repo,
        kinds: request.rev.textconv.then(|| FileKinds::new(Some(repo))),
        target_path: path.to_string(),
        target_path_parts: split_path_components(path)
            .into_iter()
            .map(|s| s.to_vec())
            .collect(),
        origins: Vec::new(),
        by_key: HashMap::new(),
        seen_commits: HashSet::new(),
        commits: HashMap::new(),
        lites: HashMap::new(),
        fake: None,
        line_opts: LineOpts {
            algo: if request.minimal {
                Algo::Minimal
            } else {
                Algo::Myers
            },
            ignore_all_space: request.ignore_all_space,
            ..LineOpts::default()
        },
        move_score: request.move_score,
        copy_level: request.copy_level,
        copy_score: request.copy_score,
        ignored: HashSet::new(),
        grafts: HashMap::new(),
        uninteresting: HashSet::new(),
        reverse_bottom: None,
        children: None,
        first_parent: request.rev.first_parent,
        show_root: request.form.show_root,
        since: request.rev.since,
        multi_path: HashSet::new(),
        boundary: HashSet::new(),
        patches: 0,
    }
}

/// The walk from the commit of `first`: newest commit first; ties in insertion order. Each part
/// that no other commit takes goes to `found` and is in the result.
fn walk(
    eng: &mut Engine<'_>,
    first: usize,
    entries: Vec<Entry>,
    mut found: impl FnMut(&mut Engine<'_>, &Entry) -> CliResult<()>,
) -> CliResult<Vec<Entry>> {
    let mut pending: BTreeMap<usize, Vec<Entry>> = BTreeMap::new();
    let mut queue: Vec<(i64, u64, Oid)> = Vec::new();
    let mut seq: u64 = 0;
    let mut queued: HashSet<Oid> = HashSet::new();
    let mut guilty: Vec<Entry> = Vec::new();
    let fc = eng.origins[first].commit;
    if !entries.is_empty() {
        pending.insert(first, entries);
        let d = eng.date(fc)?;
        queue.push((d, seq, fc));
        queued.insert(fc);
        seq += 1;
    }
    while !queue.is_empty() {
        let Some(best) = (0..queue.len()).max_by(|&a, &b| {
            queue[a]
                .0
                .cmp(&queue[b].0)
                .then(queue[b].1.cmp(&queue[a].1))
        }) else {
            break;
        };
        let (_, _, c) = queue.remove(best);
        queued.remove(&c);
        let mine: Vec<usize> = pending
            .keys()
            .copied()
            .filter(|o| eng.origins[*o].commit == c)
            .collect();
        for o in mine {
            let Some(entries) = pending.remove(&o) else {
                continue;
            };
            let mut max_other_ts = queue.iter().map(|&(ts, _, _)| ts).max();
            if !pending.is_empty() {
                let c_ts = eng.date(c)?;
                max_other_ts = Some(max_other_ts.map_or(c_ts, |t| t.max(c_ts)));
            }
            let (passed, mut kept) = eng.pass_blame(o, entries, max_other_ts)?;
            for e in passed {
                let pc = eng.origins[e.origin].commit;
                pending.entry(e.origin).or_default().push(e);
                if !queued.contains(&pc) {
                    let d = eng.date(pc)?;
                    queue.push((d, seq, pc));
                    seq += 1;
                    queued.insert(pc);
                }
            }
            kept.sort_by_key(|e| e.lno);
            for e in &kept {
                found(eng, e)?;
            }
            guilty.extend(kept);
        }
    }
    Ok(guilty)
}
