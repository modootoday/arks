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

mod options;
mod render;
mod walk;

pub(crate) use render::{decoration_labels, format_commit_header};

use crate::cmd::date_spec::DateStyle;
use crate::cmd::diffcore::{self, Content, combined};
use crate::cmd::log_format::{FmtCtx, Pretty};
use crate::cmd::log_graph::Graph;
use crate::cmd::mailmap::Mailmap;
use crate::cmd::reflog_walk;
use crate::cmd::revwalk;
use crate::cmd::shared::{resolve_rev, tag_target};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_object::{Commit, ObjectKind, Signature};
use arks_oid::Oid;
use options::{Decorate, DiffMerges, LogOpts, parse_opts, pathspecs};
use render::{
    HeaderFmt, Printer, RecordDiff, decorations_filtered, diff_against, mark_of,
    pretty_uses_decoration,
};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use walk::{follow_select, line_log_select, sources, try_fast_linear_oneline};

/// Shared driver for `log` and `whatchanged`.
fn run_log(args: &[String], cmd: &str) -> CliResult<()> {
    let (mut opts, paths, parsed_repo, parsed_cfg) = parse_opts(args, cmd)?;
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
    let can_limit_in_walk = !opts.graph
        && !opts.source
        && opts.line_ranges.is_empty()
        && !opts.diff.follow
        && !selects
        && cmd != "whatchanged"
        && !opts.rev.reverse
        && opts.rev.order.is_none()
        && !opts.rev.boundary
        && !opts.children;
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
        if tips.include.is_empty() && tips.given.is_empty() {
            let has_ref_selector = args.iter().any(|a| {
                a == "--all"
                    || a == "--branches"
                    || a.starts_with("--branches=")
                    || a == "--tags"
                    || a.starts_with("--tags=")
                    || a == "--remotes"
                    || a.starts_with("--remotes=")
                    || a == "--glob"
                    || a.starts_with("--glob=")
            });
            if opts.rev.revs.is_empty() && !has_ref_selector && repo.head_oid().is_err() {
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
    let merges = opts.merges.unwrap_or(if opts.rev.first_parent {
        DiffMerges::FirstParent
    } else {
        DiffMerges::Off
    });
    // `-q` in log does not suppress diffs (only `show -q` does).
    let wants_diff = opts.diff.any_format();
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
    let decos = if decorate || pretty_uses_decoration(&opts.pretty) {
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
    let mailmap = if opts.mailmap {
        Some(Mailmap::load(work_tree(&repo).ok().as_deref(), &parsed_cfg))
    } else {
        None
    };
    let source_map = SOURCE.with(|s| s.borrow().clone());
    let abbrev = match (opts.abbrev_commit, &opts.pretty) {
        (Some(false), _) => None,
        (Some(true), _) | (None, Pretty::Oneline) => Some(opts.abbrev),
        _ => None,
    };
    let graph_parents: HashMap<Oid, Vec<Oid>> = if opts.graph {
        let shown: HashSet<Oid> = list.iter().map(|w| w.oid).collect();
        list.iter()
            .map(|w| {
                let lim = if opts.rev.first_parent { 1 } else { usize::MAX };
                let mut kept: Vec<Oid> = Vec::new();
                for p in w.parents.iter().take(lim) {
                    if shown.contains(p) && !kept.contains(p) {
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
            ctx: FmtCtx {
                date: opts.date.clone(),
                decorations: decos.as_ref(),
                abbrev: Some(opts.abbrev),
                repo: Some(&repo),
                reflog: None,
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
            g.next_commit(w.oid, graph_parents.remove(&w.oid).unwrap_or_default());
        }
        printer.fmt.ctx.reflog = w.reflog.clone();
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
                        false,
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
    Ok(())
}

thread_local! {
    static SOURCE: std::cell::RefCell<HashMap<Oid, String>> = std::cell::RefCell::new(HashMap::new());
}

pub fn cmd_log(args: &[String]) -> CliResult<()> {
    // Cite: https://git-scm.com/docs/git-log
    run_log(args, "log")
}

pub fn cmd_whatchanged(args: &[String]) -> CliResult<()> {
    // Cite: https://git-scm.com/docs/git-whatchanged
    run_log(args, "whatchanged")
}

pub fn cmd_show(args: &[String]) -> CliResult<()> {
    // Cite: https://git-scm.com/docs/git-show
    let (mut opts, paths, parsed_repo, parsed_cfg) = parse_opts(args, "show")?;
    let repo = match parsed_repo {
        Some(r) => r,
        None => open_repo()?,
    };
    let specs = pathspecs(&repo, &paths)?;
    if !opts.diff.any_format() && !opts.diff.no_output {
        opts.diff.patch = true;
    }
    if opts.quiet {
        opts.diff.no_output = true;
    }
    let revs = if opts.rev.revs.is_empty() {
        vec!["HEAD".to_string()]
    } else {
        opts.rev.revs.clone()
    };
    let decorate = matches!(opts.decorate, Some(Decorate::Short) | Some(Decorate::Full));
    let decos = if decorate || pretty_uses_decoration(&opts.pretty) {
        Some(decorations_filtered(
            &repo,
            opts.decorate == Some(Decorate::Full),
            &opts.decorate_refs,
            &opts.decorate_refs_exclude,
        )?)
    } else {
        None
    };
    let mailmap = if opts.mailmap {
        Some(Mailmap::load(work_tree(&repo).ok().as_deref(), &parsed_cfg))
    } else {
        None
    };
    let content = Content::new(&repo);
    let empty_src = HashMap::new();
    let merges = opts.merges.unwrap_or(DiffMerges::Dense);
    let abbrev = match (opts.abbrev_commit, &opts.pretty) {
        (Some(false), _) => None,
        (Some(true), _) | (None, Pretty::Oneline) => Some(opts.abbrev),
        _ => None,
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut printer = Printer {
        content: &content,
        opts: &opts,
        fmt: HeaderFmt {
            repo: &repo,
            pretty: opts.pretty.clone(),
            decorate,
            abbrev,
            parents: opts.parents,
            children: None,
            source: opts.source.then_some(&empty_src),
            mailmap: mailmap.as_ref(),
            log_size: opts.log_size,
            show_signature: opts.show_signature,
            ctx: FmtCtx {
                date: opts.date.clone(),
                decorations: decos.as_ref(),
                abbrev: Some(opts.abbrev),
                repo: Some(&repo),
                reflog: None,
            },
        },
        shown_one: false,
        graph: None,
        missing_newline: false,
    };
    for rev in &revs {
        if rev.contains("..") {
            // A range walks like `log` (`show A..B`).
            let mut ro = opts.rev.clone();
            ro.revs = vec![rev.clone()];
            ro.no_walk = None;
            ro.specs = specs.clone();
            let tips = revwalk::resolve_tips(&repo, &ro, None)?;
            for w in revwalk::walk(&repo, &ro, &tips)? {
                show_commit(
                    &mut printer,
                    &mut out,
                    &content,
                    &opts,
                    merges,
                    &w.oid,
                    &w.commit,
                    &specs,
                )?;
            }
            continue;
        }
        let mut oid = resolve_rev(&repo, rev)?;
        loop {
            let obj = repo.store().get_shared(&oid)?;
            match obj.kind {
                ObjectKind::Commit => {
                    let mut c = Commit::decode(&obj.payload)?;
                    if repo.is_shallow_commit(&oid) {
                        c.parents.clear();
                    }
                    show_commit(
                        &mut printer,
                        &mut out,
                        &content,
                        &opts,
                        merges,
                        &oid,
                        &c,
                        &specs,
                    )?;
                    break;
                }
                ObjectKind::Tag => {
                    if printer.shown_one {
                        writeln!(out)?;
                    }
                    write_tag(&mut out, &obj.payload, &opts.date)?;
                    printer.shown_one = true;
                    oid = tag_target(&obj.payload)
                        .ok_or_else(|| CliError::Msg(format!("{rev}: bad tag object")))?;
                }
                ObjectKind::Blob => {
                    out.write_all(&obj.payload)?;
                    break;
                }
                ObjectKind::Tree => {
                    if printer.shown_one {
                        writeln!(out)?;
                    }
                    writeln!(out, "tree {rev}\n")?;
                    let t = arks_object::Tree::decode(&obj.payload, repo.oid_kind())?;
                    for e in &t.entries {
                        let slash = if e.mode.is_tree() { "/" } else { "" };
                        writeln!(out, "{}{slash}", e.name)?;
                    }
                    printer.shown_one = true;
                    break;
                }
            }
        }
    }
    out.flush()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn show_commit(
    printer: &mut Printer<'_>,
    out: &mut impl Write,
    content: &Content<'_>,
    opts: &LogOpts,
    merges: DiffMerges,
    oid: &Oid,
    c: &Commit,
    specs: &[String],
) -> CliResult<()> {
    if !opts.line_ranges.is_empty() {
        let work = work_tree(content.repo)?;
        let ls = crate::cmd::line_log::parse_specs(&opts.line_ranges, &work)?;
        let t = crate::cmd::line_log::show_text(content.repo, c, &ls)?;
        let diff = if opts.diff.no_output {
            RecordDiff::None
        } else {
            RecordDiff::Text(format!("\n{t}"))
        };
        return printer.commit(out, oid, c, "", None, &diff, false);
    }
    if c.parents.len() < 2 {
        let p = diff_against(content, &opts.diff, c.parents.first(), c, specs)?;
        return printer.commit(out, oid, c, "", None, &RecordDiff::Pairs(p), false);
    }
    let d = &opts.diff;
    match merges {
        DiffMerges::Off => printer.commit(out, oid, c, "", None, &RecordDiff::None, false),
        DiffMerges::FirstParent => {
            let p = diff_against(content, d, c.parents.first(), c, specs)?;
            printer.commit(out, oid, c, "", None, &RecordDiff::Pairs(p), false)
        }
        DiffMerges::Separate => {
            for parent in &c.parents {
                let p = diff_against(content, d, Some(parent), c, specs)?;
                printer.commit(out, oid, c, "", Some(parent), &RecordDiff::Pairs(p), false)?;
            }
            Ok(())
        }
        DiffMerges::Remerge => {
            let (p, msgs) = crate::cmd::remerge::remerge_pairs(content, d, c, specs)?;
            printer.commit(out, oid, c, "", None, &RecordDiff::Remerge(p, msgs), false)
        }
        DiffMerges::Combined | DiffMerges::Dense => {
            // Stat formats of a merge show the first-parent diff.
            let fp = if combined::wants_stat(d) {
                diff_against(content, d, c.parents.first(), c, specs)?
            } else {
                Vec::new()
            };
            let mode = if merges == DiffMerges::Dense {
                combined::Mode::Dense
            } else {
                combined::Mode::Combined
            };
            let e = combined::entries(content, d, &c.parents, oid, specs)?;
            printer.commit(
                out,
                oid,
                c,
                "",
                None,
                &RecordDiff::Combined(e, mode, fp),
                true,
            )
        }
    }
}

/// Annotated tag header as `git show` prints it: `tag <name>`, `Tagger:`,
/// `Date:`, blank line, then the tag message.
fn write_tag(out: &mut impl Write, payload: &[u8], date: &DateStyle) -> CliResult<()> {
    let text = String::from_utf8_lossy(payload);
    let (head, body) = text.split_once("\n\n").unwrap_or((&text, ""));
    let mut name = "";
    let mut tagger = None;
    for line in head.lines() {
        if let Some(v) = line.strip_prefix("tag ") {
            name = v;
        } else if let Some(v) = line.strip_prefix("tagger ") {
            tagger = Signature::parse_line(v).ok();
        }
    }
    writeln!(out, "tag {name}")?;
    if let Some(t) = &tagger {
        writeln!(out, "Tagger: {} <{}>", t.name, t.email)?;
        writeln!(out, "Date:   {}", date.format(t))?;
    }
    writeln!(out)?;
    write!(out, "{body}")?;
    if !body.is_empty() && !body.ends_with('\n') {
        writeln!(out)?;
    }
    Ok(())
}
