//! Read-only inspection and traversal subcommands (`status`, `summary`, `foreach`).

use super::context::{
    Opts, Super, in_submodule, is_active, module_list, normalize, open_populated,
};
use super::usage;
use crate::cmd::other_repository::work_in_submodule;
use crate::error::{CliError, CliResult};
use crate::util::read_index;
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------- status --

pub(super) fn sm_status(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(args, &["-q", "--quiet", "--cached", "--recursive"], &[])?;
    let sp = Super::open()?;
    status_in(
        &sp,
        &o.args,
        o.on(&["--cached"]),
        o.on(&["--recursive"]),
        o.on(&["-q", "--quiet"]),
        "",
    )
}

fn status_in(
    sp: &Super,
    specs: &[String],
    cached: bool,
    recursive: bool,
    quiet: bool,
    outer: &str,
) -> CliResult<()> {
    let cfg = sp.config();
    for e in module_list(sp, specs)? {
        let display = format!("{outer}{}", sp.display(&e.path));
        if e.stage != 0 {
            if !quiet {
                println!("U{} {display}", "0".repeat(e.oid.to_hex().len()));
            }
            continue;
        }
        let Some(m) = &e.module else { continue };
        let sub = match is_active(&cfg, &m.name) {
            true => open_populated(sp, &e.path)?,
            false => None,
        };
        let Some(sub) = sub else {
            if !quiet {
                println!("-{} {display}", e.oid.to_hex());
            }
            continue;
        };
        let head = sub.head_oid().ok();
        let flag = if head == Some(e.oid) { ' ' } else { '+' };
        let shown = if cached { e.oid } else { head.unwrap_or(e.oid) };
        if !quiet {
            match describe(&sub, &shown) {
                Some(d) => println!("{flag}{} {display} ({d})", shown.to_hex()),
                None => println!("{flag}{} {display}", shown.to_hex()),
            }
        }
        if recursive {
            let abs = sp.work.join(&e.path);
            let nested_outer = format!("{display}/");
            let stopped = format!("failed to recurse into submodule '{display}'");
            in_submodule(&abs, &stopped, |inner| {
                status_in(&inner, &[], cached, true, quiet, &nested_outer)
            })?;
        }
    }
    Ok(())
}

/// git-submodule status names a commit by `describe`, then `describe
/// --tags`, `describe --contains`, `describe --all --always`.
fn describe(repo: &Repository, oid: &Oid) -> Option<String> {
    let refs = repo.refs().list_refs("refs/").ok()?;
    let peel = |o: &Oid| crate::cmd::remote_local::peel(repo, o);
    let annotated = |o: &Oid| {
        repo.get_object(o)
            .map(|x| x.kind == ObjectKind::Tag)
            .unwrap_or(false)
    };
    let tags: Vec<(String, Oid, bool)> = refs
        .iter()
        .filter_map(|(n, o)| {
            n.strip_prefix("refs/tags/")
                .map(|t| (t.to_string(), peel(o), annotated(o)))
        })
        .collect();
    let abbrev_len = crate::cmd::shared::default_abbrev_len(repo);
    let abbrev = crate::cmd::shared::abbrev_hex(repo, oid, abbrev_len);
    let reach = arks_repo::ancestor_set(repo, *oid).ok()?;
    let nearest = |names: &[(String, Oid)]| -> Option<String> {
        let mut exact: Vec<&str> = names
            .iter()
            .filter(|(_, o)| *o == *oid)
            .map(|(n, _)| n.as_str())
            .collect();
        exact.sort_unstable();
        if let Some(n) = exact.first() {
            return Some((*n).to_string());
        }
        let mut best: Option<(usize, &str)> = None;
        for (name, target) in names {
            if !reach.contains(target) {
                continue;
            }
            let Ok(theirs) = arks_repo::ancestor_set(repo, *target) else {
                continue;
            };
            let depth = reach.iter().filter(|o| !theirs.contains(o)).count();
            if best.is_none_or(|(d, b_name)| depth < d || (depth == d && name.as_str() < b_name)) {
                best = Some((depth, name.as_str()));
            }
        }
        best.map(|(depth, name)| format!("{name}-{depth}-g{abbrev}"))
    };
    let ann: Vec<(String, Oid)> = tags
        .iter()
        .filter(|t| t.2)
        .map(|t| (t.0.clone(), t.1))
        .collect();
    let all: Vec<(String, Oid)> = tags.iter().map(|t| (t.0.clone(), t.1)).collect();
    if let Some(d) = nearest(&ann).or_else(|| nearest(&all)) {
        return Some(d);
    }
    // --contains: a tag whose first-parent chain reaches the commit.
    let mut best: Option<(usize, String)> = None;
    for (name, tip) in &all {
        let mut cur = Some(*tip);
        let mut n = 0;
        while let Some(c) = cur {
            if c == *oid {
                if best.as_ref().is_none_or(|b| n < b.0) {
                    best = Some((n, format!("{name}~{n}")));
                }
                break;
            }
            cur = parents(repo, &c).first().copied();
            n += 1;
        }
    }
    if let Some((_, d)) = best {
        return Some(d);
    }
    let named: Vec<(String, Oid)> = refs
        .iter()
        .map(|(n, o)| (n.strip_prefix("refs/").unwrap_or(n).to_string(), peel(o)))
        .collect();
    nearest(&named).or(Some(abbrev))
}

