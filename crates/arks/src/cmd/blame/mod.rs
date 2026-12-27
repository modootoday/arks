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

mod engine;
#[cfg(test)]
mod tests;

use crate::cmd::diffcore;
use crate::cmd::diffcore::xdiff::{Algo, LineOpts};
use crate::cmd::file_kind::FileKinds;
use crate::cmd::log_format::subject_line;
use crate::cmd::opt_parse::{Item, Mode, OptDef, Takes, o, parse};
use crate::cmd::shared::{ObjKind, abbrev_hex, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_object::{Commit, Signature};
use arks_oid::Oid;
use arks_repo::Repository;
use engine::{Engine, Entry, Origin, split_path_components};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

const USAGE: &str = "usage: git blame [<options>] [<rev-opts>] [<rev>] [--] <file>\n\n    <rev-opts> are documented in git-rev-list(1)\n";

const OPTS: &[OptDef] = &[
    o("incremental", ' ', Takes::No, true),
    o("-b", 'b', Takes::No, false),
    o("root", ' ', Takes::No, true),
    o("show-stats", ' ', Takes::No, true),
    o("progress", ' ', Takes::No, true),
    o("score-debug", ' ', Takes::No, true),
    o("show-name", 'f', Takes::No, true),
    o("show-number", 'n', Takes::No, true),
    o("porcelain", 'p', Takes::No, true),
    o("line-porcelain", ' ', Takes::No, true),
    o("-c", 'c', Takes::No, false),
    o("-t", 't', Takes::No, false),
    o("-l", 'l', Takes::No, false),
    o("-s", 's', Takes::No, false),
    o("show-email", 'e', Takes::No, true),
    o("-w", 'w', Takes::No, false),
    o("ignore-rev", ' ', Takes::Req, true),
    o("ignore-revs-file", ' ', Takes::Req, true),
    o("color-lines", ' ', Takes::No, true),
    o("color-by-age", ' ', Takes::No, true),
    o("minimal", ' ', Takes::No, true),
    o("-S", 'S', Takes::Req, false),
    o("contents", ' ', Takes::Req, true),
    o("-C", 'C', Takes::Opt, false),
    o("-M", 'M', Takes::Opt, false),
    o("-L", 'L', Takes::Req, false),
    o("abbrev", ' ', Takes::Opt, true),
];

const DEFAULT_MOVE_SCORE: usize = 20;
const DEFAULT_COPY_SCORE: usize = 40;

#[derive(Default)]
struct Settings {
    incremental: bool,
    blank_boundary: bool,
    show_root: bool,
    show_stats: bool,
    score_debug: bool,
    show_name: Option<bool>,
    show_number: bool,
    porcelain: bool,
    line_porcelain: bool,
    compat: bool,
    raw_time: bool,
    long_names: bool,
    suppress: bool,
    email: bool,
    color_lines: bool,
    color_by_age: bool,
    abbrev: Option<usize>,
    date: String,
}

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

fn usage_err(msg: &str) -> CliError {
    CliError::Exit(129, format!("{msg}\n{USAGE}"))
}

/// Revision options blame takes from the rev-list family.
struct RevOpts {
    reverse: bool,
    first_parent: bool,
    date: Option<String>,
    since: Option<i64>,
    /// Convert with `diff.<driver>.textconv`.
    textconv: bool,
}

fn take_rev_opts(unknown: &[String]) -> CliResult<RevOpts> {
    let mut r = RevOpts {
        reverse: false,
        first_parent: false,
        date: None,
        since: None,
        textconv: true,
    };
    for u in unknown {
        match u.as_str() {
            "--reverse" => r.reverse = true,
            "--first-parent" => r.first_parent = true,
            "--relative-date" => r.date = Some("relative".into()),
            "--textconv" => r.textconv = true,
            "--no-textconv" => r.textconv = false,
            _ => {
                if let Some(v) = u.strip_prefix("--date=") {
                    r.date = Some(v.to_string());
                } else if u.starts_with("--encoding=") {
                } else if let Some(v) = u
                    .strip_prefix("--since=")
                    .or_else(|| u.strip_prefix("--after="))
                    .or_else(|| u.strip_prefix("--max-age="))
                {
                    r.since = Some(crate::cmd::date_text::read(v));
                } else {
                    return Err(usage_err(&format!("error: unknown option `{u}'")));
                }
            }
        }
    }
    Ok(r)
}

/// Date column width git pads `--date` output to.
fn date_width(spec: &str) -> usize {
    let base = spec.strip_suffix("-local").unwrap_or(spec);
    if let Some(f) = spec
        .strip_prefix("format:")
        .or_else(|| spec.strip_prefix("format-local:"))
    {
        return crate::cmd::date_spec::strftime(f, 0, "+0000")
            .chars()
            .count();
    }
    match base {
        "relative" => 22,
        "human" => 16,
        "short" => 10,
        "unix" => 10,
        "raw" => 16,
        "iso" | "iso8601" | "iso-strict" | "iso8601-strict" => 25,
        "rfc" | "rfc2822" => 31,
        _ => 30,
    }
}

fn digits(n: usize) -> usize {
    n.max(1).to_string().len()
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

/// The name of the file of `--contents` as the attributes know it: from the top of the work tree,
/// the last part alone for a file elsewhere.
fn name_of_contents(work: &Path, file: &str) -> String {
    let file = Path::new(file);
    let name = file.file_name().unwrap_or_default();
    let directory = match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let whole = diffcore::normalize_for_prefix(directory).join(name);
    let below = diffcore::relative_work_path(&whole, &diffcore::normalize_for_prefix(work));
    below.unwrap_or_else(|| name.to_string_lossy().into_owned())
}

fn run_inner(
    repo_override: Option<(&Repository, &Path)>,
    args: &[String],
    annotate: bool,
    sink: &mut dyn Write,
) -> CliResult<()> {
    // `--date x` / `--encoding x` take a separate value in the rev-list family.
    let mut argv: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if (a == "--date" || a == "--encoding" || a == "--since" || a == "--after")
            && i + 1 < args.len()
        {
            argv.push(format!("{a}={}", args[i + 1]));
            i += 2;
            continue;
        }
        argv.push(a.clone());
        i += 1;
    }
    let p = parse(
        "blame",
        &argv,
        OPTS,
        Mode {
            keep_unknown: true,
            ..Mode::default()
        },
    )
    .map_err(|e| match e {
        CliError::Exit(129, m) => usage_err(m.split("\nusage:").next().unwrap_or("")),
        other => other,
    })?;
    let rev = take_rev_opts(&p.unknown())?;
    let mut st = Settings {
        compat: annotate,
        date: "iso".into(),
        ..Settings::default()
    };
    let mut move_score: Option<usize> = None;
    let mut copy_level = 0usize;
    let mut copy_score = DEFAULT_COPY_SCORE;
    let mut ranges: Vec<String> = Vec::new();
    let mut ignore_revs: Vec<String> = Vec::new();
    let mut ignore_files: Vec<String> = Vec::new();
    let mut contents: Option<String> = None;
    let mut graft_file: Option<String> = None;
    let mut minimal = false;
    let mut ws = false;
    for it in &p.items {
        let Item::Opt { key, val, neg } = it else {
            continue;
        };
        let on = !neg;
        match *key {
            "incremental" => st.incremental = on,
            "-b" => st.blank_boundary = true,
            "root" => st.show_root = on,
            "show-stats" => st.show_stats = on,
            "progress" => {}
            "score-debug" => st.score_debug = on,
            "show-name" => st.show_name = Some(on),
            "show-number" => st.show_number = on,
            "porcelain" => st.porcelain = on,
            "line-porcelain" => {
                st.line_porcelain = on;
                st.porcelain = on;
            }
            "-c" => st.compat = true,
            "-t" => st.raw_time = true,
            "-l" => st.long_names = true,
            "-s" => st.suppress = true,
            "show-email" => st.email = on,
            "-w" => ws = true,
            "ignore-rev" => {
                if *neg {
                    ignore_revs.clear();
                } else if let Some(v) = val {
                    ignore_revs.push(v.clone());
                }
            }
            "ignore-revs-file" => {
                if *neg {
                    ignore_files.clear();
                } else if let Some(v) = val {
                    ignore_files.push(v.clone());
                }
            }
            "color-lines" => st.color_lines = on,
            "color-by-age" => st.color_by_age = on,
            "minimal" => minimal = on,
            "-S" => graft_file = val.clone(),
            "contents" => contents = if *neg { None } else { val.clone() },
            "-C" => {
                copy_level += 1;
                if move_score.is_none() {
                    move_score = Some(DEFAULT_MOVE_SCORE);
                }
                if let Some(v) = val {
                    copy_score = v
                        .parse()
                        .map_err(|_| usage_err("error: switch `C' expects a numerical value"))?;
                }
            }
            "-M" => {
                move_score = Some(match val {
                    Some(v) => v
                        .parse()
                        .map_err(|_| usage_err("error: switch `M' expects a numerical value"))?,
                    None => DEFAULT_MOVE_SCORE,
                });
            }
            "-L" => {
                if let Some(v) = val {
                    ranges.push(v.clone());
                }
            }
            "abbrev" => {
                st.abbrev = if *neg {
                    Some(usize::MAX)
                } else {
                    match val {
                        None => Some(7),
                        Some(v) => Some(v.parse().map_err(|_| {
                            usage_err("error: option `abbrev' expects a numerical value")
                        })?),
                    }
                };
            }
            _ => {}
        }
    }
    if let Some(d) = &rev.date {
        st.date = d.clone();
    }
    if st.raw_time {
        st.date = "raw".into();
    }
    if !crate::cmd::date_spec::valid(&st.date) {
        return Err(CliError::fatal(format!("unknown date format {}", st.date)));
    }

    // Positionals: [<rev>...] [--] <file> (also the old `<file> <rev>`).
    let before: Vec<String> = p.args();
    let after: Vec<String> = p.after_dashdash();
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
    let (revs, path_arg): (Vec<String>, String) = if !after.is_empty() {
        if after.len() != 1 {
            return Err(usage_err(""));
        }
        (before, after[0].clone())
    } else {
        match before.as_slice() {
            [] => return Err(usage_err("")),
            [f] => (Vec::new(), f.clone()),
            [a, b]
                if work.join(a).exists()
                    && resolve_rev(repo, b).is_ok()
                    && resolve_rev(repo, a).is_err() =>
            {
                (vec![b.clone()], a.clone())
            }
            many => (
                many[..many.len() - 1].to_vec(),
                many[many.len() - 1].clone(),
            ),
        }
    };
    let path = crate::cmd::core::path_rel(work, &path_arg)?;
    let target_path_parts: Vec<Vec<u8>> = split_path_components(&path)
        .into_iter()
        .map(|s| s.to_vec())
        .collect();

    // Revisions: one positive (start), any number of negatives.
    let mut positive: Vec<(String, Oid)> = Vec::new();
    let mut negative: Vec<Oid> = Vec::new();
    let resolve_commit = |r: &str| -> CliResult<Oid> {
        let oid =
            resolve_rev(repo, r).map_err(|_| CliError::fatal(format!("bad revision '{r}'")))?;
        peel_to_kind(repo, &oid, ObjKind::Commit, r)
            .map_err(|_| CliError::fatal(format!("bad revision '{r}'")))
    };
    for r in &revs {
        if let Some((a, b)) = r.split_once("..") {
            if b.starts_with('.') {
                return Err(CliError::fatal(format!("bad revision '{r}'")));
            }
            let a = if a.is_empty() { "HEAD" } else { a };
            let b = if b.is_empty() { "HEAD" } else { b };
            negative.push(resolve_commit(a)?);
            positive.push((b.to_string(), resolve_commit(b)?));
        } else if let Some(n) = r.strip_prefix('^') {
            negative.push(resolve_commit(n)?);
        } else {
            positive.push((r.clone(), resolve_commit(r)?));
        }
    }
    if positive.len() > 1 {
        return Err(CliError::fatal("cannot handle more than one rev."));
    }

    let mut eng = Engine {
        repo,
        kinds: rev.textconv.then(|| FileKinds::new(Some(repo))),
        target_path: path.clone(),
        target_path_parts,
        origins: Vec::new(),
        by_key: HashMap::new(),
        seen_commits: HashSet::new(),
        commits: HashMap::new(),
        lites: HashMap::new(),
        fake: None,
        line_opts: LineOpts {
            algo: if minimal { Algo::Minimal } else { Algo::Myers },
            ignore_all_space: ws,
            ..LineOpts::default()
        },
        move_score,
        copy_level,
        copy_score,
        ignored: HashSet::new(),
        grafts: HashMap::new(),
        uninteresting: HashSet::new(),
        reverse_bottom: None,
        children: None,
        first_parent: rev.first_parent,
        show_root: st.show_root,
        since: rev.since,
        multi_path: HashSet::new(),
        boundary: HashSet::new(),
        patches: 0,
    };
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
    if ignore_files.is_empty()
        && !p.items.iter().any(|it| {
            matches!(
                it,
                Item::Opt {
                    key: "ignore-revs-file",
                    neg: true,
                    ..
                }
            )
        })
    {
        ignore_files = cfg.get_all("blame.ignoreRevsFile");
    }
    for f in &ignore_files {
        let text = std::fs::read_to_string(work.join(f))
            .or_else(|_| std::fs::read_to_string(f))
            .map_err(|_| CliError::fatal(format!("could not open object name list: {f}")))?;
        for l in text.lines() {
            let l = l.split('#').next().unwrap_or("").trim();
            if l.is_empty() {
                continue;
            }
            let o = resolve_rev(repo, l)
                .map_err(|_| CliError::fatal(format!("invalid object name: {l}")))?;
            eng.ignored.insert(o);
        }
    }
    for r in &ignore_revs {
        let o = resolve_rev(repo, r)
            .ok()
            .and_then(|o| peel_to_kind(repo, &o, ObjKind::Commit, r).ok())
            .ok_or_else(|| CliError::fatal(format!("cannot find revision {r} to ignore")))?;
        eng.ignored.insert(o);
    }
    if let Some(g) = &graft_file {
        let text = std::fs::read_to_string(g).map_err(|e| {
            CliError::fatal(format!(
                "reading graft file '{g}' failed: {}",
                match e.kind() {
                    std::io::ErrorKind::NotFound => "No such file or directory".to_string(),
                    std::io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
                    _ => e.to_string(),
                }
            ))
        })?;
        for l in text.lines() {
            let mut it = l.split_whitespace();
            let Some(c) = it.next().and_then(|h| Oid::from_hex(h).ok()) else {
                continue;
            };
            let ps: Vec<Oid> = it.filter_map(|h| Oid::from_hex(h).ok()).collect();
            eng.grafts.insert(c, ps);
        }
    }
    for n in &negative {
        eng.uninteresting.extend(arks_repo::ancestor_set(repo, *n)?);
    }

    // The final file and its owner.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let final_origin: usize;
    if rev.reverse {
        if contents.is_some() {
            return Err(CliError::fatal(
                "--contents and --reverse do not blend well.",
            ));
        }
        let (bottom, top) = match (negative.first(), positive.first()) {
            (Some(b), Some((_, t))) => (*b, *t),
            (Some(b), None) => (*b, repo.head_oid()?),
            (None, Some((_, t))) => (*t, repo.head_oid()?),
            (None, None) => {
                return Err(CliError::fatal(
                    "--reverse and --first-parent together require specified latest commit",
                ));
            }
        };
        // Children within bottom..top.
        let mut children: HashMap<Oid, Vec<Oid>> = HashMap::new();
        let excluded = arks_repo::ancestor_set(repo, bottom)?;
        let mut list: Vec<(i64, Oid)> = Vec::new();
        for c in arks_repo::ancestor_set(repo, top)? {
            if excluded.contains(&c) {
                continue;
            }
            list.push((eng.date(c)?, c));
        }
        list.sort_by_key(|x| std::cmp::Reverse(x.0));
        for (_, c) in &list {
            let mut ps = eng.commit(*c)?.parents.clone();
            if rev.first_parent {
                ps.truncate(1);
            }
            for pp in ps {
                children.entry(pp).or_default().push(*c);
            }
        }
        eng.children = Some(children);
        eng.uninteresting.clear();
        eng.reverse_bottom = Some(bottom);
        eng.first_parent = false;
        let blob = eng
            .blob_in(bottom, &path)?
            .ok_or_else(|| CliError::fatal(format!("no such path {path} in {}", revs.join(" "))))?;
        final_origin = eng.get_origin(bottom, &path, blob)?;
    } else if positive.is_empty() || contents.is_some() {
        // Working tree (or --contents) on top of HEAD / the given revision.
        let parent = match positive.first() {
            Some((_, o)) => Some(*o),
            None => repo.head_oid().ok(),
        };
        let content = match &contents {
            Some(f) if f == "-" => {
                let mut b = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut b)?;
                b
            }
            Some(f) => std::fs::read(f)
                .map_err(|_| CliError::fatal(format!("cannot open or read '{f}'")))?,
            None => std::fs::read(work.join(&path))
                .map_err(|_| CliError::fatal(format!("no such path '{path}' in HEAD")))?,
        };
        // The name by which the attributes choose a program that makes text of it.
        let named = match &contents {
            Some(f) if f == "-" => None,
            Some(f) => Some(name_of_contents(work, f)),
            None if work.join(&path).is_symlink() => None,
            None => Some(path.clone()),
        };
        let mut clean_head_origin: Option<usize> = None;
        if contents.is_none() {
            let head_blob = match parent {
                Some(h) => eng.blob_in(h, &path)?,
                None => None,
            };
            if head_blob.is_none()
                && !crate::util::read_index(repo)?
                    .entries
                    .iter()
                    .any(|e| e.path == path)
            {
                return Err(CliError::fatal(format!("no such path '{path}' in HEAD")));
            }
            // Clean working-tree short-circuit: if worktree bytes equal HEAD's blob bytes,
            // start directly at HEAD (skipping fake "Not Committed Yet" + initial full diff).
            if positive.is_empty()
                && let (Some(h), Some(hb)) = (parent, head_blob)
            {
                let head_obj = repo.store().get_shared(&hb)?;
                if head_obj.payload == content {
                    clean_head_origin = Some(eng.get_origin_from_object(h, &path, hb, head_obj)?);
                }
            }
        }
        if let Some(origin) = clean_head_origin {
            final_origin = origin;
        } else {
            let hexlen = parent.map(|o| o.to_hex().len()).unwrap_or(40);
            let fake = Oid::from_hex(&"0".repeat(hexlen))
                .map_err(|_| CliError::fatal("bad object format"))?;
            let (who, mail, src) = match &contents {
                Some(f) => ("External file (--contents)", "external.file", f.clone()),
                None => ("Not Committed Yet", "not.committed.yet", path.clone()),
            };
            let sig = Signature {
                name: who.into(),
                email: mail.into(),
                timestamp: now,
                timezone: crate::cmd::date_text::system_zone(now),
            };
            let tree = parent
                .and_then(|h| crate::cmd::shared::commit_tree_fast(repo, &h).ok())
                .unwrap_or(fake);
            eng.commits.insert(
                fake,
                Commit {
                    tree,
                    parents: parent.into_iter().collect(),
                    author: sig.clone(),
                    committer: sig,
                    gpgsig: None,
                    message: format!("Version of {path} from {src}\n"),
                },
            );
            eng.fake = Some(fake);
            eng.origins.push(Origin {
                commit: fake,
                path: path.clone(),
                blob: None,
                lines: eng.lines_of(named.as_deref(), content)?,
                previous: None,
            });
            final_origin = eng.origins.len() - 1;
            eng.by_key.insert((fake, path.clone()), final_origin);
            eng.seen_commits.insert(fake);
        }
    } else {
        let (name, oid) = positive[0].clone();
        let blob = eng
            .blob_in(oid, &path)?
            .ok_or_else(|| CliError::fatal(format!("no such path {path} in {name}")))?;
        final_origin = eng.get_origin(oid, &path, blob)?;
    }

    let final_lines = eng.origins[final_origin].lines.clone();
    let total = final_lines.len();
    let plain: Vec<&[u8]> = (0..total)
        .map(|idx| {
            let l = final_lines.line(idx);
            l.strip_suffix(b"\n").unwrap_or(l)
        })
        .collect();
    let spans = if ranges.is_empty() {
        vec![(1, total)]
    } else {
        crate::cmd::line_range::parse_all(&ranges, &plain, &path)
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

    // The walk: newest commit first; ties in insertion order.
    let mut pending: BTreeMap<usize, Vec<Entry>> = BTreeMap::new();
    let mut queue: Vec<(i64, u64, Oid)> = Vec::new();
    let mut seq: u64 = 0;
    let mut queued: HashSet<Oid> = HashSet::new();
    let mut guilty: Vec<Entry> = Vec::new();
    let mut emitted_info: HashSet<Oid> = HashSet::new();
    let fc = eng.origins[final_origin].commit;
    if !start_entries.is_empty() {
        pending.insert(final_origin, start_entries);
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
            let (passed, kept) = eng.pass_blame(o, entries, max_other_ts)?;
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
            let mut kept = kept;
            kept.sort_by_key(|e| e.lno);
            if st.incremental {
                for e in &kept {
                    let oc = eng.origins[e.origin].commit;
                    let hex = oc.to_hex();
                    writeln!(out, "{hex} {} {} {}", e.s_lno + 1, e.lno + 1, e.num)?;
                    if emitted_info.insert(oc) {
                        write_info(&mut out, &mut eng, oc, &mailmap)?;
                    }
                    write_filename_info(&mut out, &eng, e.origin)?;
                }
            }
            guilty.extend(kept);
        }
    }
    if st.incremental {
        out.flush()?;
        return Ok(());
    }

    // Coalesce and output.
    guilty.sort_by_key(|e| e.lno);
    let mut ents: Vec<Entry> = Vec::new();
    for e in guilty {
        if let Some(l) = ents.last_mut()
            && l.origin == e.origin
            && l.ignored == e.ignored
            && l.lno + l.num == e.lno
            && l.s_lno + l.num == e.s_lno
        {
            l.num += e.num;
            continue;
        }
        ents.push(e);
    }

    if st.porcelain {
        let mut paths_per_commit: HashMap<Oid, HashSet<String>> = HashMap::new();
        for e in &ents {
            let o = &eng.origins[e.origin];
            paths_per_commit
                .entry(o.commit)
                .or_default()
                .insert(o.path.clone());
        }
        for (c, ps) in &paths_per_commit {
            if ps.len() > 1 {
                eng.multi_path.insert(*c);
            }
        }
        let mut seen: HashSet<Oid> = HashSet::new();
        for e in &ents {
            let oc = eng.origins[e.origin].commit;
            let hex = oc.to_hex();
            for k in 0..e.num {
                if k == 0 {
                    writeln!(out, "{hex} {} {} {}", e.s_lno + 1, e.lno + 1, e.num)?;
                } else {
                    writeln!(out, "{hex} {} {}", e.s_lno + k + 1, e.lno + k + 1)?;
                }
                let first = seen.insert(oc);
                if st.line_porcelain || (k == 0 && first) {
                    write_info(&mut out, &mut eng, oc, &mailmap)?;
                    write_filename_info(&mut out, &eng, e.origin)?;
                } else if k == 0 && eng.multi_path.contains(&oc) {
                    write_filename_info(&mut out, &eng, e.origin)?;
                }
                out.write_all(b"\t")?;
                out.write_all(plain[e.lno + k])?;
                out.write_all(b"\n")?;
            }
        }
        if st.show_stats {
            write_stats(&mut out, &eng)?;
        }
        out.flush()?;
        return Ok(());
    }

    // Column widths.
    let hexlen = eng.origins[final_origin].commit.to_hex().len();
    let mut abbrev = match st.abbrev {
        Some(usize::MAX) => hexlen,
        Some(n) => n.max(4),
        None => 7,
    };
    let mut abbrev_cache: HashMap<Oid, usize> = HashMap::new();
    if !st.long_names && abbrev < hexlen {
        let mut need = abbrev;
        for e in &ents {
            let oc = eng.origins[e.origin].commit;
            if Some(oc) == eng.fake || abbrev_cache.contains_key(&oc) {
                continue;
            }
            let len = abbrev_hex(repo, &oc, need).len();
            abbrev_cache.insert(oc, len);
            need = need.max(len);
        }
        abbrev = need;
    }
    let length = if st.long_names {
        hexlen
    } else {
        (abbrev + 1).min(hexlen)
    };
    let show_name = st
        .show_name
        .unwrap_or_else(|| ents.iter().any(|e| eng.origins[e.origin].path != path));
    let mut authors: HashMap<Oid, Signature> = HashMap::new();
    let mut hexes: HashMap<Oid, String> = HashMap::new();
    let mut formatted_times: HashMap<Oid, String> = HashMap::new();
    let mut longest_author = 0;
    let mut longest_file = 0;
    let mut max_orig = 0;
    let mut max_final = 0;
    let mut max_score = 0;
    for e in &ents {
        let oc = eng.origins[e.origin].commit;
        let a = match authors.get(&oc) {
            Some(sig) => sig,
            None => {
                let raw = eng.commit(oc)?.author.clone();
                let mapped = if Some(oc) == eng.fake {
                    raw
                } else {
                    let (name, email) = mailmap.map(&raw.name, &raw.email);
                    Signature { name, email, ..raw }
                };
                authors.entry(oc).or_insert(mapped)
            }
        };
        let w = if st.email {
            a.email.chars().count() + 2
        } else {
            a.name.chars().count()
        };
        longest_author = longest_author.max(w);
        longest_file = longest_file.max(eng.origins[e.origin].path.chars().count());
        max_orig = max_orig.max(e.s_lno + e.num);
        max_final = max_final.max(e.lno + e.num);
        if st.score_debug {
            max_score = max_score.max(final_lines.alnum_score_range(e.lno, e.num));
        }
    }
    // refcnt for --score-debug: entries plus live origins that point back.
    let refcnts: HashMap<usize, usize> = if st.score_debug {
        let mut alive: HashSet<usize> = ents.iter().map(|e| e.origin).collect();
        let mut stack: Vec<usize> = alive.iter().copied().collect();
        while let Some(x) = stack.pop() {
            if let Some(pv) = eng.origins[x].previous
                && alive.insert(pv)
            {
                stack.push(pv);
            }
        }
        let mut counts: HashMap<usize, usize> = HashMap::new();
        for e in &ents {
            *counts.entry(e.origin).or_default() += 1;
        }
        for x in &alive {
            if let Some(pv) = eng.origins[*x].previous {
                *counts.entry(pv).or_default() += 1;
            }
        }
        counts
    } else {
        HashMap::new()
    };
    let dw = date_width(&st.date);
    let age_colors = if st.color_by_age {
        Some(heat_map(&cfg, now))
    } else {
        None
    };
    let repeated_line_color: Option<String> = if st.color_lines && age_colors.is_none() {
        Some(
            cfg.get("color.blame.repeatedLines")
                .and_then(|c| crate::cmd::config::parse_color(&c))
                .unwrap_or_else(|| "\x1b[36m".into()),
        )
    } else {
        None
    };
    let orig_width = digits(max_orig);
    let final_width = digits(max_final);
    let score_width = if st.score_debug { digits(max_score) } else { 0 };
    for e in &ents {
        let oc = eng.origins[e.origin].commit;
        let hex = hexes.entry(oc).or_insert_with(|| oc.to_hex());
        let boundary = eng.boundary.contains(&oc);
        let Some(a) = authors.get(&oc) else {
            return Err(CliError::Msg(format!(
                "missing cached author for commit {}",
                oc.to_hex()
            )));
        };
        let time: &str = match formatted_times.get(&oc) {
            Some(t) => t.as_str(),
            None => {
                let mut t = if st.raw_time {
                    format!("{} {}", a.timestamp, a.timezone)
                } else {
                    crate::cmd::date_spec::format(&st.date, a)?
                };
                if !st.raw_time {
                    let w = t.chars().count();
                    if w < dw {
                        t.push_str(&" ".repeat(dw - w));
                    }
                }
                formatted_times.entry(oc).or_insert(t).as_str()
            }
        };
        let who = if st.email {
            format!("<{}>", a.email)
        } else {
            a.name.clone()
        };
        let author_pad = " ".repeat(longest_author.saturating_sub(who.chars().count()));
        let score = if st.score_debug {
            final_lines.alnum_score_range(e.lno, e.num)
        } else {
            0
        };
        let rc = if st.score_debug {
            refcnts.get(&e.origin).copied().unwrap_or(0)
        } else {
            0
        };
        let age_color = age_colors.as_ref().map(|h| heat_color(h, a.timestamp));
        for k in 0..e.num {
            let lno = e.lno + k;
            let s_lno = e.s_lno + k;
            let mut meta = String::new();
            let mut len = length;
            if boundary {
                if st.blank_boundary {
                    meta.push_str(&" ".repeat(len));
                    len = 0;
                } else if !st.compat {
                    meta.push('^');
                    len -= 1;
                }
            }
            if len > 0 {
                meta.push_str(&hex[..len.min(hex.len())]);
            }
            if st.compat {
                out.write_all(meta.as_bytes())?;
                write!(out, "\t({who:>10}\t{time:>10}\t{})", lno + 1)?;
                out.write_all(plain[lno])?;
                out.write_all(b"\n")?;
                continue;
            }
            if st.score_debug {
                meta.push_str(&format!(" {score:>w$} {rc:02}", w = score_width));
            }
            if show_name {
                meta.push_str(&format!(
                    " {:<w$}",
                    eng.origins[e.origin].path,
                    w = longest_file
                ));
            }
            if st.show_number {
                meta.push_str(&format!(" {:>w$}", s_lno + 1, w = orig_width));
            }
            if !st.suppress {
                meta.push_str(&format!(" ({who}{author_pad} {time:>10}"));
            }
            meta.push_str(&format!(" {:>w$}) ", lno + 1, w = final_width));
            let color: Option<&str> = match &age_color {
                Some(c) => Some(c.as_str()),
                None if k > 0 => repeated_line_color.as_deref(),
                None => None,
            };
            match color {
                Some(c) => {
                    out.write_all(c.as_bytes())?;
                    out.write_all(meta.as_bytes())?;
                    out.write_all(b"\x1b[m")?;
                }
                None => out.write_all(meta.as_bytes())?,
            }
            out.write_all(plain[lno])?;
            out.write_all(b"\n")?;
        }
    }
    if st.show_stats {
        write_stats(&mut out, &eng)?;
    }
    out.flush()?;
    Ok(())
}

