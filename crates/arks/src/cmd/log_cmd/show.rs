//! `show`: each object that is named, or with a limit or a range the commits of a walk.
//!
//! Cite: <https://git-scm.com/docs/git-show>.

use super::options::{Decorate, DiffMerges, LogOpts, ParsedLogOpts, parse_opts, pathspecs};
use super::render::{HeaderFmt, Printer, RecordDiff, decorations_filtered, diff_against};
use crate::cmd::date_spec::DateStyle;
use crate::cmd::diffcore::exit_status::walk_status;
use crate::cmd::diffcore::{Content, combined};
use crate::cmd::log_format::names::{shows_mapped_names, shows_refs};
use crate::cmd::log_format::{FmtCtx, Pretty, rfc2822};
use crate::cmd::mailmap::Mailmap;
use crate::cmd::revwalk::{self, LeftOut, RevOpts, Tips, Walked};
use crate::cmd::shared::{resolve_rev, tag_target};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_object::{ObjectKind, Signature};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::io::{self, Write};

pub fn cmd_show(args: &[String]) -> CliResult<()> {
    // Cite: https://git-scm.com/docs/git-show
    let _note = crate::cmd::diffcore::rename::LimitNote::start();
    let mut parsed = parse_opts(args, "show")?;
    let opts = &mut parsed.0;
    if !opts.diff.any_format() && !opts.diff.no_output {
        opts.diff.patch = true;
    }
    if opts.rev.no_walk.is_none() {
        return super::run_log(parsed, "show");
    }
    show_each(parsed)
}

/// Which of the commits that are named one after the other are shown.
struct Choice<'r> {
    repo: &'r Repository,
    rev: RevOpts,
    /// How many commits are still taken, and how many of them are not shown at first.
    left: usize,
    to_skip: usize,
    seen: HashSet<Oid>,
    left_out: LeftOut<'r>,
}

impl<'r> Choice<'r> {
    fn new(repo: &'r Repository, rev: &RevOpts, tips: &Tips) -> CliResult<Self> {
        let mut rev = rev.clone();
        // A tag that is excluded leaves its commit in.
        let excluded = tips.named.iter().filter(|one| one.excluded);
        let excluded = excluded.filter(|one| one.commit == Some(one.oid));
        let excluded = excluded.map(|one| one.oid).collect();
        Ok(Self {
            repo,
            left: rev.max_count.take().unwrap_or(usize::MAX),
            to_skip: std::mem::take(&mut rev.skip),
            rev,
            seen: HashSet::new(),
            left_out: LeftOut::new(repo, excluded, tips)?,
        })
    }

    /// The commit if it is shown, and whether it is excluded.
    fn take(&mut self, oid: Oid) -> CliResult<Option<(Walked, bool)>> {
        // With `--reverse` git counts, filters and excludes the first commit only.
        let later = self.rev.reverse && !self.seen.is_empty();
        if !self.seen.insert(oid) || (self.left == 0 && !later) {
            return Ok(None);
        }
        let excluded = self.left_out.has(&oid);
        if excluded {
            self.left_out.take_along(oid)?;
            // Behind an excluded commit the paths no longer choose, as in git.
            self.rev.specs.clear();
        }
        if later {
            let mut every = RevOpts::default();
            every.no_walk = Some(false);
            return Ok(self.walk(&every, oid)?.map(|walked| (walked, excluded)));
        }
        // `-<n> --no-walk` counts each commit once, and once more when it is shown, as git does.
        self.left -= 1;
        if excluded {
            return Ok(None);
        }
        let Some(walked) = self.walk(&self.rev, oid)? else {
            return Ok(None);
        };
        if self.to_skip > 0 {
            self.to_skip -= 1;
            return Ok(None);
        }
        self.left = self.left.saturating_sub(1);
        self.left_out.shown(&oid);
        Ok(Some((walked, false)))
    }

    /// The commit alone, if the options of `rev` leave it.
    fn walk(&self, rev: &RevOpts, oid: Oid) -> CliResult<Option<Walked>> {
        let mut one = Tips::default();
        one.add(self.repo, oid, "", false)?;
        Ok(revwalk::walk(self.repo, rev, &one)?.pop())
    }
}

