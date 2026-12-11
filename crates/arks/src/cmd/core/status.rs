//! Working-tree status (`git status`), porcelain v1/v2, and untracked folding.

use super::pathspec_rel;
use crate::cmd::shared::file_mode;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::io;

fn quote_status_path(p: &str, quote_spaces: bool, quote_utf8: bool) -> String {
    let needs = p.bytes().any(|b| {
        b < 0x20
            || b == b'"'
            || b == b'\\'
            || b == 0x7f
            || (quote_spaces && b == b' ')
            || (quote_utf8 && b >= 0x80)
    });
    if !needs {
        return p.to_string();
    }
    let mut s = String::from("\"");
    for b in p.bytes() {
        match b {
            b'"' => s.push_str("\\\""),
            b'\\' => s.push_str("\\\\"),
            b'\n' => s.push_str("\\n"),
            b'\t' => s.push_str("\\t"),
            0x07 => s.push_str("\\a"),
            0x08 => s.push_str("\\b"),
            0x0c => s.push_str("\\f"),
            0x0d => s.push_str("\\r"),
            0x0b => s.push_str("\\v"),
            b if b == 0x7f || b < 0x20 || (quote_utf8 && b >= 0x80) => {
                s.push_str(&format!("\\{b:03o}"));
            }
            b => s.push(b as char),
        }
    }
    s.push('"');
    s
}

