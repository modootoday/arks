//! `log`, `show` and `whatchanged`: option parsing (revision options from
//! `revwalk`, diff options from `diffcore`, log formatting options),
//! commit headers (medium / short / full / fuller / raw / oneline / user
//! formats), decorations, merge diffs (`-m`, `-c`, `--cc`,
//! `--diff-merges`) and per-commit diff output.
//!
//! Record layout follows git: separator-style formats (medium, `format:`)
//! put a newline *between* commits; terminator-style formats (oneline,
//! `tformat:`) end every commit with one. When a diff follows a
//! non-oneline header, one blank line (or `---` when both a diffstat and a
//! patch are shown) precedes it.
//!
//! Primary: <https://git-scm.com/docs/git-log>, <https://git-scm.com/docs/git-show>,
//! <https://git-scm.com/docs/git-whatchanged>, <https://git-scm.com/docs/pretty-formats>.
//!
//! `-L` line-range history lives in `line_log`.
//!
//! `--follow` follows a single file across exact and similarity-based renames;
//! `log --graph` draws the lane graph over a topo-ordered walk; `show --graph`
//! prints each commit as a lone `*`.

mod follow;
mod options;
mod render;
mod show;
mod walk;

pub(crate) use render::{decoration_labels, format_commit_header};
pub use show::cmd_show;

use crate::cmd::diffcore::exit_status::walk_status;
use crate::cmd::diffcore::{self, Content, combined};
use crate::cmd::log_format::FmtCtx;
use crate::cmd::log_format::names::{shows_mapped_names, shows_refs};
use crate::cmd::log_graph::Graph;
use crate::cmd::mailmap::Mailmap;
use crate::cmd::reflog_walk;
use crate::cmd::revwalk;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_oid::Oid;
use options::{Decorate, DiffMerges, ParsedLogOpts, parse_opts, pathspecs};
use render::{HeaderFmt, Printer, RecordDiff, decorations_filtered, diff_against, mark_of};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use walk::{follow_select, line_log_select, sources, try_fast_linear_oneline};