fn parents(repo: &Repository, oid: &Oid) -> Vec<Oid> {
    repo.get_object(oid)
        .ok()
        .and_then(|o| Commit::decode(&o.payload).ok())
        .map(|c| c.parents)
        .unwrap_or_default()
}

// ---------------------------------------------------------------- summary --

pub(super) fn sm_summary(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(
        args,
        &["-q", "--quiet", "--cached", "--files", "--for-status"],
        &["-n", "--summary-limit", "--summary-limit="],
    )?;
    let cached = o.on(&["--cached"]);
    let files = o.on(&["--files"]);
    if cached && files {
        return Err(CliError::fatal(
            "options '--cached' and '--files' cannot be used together",
        ));
    }
    let limit: Option<usize> = match o.value(&["-n", "--summary-limit"]) {
        Some(v) => {
            let n: i64 = v.parse().map_err(|_| usage())?;
            if n == 0 {
                return Ok(());
            }
            (n > 0).then_some(n as usize)
        }
        None => None,
    };
    let sp = Super::open()?;
    // An optional leading commit; the rest are pathspecs.
    let mut specs = o.args.clone();
    let commit = match specs.first() {
        Some(c) if !files && crate::cmd::shared::resolve_rev(&sp.repo, c).is_ok() => {
            let c = specs.remove(0);
            Some(crate::cmd::shared::resolve_rev(&sp.repo, &c)?)
        }
        _ if files => None,
        _ => sp.repo.head_oid().ok(),
    };
    let base: HashMap<String, Oid> = match commit {
        Some(c) => gitlinks_of_commit(&sp.repo, &c)?,
        None => HashMap::new(),
    };
    let index = read_index(&sp.repo)?;
    let mut paths: Vec<String> = base.keys().cloned().collect();
    for e in index.entries.iter().filter(|e| e.mode == 0o160000) {
        if !paths.contains(&e.path) {
            paths.push(e.path.clone());
        }
    }
    paths.sort();
    let full: Vec<String> = specs
        .iter()
        .map(|s| normalize(&format!("{}{s}", sp.prefix)))
        .collect();
    for path in paths {
        if !full.is_empty()
            && !full
                .iter()
                .any(|f| f.is_empty() || path == *f || path.starts_with(&format!("{f}/")))
        {
            continue;
        }
        let idx = index
            .entries
            .iter()
            .find(|e| e.path == path && e.stage() == 0 && e.mode == 0o160000)
            .map(|e| e.oid);
        let sub = open_populated(&sp, &path).ok().flatten();
        let head = sub.as_ref().and_then(|s| s.head_oid().ok());
        let (src, dst) = if files {
            (idx, head.or(idx))
        } else if cached {
            (base.get(&path).copied(), idx)
        } else {
            (base.get(&path).copied(), head.or(idx))
        };
        if src == dst {
            continue;
        }
        let Some(sub) = sub else { continue };
        print_summary_block(&sp, &sub, &path, src, dst, limit)?;
    }
    Ok(())
}

