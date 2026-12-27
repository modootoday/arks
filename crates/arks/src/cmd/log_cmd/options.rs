//! Option parsing and worktree-relative pathspecs for `log`, `show`, and `whatchanged`.

use crate::cmd::date_spec::DateStyle;
use crate::cmd::diffcore::options::{Args, DiffOptions};
use crate::cmd::log_format::Pretty;
use crate::cmd::mailmap::Mailmap;
use crate::cmd::pretty::{Chosen, MailStyle};
use crate::cmd::revwalk::RevOpts;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_repo::Repository;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiffMerges {
    Off,
    FirstParent,
    Separate,
    Combined,
    Dense,
    /// `--remerge-diff`: diff against an in-memory re-merge of the parents.
    Remerge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decorate {
    No,
    Short,
    Full,
}

/// Options shared by `log`, `show` and `whatchanged` after parsing.
pub(super) struct LogOpts {
    pub(super) pretty: Pretty,
    pub(super) diff: DiffOptions,
    pub(super) rev: RevOpts,
    pub(super) date: DateStyle,
    /// `--date` or `--relative-date` was given; `log.date` does not count.
    pub(super) date_given: bool,
    pub(super) decorate: Option<Decorate>,
    pub(super) decorate_refs: Vec<String>,
    pub(super) decorate_refs_exclude: Vec<String>,
    pub(super) graph: bool,
    pub(super) abbrev_commit: Option<bool>,
    pub(super) abbrev: usize,
    pub(super) source: bool,
    pub(super) mailmap: bool,
    pub(super) merges: Option<DiffMerges>,
    pub(super) combined_all_paths: bool,
    pub(super) parents: bool,
    pub(super) children: bool,
    pub(super) log_size: bool,
    pub(super) show_signature: bool,
    pub(super) mail: MailStyle,
    /// The user asked for a diff format (`-p`, `--stat`, ...).
    pub(super) diff_given: bool,
    /// `-L <range>:<file>` values (line-range history).
    pub(super) line_ranges: Vec<String>,
}

pub(super) type ParsedLogOpts = (
    LogOpts,
    Vec<String>,
    Option<Repository>,
    arks_config::ConfigSet,
);

/// The settings `log.*`; `short` is the date style that a format brings with it.
fn take_settings(
    o: &mut LogOpts,
    cfg: &arks_config::ConfigSet,
    short: Option<DateStyle>,
) -> CliResult<()> {
    if cfg.get_bool("log.mailmap") == Some(false) {
        o.mailmap = false;
    }
    if cfg.get_bool("log.showsignature") == Some(true) {
        o.show_signature = true;
    }
    if let Some(d) = cfg.get("log.date") {
        o.date = DateStyle::parse(&d)?;
    }
    if let Some(short) = short {
        o.date = short;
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
    Ok(())
}

pub(super) fn parse_opts(args: &[String], cmd: &str) -> CliResult<ParsedLogOpts> {
    let (head, mut paths): (Vec<String>, Vec<String>) = match args.iter().position(|a| a == "--") {
        Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
        None => (args.to_vec(), Vec::new()),
    };
    let mut head = head;
    // `--oneline` is `--pretty=oneline --abbrev-commit`; the later of it and
    // `--no-abbrev-commit` wins.
    let last = |f: &str| head.iter().rposition(|a| a == f);
    let oneline_abbrevs = match (last("--oneline"), last("--no-abbrev-commit")) {
        (Some(a), Some(b)) => a > b,
        (one, _) => one.is_some(),
    };
    let remerge_patch = head.iter().any(|a| a == "--remerge-diff");
    let repo = open_repo().ok();
    let cfg = match &repo {
        Some(r) => arks_config::ConfigSet::load(Some(r.common_dir())),
        None => arks_config::ConfigSet::load(None),
    };
    let mut chosen = Chosen::from_config(&cfg)?;
    chosen.take(&mut head, &cfg)?;
    let short = chosen.date();
    let pretty = chosen.pretty.unwrap_or(Pretty::Default);
    let default_abbrev = repo.as_ref().map_or(7, |r| {
        crate::cmd::shared::default_abbrev_len_with_cfg(r, &cfg)
    });
    let mut diff = DiffOptions::default();
    crate::cmd::diff_cmd::porcelain_defaults_from_config(&cfg, &mut diff)?;
    let mut o = LogOpts {
        pretty,
        diff,
        rev: RevOpts::default(),
        date: DateStyle::default(),
        date_given: false,
        decorate: None,
        decorate_refs: Vec::new(),
        decorate_refs_exclude: Vec::new(),
        graph: false,
        abbrev_commit: None,
        abbrev: default_abbrev,
        source: false,
        mailmap: true,
        merges: None,
        combined_all_paths: false,
        parents: false,
        children: false,
        log_size: false,
        show_signature: false,
        mail: MailStyle::from_config(&cfg),
        diff_given: false,
        line_ranges: Vec::new(),
    };
    // `show` takes each object that is named, unless a later argument asks for a walk.
    o.rev.no_walk = (cmd == "show").then_some(false);
    if repo.is_some() {
        take_settings(&mut o, &cfg, short)?;
    }
    let mut quiet = false;
    let mut a = Args::new(&head);
    while a.i < head.len() {
        let cur = a.cur().to_string();
        // Here `--quiet` is as `-s` before every other option, wherever it stands.
        if matches!(cur.as_str(), "-q" | "--quiet" | "--no-quiet") {
            quiet = cur != "--no-quiet";
            a.i += 1;
            continue;
        }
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
        if cur.is_empty() {
            return Err(CliError::fatal(
                "ambiguous argument '': unknown revision or path not in the working tree.\n\
                 Use '--' to separate paths from revisions, like this:\n\
                 'git <command> [<revision>...] -- [<file>...]'",
            ));
        }
        // Pushed in order so `--not` negates only what follows it.
        o.rev.push_rev(&cur);
        a.i += 1;
    }
    let alone = o.diff.name_only || o.diff.name_status || o.diff.check;
    if quiet && (alone || !o.diff.any_format()) {
        (o.diff.no_output, o.diff_given) = (true, true);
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
    // `--author` and `--committer` look at the names that are shown.
    let looks_for_names = !o.rev.authors.is_empty() || !o.rev.committers.is_empty();
    if let Some(repo) = repo.as_ref().filter(|_| o.mailmap && looks_for_names) {
        o.rev.mailmap = Some(Mailmap::load(work_tree(repo).ok().as_deref(), &cfg));
    }
    paths.append(&mut o.rev.specs);
    Ok((o, paths, repo, cfg))
}

impl LogOpts {
    /// How the diff of a merge is shown; `otherwise` when no option says it. A walk along the
    /// first parents knows no diff against the others.
    pub(super) fn merges_or(&self, otherwise: DiffMerges) -> DiffMerges {
        match self.merges {
            None | Some(DiffMerges::Separate) if self.rev.first_parent => DiffMerges::FirstParent,
            merges => merges.unwrap_or(otherwise),
        }
    }
}

fn take_log_opt(o: &mut LogOpts, a: &mut Args<'_>, default_abbrev: usize) -> CliResult<bool> {
    let cur = a.cur();
    match cur {
        "--graph" => o.graph = true,
        "--no-graph" => o.graph = false,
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
        "--relative-date" => {
            o.date = DateStyle::parse("relative")?;
            o.date_given = true;
        }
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
        "--encode-email-headers" => o.mail.set_encode(true),
        "--no-encode-email-headers" => o.mail.set_encode(false),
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
                o.date = DateStyle::parse(&v)?;
                o.date_given = true;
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
pub(super) fn pathspecs(repo: &Repository, paths: &[String]) -> CliResult<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    for p in paths {
        crate::cmd::core::refuse_empty_pathspec(p)?;
    }
    let work = work_tree(repo).ok();
    Ok(paths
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
        .collect())
}