/// `color.blame.highlightRecent`: (color, newer-than threshold) steps.
fn heat_map(cfg: &arks_config::ConfigSet, now: i64) -> Vec<(String, i64)> {
    let spec = cfg
        .get("color.blame.highlightRecent")
        .unwrap_or_else(|| "blue,12 month ago,white,1 month ago,red".into());
    let mut steps: Vec<(String, i64)> = Vec::new();
    let mut color = String::new();
    for part in spec.split(',') {
        let part = part.trim();
        if let Some(c) = crate::cmd::config::parse_color(part).filter(|c| !c.is_empty()) {
            color = c;
            continue;
        }
        let words: Vec<&str> = part.split_whitespace().collect();
        if let [n, unit, ..] = words.as_slice() {
            let n: i64 = n.parse().unwrap_or(0);
            let secs = match unit.trim_end_matches('s') {
                "day" => 86_400,
                "week" => 7 * 86_400,
                "month" => 2_629_746,
                "year" => 31_556_952,
                _ => 0,
            };
            steps.push((color.clone(), now - n * secs));
        }
    }
    steps.push((color, i64::MAX));
    steps
}

fn heat_color(steps: &[(String, i64)], ts: i64) -> String {
    steps
        .iter()
        .find(|(_, limit)| ts < *limit)
        .map(|(c, _)| c.clone())
        .unwrap_or_default()
}

