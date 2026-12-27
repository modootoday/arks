//! Decorations, commit header formatting, and record/graph rendering for `log` and `show`.

use super::follow;
use super::options::LogOpts;
use crate::cmd::date_spec::DateStyle;
use crate::cmd::diffcore::combined;
use crate::cmd::diffcore::emit::{EmitCtx, emit};
use crate::cmd::diffcore::options::DiffOptions;
use crate::cmd::diffcore::{self, Content, Pair};
use crate::cmd::log_format::{FmtCtx, Pretty, expand_ctx, take_pretty};
use crate::cmd::log_graph::Graph;
use crate::cmd::mailmap::Mailmap;
use crate::cmd::revwalk::Walked;
use crate::cmd::shared::{abbrev_hex, tag_target};
use crate::error::CliResult;
use arks_object::{Commit, ObjectKind, Signature};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::HashMap;
use std::io::Write;

fn refname_matches(pat: &str, name: &str) -> bool {
    let full = if pat.starts_with("refs/") {
        pat.to_string()
    } else {
        format!("refs/{pat}")
    };
    let globbed = if full.contains(['*', '?', '[']) {
        full
    } else {
        format!("{}/*", full.trim_end_matches('/'))
    };
    crate::cmd::branch_cmd::fnmatch(globbed.as_bytes(), name.as_bytes())
        || name == pat
        || name == format!("refs/{pat}")
}

/// Ref decorations per commit, in git order: `HEAD` (as `HEAD -> <branch>`
/// when attached) first, then refs in reverse refname order; tags as
/// `tag: <name>`, annotated tags on their target.
pub(crate) fn decoration_labels(repo: &Repository) -> CliResult<HashMap<Oid, Vec<String>>> {
    decorations_filtered(repo, false, &[], &[])
}

pub(super) fn decorations_filtered(
    repo: &Repository,
    full: bool,
    include: &[String],
    exclude: &[String],
) -> CliResult<HashMap<Oid, Vec<String>>> {
    let mut map: HashMap<Oid, Vec<String>> = HashMap::new();
    let head_branch = match repo.head_target() {
        Ok(RefTarget::Symbolic(s)) => Some(s),
        _ => None,
    };
    let keep = |name: &str| -> bool {
        (include.is_empty() || include.iter().any(|p| refname_matches(p, name)))
            && !exclude.iter().any(|p| refname_matches(p, name))
    };
    let mut refs = repo.refs().list_refs("refs/")?;
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, oid) in refs.iter().rev() {
        if Some(name) == head_branch.as_ref() && keep("HEAD") {
            continue;
        }
        if !keep(name) {
            continue;
        }
        let label = if full {
            if name.starts_with("refs/tags/") {
                format!("tag: {name}")
            } else {
                name.clone()
            }
        } else if let Some(t) = name.strip_prefix("refs/tags/") {
            format!("tag: {t}")
        } else if let Some(h) = name.strip_prefix("refs/heads/") {
            h.to_string()
        } else if let Some(r) = name.strip_prefix("refs/remotes/") {
            r.to_string()
        } else {
            name.clone()
        };
        let mut target = *oid;
        if let Ok(Some(t)) = repo.store().visit_object(oid, |kind, payload| {
            if kind == ObjectKind::Tag {
                tag_target(payload)
            } else {
                None
            }
        }) {
            target = crate::cmd::shared::peel_tags(repo, &t).unwrap_or(t);
        }
        map.entry(target).or_default().push(label);
    }
    if keep("HEAD")
        && let Ok(head) = repo.head_oid()
    {
        let label = match &head_branch {
            Some(b) if keep(b) => format!(
                "HEAD -> {}",
                if full {
                    b.as_str()
                } else {
                    b.strip_prefix("refs/heads/").unwrap_or(b.as_str())
                }
            ),
            _ => "HEAD".to_string(),
        };
        map.entry(head).or_default().insert(0, label);
    }
    Ok(map)
}