fn gitlinks_of_commit(repo: &Repository, commit: &Oid) -> CliResult<HashMap<String, Oid>> {
    let files = crate::cmd::switch_tree::commit_files(repo, commit)?;
    Ok(files
        .into_iter()
        .filter(|(_, f)| f.mode == 0o160000)
        .map(|(p, f)| (p, f.oid))
        .collect())
}

fn print_summary_block(
    sp: &Super,
    sub: &Repository,
    path: &str,
    src: Option<Oid>,
    dst: Option<Oid>,
    limit: Option<usize>,
) -> CliResult<()> {
    let zero = "0000000".to_string();
    let short = |o: &Option<Oid>| {
        o.as_ref()
            .map(|o| crate::cmd::shared::abbrev_hex(sub, o, 7))
            .unwrap_or_else(|| zero.clone())
    };
    let display = sp.display(path);
    let subject = |o: &Oid| -> (i64, String) {
        sub.get_object(o)
            .ok()
            .and_then(|x| Commit::decode(&x.payload).ok())
            .map(|c| {
                (
                    c.committer.timestamp,
                    c.message.lines().next().unwrap_or("").to_string(),
                )
            })
            .unwrap_or_default()
    };
    let ancestors = |tip: &Oid| -> HashSet<Oid> {
        let mut seen = HashSet::new();
        let mut stack = vec![*tip];
        while let Some(c) = stack.pop() {
            if seen.insert(c) {
                stack.extend(parents(sub, &c));
            }
        }
        seen
    };
    let mut lines: Vec<(i64, usize, char, String)> = Vec::new();
    let total;
    match (src, dst) {
        (Some(s), Some(d)) => {
            if sub.get_object(&s).is_err() || sub.get_object(&d).is_err() {
                return Ok(());
            }
            let left = ancestors(&s);
            let right = ancestors(&d);
            let mut n = 0;
            for (side, set, other, mark) in [(0, &right, &left, '>'), (1, &left, &right, '<')] {
                for c in set.difference(other) {
                    let (t, s) = subject(c);
                    lines.push((t, side, mark, s));
                    n += 1;
                }
            }
            total = n;
            lines.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        (None, Some(d)) | (Some(d), None) => {
            if sub.get_object(&d).is_err() {
                return Ok(());
            }
            total = ancestors(&d).len();
            let mark = if src.is_none() { '>' } else { '<' };
            let (t, s) = subject(&d);
            lines.push((t, 0, mark, s));
        }
        (None, None) => return Ok(()),
    }
    println!("* {display} {}...{} ({total}):", short(&src), short(&dst));
    for (_, _, mark, s) in lines.iter().take(limit.unwrap_or(usize::MAX)) {
        println!("  {mark} {s}");
    }
    println!();
    Ok(())
}

// ---------------------------------------------------------------- foreach --

pub(super) fn sm_foreach(args: &[String]) -> CliResult<()> {
    let mut quiet = false;
    let mut recursive = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-q" | "--quiet" => quiet = true,
            "--recursive" => recursive = true,
            "--" => {
                i += 1;
                break;
            }
            a if a.starts_with('-') => return Err(usage()),
            _ => break,
        }
        i += 1;
    }
    let sp = Super::open()?;
    foreach_in(&sp, &args[i..], quiet, recursive, "")
}