/// Shared driver for `log`, `whatchanged`, and `show` when it walks.
fn run_log((mut opts, paths, parsed_repo, parsed_cfg): ParsedLogOpts, cmd: &str) -> CliResult<()> {
    let _note = crate::cmd::diffcore::rename::LimitNote::start();
    if cmd == "whatchanged" && !opts.diff.any_format() {
        opts.diff.raw = true;
        opts.diff_given = true;
    }
    if opts.graph && opts.rev.reverse {
        return Err(CliError::fatal(
            "options '--reverse' and '--graph' cannot be used together",
        ));
    }
    let repo = match parsed_repo {
        Some(r) => r,
        None => open_repo()?,
    };
    opts.rev.specs = pathspecs(&repo, &paths)?;
    if opts.parents || opts.children || opts.graph {
        opts.rev.rewrite = true;
    }
    if opts.graph && opts.rev.order.is_none() {
        opts.rev.order = Some(revwalk::Order::Topo);
    }
    if opts.diff.follow && opts.rev.specs.len() != 1 {
        return Err(CliError::fatal("--follow requires exactly one pathspec"));
    }
    if opts.diff.follow && opts.diff.detect == diffcore::options::Detect::Off {
        opts.diff.detect = diffcore::options::Detect::Renames;
    }
    let selects = opts.diff.pickaxe.is_some()
        || opts.diff.find_object.is_some()
        || opts.diff.diff_filter.is_some();
    let can_limit_in_walk = !opts.source
        && opts.line_ranges.is_empty()
        && !opts.diff.follow
        && !selects
        && cmd != "whatchanged"
        && !opts.children
        // The boundary commits depend on what `-n` leaves.
        && (opts.rev.boundary
            || !opts.graph && !opts.rev.reverse && opts.rev.order.is_none());
    let mut already_sliced = false;
    let mut follow_specs: HashMap<Oid, Vec<String>> = HashMap::new();
    let mut list = if opts.rev.walk_reflogs {
        if opts.children || !opts.line_ranges.is_empty() {
            return Err(reflog_walk::refuse_history_limits());
        }
        // A limit counts the commits that are shown, after the choice by their diff.
        already_sliced = !selects && cmd != "whatchanged";
        let mut rev = opts.rev.clone();
        if !already_sliced {
            rev.max_count = None;
            rev.skip = 0;
        }
        reflog_walk::walk(&repo, &rev, &opts.date, opts.date_given)?
    } else if !opts.rev.grep_reflog.is_empty() {
        return Err(CliError::fatal(
            "the option '--grep-reflog' requires '--walk-reflogs'",
        ));
    } else {
        let tips = revwalk::resolve_tips(&repo, &opts.rev, Some("HEAD"))?;
        if tips.include.is_empty() && tips.named.iter().all(|one| one.excluded) {
            if opts.rev.revs.is_empty() && repo.head_oid().is_err() {
                crate::cmd::unreadable_refs::refuse_history(&repo)?;
                let branch = crate::reflog::head_label(&repo);
                return Err(CliError::fatal(format!(
                    "your current branch '{branch}' does not have any commits yet"
                )));
            }
            return Ok(());
        }
        if try_fast_linear_oneline(&repo, cmd, &opts, selects, &tips)? {
            return Ok(());
        }
        let l = if opts.diff.follow {
            let (kept, specs_map) = follow_select(&repo, &opts, &tips)?;
            follow_specs = specs_map;
            kept
        } else {
            // Diff-based limiting and the graph see past `-n` / `--skip`:
            // walk unlimited only when a post-walk pass needs full history.
            let mut ro = opts.rev.clone();
            if can_limit_in_walk {
                already_sliced = true;
            } else {
                ro.max_count = None;
                ro.skip = 0;
                ro.reverse = false;
            }
            revwalk::walk(&repo, &ro, &tips)?
        };
        if opts.source {
            let src = sources(&repo, &tips, &l)?;
            SOURCE.with(|s| *s.borrow_mut() = src);
        }
        if opts.rev.left_right {
            // sides already set by the walk
        }
        l
    };
    let line_log = if opts.line_ranges.is_empty() {
        None
    } else {
        Some(line_log_select(&repo, &opts, &paths, &mut list)?)
    };
    let content = Content::new(&repo);
    let otherwise = match cmd {
        "show" => DiffMerges::Dense,
        _ => DiffMerges::Off,
    };
    let merges = opts.merges_or(otherwise);
    // `-q` in log does not suppress diffs (only `show -q` does).
    let wants_diff = opts.diff.any_format() || opts.diff.exit_code;
    let diff_filter_opts = opts.diff.clone();
    // Pickaxe / --diff-filter limit commits by their (first-parent) diff.
    if selects {
        let mut keep = Vec::new();
        for w in list.drain(..) {
            if w.commit.parents.len() > 1 && merges != DiffMerges::FirstParent {
                continue;
            }
            let specs = follow_specs
                .get(&w.oid)
                .map(Vec::as_slice)
                .unwrap_or(&opts.rev.specs);
            let pairs = diff_against(
                &content,
                &diff_filter_opts,
                w.commit.parents.first(),
                &w.commit,
                specs,
            )?;
            if !pairs.is_empty() {
                keep.push(w);
            }
        }
        list = keep;
    }
    // whatchanged hides commits without a diff (merges included) before
    // `-n` / `--skip` count them.
    if cmd == "whatchanged" {
        let mut keep = Vec::new();
        for w in list.drain(..) {
            if w.commit.parents.len() > 1 {
                if merges != DiffMerges::Off {
                    keep.push(w);
                }
                continue;
            }
            let specs = follow_specs
                .get(&w.oid)
                .map(Vec::as_slice)
                .unwrap_or(&opts.rev.specs);
            let pairs = diff_against(
                &content,
                &opts.diff,
                w.commit.parents.first(),
                &w.commit,
                specs,
            )?;
            if !pairs.is_empty() {
                keep.push(w);
            }
        }
        list = keep;
    }
    let decorate = match opts.decorate {
        Some(Decorate::No) => false,
        Some(_) => true,
        None => false,
    };
    let full = opts.decorate == Some(Decorate::Full);
    let decos = if decorate || shows_refs(&opts.pretty) {
        Some(decorations_filtered(
            &repo,
            full,
            &opts.decorate_refs,
            &opts.decorate_refs_exclude,
        )?)
    } else {
        None
    };
    let children: Option<HashMap<Oid, Vec<Oid>>> = if opts.children {
        let mut m: HashMap<Oid, Vec<Oid>> = HashMap::new();
        for w in &list {
            for p in &w.parents {
                m.entry(*p).or_default().push(w.oid);
            }
        }
        // Each child is prepended as the walk reaches it.
        for v in m.values_mut() {
            v.reverse();
        }
        Some(m)
    } else {
        None
    };
    let load_names = || Mailmap::load(work_tree(&repo).ok().as_deref(), &parsed_cfg);
    let mailmap = opts.mailmap.then(load_names);
    // `%aN` and the like read it in any case.
    let names = shows_mapped_names(&opts.pretty).then(load_names);
    let source_map = SOURCE.with(|s| s.borrow().clone());
    let abbrev = (opts.abbrev_commit == Some(true)).then_some(opts.abbrev);
    let graph_parents: HashMap<Oid, Vec<Oid>> = if opts.graph {
        let shown: HashSet<Oid> = list.iter().map(|w| w.oid).collect();
        list.iter()
            .map(|w| {
                let lim = if opts.rev.first_parent { 1 } else { usize::MAX };
                let mut kept: Vec<Oid> = Vec::new();
                let open = w.parents.iter().take(lim).filter(|p| shown.contains(p));
                for p in w.lanes.iter().chain(open) {
                    if !kept.contains(p) {
                        kept.push(*p);
                    }
                }
                (w.oid, kept)
            })
            .collect()
    } else {
        HashMap::new()
    };
    let mut graph_parents = graph_parents;
    if !already_sliced {
        list = list
            .into_iter()
            .skip(opts.rev.skip)
            .take(opts.rev.max_count.unwrap_or(usize::MAX))
            .collect();
        if opts.rev.reverse {
            list.reverse();
        }
    }
    let mut printer = Printer {
        content: &content,
        opts: &opts,
        fmt: HeaderFmt {
            repo: &repo,
            pretty: opts.pretty.clone(),
            decorate,
            abbrev,
            parents: opts.parents,
            children: children.as_ref(),
            source: opts.source.then_some(&source_map),
            mailmap: mailmap.as_ref(),
            log_size: opts.log_size,
            show_signature: opts.show_signature,
            mail: opts.mail.clone(),
            ctx: FmtCtx {
                date: opts.date.clone(),
                decorations: decos.as_ref(),
                abbrev: Some(opts.abbrev),
                repo: Some(&repo),
                reflog: None,
                mark: None,
                mailmap: names.as_ref(),
                indent: 0,
            },
        },
        shown_one: false,
        graph: opts.graph.then(Graph::new),
        missing_newline: false,
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    // `--parents` / `--children` / `--graph` with a pathspec show (and
    // diff against) the rewritten parents.
    let rewrite = (!opts.rev.specs.is_empty() || opts.rev.simplify_by_decoration)
        && (opts.parents || opts.children || opts.graph);
    for w in &list {
        let rewritten;
        let w = if rewrite && w.parents != w.commit.parents {
            let mut x = w.clone();
            x.commit.parents = x.parents.clone();
            rewritten = x;
            &rewritten
        } else {
            w
        };
        let mark = mark_of(w, &opts);
        if let Some(g) = printer.graph.as_mut() {
            g.mark = w.graph_mark(&opts.rev);
            g.next_commit(w.oid, graph_parents.remove(&w.oid).unwrap_or_default());
        }
        printer.fmt.ctx.reflog = w.reflog.clone();
        printer.fmt.ctx.mark = Some(w.mark());
        let is_merge = w.commit.parents.len() > 1;
        if let Some(patches) = &line_log {
            let diff = match patches.get(&w.oid) {
                Some(t) if !opts.diff.no_output => RecordDiff::Text(t.clone()),
                _ => RecordDiff::None,
            };
            printer.commit(&mut out, &w.oid, &w.commit, &mark, None, &diff, false)?;
            continue;
        }
        if !wants_diff {
            printer.commit(
                &mut out,
                &w.oid,
                &w.commit,
                &mark,
                None,
                &RecordDiff::None,
                false,
            )?;
            continue;
        }
        let specs = follow_specs
            .get(&w.oid)
            .map(Vec::as_slice)
            .unwrap_or(&opts.rev.specs);
        if is_merge {
            match merges {
                DiffMerges::Off => {
                    if cmd == "whatchanged" {
                        continue;
                    }
                    printer.commit(
                        &mut out,
                        &w.oid,
                        &w.commit,
                        &mark,
                        None,
                        &RecordDiff::None,
                        false,
                    )?;
                }
                DiffMerges::FirstParent => {
                    let p = diff_against(
                        &content,
                        &opts.diff,
                        w.commit.parents.first(),
                        &w.commit,
                        specs,
                    )?;
                    printer.commit(
                        &mut out,
                        &w.oid,
                        &w.commit,
                        &mark,
                        None,
                        &RecordDiff::Pairs(p),
                        false,
                    )?;
                }
                DiffMerges::Separate => {
                    for parent in &w.commit.parents {
                        let p = diff_against(&content, &opts.diff, Some(parent), &w.commit, specs)?;
                        printer.commit(
                            &mut out,
                            &w.oid,
                            &w.commit,
                            &mark,
                            Some(parent),
                            &RecordDiff::Pairs(p),
                            false,
                        )?;
                    }
                }
                DiffMerges::Remerge => {
                    let (p, msgs) =
                        crate::cmd::remerge::remerge_pairs(&content, &opts.diff, &w.commit, specs)?;
                    printer.commit(
                        &mut out,
                        &w.oid,
                        &w.commit,
                        &mark,
                        None,
                        &RecordDiff::Remerge(p, msgs),
                        false,
                    )?;
                }
                DiffMerges::Combined | DiffMerges::Dense => {
                    let mode = if merges == DiffMerges::Dense {
                        combined::Mode::Dense
                    } else {
                        combined::Mode::Combined
                    };
                    let e =
                        combined::entries(&content, &opts.diff, &w.commit.parents, &w.oid, specs)?;
                    let fp = if combined::wants_stat(&opts.diff) {
                        diff_against(
                            &content,
                            &opts.diff,
                            w.commit.parents.first(),
                            &w.commit,
                            specs,
                        )?
                    } else {
                        Vec::new()
                    };
                    printer.commit(
                        &mut out,
                        &w.oid,
                        &w.commit,
                        &mark,
                        None,
                        &RecordDiff::Combined(e, mode, fp),
                        cmd == "show",
                    )?;
                }
            }
            continue;
        }
        let pairs = diff_against(
            &content,
            &opts.diff,
            w.commit.parents.first(),
            &w.commit,
            specs,
        )?;
        if cmd == "whatchanged" && pairs.is_empty() {
            continue;
        }
        printer.commit(
            &mut out,
            &w.oid,
            &w.commit,
            &mark,
            None,
            &RecordDiff::Pairs(pairs),
            false,
        )?;
    }
    out.flush()?;
    walk_status(&opts.diff)
}

thread_local! {
    static SOURCE: std::cell::RefCell<HashMap<Oid, String>> = std::cell::RefCell::new(HashMap::new());
}

pub fn cmd_log(args: &[String]) -> CliResult<()> {
    // Cite: https://git-scm.com/docs/git-log
    run_log(parse_opts(args, "log")?, "log")
}

pub fn cmd_whatchanged(args: &[String]) -> CliResult<()> {
    // Cite: https://git-scm.com/docs/git-whatchanged
    run_log(parse_opts(args, "whatchanged")?, "whatchanged")
}