/// Commit message as printed by the medium format: leading blank lines
/// dropped, trailing whitespace trimmed, every line indented by four spaces.
fn indented_message(msg: &str) -> String {
    let mut out = String::new();
    let mut started = false;
    for line in msg.trim_end().lines() {
        if !started && line.trim().is_empty() {
            continue;
        }
        started = true;
        out.push_str("    ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Per-run formatting state for commit headers.
pub(super) struct HeaderFmt<'a> {
    pub(super) repo: &'a Repository,
    pub(super) pretty: Pretty,
    pub(super) decorate: bool,
    pub(super) abbrev: Option<usize>,
    pub(super) parents: bool,
    pub(super) children: Option<&'a HashMap<Oid, Vec<Oid>>>,
    pub(super) source: Option<&'a HashMap<Oid, String>>,
    pub(super) mailmap: Option<&'a Mailmap>,
    pub(super) log_size: bool,
    pub(super) show_signature: bool,
    pub(super) ctx: FmtCtx<'a>,
}

impl HeaderFmt<'_> {
    fn hex(&self, oid: &Oid) -> String {
        match self.abbrev {
            Some(n) if n < 40 => abbrev_hex(self.repo, oid, n),
            _ => oid.to_hex(),
        }
    }

    fn person(&self, label: &str, sig: &Signature) -> String {
        let (n, e) = match self.mailmap {
            Some(m) => m.map(&sig.name, &sig.email),
            None => (sig.name.clone(), sig.email.clone()),
        };
        format!("{label}{n} <{e}>\n")
    }

    /// `-g`: the lines about the entry, below the `commit` line.
    fn reflog_lines(&self) -> String {
        self.ctx.reflog.as_ref().map_or_else(String::new, |line| {
            format!(
                "Reflog: {} ({} <{}>)\nReflog message: {}\n",
                line.selector, line.who.name, line.who.email, line.message
            )
        })
    }

    /// `commit` line (or oneline prefix) pieces: marks, id, parents /
    /// children, `(from <parent>)`, decorations and source.
    fn id_line(
        &self,
        oid: &Oid,
        c: &Commit,
        mark: &str,
        from: Option<&Oid>,
        oneline: bool,
    ) -> String {
        let mut s = format!("{mark}{}", self.hex(oid));
        if self.parents {
            for p in &c.parents {
                s.push(' ');
                s.push_str(&self.hex(p));
            }
        }
        if let Some(ch) = self.children {
            for x in ch.get(oid).into_iter().flatten() {
                s.push(' ');
                s.push_str(&self.hex(x));
            }
        }
        if let Some(p) = from {
            s.push_str(&format!(" (from {})", self.hex(p)));
        }
        if self.decorate {
            let d = self.ctx.decoration(oid);
            if !d.is_empty() {
                s.push_str(&format!(" ({d})"));
            }
        }
        if let Some(src) = self.source.and_then(|m| m.get(oid)) {
            s.push('\t');
            s.push_str(src);
        }
        let _ = oneline;
        s
    }

    /// The `commit <id>` line and what belongs to it: the reflog entry and the signature.
    fn first_lines(&self, oid: &Oid, c: &Commit, mark: &str, from: Option<&Oid>) -> String {
        let id_line = self.id_line(oid, c, mark, from, false);
        let mut s = if crate::cmd::ergonomics::should_use_color(None) {
            format!("\x1b[33mcommit {id_line}\x1b[0m\n")
        } else {
            format!("commit {id_line}\n")
        };
        s.push_str(&self.reflog_lines());
        if self.show_signature
            && let Some(sig) = crate::cmd::sign::verify_commit_for_display(self.repo, c)
        {
            s.push_str(&sig);
        }
        s
    }

    /// The first lines, then `log size <n>` (bytes of the rest of the record) when
    /// `--log-size` is on, then the rest.
    fn with_commit_line(
        &self,
        oid: &Oid,
        c: &Commit,
        mark: &str,
        from: Option<&Oid>,
        rest: String,
    ) -> String {
        let mut s = self.first_lines(oid, c, mark, from);
        if self.log_size {
            s.push_str(&format!("log size {}\n", rest.len()));
        }
        s.push_str(&rest);
        s
    }

    fn header(&self, oid: &Oid, c: &Commit, mark: &str, from: Option<&Oid>) -> Vec<u8> {
        let commit_line = || {
            let mut s = String::new();
            if c.parents.len() > 1 && !matches!(self.pretty, Pretty::Raw) {
                let ps: Vec<String> =
                    c.parents
                        .iter()
                        .map(|p| {
                            let min = self.abbrev.or(self.ctx.abbrev).unwrap_or_else(|| {
                                crate::cmd::shared::default_abbrev_len(self.repo)
                            });
                            abbrev_hex(self.repo, p, min)
                        })
                        .collect();
                s.push_str(&format!("Merge: {}\n", ps.join(" ")));
            }
            s
        };
        let text = match &self.pretty {
            Pretty::Default => {
                let mut s = commit_line();
                s.push_str(&self.person("Author: ", &c.author));
                s.push_str(&format!("Date:   {}\n", self.ctx.date.format(&c.author)));
                s.push('\n');
                s.push_str(&indented_message(&c.message));
                self.with_commit_line(oid, c, mark, from, s)
            }
            Pretty::Short => {
                let mut s = commit_line();
                s.push_str(&self.person("Author: ", &c.author));
                s.push('\n');
                s.push_str(&indented_message(&crate::cmd::log_format::subject_line(
                    &c.message,
                )));
                self.with_commit_line(oid, c, mark, from, s)
            }
            Pretty::Full => {
                let mut s = commit_line();
                s.push_str(&self.person("Author: ", &c.author));
                s.push_str(&self.person("Commit: ", &c.committer));
                s.push('\n');
                s.push_str(&indented_message(&c.message));
                self.with_commit_line(oid, c, mark, from, s)
            }
            Pretty::Fuller => {
                let mut s = commit_line();
                s.push_str(&self.person("Author:     ", &c.author));
                s.push_str(&format!(
                    "AuthorDate: {}\n",
                    self.ctx.date.format(&c.author)
                ));
                s.push_str(&self.person("Commit:     ", &c.committer));
                s.push_str(&format!(
                    "CommitDate: {}\n",
                    self.ctx.date.format(&c.committer)
                ));
                s.push('\n');
                s.push_str(&indented_message(&c.message));
                self.with_commit_line(oid, c, mark, from, s)
            }
            Pretty::Raw => {
                let mut s = self.first_lines(oid, c, mark, from);
                s.push_str(&format!("tree {}\n", c.tree.to_hex()));
                for p in &c.parents {
                    s.push_str(&format!("parent {}\n", p.to_hex()));
                }
                let sig = |l: &str, g: &Signature| {
                    format!(
                        "{l} {} <{}> {} {}\n",
                        g.name, g.email, g.timestamp, g.timezone
                    )
                };
                s.push_str(&sig("author", &c.author));
                s.push_str(&sig("committer", &c.committer));
                s.push('\n');
                s.push_str(&indented_message(&c.message));
                s
            }
            Pretty::Oneline => {
                let text = match &self.ctx.reflog {
                    Some(line) => format!("{}: {}", line.selector, line.message),
                    None => crate::cmd::log_format::subject_line(&c.message),
                };
                let mut s = format!("{} {text}\n", self.id_line(oid, c, mark, from, true));
                if self.show_signature
                    && let Some(sig) = crate::cmd::sign::verify_commit_for_display(self.repo, c)
                {
                    s.push_str(&sig);
                }
                s
            }
            Pretty::TFormat(f) if f.is_empty() => String::new(),
            Pretty::TFormat(f) => {
                let mut line = self.expand(f, oid, c);
                line.push(b'\n');
                return line;
            }
            Pretty::Format(f) => return self.expand(f, oid, c),
        };
        text.into_bytes()
    }

    fn expand(&self, f: &str, oid: &Oid, c: &Commit) -> Vec<u8> {
        match self.mailmap {
            Some(m)
                if f.contains("%aN")
                    || f.contains("%aE")
                    || f.contains("%cN")
                    || f.contains("%cE") =>
            {
                let mut c2 = c.clone();
                let (an, ae) = m.map(&c.author.name, &c.author.email);
                let (cn, ce) = m.map(&c.committer.name, &c.committer.email);
                let f = f
                    .replace("%aN", &an)
                    .replace("%aE", &ae)
                    .replace("%cN", &cn)
                    .replace("%cE", &ce);
                c2.message = c.message.clone();
                expand_ctx(&f, oid, &c2, &self.ctx)
            }
            _ => expand_ctx(f, oid, c, &self.ctx),
        }
    }
}

/// One commit header as `diff-tree --pretty=<spec>` prints it.
pub(crate) fn format_commit_header(
    repo: &Repository,
    oid: &Oid,
    c: &Commit,
    spec: &str,
    date: &DateStyle,
) -> CliResult<Vec<u8>> {
    let mut v = vec![format!("--pretty={spec}")];
    let pretty = take_pretty(&mut v)?;
    let h = HeaderFmt {
        repo,
        pretty,
        decorate: false,
        abbrev: None,
        parents: false,
        children: None,
        source: None,
        mailmap: None,
        log_size: false,
        show_signature: false,
        ctx: FmtCtx {
            date: date.clone(),
            ..FmtCtx::default()
        },
    };
    Ok(h.header(oid, c, "", None))
}

/// Writes commit records with git's separator / terminator rules.
pub(super) struct Printer<'a> {
    pub(super) content: &'a Content<'a>,
    pub(super) opts: &'a LogOpts,
    pub(super) fmt: HeaderFmt<'a>,
    pub(super) shown_one: bool,
    pub(super) graph: Option<Graph<Oid>>,
    pub(super) missing_newline: bool,
}

