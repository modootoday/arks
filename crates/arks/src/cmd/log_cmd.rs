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

use crate::cmd::diffcore::combined;
use crate::cmd::diffcore::emit::{EmitCtx, emit};
use crate::cmd::diffcore::options::{Args, DiffOptions};
use crate::cmd::diffcore::{self, Content, Pair};
use crate::cmd::log_format::{DateMode, FmtCtx, Pretty, expand_ctx, read_commit, take_pretty};
use crate::cmd::log_graph::Graph;
use crate::cmd::mailmap::Mailmap;
use crate::cmd::revwalk::{self, RevOpts, Walked};
use crate::cmd::shared::{abbrev_hex, resolve_rev, tag_target};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_object::{Commit, ObjectKind, Signature};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffMerges {
    Off,
    FirstParent,
    Separate,
    Combined,
    Dense,
    /// `--remerge-diff`: diff against an in-memory re-merge of the parents.
    Remerge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decorate {
    No,
    Short,
    Full,
}

/// Options shared by `log`, `show` and `whatchanged` after parsing.
struct LogOpts {
    pretty: Pretty,
    diff: DiffOptions,
    rev: RevOpts,
    date: DateMode,
    decorate: Option<Decorate>,
    decorate_refs: Vec<String>,
    decorate_refs_exclude: Vec<String>,
    graph: bool,
    abbrev_commit: Option<bool>,
    abbrev: usize,
    source: bool,
    mailmap: bool,
    quiet: bool,
    merges: Option<DiffMerges>,
    combined_all_paths: bool,
    parents: bool,
    children: bool,
    log_size: bool,
    show_signature: bool,
    /// The user asked for a diff format (`-p`, `--stat`, ...).
    diff_given: bool,
    /// `-L <range>:<file>` values (line-range history).
    line_ranges: Vec<String>,
}

type ParsedLogOpts = (
    LogOpts,
    Vec<String>,
    Option<Repository>,
    arks_config::ConfigSet,
);

fn parse_opts(args: &[String], cmd: &str) -> CliResult<ParsedLogOpts> {
    let (head, paths): (Vec<String>, Vec<String>) = match args.iter().position(|a| a == "--") {
        Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
        None => (args.to_vec(), Vec::new()),
    };
    let mut head = head;
    // `--oneline` implies `--abbrev-commit`; the later of it and
    // `--no-abbrev-commit` wins.
    let last = |f: &str| head.iter().rposition(|a| a == f);
    let oneline_abbrevs = match (last("--oneline"), last("--no-abbrev-commit")) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    };
    let pretty = take_pretty(&mut head)?;
    let remerge_patch = head.iter().any(|a| a == "--remerge-diff");
    let repo = open_repo().ok();
    let cfg = match &repo {
        Some(r) => arks_config::ConfigSet::load(Some(r.common_dir())),
        None => arks_config::ConfigSet::load(None),
    };
    let default_abbrev = repo.as_ref().map_or(7, |r| {
        crate::cmd::shared::default_abbrev_len_with_cfg(r, &cfg)
    });
    let mut diff = DiffOptions::default();
    crate::cmd::diff_cmd::porcelain_defaults_from_config(&cfg, &mut diff);
    let mut o = LogOpts {
        pretty,
        diff,
        rev: RevOpts::default(),
        date: DateMode::Default,
        decorate: None,
        decorate_refs: Vec::new(),
        decorate_refs_exclude: Vec::new(),
        graph: false,
        abbrev_commit: None,
        abbrev: default_abbrev,
        source: false,
        mailmap: false,
        quiet: false,
        merges: None,
        combined_all_paths: false,
        parents: false,
        children: false,
        log_size: false,
        show_signature: false,
        diff_given: false,
        line_ranges: Vec::new(),
    };
    if repo.is_some() {
        if cfg.get_bool("log.mailmap") == Some(true) {
            o.mailmap = true;
        }
        if cfg.get_bool("log.showsignature") == Some(true) {
            o.show_signature = true;
        }
        if let Some(d) = cfg.get("log.date") {
            o.date = DateMode::parse(&d).unwrap_or_default();
        }
        if cfg.get_bool("log.abbrevcommit") == Some(true) {
            o.abbrev_commit = Some(true);
        }
        match cfg.get("log.decorate").as_deref() {
            Some("full") => o.decorate = Some(Decorate::Full),
            Some("short") | Some("true") | Some("yes") | Some("1") => {
                o.decorate = Some(Decorate::Short)
            }
            _ => {}
        }
    }
    let mut a = Args::new(&head);
    while a.i < head.len() {
        let cur = a.cur().to_string();
        let before = (o.diff.any_format(), o.diff.no_output);
        if o.diff.take(&mut a)? {
            if (o.diff.any_format(), o.diff.no_output) != before {
                o.diff_given = true;
            }
            a.i += 1;
            continue;
        }
        if o.rev.take(&mut a)? {
            a.i += 1;
            continue;
        }
        if take_log_opt(&mut o, &mut a, default_abbrev)? {
            a.i += 1;
            continue;
        }
        if cur.starts_with('-') && cur.len() > 1 {
            return Err(CliError::NotImplemented(format!(
                "{cmd}: unsupported option: {cur}"
            )));
        }
        // Pushed in order so `--not` negates only what follows it.
        o.rev.push_rev(&cur);
        a.i += 1;
    }
    o.diff.finish()?;
    if oneline_abbrevs {
        o.abbrev_commit = Some(true);
    }
    // `--abbrev` is a diff option too; it also sets the commit-id length.
    if o.diff.abbrev_given {
        o.abbrev = match o.diff.abbrev {
            Some(0) => 40,
            Some(n) => n.clamp(4, 40),
            None => default_abbrev,
        };
    }
    // `--remerge-diff` (not `--diff-merges=remerge`) without a format implies `-p`.
    if remerge_patch && o.merges == Some(DiffMerges::Remerge) && !o.diff_given {
        o.diff.patch = true;
        o.diff_given = true;
    }
    // In log, `-c` / `--cc` without a format imply `-p`.
    if cmd != "show"
        && matches!(o.merges, Some(DiffMerges::Combined | DiffMerges::Dense))
        && !o.diff_given
    {
        o.diff.patch = true;
        o.diff_given = true;
    }
    Ok((o, paths, repo, cfg))
}