pub fn cmd_status(args_in: &[String]) -> CliResult<()> {
    // Optional locks: stock Git may refresh the index under `index.lock` unless
    // `--no-optional-locks` / `GIT_OPTIONAL_LOCKS=0` (IDX-002 background status
    // vs writers; AGENT-006 / IDX-008 agent readers). arks status is read-only
    // on the index (product default = no optional locks). Cite: git-status.
    // Every option of `git status -h` parses through the shared table; the
    // last of `--short` / `--long` / `--porcelain` wins, `-z` implies
    // `--porcelain` when no format was chosen.
    // Cite: https://git-scm.com/docs/git-status
    use crate::cmd::opt_parse::{Item, Mode, parse};
    let is_arks_personality =
        crate::factory::personality::resolve_personality(std::env::args().next().as_deref())
            == Ok(crate::factory::personality::Personality::Arks);
    let mut json_out = false;
    let mut after_dd_scan = false;
    let mut args: Vec<String> = Vec::with_capacity(args_in.len());
    for a in args_in {
        if a == "--" {
            after_dd_scan = true;
            args.push(a.clone());
            continue;
        }
        if !after_dd_scan && a == "--no-optional-locks" {
            continue;
        }
        if !after_dd_scan && is_arks_personality && a == "--json" {
            json_out = true;
            continue;
        }
        args.push(a.clone());
    }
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
    let (show_ignored, ignored_matching) = match p.last("ignored") {
        None => (false, false),
        Some(None) => (true, false),
        Some(Some(v)) => match v.as_str() {
            "traditional" => (true, false),
            "matching" => (true, true),
            "no" => (false, false),
            other => {
                return Err(CliError::fatal(format!("Invalid ignored mode '{other}'")));
            }
        },
    };
    let ignore_submodules = match p.last("ignore-submodules") {
        None => None,
        Some(None) => Some(crate::cmd::submodule_state::IgnoreSubmodules::All),
        Some(Some(v)) => Some(
            crate::cmd::submodule_state::IgnoreSubmodules::parse(&v)
                .ok_or_else(|| CliError::fatal(format!("bad --ignore-submodules argument: {v}")))?,
        ),
    };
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
    let canonical_fsm = repo
        .git_dir()
        .join("arks")
        .join("state")
        .join("fsm-transition");
    let legacy_fsm = repo.git_dir().join(".arks-fsm-transition");
    if canonical_fsm.is_file() || legacy_fsm.is_file() {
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
    use crate::cmd::status_report::{Untracked, collect_with_options, write_long};
    use std::io::Write as _;
    let mode = if untracked_no {
        Untracked::No
    } else if untracked_all {
        Untracked::All
    } else {
        Untracked::Normal
    };
    let mut d = collect_with_options(&repo, mode, ignore_submodules)?;
    if show_ignored && mode != Untracked::No {
        d.ignored = crate::cmd::status_report::collect_ignored(&repo, ignored_matching)?;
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
        d.staged
            .retain(|k, _| hit(k) || d.staged_renames.get(k).is_some_and(|(old, _)| hit(old)));
        d.staged_renames.retain(|k, (old, _)| hit(k) || hit(old));
        d.unstaged.retain(|k, _| hit(k));
        d.submodule_states.retain(|k, _| hit(k));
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
    if json_out {
        let staged_renames_json: std::collections::BTreeMap<&String, serde_json::Value> = d
            .staged_renames
            .iter()
            .map(|(k, (old, score))| (k, serde_json::json!({ "from": old, "score": score })))
            .collect();
        let clean = d.staged.is_empty()
            && d.unstaged.is_empty()
            && d.untracked.is_empty()
            && d.unmerged.is_empty();
        let payload = serde_json::to_string_pretty(&serde_json::json!({
            "ok": true,
            "branch": d.branch,
            "head": d.head_abbrev,
            "initial": d.initial,
            "clean": clean,
            "staged": d.staged,
            "staged_renames": staged_renames_json,
            "unstaged": d.unstaged,
            "untracked": d.untracked,
            "ignored": d.ignored,
            "unmerged": d.unmerged,
        }))
        .map_err(|e| CliError::Msg(e.to_string()))?;
        writeln!(out, "{payload}")?;
    } else if porcelain_v2 {
        write_porcelain_v2(&mut out, &repo, &d, show_branch, stash_entries, nul)?;
    } else if porcelain {
        // v1 porcelain: optional `## branch` then XY PATH (git-status §Short Format):
        // X = index vs HEAD (A/M/D/R), Y = worktree vs index (M/D), sorted by path,
        // untracked (`??`) last.
        // Colours of the short format (`color.status`, then `color.ui`;
        // `auto` colours a terminal). `--porcelain` and `-z` are never
        // coloured. Cite: git-status(1) "Short Format", git-config(1).
        let color = format == Fmt::Short && !nul && {
            let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
            match cfg
                .get("color.status")
                .or_else(|| cfg.get("color.ui"))
                .as_deref()
            {
                Some("always") => true,
                Some("never" | "false" | "no" | "off" | "0") => false,
                _ => std::io::IsTerminal::is_terminal(&std::io::stdout()),
            }
        };
        let (green, red, reset) = if color {
            ("\x1b[32m", "\x1b[31m", "\x1b[m")
        } else {
            ("", "", "")
        };
        if show_branch {
            match (&d.branch, d.initial) {
                (Some(b), true) => writeln!(out, "## No commits yet on {green}{b}{reset}")?,
                (Some(b), false) => match b.split_once("...") {
                    Some((local, rest)) if color => {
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
        // "Short Format"); without it a stopped merge looked resolved (#1003).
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
        let quote_utf8 = arks_config::ConfigSet::load(Some(repo.common_dir()))
            .get_bool("core.quotepath")
            .unwrap_or(true);
        // `--porcelain` paths are always root-relative; `-s` follows cwd.
        // C-quote special/space paths when `-z` is not requested (`git status -s`/`--porcelain`).
        let show = |p: &str| {
            let raw = if porcelain_v1 {
                p.to_string()
            } else {
                d.show(p)
            };
            if nul {
                raw
            } else {
                quote_status_path(&raw, true, quote_utf8)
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
            if *x == 'R'
                && let Some((old, _)) = d.staged_renames.get(*p)
            {
                if nul {
                    writeln!(out, "{xy} {}\0{}", show(p), show(old))?;
                } else {
                    writeln!(out, "{xy} {} -> {}", show(old), show(p))?;
                }
            } else {
                writeln!(out, "{xy} {}", show(p))?;
            }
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
        let mut long = String::from_utf8_lossy(&long).into_owned();
        if d.branch.is_none()
            && d.head_abbrev.is_some()
            && crate::factory::personality::resolve_personality(std::env::args().next().as_deref())
                == Ok(crate::factory::personality::Personality::Arks)
            && arks_kinetic::is_kinetic_enabled(repo.common_dir())
            && let Ok(head_oid) = repo.head_oid()
            && let Ok(Some(kstore)) = arks_kinetic::KineticStore::open_readonly(repo.common_dir())
            && let Ok(Some(env)) = kstore.get_envelope(&head_oid)
            && env.visibility == arks_kinetic::Visibility::Draft
            && let Some(nl) = long.find('\n')
        {
            let uid_b32 = env.change_uid.to_base32();
            let short_uid = &uid_b32[..8.min(uid_b32.len())];
            let branch = crate::cmd::kinetic::colocated::detect_reattach_branch_name(&repo);
            let note = format!(
                "  (detached by Kinetic draft k-{short_uid}; run \"arks switch {branch}\" to reattach)\n"
            );
            long.insert_str(nl + 1, &note);
        }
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
            write_status_verbose(&mut out, &repo, verbose)?;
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
    // Honesty: status must not create optional index.lock (AGENT-006 / IDX-008 / IDX-002).
    // Track this process's own lock creations rather than polling the filesystem so a
    // concurrent writer (`git commit`, `arks add`, etc.) holding `index.lock` never triggers
    // a false positive on read-only `arks status`.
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
fn write_status_verbose(out: &mut Vec<u8>, repo: &Repository, level: usize) -> CliResult<()> {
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
    let head = crate::cmd::shared::head_blob_map(repo).unwrap_or_default();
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
    nul: bool,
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
    if let Ok(h) = repo.head_oid() {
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
            let head_key = d
                .staged_renames
                .get(&p)
                .map(|(old, _)| old.as_str())
                .unwrap_or(p.as_str());
            let (mh, hh) = head
                .get(head_key)
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let (mi, hi) = index
                .get(&p)
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let mw = match y {
                'D' => 0,
                '.' => mi,
                _ => {
                    let meta = fs::symlink_metadata(work.join(&p));
                    match meta {
                        Ok(m) if mi == 0o160000 && m.file_type().is_dir() => 0o160000,
                        Ok(m) => {
                            if m.file_type().is_symlink() {
                                0o120000
                            } else {
                                file_mode(&m)
                            }
                        }
                        Err(_) => mi,
                    }
                }
            };
            let sub_field = if mi == 0o160000 || mh == 0o160000 {
                d.submodule_states
                    .get(&p)
                    .map(|st| st.porcelain_v2_field())
                    .unwrap_or_else(|| "S...".to_string())
            } else {
                "N...".to_string()
            };
            if *x == 'R'
                && let Some((old, score)) = d.staged_renames.get(&p)
            {
                let sep = if nul { '\0' } else { '\t' };
                writeln!(
                    out,
                    "2 {x}{y} {sub_field} {mh:06o} {mi:06o} {mw:06o} {hh} {hi} R{score} {p}{sep}{old}"
                )?;
            } else {
                writeln!(
                    out,
                    "1 {x}{y} {sub_field} {mh:06o} {mi:06o} {mw:06o} {hh} {hi} {p}"
                )?;
            }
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

/// `-unormal` (default): show a wholly untracked directory once as `dir/`
/// (git-status `--untracked-files`).
pub(crate) fn collapse_untracked_dirs(
    untracked: &[String],
    indexed: &std::collections::HashSet<String>,
) -> Vec<String> {
    if untracked.is_empty() {
        return Vec::new();
    }
    let mut tracked_dirs: HashSet<&str> = HashSet::new();
    for p in indexed {
        let mut cut = p.len();
        while let Some(i) = p[..cut].rfind('/') {
            if !tracked_dirs.insert(&p[..i]) {
                break;
            }
            cut = i;
        }
    }
    let mut out: Vec<String> = Vec::new();
    for p in untracked {
        let mut shown = p.clone();
        let mut search = 0;
        while let Some(off) = p[search..].find('/') {
            let dir = &p[..search + off];
            if !tracked_dirs.contains(dir) {
                shown = format!("{dir}/");
                break;
            }
            search += off + 1;
        }
        if out.last() != Some(&shown) {
            out.push(shown);
        }
    }
    out.sort();
    out.dedup();
    out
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