impl Printer<'_> {
    fn uses_terminator(&self) -> bool {
        matches!(self.opts.pretty, Pretty::Oneline | Pretty::TFormat(_))
    }

    /// The byte behind a record: with `-z` NUL, else a line end.
    fn record_end(&self) -> u8 {
        if self.opts.diff.nul { 0 } else { b'\n' }
    }

    fn format_is_empty(&self) -> bool {
        matches!(&self.opts.pretty, Pretty::Format(f) | Pretty::TFormat(f) if f.is_empty())
    }

    /// Render the diff part of a record (after the header).
    fn diff_text(&self, diff: &RecordDiff, force_sep: bool) -> CliResult<String> {
        if let RecordDiff::Text(t) = diff {
            return Ok(t.clone());
        }
        let d = &self.opts.diff;
        let empty = match diff {
            RecordDiff::None => true,
            RecordDiff::Pairs(p) => p.is_empty(),
            RecordDiff::Combined(e, _, _) => e.is_empty(),
            RecordDiff::Text(t) => t.is_empty(),
            RecordDiff::Remerge(p, _) => p.is_empty(),
        };
        let written = d.any_format() && !d.no_output;
        if !written
            && d.exit_code
            && let RecordDiff::Pairs(p) = diff
        {
            emit(&mut std::io::sink(), self.content, d, EmitCtx::default(), p)?;
        }
        if !written || (empty && !force_sep) {
            return Ok(String::new());
        }
        let mut text = String::new();
        let is_combined = matches!(diff, RecordDiff::Combined(..));
        // Merges' combined output keeps the blank line even after --oneline.
        if (is_combined || !matches!(self.opts.pretty, Pretty::Oneline)) && !self.format_is_empty()
        {
            text.push_str(&d.line_prefix);
            if !is_combined && d.stat && d.patch && !d.name_only && !d.name_status {
                text.push_str("---");
            }
            text.push(if empty {
                self.record_end().into()
            } else {
                '\n'
            });
        }
        let mut buf = Vec::new();
        match diff {
            RecordDiff::None | RecordDiff::Text(_) => {}
            RecordDiff::Pairs(p) => emit(&mut buf, self.content, d, EmitCtx::default(), p)?,
            RecordDiff::Remerge(p, msgs) => {
                let mut b = Vec::new();
                emit(&mut b, self.content, d, EmitCtx::default(), p)?;
                let t = crate::cmd::remerge::annotate(&String::from_utf8_lossy(&b), msgs);
                buf.extend_from_slice(t.as_bytes());
            }
            RecordDiff::Combined(e, mode, fp) => combined::emit(
                &mut buf,
                self.content,
                d,
                *mode,
                self.opts.combined_all_paths,
                EmitCtx::default(),
                fp,
                e,
            )?,
        }
        text.push_str(&String::from_utf8_lossy(&buf));
        Ok(text)
    }

    /// One commit record.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit(
        &mut self,
        out: &mut impl Write,
        oid: &Oid,
        c: &Commit,
        mark: &str,
        from: Option<&Oid>,
        diff: &RecordDiff,
        force_sep: bool,
    ) -> CliResult<()> {
        let header = self.fmt.header(oid, c, mark, from);
        let diff_text = self.diff_text(diff, force_sep)?;
        if self.graph.is_some() {
            return self.commit_with_graph(out, &header, &diff_text);
        }
        let lp = self.opts.diff.line_prefix.clone();
        if self.shown_one && !self.uses_terminator() {
            write!(out, "{lp}")?;
            out.write_all(&[self.record_end()])?;
        }
        self.shown_one = true;
        let hlen = header.len();
        let mut text = header;
        if self.uses_terminator()
            && let Some(last) = text.last_mut()
        {
            *last = self.record_end();
        }
        text.extend_from_slice(diff_text.as_bytes());
        if self.opts.graph {
            // `show --graph`: every record is a lone commit.
            for (i, line) in text.split_inclusive(|b| *b == b'\n').enumerate() {
                out.write_all(if i == 0 { b"* " } else { b"  " })?;
                out.write_all(line)?;
            }
        } else if lp.is_empty() {
            out.write_all(&text)?;
        } else {
            // Diff lines carry the prefix already; prefix header lines.
            for line in text[..hlen].split_inclusive(|b| *b == b'\n') {
                out.write_all(lp.as_bytes())?;
                out.write_all(line)?;
            }
            out.write_all(&text[hlen..])?;
        }
        Ok(())
    }

    /// [`Printer::commit`] for `log --graph`.
    fn commit_with_graph(
        &mut self,
        out: &mut impl Write,
        header: &[u8],
        diff_text: &str,
    ) -> CliResult<()> {
        let terminator = self.uses_terminator();
        let format_is_empty = self.format_is_empty();
        let end = [self.record_end()];
        let Some(g) = self.graph.as_mut() else {
            return Ok(());
        };
        if self.shown_one && !terminator {
            if !self.missing_newline && !self.opts.diff.nul {
                out.write_all(g.separator_row().as_bytes())?;
            }
            out.write_all(&end)?;
        }
        self.shown_one = true;
        let msg = if terminator {
            header.strip_suffix(b"\n").unwrap_or(header)
        } else {
            header
        };
        self.missing_newline = !msg.ends_with(b"\n");
        while !g.commit_row_next() && !g.finished() {
            writeln!(out, "{}", g.next_row())?;
        }
        out.write_all(g.next_row().as_bytes())?;
        for (i, line) in msg.split_inclusive(|b| *b == b'\n').enumerate() {
            if i > 0 {
                out.write_all(g.next_row().as_bytes())?;
            }
            out.write_all(line)?;
        }
        if !g.finished() {
            if !msg.is_empty() && !msg.ends_with(b"\n") {
                writeln!(out)?;
            }
            let mut first = true;
            while !g.finished() {
                if !first {
                    writeln!(out)?;
                }
                first = false;
                out.write_all(g.next_row().as_bytes())?;
            }
            if msg.ends_with(b"\n") {
                writeln!(out)?;
            }
        }
        if terminator && !format_is_empty {
            if !self.missing_newline {
                out.write_all(g.next_row().as_bytes())?;
            }
            out.write_all(&end)?;
        }
        for line in diff_text.split_inclusive('\n') {
            out.write_all(g.next_row().as_bytes())?;
            out.write_all(line.as_bytes())?;
        }
        Ok(())
    }
}

