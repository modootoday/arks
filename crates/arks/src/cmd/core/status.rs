//! Working-tree status (`git status`), porcelain v1/v2, and untracked folding.

use super::pathspec_rel;
use crate::cmd::shared::file_mode;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::io;

/// With `amend`, what `commit --amend` would record.
pub(super) fn cmd_status(args: &[String], amend: bool) -> CliResult<()> {
    // Optional locks: stock Git may refresh the index under `index.lock` unless
    // `--no-optional-locks` / `GIT_OPTIONAL_LOCKS=0` (IDX-002 background status
    // vs writers; AGENT-006 / IDX-008 agent readers). arks status is read-only
    // on the index (product default = no optional locks). Cite: git-status.
    // Every option of `git status -h` parses through the shared table; the
    // last of `--short` / `--long` / `--porcelain` wins, `-z` implies
    // `--porcelain` when no format was chosen.
    // Cite: https://git-scm.com/docs/git-status
    use crate::cmd::opt_parse::{Item, Mode, parse};
    let args: Vec<String> = args
        .iter()
        .filter(|a| *a != "--no-optional-locks")
        .cloned()
        .collect();
    let p = parse(
        "status",
        &args,
        crate::cmd::porcelain_opts::STATUS,
        Mode::default(),
    )?;
    #[derive(Clone, Copy, PartialEq)]
    enum Fmt {
        Unset,
        Long,
        Short,
        V1,
        V2,
    }
    let mut format = Fmt::Unset;
    for it in &p.items {
        if let Item::Opt { key, val, neg } = it {
            match (*key, *neg) {
                ("short", false) => format = Fmt::Short,
                ("long", false) => format = Fmt::Long,
                ("short" | "long" | "porcelain", true) => format = Fmt::Unset,
                ("porcelain", false) => {
                    format = match val.as_deref() {
                        None | Some("v1") => Fmt::V1,
                        Some("v2") => Fmt::V2,
                        Some(v) => {
                            return Err(CliError::fatal(format!(
                                "unsupported porcelain version '{v}'"
                            )));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let nul = p.on("null");
    if nul && format == Fmt::Unset {
        format = Fmt::V1;
    }
    let untracked_arg = match p.last("untracked-files") {
        None => "normal".to_string(),
        Some(None) => "all".to_string(),
        Some(Some(v)) => v,
    };
    let (untracked_all, untracked_no) = match untracked_arg.as_str() {
        "all" => (true, false),
        "normal" | "true" => (false, false),
        "no" | "false" => (false, true),
        other => {
            return Err(CliError::fatal(format!(
                "Invalid untracked files mode '{other}'"
            )));
        }
    };
    let show_ignored = match p.last("ignored") {
        None => false,
        Some(None) => true,
        Some(Some(v)) => match v.as_str() {
            "traditional" | "matching" => true,
            "no" => false,
            other => {
                return Err(CliError::fatal(format!("Invalid ignored mode '{other}'")));
            }
        },
    };
    if let Some(Some(v)) = p.last("ignore-submodules")
        && !matches!(v.as_str(), "none" | "untracked" | "dirty" | "all")
    {
        return Err(CliError::fatal(format!(
            "bad --ignore-submodules argument: {v}"
        )));
    }
    let porcelain_v2 = format == Fmt::V2;
    let porcelain_v1 = format == Fmt::V1 || porcelain_v2;
    let porcelain = format == Fmt::Short || porcelain_v1;
    let show_branch = p.on("branch");
    let verbose = if porcelain { 0 } else { p.count("verbose") };
    let show_stash = p.on("show-stash");
    let after_dashdash = p.after_dashdash();
    let _no_optional = wants_no_optional_locks(&args);
    let args = &p.args();
    let repo = open_repo()?;
    // FSM-002 (M20 Cx-7): concurrent FSM transition refuse.
    let fsm_transition = repo.git_dir().join(".arks-fsm-transition");
    if fsm_transition.is_file() {
        return Err(CliError::Msg(
            "status refused (FSM-002 — concurrent fsmonitor/state-machine transition in progress; serialize clients)".into(),
        ));
    }
    // FSM-004 (M20 Cx-7): incomplete FSM marker refuse.
    let fsm_incomplete = repo.git_dir().join(".fsmonitor-incomplete");
    if fsm_incomplete.is_file() {
        return Err(CliError::Msg(
            "status refused (FSM-004 — incomplete fsmonitor FSM marker; refuse stampede full-scan under crash recovery)".into(),
        ));
    }
    let index_locks_before = arks_index::index_lock_creations();
    use crate::cmd::status_report::{Untracked, collect_for, write_long};
    use std::io::Write as _;
    let mode = if untracked_no {
        Untracked::No
    } else if untracked_all {
        Untracked::All
    } else {
        Untracked::Normal
    };
    let mut d = collect_for(&repo, mode, amend)?;
    if show_ignored && mode != Untracked::No {
        d.ignored = crate::cmd::status_report::collect_ignored(&repo)?;
    }
    // Pathspecs limit every section (git-status `[<pathspec>...]`).
    let specs: Vec<String> = {
        let work = work_tree(&repo)?;
        args.iter()
            .filter(|a| !a.starts_with('-'))
            .chain(after_dashdash.iter())
            .map(|p| pathspec_rel(&work, p))
            .collect::<CliResult<_>>()?
    };
    if !specs.is_empty() {
        let hit = |p: &str| {
            let p = p.trim_end_matches('/');
            specs.iter().any(|s| {
                s.is_empty()
                    || p == s
                    || p.starts_with(&format!("{s}/"))
                    || s.starts_with(&format!("{p}/"))
            })
        };
        d.staged.retain(|k, _| hit(k));
        d.unstaged.retain(|k, _| hit(k));
        d.unmerged.retain(|k, _| hit(k));
        d.ignored.retain(|k| hit(k));
        // A collapsed untracked directory shown through a deeper pathspec is
        // listed at the pathspec instead.
        let work = work_tree(&repo)?;
        let mut shown = Vec::new();
        for u in d.untracked.drain(..) {
            if !hit(&u) {
                continue;
            }
            match specs
                .iter()
                .find(|s| u.ends_with('/') && s.starts_with(u.as_str()) && s.len() > u.len())
            {
                Some(s) if work.join(s).is_dir() => shown.push(format!("{s}/")),
                Some(s) => shown.push(s.clone()),
                None => shown.push(u),
            }
        }
        shown.dedup();
        d.untracked = shown;
    }
    let stash_entries = if show_stash {
        fs::read_to_string(repo.common_dir().join("logs/refs/stash"))
            .map(|t| t.lines().filter(|l| !l.is_empty()).count())
            .unwrap_or(0)
    } else {
        0
    };
    let mut out: Vec<u8> = Vec::new();
    if porcelain_v2 {
        write_porcelain_v2(&mut out, &repo, &d, show_branch, stash_entries)?;
    } else if porcelain {
        // v1 porcelain: optional `## branch` then XY PATH (git-status §Short Format):
        // X = index vs HEAD (A/M/D), Y = worktree vs index (M/D), sorted by path,
        // untracked (`??`) last.
        // `--porcelain` and `-z` are never coloured.
        let color = format == Fmt::Short && !nul && has_colours(&repo);
        let (green, red, reset) = if color {
            ("\x1b[32m", "\x1b[31m", "\x1b[m")
        } else {
            ("", "", "")
        };
        if show_branch {
            write_short_branch(&mut out, &d, (green, red, reset))?;
        }
        let mut tracked: std::collections::BTreeMap<&String, (char, char)> =
            std::collections::BTreeMap::new();
        for (p, c) in &d.staged {
            tracked.entry(p).or_insert((' ', ' ')).0 = *c;
        }
        for (p, c) in &d.unstaged {
            tracked.entry(p).or_insert((' ', ' ')).1 = *c;
        }
        // Unmerged paths carry the two-letter conflict code (git-status(1),
        // "Short Format"); without it a stopped merge looks resolved.
        for (p, what) in &d.unmerged {
            let xy = match *what {
                "both modified" => ('U', 'U'),
                "both added" => ('A', 'A'),
                "deleted by them" => ('U', 'D'),
                "deleted by us" => ('D', 'U'),
                "added by us" => ('A', 'U'),
                "added by them" => ('U', 'A'),
                _ => ('D', 'D'),
            };
            tracked.insert(p, xy);
        }
        // `--porcelain` paths are always root-relative; `-s` follows cwd.
        let show = |p: &str| {
            if porcelain_v1 {
                p.to_string()
            } else {
                d.show(p)
            }
        };
        for (p, (x, y)) in &tracked {
            // Index column green, work-tree column red, unmerged codes red.
            let xy = if !color {
                format!("{x}{y}")
            } else if d.unmerged.iter().any(|(u, _)| u == *p) {
                format!("{red}{x}{y}{reset}")
            } else {
                let paint = |c: char, on: &str| {
                    if c == ' ' {
                        " ".to_string()
                    } else {
                        format!("{on}{c}{reset}")
                    }
                };
                format!("{}{}", paint(*x, green), paint(*y, red))
            };
            writeln!(out, "{xy} {}", show(p))?;
        }
        for p in &d.untracked {
            writeln!(out, "{red}??{reset} {}", show(p))?;
        }
        for p in &d.ignored {
            writeln!(out, "{red}!!{reset} {}", show(p))?;
        }
    } else {
        let mut long = Vec::new();
        write_long(&mut long, &d, mode)?;
        let long = String::from_utf8_lossy(&long).into_owned();
        // `--show-stash` goes before the closing "nothing to commit" summary.
        let (body, summary) = split_status_summary(&long, d.staged.is_empty());
        out.extend_from_slice(body.as_bytes());
        if stash_entries > 0 {
            writeln!(
                out,
                "Your stash currently has {stash_entries} {}",
                if stash_entries == 1 {
                    "entry"
                } else {
                    "entries"
                }
            )?;
        }
        out.extend_from_slice(summary.as_bytes());
        if verbose > 0 {
            write_status_verbose(&mut out, &repo, &d, verbose)?;
        }
    }
    if nul && porcelain {
        for b in out.iter_mut() {
            if *b == b'\n' {
                *b = 0;
            }
        }
    }
    io::stdout().lock().write_all(&out)?;
    // Honesty: status must not create optional index.lock (AGENT-006 / IDX-008 / IDX-002). The lock
    // of another command, such as a `commit` beside this one, does not count (#800).
    if arks_index::index_lock_creations() != index_locks_before {
        return Err(CliError::Msg(
            "internal error: status created index.lock (optional locks forbidden; IDX-002/AGENT-006)"
                .into(),
        ));
    }
    Ok(())
}

/// Split the long status into its body and the trailing one-line summary
/// ("no changes added to commit ...", "nothing to commit ..."), which is
/// printed only when nothing is staged.
fn split_status_summary(long: &str, has_summary: bool) -> (String, String) {
    if !has_summary {
        return (long.to_string(), String::new());
    }
    let trimmed = long.trim_end_matches('\n');
    match trimmed.rfind('\n') {
        Some(i) => (long[..=i].to_string(), long[i + 1..].to_string()),
        None => (String::new(), long.to_string()),
    }
}

/// `status -v`: the staged diff after the long status; `-vv` adds the
/// unstaged diff, each part under its section title, with the mnemonic
/// `c/` (HEAD), `i/` (index) and `w/` (work tree) prefixes.
fn write_status_verbose(
    out: &mut Vec<u8>,
    repo: &Repository,
    d: &crate::cmd::status_report::StatusData,
    level: usize,
) -> CliResult<()> {
    use crate::cmd::diff_render::{DiffFormat, changes_between, render};
    let fmt = DiffFormat {
        patch: true,
        ..DiffFormat::default()
    };
    let work = work_tree(repo)?;
    let index: std::collections::HashMap<String, Oid> = read_index(repo)?
        .entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), e.oid))
        .collect();
    let head = match &d.base {
        Some(base) => crate::cmd::replay::tree_map(repo, base)?,
        None => Default::default(),
    };
    let staged = changes_between(&head, &index, None);
    let mut part = Vec::new();
    render(&mut part, repo, &fmt, &staged)?;
    if level < 2 {
        out.extend_from_slice(&part);
        return Ok(());
    }
    if !staged.is_empty() {
        out.extend_from_slice(b"Changes to be committed:\n");
        out.extend_from_slice(&reprefix_patch(&part, "c/", "i/"));
    }
    let wt = crate::cmd::working_tree::worktree_map(repo, &work)?;
    let unstaged = changes_between(&index, &wt, Some(work.as_path()));
    if !unstaged.is_empty() {
        let mut part = Vec::new();
        render(&mut part, repo, &fmt, &unstaged)?;
        if !staged.is_empty() {
            out.extend_from_slice(b"--------------------------------------------------\n");
        }
        out.extend_from_slice(b"Changes not staged for commit:\n");
        out.extend_from_slice(&reprefix_patch(&part, "i/", "w/"));
    }
    Ok(())
}

/// Swap the `a/` / `b/` prefixes of a rendered patch's header lines.
fn reprefix_patch(patch: &[u8], src: &str, dst: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(patch);
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            let rest = rest.replacen(" b/", &format!(" {dst}"), 1);
            out.push_str(&format!("diff --git {src}{rest}"));
        } else if let Some(rest) = line.strip_prefix("--- a/") {
            out.push_str(&format!("--- {src}{rest}"));
        } else if let Some(rest) = line.strip_prefix("+++ b/") {
            out.push_str(&format!("+++ {dst}{rest}"));
        } else {
            out.push_str(line);
        }
    }
    out.into_bytes()
}

/// `status --porcelain=v2` (git-status §Porcelain Format Version 2):
/// `# branch.*` headers with `--branch`, `1 <XY> N... <mH> <mI> <mW> <hH>
/// <hI> <path>` per changed tracked path, then `? <path>` and `! <path>`.
/// Partial: rename (`2`) and unmerged (`u`) records are not emitted.
fn write_porcelain_v2(
    out: &mut impl io::Write,
    repo: &Repository,
    d: &crate::cmd::status_report::StatusData,
    show_branch: bool,
    stash_entries: usize,
) -> CliResult<()> {
    let zero = "0".repeat(repo.oid_kind().hex_len());
    if show_branch {
        let head = repo.head_oid().ok();
        writeln!(
            out,
            "# branch.oid {}",
            head.map_or("(initial)".to_string(), |o| o.to_hex())
        )?;
        let name = d.branch.clone().unwrap_or_else(|| "(detached)".to_string());
        writeln!(out, "# branch.head {name}")?;
        if let (Some(b), Some(h)) = (&d.branch, head) {
            let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
            if let (Some(remote), Some(merge)) = (
                cfg.get(&format!("branch.{b}.remote")),
                cfg.get(&format!("branch.{b}.merge")),
            ) {
                let short = merge.trim_start_matches("refs/heads/").to_string();
                let (full, shown) = if remote == "." {
                    (format!("refs/heads/{short}"), short.clone())
                } else {
                    (
                        format!("refs/remotes/{remote}/{short}"),
                        format!("{remote}/{short}"),
                    )
                };
                writeln!(out, "# branch.upstream {shown}")?;
                if let Ok(up) = repo.refs().resolve(&full) {
                    let a = arks_repo::ancestor_set(repo, h)?;
                    let b = arks_repo::ancestor_set(repo, up)?;
                    writeln!(
                        out,
                        "# branch.ab +{} -{}",
                        a.difference(&b).count(),
                        b.difference(&a).count()
                    )?;
                }
            }
        }
    }
    if stash_entries > 0 {
        writeln!(out, "# stash {stash_entries}")?;
    }
    let mut head: std::collections::HashMap<String, (u32, Oid)> = Default::default();
    if let Some(h) = d.base {
        let tree = crate::cmd::log_format::read_commit(repo, &h)?.tree;
        let mut v = Vec::new();
        crate::cmd::plumbing::flatten_tree_to_index(repo, &tree, "", &mut v)?;
        head = v.into_iter().map(|e| (e.path, (e.mode, e.oid))).collect();
    }
    let raw_index = read_index(repo)?;
    let mut index: std::collections::HashMap<String, (u32, Oid)> = Default::default();
    let mut unmerged: std::collections::BTreeMap<String, [Option<(u32, Oid)>; 3]> =
        Default::default();
    for e in raw_index.entries {
        match e.stage() {
            0 => {
                index.insert(e.path, (e.mode, e.oid));
            }
            s @ 1..=3 => {
                unmerged.entry(e.path).or_default()[(s - 1) as usize] = Some((e.mode, e.oid));
            }
            _ => {}
        }
    }
    let work = work_tree(repo)?;
    let mut tracked: std::collections::BTreeMap<String, (char, char)> = Default::default();
    for (p, c) in &d.staged {
        tracked.entry(p.clone()).or_insert(('.', '.')).0 = *c;
    }
    for (p, c) in &d.unstaged {
        tracked.entry(p.clone()).or_insert(('.', '.')).1 = *c;
    }
    let mut all_paths: std::collections::BTreeSet<String> = tracked
        .keys()
        .cloned()
        .chain(unmerged.keys().cloned())
        .collect();
    for p in all_paths.iter().cloned().collect::<Vec<_>>() {
        if let Some(stages) = unmerged.get(&p) {
            let (s1, s2, s3) = (&stages[0], &stages[1], &stages[2]);
            let xy = match (s1.is_some(), s2.is_some(), s3.is_some()) {
                (true, true, true) => "UU",
                (false, true, true) => "AA",
                (true, false, false) => "DD",
                (false, true, false) => "AU",
                (false, false, true) => "UA",
                (true, false, true) => "DU",
                (true, true, false) => "UD",
                (false, false, false) => "UU",
            };
            let (m1, h1) = s1
                .as_ref()
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let (m2, h2) = s2
                .as_ref()
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let (m3, h3) = s3
                .as_ref()
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let mw = fs::symlink_metadata(work.join(&p))
                .map(|m| {
                    if m.file_type().is_symlink() {
                        0o120000
                    } else {
                        file_mode(&m)
                    }
                })
                .unwrap_or(0);
            writeln!(
                out,
                "u {xy} N... {m1:06o} {m2:06o} {m3:06o} {mw:06o} {h1} {h2} {h3} {p}"
            )?;
            all_paths.remove(&p);
            continue;
        }
        if let Some((x, y)) = tracked.get(&p) {
            let (mh, hh) = head
                .get(&p)
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let (mi, hi) = index
                .get(&p)
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let mw = match y {
                'D' => 0,
                '.' => mi,
                _ => fs::symlink_metadata(work.join(&p))
                    .map(|m| {
                        if m.file_type().is_symlink() {
                            0o120000
                        } else {
                            file_mode(&m)
                        }
                    })
                    .unwrap_or(mi),
            };
            writeln!(
                out,
                "1 {x}{y} N... {mh:06o} {mi:06o} {mw:06o} {hh} {hi} {p}"
            )?;
        }
    }
    for p in &d.untracked {
        writeln!(out, "? {p}")?;
    }
    for p in &d.ignored {
        writeln!(out, "! {p}")?;
    }
    Ok(())
}

/// True when agent/profile path or Git-compatible no-optional-locks is requested.
///
/// Defaults **on** for `ARKS_PROFILE=agent` (arks agent overlay). Also honors
/// `--no-optional-locks` and `GIT_OPTIONAL_LOCKS=0` (git-status).
/// True when agent/profile path or Git-compatible no-optional-locks is requested.
///
/// Defaults **on** for `ARKS_PROFILE=agent` (arks agent overlay). Also honors
/// `--no-optional-locks` and `GIT_OPTIONAL_LOCKS=0` (git-status).
pub fn wants_no_optional_locks(args: &[String]) -> bool {
    if args.iter().any(|a| a == "--no-optional-locks") {
        return true;
    }
    if std::env::var("GIT_OPTIONAL_LOCKS")
        .map(|v| v == "0")
        .unwrap_or(false)
    {
        return true;
    }
    if std::env::var("ARKS_PROFILE")
        .map(|v| v.eq_ignore_ascii_case("agent"))
        .unwrap_or(false)
    {
        return true;
    }
    // Default product path: status never takes optional locks (compat mitigate).
    true
}

/// Whether the short format has colours: `color.status`, then `color.ui`; `auto` colours a
/// terminal. Cite: git-status(1) "Short Format", git-config(1).
fn has_colours(repo: &Repository) -> bool {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let when = cfg.get("color.status").or_else(|| cfg.get("color.ui"));
    // An unset or a `dumb` TERM is a terminal without colours.
    let able = || std::env::var("TERM").is_ok_and(|t| !t.is_empty() && t != "dumb");
    match when.unwrap_or_default().to_ascii_lowercase().as_str() {
        "always" => true,
        "never" | "false" | "no" | "off" | "0" => false,
        _ => std::io::IsTerminal::is_terminal(&std::io::stdout()) && able(),
    }
}

/// The first line of `status -sb`.
fn write_short_branch(
    out: &mut impl io::Write,
    d: &crate::cmd::status_report::StatusData,
    (green, red, reset): (&str, &str, &str),
) -> CliResult<()> {
    match (&d.branch, d.initial) {
        (Some(b), true) => writeln!(out, "## No commits yet on {green}{b}{reset}")?,
        (Some(b), false) => match b.split_once("...") {
            Some((local, rest)) if !green.is_empty() => {
                let (upstream, tail) = rest.split_once(' ').unwrap_or((rest, ""));
                let sep = if tail.is_empty() { "" } else { " " };
                writeln!(
                    out,
                    "## {green}{local}{reset}...{red}{upstream}{reset}{sep}{tail}"
                )?
            }
            _ => writeln!(out, "## {green}{b}{reset}")?,
        },
        (None, _) => writeln!(out, "## {red}HEAD (no branch){reset}")?,
    }
    Ok(())
}