/// Show each object that is named, without a walk.
fn show_each((mut opts, paths, parsed_repo, parsed_cfg): ParsedLogOpts) -> CliResult<()> {
    if opts.graph {
        return Err(CliError::fatal(
            "options '--no-walk' and '--graph' cannot be used together",
        ));
    }
    // The entries of a reflog are there for a walk only.
    if opts.rev.walk_reflogs {
        return Ok(());
    }
    let repo = match parsed_repo {
        Some(r) => r,
        None => open_repo()?,
    };
    opts.rev.specs = pathspecs(&repo, &paths)?;
    let tips = revwalk::resolve_tips(&repo, &opts.rev, Some("HEAD"))?;
    if tips.named.is_empty() && opts.rev.revs.is_empty() {
        resolve_rev(&repo, "HEAD")?;
    }
    let mut choice = Choice::new(&repo, &opts.rev, &tips)?;
    let decorate = matches!(opts.decorate, Some(Decorate::Short) | Some(Decorate::Full));
    let decos = if decorate || shows_refs(&opts.pretty) {
        Some(decorations_filtered(
            &repo,
            opts.decorate == Some(Decorate::Full),
            &opts.decorate_refs,
            &opts.decorate_refs_exclude,
        )?)
    } else {
        None
    };
    let load_names = || Mailmap::load(work_tree(&repo).ok().as_deref(), &parsed_cfg);
    let mailmap = opts.mailmap.then(load_names);
    // `%aN` and the like read it in any case.
    let names = shows_mapped_names(&opts.pretty).then(load_names);
    let content = Content::new(&repo);
    let merges = opts.merges_or(DiffMerges::Dense);
    let abbrev = (opts.abbrev_commit == Some(true)).then_some(opts.abbrev);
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
            source: opts.source.then_some(&tips.names),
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
        graph: None,
        missing_newline: false,
    };
    let mark = match opts.pretty {
        Pretty::Format(_) | Pretty::TFormat(_) | Pretty::Mail { .. } => "",
        _ => "^ ",
    };
    for (name, mut oid) in tips.named.iter().map(|one| (&one.name, one.oid)) {
        loop {
            let obj = repo.store().get_shared(&oid)?;
            match obj.kind {
                ObjectKind::Commit => {
                    if let Some((walked, excluded)) = choice.take(oid)? {
                        let mark = if excluded { mark } else { "" };
                        let own = if excluded { '^' } else { walked.mark() };
                        printer.fmt.ctx.mark = Some(own);
                        show_commit(&mut printer, &mut out, &opts, merges, &walked, mark)?;
                        // The first commit that sets the exit status is the last one shown.
                        let status = walk_status(&opts.diff);
                        if status.is_err() {
                            out.flush()?;
                            return status;
                        }
                    }
                    break;
                }
                ObjectKind::Tag => {
                    if printer.shown_one {
                        writeln!(out)?;
                    }
                    write_tag(&mut out, &obj.payload, &opts.pretty, &opts.date)?;
                    printer.shown_one = true;
                    oid = tag_target(&obj.payload)
                        .ok_or_else(|| CliError::Msg(format!("{name}: bad tag object")))?;
                }
                ObjectKind::Blob => {
                    out.write_all(&obj.payload)?;
                    break;
                }
                ObjectKind::Tree => {
                    if printer.shown_one {
                        writeln!(out)?;
                    }
                    writeln!(out, "tree {name}\n")?;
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

fn show_commit(
    printer: &mut Printer<'_>,
    out: &mut impl Write,
    opts: &LogOpts,
    merges: DiffMerges,
    walked: &Walked,
    mark: &str,
) -> CliResult<()> {
    let content = printer.content;
    let (oid, c, specs) = (&walked.oid, &walked.commit, &opts.rev.specs[..]);
    if !opts.line_ranges.is_empty() {
        let work = work_tree(content.repo)?;
        let ls = crate::cmd::line_log::parse_specs(&opts.line_ranges, &work)?;
        let t = crate::cmd::line_log::show_text(content.repo, c, &ls)?;
        let diff = if opts.diff.no_output {
            RecordDiff::None
        } else {
            RecordDiff::Text(format!("\n{t}"))
        };
        return printer.commit(out, oid, c, mark, None, &diff, false);
    }
    if c.parents.len() < 2 {
        let p = diff_against(content, &opts.diff, c.parents.first(), c, specs)?;
        return printer.commit(out, oid, c, mark, None, &RecordDiff::Pairs(p), false);
    }
    let d = &opts.diff;
    match merges {
        DiffMerges::Off => printer.commit(out, oid, c, mark, None, &RecordDiff::None, false),
        DiffMerges::FirstParent => {
            let p = diff_against(content, d, c.parents.first(), c, specs)?;
            printer.commit(out, oid, c, mark, None, &RecordDiff::Pairs(p), false)
        }
        DiffMerges::Separate => {
            for parent in &c.parents {
                let p = diff_against(content, d, Some(parent), c, specs)?;
                printer.commit(
                    out,
                    oid,
                    c,
                    mark,
                    Some(parent),
                    &RecordDiff::Pairs(p),
                    false,
                )?;
            }
            Ok(())
        }
        DiffMerges::Remerge => {
            let (p, msgs) = crate::cmd::remerge::remerge_pairs(content, d, c, specs)?;
            printer.commit(
                out,
                oid,
                c,
                mark,
                None,
                &RecordDiff::Remerge(p, msgs),
                false,
            )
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
                mark,
                None,
                &RecordDiff::Combined(e, mode, fp),
                true,
            )
        }
    }
}

/// The head and the message of an annotated tag. The format decides how the tagger is shown,
/// and whether the date is.
fn write_tag(
    out: &mut impl Write,
    payload: &[u8],
    pretty: &Pretty,
    date: &DateStyle,
) -> CliResult<()> {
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
        let who = format!("{} <{}>", t.name, t.email);
        match pretty {
            Pretty::Oneline => {}
            Pretty::Mail { .. } => writeln!(out, "From: {who}\nDate: {}", rfc2822(t))?,
            Pretty::Default => writeln!(out, "Tagger: {who}\nDate:   {}", date.format(t))?,
            Pretty::Fuller => {
                writeln!(out, "Tagger:     {who}\nTaggerDate: {}", date.format(t))?;
            }
            _ => writeln!(out, "Tagger: {who}")?,
        }
    }
    writeln!(out)?;
    write!(out, "{body}")?;
    if !body.is_empty() && !body.ends_with('\n') {
        writeln!(out)?;
    }
    Ok(())
}