fn take_log_opt(o: &mut LogOpts, a: &mut Args<'_>, default_abbrev: usize) -> CliResult<bool> {
    let cur = a.cur();
    match cur {
        "--graph" => o.graph = true,
        "--no-graph" => o.graph = false,
        "-q" | "--quiet" => o.quiet = true,
        "--no-quiet" => o.quiet = false,
        "--source" => o.source = true,
        "--no-source" => o.source = false,
        "--use-mailmap" | "--mailmap" => o.mailmap = true,
        "--no-use-mailmap" | "--no-mailmap" => o.mailmap = false,
        "--decorate" => o.decorate = Some(Decorate::Short),
        "--no-decorate" => o.decorate = Some(Decorate::No),
        "--clear-decorations" => {
            o.decorate_refs.clear();
            o.decorate_refs_exclude.clear();
        }
        "--no-decorate-refs" => o.decorate_refs.clear(),
        "--no-decorate-refs-exclude" => o.decorate_refs_exclude.clear(),
        "--abbrev-commit" => o.abbrev_commit = Some(true),
        "--no-abbrev-commit" => o.abbrev_commit = Some(false),
        "--no-abbrev" => o.abbrev = 40,
        "--parents" => o.parents = true,
        "--children" => o.children = true,
        "--log-size" => o.log_size = true,
        "--left-right" => o.rev.left_right = true,
        "-m" => o.merges = Some(DiffMerges::Separate),
        // `-c` / `--cc` reset an earlier `--combined-all-paths`.
        "-c" => {
            o.merges = Some(DiffMerges::Combined);
            o.combined_all_paths = false;
        }
        "--cc" => {
            o.merges = Some(DiffMerges::Dense);
            o.combined_all_paths = false;
        }
        "--dd" => {
            o.merges = Some(DiffMerges::FirstParent);
            o.diff.patch = true;
            o.diff_given = true;
        }
        "--no-diff-merges" => o.merges = Some(DiffMerges::Off),
        "--combined-all-paths" => o.combined_all_paths = true,
        "--relative-date" => o.date = DateMode::parse("relative")?,
        "--show-signature" => o.show_signature = true,
        "--no-show-signature" => o.show_signature = false,
        // Notes refs and tabs: with none present the output is the same.
        "--notes"
        | "--no-notes"
        | "--show-notes"
        | "--standard-notes"
        | "--no-standard-notes"
        | "--expand-tabs"
        | "--no-expand-tabs"
        | "--show-linear-break" => {}
        "--remerge-diff" => o.merges = Some(DiffMerges::Remerge),
        _ => {
            if let Some(v) = a.long_opt("--decorate") {
                o.decorate = Some(match v.as_deref() {
                    None | Some("short") | Some("auto") => Decorate::Short,
                    Some("full") => Decorate::Full,
                    Some("no") => Decorate::No,
                    Some(x) => {
                        return Err(CliError::fatal(format!("invalid --decorate option: {x}")));
                    }
                });
            } else if let Some(v) = a.long_req("--decorate-refs")? {
                o.decorate_refs.push(v);
            } else if let Some(v) = a.long_req("--decorate-refs-exclude")? {
                o.decorate_refs_exclude.push(v);
            } else if let Some(v) = a.long_req("--date")? {
                o.date = DateMode::parse(&v)?;
            } else if let Some(v) = a.long_opt("--abbrev") {
                o.abbrev = match v {
                    Some(n) => {
                        let n: usize = n
                            .parse()
                            .map_err(|_| CliError::fatal("--abbrev expects a numerical value"))?;
                        if n == 0 { 40 } else { n.clamp(4, 40) }
                    }
                    None => default_abbrev,
                };
                o.diff.abbrev = Some(o.abbrev);
            } else if let Some(v) = a.long_req("--diff-merges")? {
                o.merges = Some(match v.as_str() {
                    "off" | "none" => DiffMerges::Off,
                    "on" | "m" | "separate" => DiffMerges::Separate,
                    "first-parent" | "1" => DiffMerges::FirstParent,
                    "combined" | "c" => DiffMerges::Combined,
                    "dense-combined" | "cc" => DiffMerges::Dense,
                    "remerge" | "r" => DiffMerges::Remerge,
                    x => {
                        return Err(CliError::fatal(format!(
                            "invalid value for '--diff-merges': '{x}'"
                        )));
                    }
                });
            } else if a.long_req("--encoding")?.is_some()
                || a.long_opt("--expand-tabs").is_some()
                || a.long_opt("--notes").is_some()
                || a.long_opt("--show-notes").is_some()
            {
                // UTF-8 commits, no notes: nothing changes.
            } else if let Some(v) = a.short_req('L')? {
                o.line_ranges.push(v);
            } else {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Worktree-relative pathspecs from cwd-relative arguments.
fn pathspecs(repo: &Repository, paths: &[String]) -> Vec<String> {
    if paths.is_empty() {
        return Vec::new();
    }
    let work = work_tree(repo).ok();
    paths
        .iter()
        .map(|p| {
            let abs = std::env::current_dir()
                .map(|c| c.join(p))
                .unwrap_or_else(|_| PathBuf::from(p));
            let rel = work
                .as_ref()
                .and_then(|w| {
                    abs.strip_prefix(w)
                        .ok()
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                })
                .unwrap_or_else(|| p.clone());
            let rel = rel.trim_end_matches('/').trim_start_matches("./");
            if rel == "." {
                String::new()
            } else {
                rel.to_string()
            }
        })
        .collect()
}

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

fn decorations_filtered(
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
    if keep("HEAD") {
        if let Ok(head) = repo.head_oid() {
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
struct HeaderFmt<'a> {
    repo: &'a Repository,
    pretty: Pretty,
    date: DateMode,
    decorate: bool,
    abbrev: Option<usize>,
    parents: bool,
    children: Option<&'a HashMap<Oid, Vec<Oid>>>,
    source: Option<&'a HashMap<Oid, String>>,
    mailmap: Option<&'a Mailmap>,
    log_size: bool,
    show_signature: bool,
    ctx: FmtCtx<'a>,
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

    /// `commit <id>` line, then `log size <n>` (bytes of the rest of the
    /// record) when `--log-size` is on, then the rest.
    fn with_commit_line(
        &self,
        oid: &Oid,
        c: &Commit,
        mark: &str,
        from: Option<&Oid>,
        rest: String,
    ) -> String {
        let id_line = self.id_line(oid, c, mark, from, false);
        let mut s = if crate::cmd::ergonomics::should_use_color(None) {
            format!("\x1b[33mcommit {id_line}\x1b[0m\n")
        } else {
            format!("commit {id_line}\n")
        };
        if self.show_signature {
            if let Some(sig) = crate::cmd::sign::verify_commit_for_display(self.repo, c) {
                s.push_str(&sig);
            }
        }
        if self.log_size {
            s.push_str(&format!("log size {}\n", rest.len()));
        }
        s.push_str(&rest);
        s
    }

    fn header(&self, oid: &Oid, c: &Commit, mark: &str, from: Option<&Oid>) -> String {
        let commit_line = || {
            let mut s = String::new();
            if c.parents.len() > 1 && !matches!(self.pretty, Pretty::Raw) {
                let ps: Vec<String> = c
                    .parents
                    .iter()
                    .map(|p| {
                        let min = self
                            .abbrev
                            .unwrap_or_else(|| crate::cmd::shared::default_abbrev_len(self.repo));
                        abbrev_hex(self.repo, p, min)
                    })
                    .collect();
                s.push_str(&format!("Merge: {}\n", ps.join(" ")));
            }
            s
        };
        match &self.pretty {
            Pretty::Default => {
                let mut s = commit_line();
                s.push_str(&self.person("Author: ", &c.author));
                s.push_str(&format!("Date:   {}\n", self.date.format(&c.author)));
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
                s.push_str(&format!("AuthorDate: {}\n", self.date.format(&c.author)));
                s.push_str(&self.person("Commit:     ", &c.committer));
                s.push_str(&format!("CommitDate: {}\n", self.date.format(&c.committer)));
                s.push('\n');
                s.push_str(&indented_message(&c.message));
                self.with_commit_line(oid, c, mark, from, s)
            }
            Pretty::Raw => {
                let id_line = self.id_line(oid, c, mark, from, false);
                let mut s = if crate::cmd::ergonomics::should_use_color(None) {
                    format!("\x1b[33mcommit {id_line}\x1b[0m\n")
                } else {
                    format!("commit {id_line}\n")
                };
                if self.show_signature {
                    if let Some(sig) = crate::cmd::sign::verify_commit_for_display(self.repo, c) {
                        s.push_str(&sig);
                    }
                }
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
                let mut s = format!(
                    "{} {}\n",
                    self.id_line(oid, c, mark, from, true),
                    crate::cmd::log_format::subject_line(&c.message)
                );
                if self.show_signature {
                    if let Some(sig) = crate::cmd::sign::verify_commit_for_display(self.repo, c) {
                        s.push_str(&sig);
                    }
                }
                s
            }
            Pretty::TFormat(f) => format!("{}{}\n", mark_for_format(mark), self.expand(f, oid, c)),
            Pretty::Format(f) => format!("{}{}", mark_for_format(mark), self.expand(f, oid, c)),
        }
    }

    fn expand(&self, f: &str, oid: &Oid, c: &Commit) -> String {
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

/// User formats show `--left-right` / `--boundary` marks before the text.
fn mark_for_format(mark: &str) -> &str {
    mark
}

/// One commit header as `diff-tree --pretty=<spec>` prints it.
pub(crate) fn format_commit_header(
    repo: &Repository,
    oid: &Oid,
    c: &Commit,
    spec: &str,
) -> CliResult<String> {
    let mut v = vec![format!("--pretty={spec}")];
    let pretty = take_pretty(&mut v)?;
    let h = HeaderFmt {
        repo,
        pretty,
        date: DateMode::Default,
        decorate: false,
        abbrev: None,
        parents: false,
        children: None,
        source: None,
        mailmap: None,
        log_size: false,
        show_signature: false,
        ctx: FmtCtx::default(),
    };
    Ok(h.header(oid, c, "", None))
}

/// Writes commit records with git's separator / terminator rules.
struct Printer<'a> {
    content: &'a Content<'a>,
    opts: &'a LogOpts,
    fmt: HeaderFmt<'a>,
    shown_one: bool,
    graph: Option<Graph<Oid>>,
    missing_newline: bool,
}

impl Printer<'_> {
    fn uses_terminator(&self) -> bool {
        matches!(self.opts.pretty, Pretty::Oneline | Pretty::TFormat(_))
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
        if !d.any_format() || d.no_output || (empty && !force_sep) {
            return Ok(String::new());
        }
        let mut text = String::new();
        let is_combined = matches!(diff, RecordDiff::Combined(..));
        // Merges' combined output keeps the blank line even after --oneline.
        if (is_combined || !matches!(self.opts.pretty, Pretty::Oneline)) && !self.format_is_empty()
        {
            text.push_str(&d.line_prefix);
            if !is_combined
                && (d.stat || d.numstat || d.shortstat || d.dirstat.is_some() || d.summary)
                && d.patch
                && !d.name_only
                && !d.name_status
            {
                text.push_str("---");
            }
            text.push('\n');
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
    fn commit(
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
            writeln!(out)?;
        }
        self.shown_one = true;
        let text = header + &diff_text;
        if self.opts.graph {
            // `show --graph`: every record is a lone commit.
            for (i, line) in text.split_inclusive('\n').enumerate() {
                out.write_all(if i == 0 { b"* " } else { b"  " })?;
                out.write_all(line.as_bytes())?;
            }
        } else if lp.is_empty() {
            out.write_all(text.as_bytes())?;
        } else {
            // Diff lines carry the prefix already; prefix header lines.
            let hlen = text.len() - diff_text.len();
            for line in text[..hlen].split_inclusive('\n') {
                out.write_all(lp.as_bytes())?;
                out.write_all(line.as_bytes())?;
            }
            out.write_all(diff_text.as_bytes())?;
        }
        Ok(())
    }

    /// [`Printer::commit`] for `log --graph`.
    fn commit_with_graph(
        &mut self,
        out: &mut impl Write,
        header: &str,
        diff_text: &str,
    ) -> CliResult<()> {
        let terminator = self.uses_terminator();
        let format_is_empty = self.format_is_empty();
        let Some(g) = self.graph.as_mut() else {
            return Ok(());
        };
        if self.shown_one && !terminator {
            if !self.missing_newline {
                out.write_all(g.separator_row().as_bytes())?;
            }
            writeln!(out)?;
        }
        self.shown_one = true;
        let msg = if terminator {
            header.strip_suffix('\n').unwrap_or(header)
        } else {
            header
        };
        self.missing_newline = !msg.ends_with('\n');
        while !g.commit_row_next() && !g.finished() {
            writeln!(out, "{}", g.next_row())?;
        }
        out.write_all(g.next_row().as_bytes())?;
        for (i, line) in msg.split_inclusive('\n').enumerate() {
            if i > 0 {
                out.write_all(g.next_row().as_bytes())?;
            }
            out.write_all(line.as_bytes())?;
        }
        if !g.finished() {
            if !msg.is_empty() && !msg.ends_with('\n') {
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
            if msg.ends_with('\n') {
                writeln!(out)?;
            }
        }
        if terminator && !format_is_empty {
            if !self.missing_newline {
                out.write_all(g.next_row().as_bytes())?;
            }
            writeln!(out)?;
        }
        for line in diff_text.split_inclusive('\n') {
            out.write_all(g.next_row().as_bytes())?;
            out.write_all(line.as_bytes())?;
        }
        Ok(())
    }
}

/// The diff shown with one record.
enum RecordDiff {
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
fn diff_against(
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

fn pretty_uses_decoration(p: &Pretty) -> bool {
    matches!(p, Pretty::Format(f) | Pretty::TFormat(f) if f.contains("%d") || f.contains("%D"))
}

fn mark_of(w: &Walked, o: &LogOpts) -> String {
    if w.boundary {
        return "- ".into();
    }
    if let Some(c) = w.cherry {
        return format!("{c} ");
    }
    if o.rev.left_right {
        if let Some(s) = w.side {
            return format!("{s} ");
        }
    }
    String::new()
}

/// Shared driver for `log` and `whatchanged`.
/// `-L`: keep the commits that change the tracked ranges (newest first,
/// before `-n` / `--skip`) and return their patches (`\n` + text).
fn line_log_select(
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

/// Append `log_format::subject_line` output for raw UTF-8 commit message bytes
/// directly into `out` without intermediate `Vec`/`String` allocations.
fn append_subject_bytes(msg: &[u8], out: &mut Vec<u8>) {
    let text = std::str::from_utf8(msg);
    match text {
        Ok(s) => {
            let para = s.split("\n\n").next().unwrap_or("");
            let mut first = true;
            for line in para.lines() {
                if !first {
                    out.push(b' ');
                }
                first = false;
                out.extend_from_slice(line.trim().as_bytes());
            }
        }
        Err(_) => {
            let lossy = String::from_utf8_lossy(msg);
            out.extend_from_slice(crate::cmd::log_format::subject_line(&lossy).as_bytes());
        }
    }
}

/// Zero-allocation fast path for linear `log --oneline` walks (e.g.
/// `git log --oneline`, `git log -n 50 --oneline`) using a single
/// lock-amortized `PackSession`. Buffers output until the linear chain ends or
/// `max_count` is reached; if any merge commit (with `!first_parent`) or
/// non-commit is encountered, returns `Ok(false)` before touching stdout so
/// callers fall back seamlessly to the general `revwalk::walk`.
fn try_fast_linear_oneline(
    repo: &Repository,
    cmd: &str,
    opts: &LogOpts,
    selects: bool,
    tips: &revwalk::Tips,
) -> CliResult<bool> {
    if cmd != "log"
        || !matches!(opts.pretty, Pretty::Oneline)
        || opts.diff.any_format()
        || selects
        || opts.graph
        || opts.source
        || opts.parents
        || opts.children
        || opts.log_size
        || !opts.line_ranges.is_empty()
        || matches!(opts.decorate, Some(Decorate::Short) | Some(Decorate::Full))
        || opts.rev.walk_reflogs
        || opts.rev.reverse
        || opts.rev.order.is_some()
        || !opts.rev.specs.is_empty()
        || !opts.rev.authors.is_empty()
        || !opts.rev.committers.is_empty()
        || !opts.rev.greps.is_empty()
        || opts.rev.since.is_some()
        || opts.rev.until.is_some()
        || opts.rev.boundary
        || opts.rev.cherry_pick
        || opts.rev.cherry_mark
        || opts.rev.left_right
        || opts.rev.left_only
        || opts.rev.right_only
        || opts.rev.min_parents.is_some()
        || opts.rev.max_parents.is_some()
        || opts.rev.no_walk.is_some()
        || opts.rev.simplify_by_decoration
        || opts.rev.simplify_merges
        || opts.rev.ancestry_path.is_some()
        || tips.include.len() != 1
        || !tips.exclude.is_empty()
    {
        return Ok(false);
    }

    let abbrev = match opts.abbrev_commit {
        Some(false) => None,
        Some(true) | None => Some(opts.abbrev),
    };
    let max_emit = opts.rev.max_count.unwrap_or(usize::MAX);
    if max_emit == 0 {
        return Ok(true);
    }
    let skip = opts.rev.skip;
    let first_parent_only = opts.rev.first_parent;
    let has_shallow = !repo.shallow_commits().is_empty();
    let session = repo.store().pack_session()?;

    let mut out_buf: Vec<u8> = Vec::with_capacity(max_emit.min(1024).saturating_mul(64));
    let mut scratch: Vec<Oid> = Vec::with_capacity(4);
    let mut hex_buf = [0u8; 64];
    let mut cur = Some(tips.include[0]);
    let mut seen_count = 0usize;
    let mut emitted = 0usize;

    while let Some(oid) = cur {
        if emitted >= max_emit {
            break;
        }
        enum Step {
            Linear(Option<Oid>),
            Fallback,
        }
        let need_emit = seen_count >= skip;
        let step = session.visit_object(&oid, |kind, payload| -> CliResult<Step> {
            if kind != ObjectKind::Commit {
                return Ok(Step::Fallback);
            }
            let mut first_parent: Option<Oid> = None;
            let mut parent_count = 0usize;
            let mut pos = 0usize;
            let mut msg_start = payload.len();
            while pos < payload.len() {
                let rel_nl = payload[pos..].iter().position(|&b| b == b'\n');
                let line_end = match rel_nl {
                    Some(i) => pos + i,
                    None => payload.len(),
                };
                let line = &payload[pos..line_end];
                if line.is_empty() {
                    msg_start = if line_end < payload.len() {
                        line_end + 1
                    } else {
                        payload.len()
                    };
                    break;
                }
                if let Some(rest) = line.strip_prefix(b"parent ") {
                    parent_count += 1;
                    if parent_count == 1 {
                        let s = std::str::from_utf8(rest)
                            .map_err(|_| CliError::Msg("invalid commit parent utf-8".into()))?;
                        first_parent = Some(Oid::from_hex(s)?);
                    } else if !first_parent_only {
                        return Ok(Step::Fallback);
                    }
                }
                pos = line_end + 1;
            }
            if has_shallow && repo.is_shallow_commit(&oid) {
                first_parent = None;
            }
            if need_emit {
                let hex_len = match abbrev {
                    Some(n) if n < oid.as_bytes().len() * 2 => {
                        session.abbrev_hex_into(&oid, n, &mut scratch, &mut hex_buf)
                    }
                    _ => {
                        const HEX: &[u8; 16] = b"0123456789abcdef";
                        let raw = oid.as_bytes();
                        for (i, &b) in raw.iter().enumerate() {
                            hex_buf[i * 2] = HEX[(b >> 4) as usize];
                            hex_buf[i * 2 + 1] = HEX[(b & 0x0f) as usize];
                        }
                        raw.len() * 2
                    }
                };
                out_buf.extend_from_slice(&hex_buf[..hex_len]);
                out_buf.push(b' ');
                append_subject_bytes(&payload[msg_start..], &mut out_buf);
                out_buf.push(b'\n');
            }
            Ok(Step::Linear(first_parent))
        });

        match step {
            Ok(Ok(Step::Linear(next))) => {
                if need_emit {
                    emitted += 1;
                }
                seen_count += 1;
                cur = next;
            }
            Ok(Ok(Step::Fallback)) => return Ok(false),
            Ok(Err(e)) => return Err(e),
            Err(_) if opts.rev.ignore_missing => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }

    let mut stdout = io::stdout().lock();
    stdout.write_all(&out_buf)?;
    Ok(true)
}

type FollowSpecs = HashMap<Oid, Vec<String>>;

/// `--follow`: walk history following a single file across exact and
/// similarity-based renames (primary: <https://git-scm.com/docs/git-log>).
///
/// Returns `(kept_commits, per_commit_pathspecs)` so diff renderers (`-p`,
/// `--stat`, `--name-status`, etc.) inspect the active path at each commit
/// (or `[old_path, new_path]` on rename commits).
fn follow_select(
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
        for g in &tips.given {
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
    opts.rev.specs = pathspecs(&repo, &paths);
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
        already_sliced = true;
        revwalk::walk_reflogs(&repo, &opts.rev)?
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
    if cmd == "whatchanged" && !opts.rev.walk_reflogs {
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
            date: opts.date,
            decorate,
            abbrev,
            parents: opts.parents,
            children: children.as_ref(),
            source: opts.source.then_some(&source_map),
            mailmap: mailmap.as_ref(),
            log_size: opts.log_size,
            show_signature: opts.show_signature,
            ctx: FmtCtx {
                date: opts.date,
                decorations: decos.as_ref(),
                abbrev: Some(opts.abbrev),
                repo: Some(&repo),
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
        if let Some((sel, msg)) = &w.reflog {
            // `-g`: reflog selector lines follow the commit line.
            let _ = (sel, msg);
        }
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

/// `--source`: the tip name each shown commit was first reached from
/// (tips walked newest first, as the walk visits them).
fn sources(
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
    let specs = pathspecs(&repo, &paths);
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
            date: opts.date,
            decorate,
            abbrev,
            parents: opts.parents,
            children: None,
            source: opts.source.then_some(&empty_src),
            mailmap: mailmap.as_ref(),
            log_size: opts.log_size,
            show_signature: opts.show_signature,
            ctx: FmtCtx {
                date: opts.date,
                decorations: decos.as_ref(),
                abbrev: Some(opts.abbrev),
                repo: Some(&repo),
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
                    write_tag(&mut out, &obj.payload, opts.date)?;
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
fn write_tag(out: &mut impl Write, payload: &[u8], date: DateMode) -> CliResult<()> {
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