fn write_stats(out: &mut impl Write, eng: &Engine<'_>) -> CliResult<()> {
    writeln!(out, "num read blob: {}", 1 + 2 * eng.patches)?;
    writeln!(out, "num get patch: {}", eng.patches)?;
    writeln!(out, "num commits: {}", eng.patches)?;
    Ok(())
}

fn write_info(
    out: &mut impl Write,
    eng: &mut Engine<'_>,
    oc: Oid,
    mailmap: &crate::cmd::mailmap::Mailmap,
) -> CliResult<()> {
    let fake = Some(oc) == eng.fake;
    let is_boundary = eng.boundary.contains(&oc);
    let c = eng.commit(oc)?;
    let map = |s: &Signature| -> (String, String) {
        if fake {
            (s.name.clone(), s.email.clone())
        } else {
            mailmap.map(&s.name, &s.email)
        }
    };
    let (an, ae) = map(&c.author);
    let (cn, ce) = map(&c.committer);
    writeln!(out, "author {an}")?;
    writeln!(out, "author-mail <{ae}>")?;
    writeln!(out, "author-time {}", c.author.timestamp)?;
    writeln!(out, "author-tz {}", c.author.timezone)?;
    writeln!(out, "committer {cn}")?;
    writeln!(out, "committer-mail <{ce}>")?;
    writeln!(out, "committer-time {}", c.committer.timestamp)?;
    writeln!(out, "committer-tz {}", c.committer.timezone)?;
    writeln!(out, "summary {}", subject_line(&c.message))?;
    if is_boundary {
        writeln!(out, "boundary")?;
    }
    Ok(())
}

fn write_filename_info(out: &mut impl Write, eng: &Engine<'_>, origin: usize) -> CliResult<()> {
    let o = &eng.origins[origin];
    if let Some(pv) = o.previous {
        let p = &eng.origins[pv];
        writeln!(out, "previous {} {}", p.commit.to_hex(), p.path)?;
    }
    writeln!(out, "filename {}", o.path)?;
    Ok(())
}