/// The diff shown with one record.
pub(super) enum RecordDiff {
    None,
    Pairs(Vec<Pair>),
    /// Combined entries, mode, and the first-parent pairs that stat
    /// formats describe.
    Combined(Vec<combined::Entry>, combined::Mode, Vec<Pair>),
    /// Pre-rendered text after the header (`-L` patches).
    Text(String),
    /// `--remerge-diff` pairs and their conflict messages.
    Remerge(Vec<Pair>, Vec<(String, String)>),
}

/// Diff of `c` against `parent` (root: the empty tree) through diffcore.
pub(super) fn diff_against(
    content: &Content<'_>,
    o: &DiffOptions,
    parent: Option<&Oid>,
    c: &Commit,
    specs: &[String],
) -> CliResult<Vec<Pair>> {
    let repo = content.repo;
    let pt = match parent {
        Some(p) => Some(crate::cmd::shared::commit_tree_fast(repo, p)?),
        None => None,
    };
    // `--follow` found the source of this file; the two names are its pathspecs.
    if o.follow
        && let [_, path] = specs
    {
        let found = follow::pair_of(content, o, pt.as_ref(), &c.tree, path)?;
        let mut pairs: Vec<Pair> = found.into_iter().collect();
        let shown = DiffOptions {
            detect: diffcore::options::Detect::Off,
            break_rewrites: None,
            ..o.clone()
        };
        diffcore::transform(content, &shown, &mut pairs)?;
        return Ok(pairs);
    }
    let mut pairs = diffcore::tree_pairs(repo, pt.as_ref(), Some(&c.tree), true, false, specs)?;
    let unchanged = if o.find_copies_harder {
        match &pt {
            Some(t) => crate::cmd::diffcore::sources::tree_sides(repo, t)?
                .into_values()
                .filter(|s| diffcore::spec_match(&s.path, specs))
                .collect(),
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };
    diffcore::transform_with_sources(content, o, &mut pairs, &unchanged)?;
    Ok(pairs)
}

pub(super) fn pretty_uses_decoration(p: &Pretty) -> bool {
    matches!(p, Pretty::Format(f) | Pretty::TFormat(f) if f.contains("%d") || f.contains("%D"))
}

pub(super) fn mark_of(w: &Walked, o: &LogOpts) -> String {
    // The graph has its own.
    if o.graph {
        return String::new();
    }
    let mark = w.shown_mark(&o.rev);
    mark.map(|m| format!("{m} ")).unwrap_or_default()
}