#[cfg(windows)]
fn resolve_windows_sh() -> (std::path::PathBuf, Option<std::ffi::OsString>) {
    let mut sh_path: Option<std::path::PathBuf> = None;
    let mut extra_dirs: Vec<std::path::PathBuf> = Vec::new();
    let cur_path = std::env::var_os("PATH");
    if let Some(ref pv) = cur_path {
        for dir in std::env::split_paths(pv) {
            let cand = dir.join("sh.exe");
            if cand.is_file() {
                sh_path = Some(cand);
                if dir
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
                    && let Some(parent) = dir.parent()
                    && !parent
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("usr"))
                {
                    let usr_bin = parent.join("usr").join("bin");
                    if usr_bin.is_dir() {
                        extra_dirs.push(usr_bin);
                    }
                }
                break;
            }
        }
    }
    if sh_path.is_none() {
        for env_key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(env_key) {
                let base = if env_key == "LOCALAPPDATA" {
                    std::path::PathBuf::from(root).join("Programs").join("Git")
                } else {
                    std::path::PathBuf::from(root).join("Git")
                };
                for rel in ["bin/sh.exe", "usr/bin/sh.exe"] {
                    let cand = base.join(rel);
                    if cand.is_file() {
                        let usr_bin = base.join("usr").join("bin");
                        if usr_bin.is_dir() {
                            extra_dirs.push(usr_bin);
                        }
                        let bin = base.join("bin");
                        if bin.is_dir() {
                            extra_dirs.push(bin);
                        }
                        sh_path = Some(cand);
                        break;
                    }
                }
                if sh_path.is_some() {
                    break;
                }
            }
        }
    }
    let sh = sh_path.unwrap_or_else(|| std::path::PathBuf::from("sh"));
    let joined_path = if extra_dirs.is_empty() {
        None
    } else {
        if let Some(pv) = cur_path {
            extra_dirs.extend(std::env::split_paths(&pv));
        }
        std::env::join_paths(extra_dirs).ok()
    };
    (sh, joined_path)
}

fn foreach_in(
    sp: &Super,
    cmd: &[String],
    quiet: bool,
    recursive: bool,
    outer: &str,
) -> CliResult<()> {
    use std::io::Write;
    let cfg = sp.config();
    let toplevel = sp.work.to_string_lossy().into_owned();
    for e in module_list(sp, &[])? {
        let Some(m) = &e.module else { continue };
        if !is_active(&cfg, &m.name) || open_populated(sp, &e.path)?.is_none() {
            continue;
        }
        let display = format!("{outer}{}", sp.display(&e.path));
        if !quiet {
            println!("Entering '{display}'");
        }
        std::io::stdout().flush()?;
        let abs = sp.work.join(&e.path);
        if !cmd.is_empty() {
            #[cfg(windows)]
            let mut c = {
                let (sh, new_path) = resolve_windows_sh();
                let mut c = std::process::Command::new(sh);
                if let Some(p) = new_path {
                    c.env("PATH", p);
                }
                c
            };
            #[cfg(not(windows))]
            let mut c = std::process::Command::new("sh");
            if cmd.len() == 1 {
                c.arg("-c").arg(&cmd[0]);
            } else {
                c.arg("-c").arg("\"$@\"").arg("sh").args(cmd);
            }
            let status = work_in_submodule(&mut c, &abs)
                .env("name", &m.name)
                .env("sm_path", &e.path)
                .env("path", &e.path)
                .env("displaypath", &display)
                .env("sha1", e.oid.to_hex())
                .env("toplevel", &toplevel)
                .status()?;
            if !status.success() {
                return Err(CliError::fatal(format!(
                    "run_command returned non-zero status for {display}\n."
                )));
            }
        }
        if recursive {
            let nested_outer = format!("{display}/");
            let stopped = format!(
                "run_command returned non-zero status while recursing in the nested submodules of {display}\n."
            );
            in_submodule(&abs, &stopped, |inner| {
                foreach_in(&inner, cmd, quiet, true, &nested_outer)
            })?;
        }
    }
    Ok(())
}
