//! Inspection, ref-format, attributes, mailmap, and text formatting commands
//! (`cherry`, `check-ref-format`, `stripspace`, `var`, `check-attr`,
//! `show-branch`, `check-mailmap`, `column`, `fmt-merge-msg`).

use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

/// `arks cherry [<upstream> [<head>]]`
pub fn cmd_cherry(args: &[String]) -> CliResult<()> {
    // git-cherry: `[-v] [<upstream> [<head> [<limit>]]]`.
    // Cite: https://git-scm.com/docs/git-cherry
    let mut verbose = false;
    let mut abbrev: Option<usize> = None;
    let mut positional: Vec<&String> = Vec::new();
    for a in args {
        match a.as_str() {
            "-v" | "--verbose" => verbose = true,
            "--no-verbose" => verbose = false,
            "--abbrev" => abbrev = Some(7),
            "--no-abbrev" => abbrev = None,
            x if x.starts_with("--abbrev=") => {
                let n: usize = x[9..].parse().map_err(|_| {
                    CliError::Exit(
                        129,
                        "error: option `abbrev' expects a numerical value".into(),
                    )
                })?;
                abbrev = Some(if n == 0 { 40 } else { n.clamp(4, 40) });
            }
            x if x.starts_with('-') && x.len() > 1 => {
                return Err(CliError::Exit(
                    129,
                    format!("error: unknown option `{}'", x.trim_start_matches('-')),
                ));
            }
            _ => positional.push(a),
        }
    }
    let repo = open_repo()?;
    let hex = |o: &Oid| match abbrev {
        Some(n) if n < 40 => crate::cmd::shared::abbrev_hex(&repo, o, n),
        _ => o.to_hex(),
    };
    let head = match positional.get(1) {
        Some(h) => resolve_rev(&repo, h)?,
        None => repo.head_oid()?,
    };
    let upstream = match positional.first() {
        Some(u) => resolve_rev(&repo, u)?,
        None => default_upstream(&repo)?,
    };
    // Commits in <upstream>..<head> (no merges, oldest first); `-` when an
    // equivalent change is already in <head>..<upstream>.
    let walk = |inc: Oid, exc: Oid| -> CliResult<Vec<Oid>> {
        Ok(crate::cmd::log_format::walk(&repo, &[inc], &[exc], false)?
            .into_iter()
            .filter(|(_, c)| c.parents.len() < 2)
            .map(|(o, _)| o)
            .collect())
    };
    let mut listed = walk(head, upstream)?;
    listed.reverse();
    let mut upstream_ids = HashSet::new();
    for o in walk(upstream, head)? {
        upstream_ids.insert(patch_identity(&repo, &o)?);
    }
    let limit = positional
        .get(2)
        .map(|l| resolve_rev(&repo, l))
        .transpose()?
        .map(|l| crate::cmd::shared::is_ancestor_set(&repo, l))
        .transpose()?;
    for oid in listed {
        if limit.as_ref().is_some_and(|set| set.contains(&oid)) {
            continue;
        }
        let mark = if upstream_ids.contains(&patch_identity(&repo, &oid)?) {
            '-'
        } else {
            '+'
        };
        if verbose {
            let c = arks_object::Commit::decode(&repo.get_object(&oid)?.payload)?;
            println!("{mark} {} {}", hex(&oid), c.subject());
        } else {
            println!("{mark} {}", hex(&oid));
        }
    }
    Ok(())
}

/// Change identity of a non-merge commit for `cherry`: its patch text with
/// `index` lines and hunk positions dropped (the `git patch-id --stable`
/// idea: equal changes on different bases compare equal).
fn patch_identity(repo: &Repository, oid: &Oid) -> CliResult<String> {
    let c = crate::cmd::log_format::read_commit(repo, oid)?;
    let old = match c.parents.first() {
        Some(p) => crate::cmd::shared::tree_blob_map(repo, p)?,
        None => Default::default(),
    };
    let new = crate::cmd::shared::tree_blob_map(repo, oid)?;
    let changes = crate::cmd::diff_render::changes_between(&old, &new, None);
    let fmt = crate::cmd::diff_render::DiffFormat {
        patch: true,
        ..Default::default()
    };
    let mut buf = Vec::new();
    crate::cmd::diff_render::render(&mut buf, repo, &fmt, &changes)?;
    Ok(String::from_utf8_lossy(&buf)
        .lines()
        .filter(|l| !l.starts_with("index "))
        .map(|l| if l.starts_with("@@") { "@@" } else { l })
        .collect::<Vec<_>>()
        .join("\n"))
}

fn default_upstream(repo: &Repository) -> CliResult<Oid> {
    let branch = match repo.head_target()? {
        arks_refs::RefTarget::Symbolic(s) => {
            s.strip_prefix("refs/heads/")
                .map(|s| s.to_string())
                .ok_or_else(|| CliError::Msg("cherry: detached HEAD needs <upstream>".into()))?
        }
        arks_refs::RefTarget::Direct(_) => {
            return Err(CliError::Msg(
                "cherry: detached HEAD needs <upstream>".into(),
            ));
        }
    };
    let cfg = fs::read_to_string(repo.git_dir().join("config")).unwrap_or_default();
    let remote =
        config_val(&cfg, &format!("branch.{branch}.remote")).unwrap_or_else(|| "origin".into());
    let merge = config_val(&cfg, &format!("branch.{branch}.merge")).ok_or_else(|| {
        CliError::Msg(format!(
            "cherry: no upstream configured for branch '{branch}'"
        ))
    })?;
    let short = merge.strip_prefix("refs/heads/").unwrap_or(&merge);
    let tracking = format!("refs/remotes/{remote}/{short}");
    repo.refs()
        .resolve(&tracking)
        .or_else(|_| repo.refs().resolve(&merge))
        .map_err(|_| CliError::Msg(format!("cherry: missing upstream ref {tracking}")))
}

fn config_val(cfg: &str, key: &str) -> Option<String> {
    let (section, rest) = key.split_once('.')?;
    let (sub, keyname) = if let Some((a, b)) = rest.split_once('.') {
        (Some(a), b)
    } else {
        (None, rest)
    };
    let mut in_sec = false;
    for raw in cfg.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            let inner = &line[1..line.len() - 1];
            in_sec = match sub {
                Some(s) => {
                    let want = format!("{section} \"{s}\"");
                    inner.eq_ignore_ascii_case(&want)
                        || inner.eq_ignore_ascii_case(&format!("{section} '{s}'"))
                }
                None => inner.eq_ignore_ascii_case(section),
            };
            continue;
        }
        if in_sec {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case(keyname) {
                    return Some(v.trim().trim_matches('"').to_string());
                }
            }
        }
    }
    None
}

/// `arks check-ref-format [--normalize] [--[no-]allow-onelevel] [--refspec-pattern] <refname>`
/// and `--branch <name>`. Exit 1 (silent) for an invalid name.
/// Cite: https://git-scm.com/docs/git-check-ref-format
pub fn cmd_check_ref_format(args: &[String]) -> CliResult<()> {
    let usage = || {
        CliError::Exit(
            129,
            "usage: git check-ref-format [--normalize] [<options>] <refname>\n   or: git check-ref-format --branch <branchname-shorthand>".into(),
        )
    };
    let mut normalize = false;
    let mut allow_one = false;
    let mut pattern = false;
    let mut branch = false;
    let mut rest: Vec<&String> = Vec::new();
    for a in args {
        match a.as_str() {
            "--normalize" | "--print" => normalize = true,
            "--allow-onelevel" => allow_one = true,
            "--no-allow-onelevel" => allow_one = false,
            "--refspec-pattern" => pattern = true,
            "--branch" => branch = true,
            _ if a.starts_with("--") => return Err(usage()),
            _ => rest.push(a),
        }
    }
    if branch {
        let [name] = rest.as_slice() else {
            return Err(usage());
        };
        let repo = open_repo().ok();
        let resolved = match repo.as_ref() {
            Some(r) => previous_branch(r, name).unwrap_or_else(|| (*name).clone()),
            None => (*name).clone(),
        };
        let full = format!("refs/heads/{resolved}");
        if resolved.starts_with('-') || !refname_ok(&full, false, false) {
            return Err(CliError::fatal(format!(
                "'{name}' is not a valid branch name"
            )));
        }
        println!("{resolved}");
        return Ok(());
    }
    let [name] = rest.as_slice() else {
        return Err(usage());
    };
    let mut name = (*name).clone();
    if normalize {
        let lead = name.starts_with('/');
        let trail = name.ends_with('/') && name.len() > 1;
        let collapsed: Vec<String> = name
            .split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if trail || (lead && collapsed.is_empty()) {
            return Err(CliError::silent(1));
        }
        name = collapsed.join("/");
    }
    if !refname_ok(&name, allow_one, pattern) {
        return Err(CliError::silent(1));
    }
    if normalize {
        println!("{name}");
    }
    Ok(())
}

pub(super) fn refname_ok(name: &str, allow_onelevel: bool, pattern: bool) -> bool {
    if name.is_empty() || name == "@" {
        return false;
    }
    if name.contains("..") || name.contains("@{") || name.contains('\\') {
        return false;
    }
    if name.starts_with('/') || name.ends_with('/') || name.ends_with('.') {
        return false;
    }
    if name.contains("//") || name.contains(' ') {
        return false;
    }
    let stars = name.matches('*').count();
    if stars > usize::from(pattern) {
        return false;
    }
    for ch in name.chars() {
        if ch.is_ascii_control() || "^:~?[".contains(ch) {
            return false;
        }
    }
    let has_slash = name.contains('/');
    if !has_slash && !allow_onelevel {
        return false;
    }
    !name
        .split('/')
        .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock"))
}

/// `arks stripspace [-s | --strip-comments | -c | --comment-lines]` (stdin→stdout):
/// trailing whitespace removed, blank-line runs collapsed, leading/trailing
/// blank lines dropped. Cite: https://git-scm.com/docs/git-stripspace
pub fn cmd_stripspace(args: &[String]) -> CliResult<()> {
    let mut strip_comments = false;
    let mut comment_lines = false;
    for a in args {
        match a.as_str() {
            "-s" | "--strip-comments" => strip_comments = true,
            "-c" | "--comment-lines" => comment_lines = true,
            "-sc" | "-cs" => {
                strip_comments = true;
                comment_lines = true;
            }
            _ => {
                return Err(CliError::Exit(
                    129,
                    "usage: git stripspace [-s | --strip-comments]\n   or: git stripspace [-c | --comment-lines]".into(),
                ));
            }
        }
    }
    if strip_comments && comment_lines {
        return Err(CliError::Exit(
            129,
            "error: --comment-lines is incompatible with --strip-comments".into(),
        ));
    }
    let cfg = arks_config::ConfigSet::load_discovered(&crate::util::cwd()?);
    let cc = cfg
        .get("core.commentchar")
        .filter(|c| !c.is_empty() && c != "auto")
        .unwrap_or_else(|| "#".into());
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    let input = String::from_utf8_lossy(&input).into_owned();
    let mut out = String::new();
    if comment_lines {
        let body = input.strip_suffix('\n').unwrap_or(&input);
        if !input.is_empty() {
            for line in body.split('\n') {
                if line.is_empty() {
                    out.push_str(&cc);
                } else {
                    out.push_str(&format!("{cc} {line}"));
                }
                out.push('\n');
            }
        }
        print!("{out}");
        return Ok(());
    }
    let mut blank_run = false;
    for line in input.lines() {
        if strip_comments && line.starts_with(cc.as_str()) {
            continue;
        }
        let l = line.trim_end();
        if l.is_empty() {
            blank_run = !out.is_empty();
            continue;
        }
        if blank_run {
            out.push('\n');
            blank_run = false;
        }
        out.push_str(l);
        out.push('\n');
    }
    print!("{out}");
    Ok(())
}

/// `arks var (-l | <variable>)` — logical variables of git-var (2.43 set).
/// Cite: https://git-scm.com/docs/git-var
pub fn cmd_var(args: &[String]) -> CliResult<()> {
    let usage = || CliError::Exit(129, "usage: git var (-l | <variable>)".into());
    let [arg] = args else {
        return Err(usage());
    };
    let cwd = crate::util::cwd()?;
    let cfg = arks_config::ConfigSet::load_discovered(&cwd);
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let home = env("HOME");
    let xdg = env("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| format!("{h}/.config")));
    let ident = |author: bool| -> Option<String> {
        let s = if author {
            crate::cmd::shared::commit_signature().ok()?
        } else {
            crate::cmd::shared::committer_signature().ok()?
        };
        Some(format!(
            "{} <{}> {} {}",
            s.name, s.email, s.timestamp, s.timezone
        ))
    };
    let editor = || {
        env("GIT_EDITOR")
            .or_else(|| cfg.get("core.editor"))
            .or_else(|| env("VISUAL"))
            .or_else(|| env("EDITOR"))
            .unwrap_or_else(|| "vi".into())
    };
    let nosystem = |k: &str| env(k).is_some_and(|v| arks_config::parse_bool(&v).unwrap_or(true));
    let vars: Vec<(&str, Vec<String>)> = vec![
        ("GIT_COMMITTER_IDENT", ident(false).into_iter().collect()),
        ("GIT_AUTHOR_IDENT", ident(true).into_iter().collect()),
        ("GIT_EDITOR", vec![editor()]),
        (
            "GIT_SEQUENCE_EDITOR",
            vec![
                env("GIT_SEQUENCE_EDITOR")
                    .or_else(|| cfg.get("sequence.editor"))
                    .unwrap_or_else(editor),
            ],
        ),
        (
            "GIT_PAGER",
            vec![
                env("GIT_PAGER")
                    .or_else(|| cfg.get("core.pager"))
                    .or_else(|| env("PAGER"))
                    .unwrap_or_else(|| "less".into()),
            ],
        ),
        (
            "GIT_DEFAULT_BRANCH",
            vec![
                cfg.get("init.defaultbranch")
                    .unwrap_or_else(|| "master".into()),
            ],
        ),
        ("GIT_SHELL_PATH", vec!["/bin/sh".into()]),
        (
            "GIT_ATTR_SYSTEM",
            if nosystem("GIT_ATTR_NOSYSTEM") {
                Vec::new()
            } else {
                vec!["/etc/gitattributes".into()]
            },
        ),
        (
            "GIT_ATTR_GLOBAL",
            cfg.get("core.attributesfile")
                .or_else(|| xdg.as_ref().map(|x| format!("{x}/git/attributes")))
                .into_iter()
                .collect(),
        ),
        (
            "GIT_CONFIG_SYSTEM",
            if nosystem("GIT_CONFIG_NOSYSTEM") {
                Vec::new()
            } else {
                vec![env("GIT_CONFIG_SYSTEM").unwrap_or_else(|| "/etc/gitconfig".into())]
            },
        ),
        (
            "GIT_CONFIG_GLOBAL",
            match env("GIT_CONFIG_GLOBAL") {
                Some(g) => vec![g],
                None => xdg
                    .iter()
                    .map(|x| format!("{x}/git/config"))
                    .chain(home.iter().map(|h| format!("{h}/.gitconfig")))
                    .collect(),
            },
        ),
    ];
    if arg == "-l" {
        let mut out = String::new();
        for e in cfg.entries() {
            match &e.value {
                Some(v) => out.push_str(&format!("{}={v}\n", e.key)),
                None => out.push_str(&format!("{}\n", e.key)),
            }
        }
        // `-l` lists the variables pin 2.39.5 knows; the later ones
        // (GIT_SEQUENCE_EDITOR 2.40, GIT_SHELL_PATH / GIT_ATTR_* /
        // GIT_CONFIG_* 2.42) stay readable by name only.
        const PIN_LISTED: &[&str] = &[
            "GIT_COMMITTER_IDENT",
            "GIT_AUTHOR_IDENT",
            "GIT_EDITOR",
            "GIT_PAGER",
            "GIT_DEFAULT_BRANCH",
        ];
        for (k, vs) in vars.iter().filter(|(k, _)| PIN_LISTED.contains(k)) {
            for v in vs {
                out.push_str(&format!("{k}={v}\n"));
            }
        }
        print!("{out}");
        return Ok(());
    }
    match vars.iter().find(|(k, _)| *k == arg.as_str()) {
        Some((_, vs)) if vs.is_empty() => Err(CliError::silent(1)),
        Some((_, vs)) => {
            for v in vs {
                println!("{v}");
            }
            Ok(())
        }
        None => Err(usage()),
    }
}

/// `arks check-attr [--source <tree-ish>] [--cached] [--stdin [-z]] [-a | --all | <attr>...] [--] <pathname>...`
/// over the gitattributes(5) sources (see `cmd::attr`).
/// Cite: https://git-scm.com/docs/git-check-attr
pub fn cmd_check_attr(args: &[String]) -> CliResult<()> {
    let mut all = false;
    let mut cached = false;
    let mut stdin = false;
    let mut nul = false;
    let mut source: Option<String> = None;
    let mut before: Vec<&String> = Vec::new();
    let mut after: Option<Vec<&String>> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if let Some(v) = after.as_mut() {
            v.push(a);
            continue;
        }
        match a.as_str() {
            "-a" | "--all" => all = true,
            "--no-all" => all = false,
            "--cached" => cached = true,
            "--no-cached" => cached = false,
            "--stdin" => stdin = true,
            "--no-stdin" => stdin = false,
            "-z" => nul = true,
            "--source" => {
                source = args.get(i).cloned();
                i += 1;
            }
            "--no-source" => source = None,
            "--" => after = Some(Vec::new()),
            _ if a.starts_with("--source=") => source = Some(a["--source=".len()..].to_string()),
            _ if a.starts_with('-') && a.len() > 1 => {
                return Err(CliError::Exit(
                    129,
                    format!(
                        "error: unknown option `{}'\nusage: git check-attr [--source <tree-ish>] [-a | --all | <attr>...] [--] <pathname>...",
                        a.trim_start_matches('-')
                    ),
                ));
            }
            _ => before.push(a),
        }
    }
    let (attrs, mut paths): (Vec<String>, Vec<String>) = match after {
        Some(p) => (
            before.iter().map(|s| s.to_string()).collect(),
            p.iter().map(|s| s.to_string()).collect(),
        ),
        None if all || stdin => (
            if all {
                Vec::new()
            } else {
                before.iter().map(|s| s.to_string()).collect()
            },
            if all {
                before.iter().map(|s| s.to_string()).collect()
            } else {
                Vec::new()
            },
        ),
        None if before.len() >= 2 => (
            vec![before[0].to_string()],
            before[1..].iter().map(|s| s.to_string()).collect(),
        ),
        None => {
            return Err(CliError::Exit(129, "error: No attribute specified".into()));
        }
    };
    if all && !attrs.is_empty() {
        return Err(CliError::Exit(
            129,
            "error: Attributes and --all both specified".into(),
        ));
    }
    if stdin {
        if !paths.is_empty() {
            return Err(CliError::Exit(
                129,
                "error: Can't specify files with --stdin".into(),
            ));
        }
        let mut input = Vec::new();
        io::stdin().read_to_end(&mut input)?;
        let sep = if nul { b'\0' } else { b'\n' };
        paths = input
            .split(|b| *b == sep)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
    } else if paths.is_empty() {
        return Err(CliError::Exit(129, "error: No file specified".into()));
    }
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    // `--source` / `--cached`: materialize the .gitattributes files of that
    // tree (or the index) into a scratch tree and read rules from there.
    let scratch = match (&source, cached) {
        (Some(rev), _) => {
            let oid = resolve_rev(&repo, rev)
                .map_err(|_| CliError::fatal(format!("bad --source or --cached: {rev}")))?;
            let files = crate::cmd::switch_tree::commit_files(&repo, &oid)
                .map_err(|_| CliError::fatal(format!("{rev}: not a tree-ish")))?;
            Some(attr_scratch(
                &repo,
                files
                    .iter()
                    .filter(|(p, _)| p.ends_with(".gitattributes"))
                    .map(|(p, f)| (p.clone(), f.oid))
                    .collect(),
            )?)
        }
        (None, true) => {
            let index = crate::util::read_index(&repo)?;
            Some(attr_scratch(
                &repo,
                index
                    .entries
                    .iter()
                    .filter(|e| e.stage() == 0 && e.path.ends_with(".gitattributes"))
                    .map(|e| (e.path.clone(), e.oid))
                    .collect(),
            )?)
        }
        _ => None,
    };
    let base = scratch
        .as_ref()
        .map(|t| t.path().to_path_buf())
        .unwrap_or_else(|| work.clone());
    let mut out = Vec::new();
    for path in &paths {
        let rel = crate::util::rel_path_from_worktree(&work, Path::new(path))
            .unwrap_or_else(|_| path.to_string());
        let rules = crate::cmd::attr::Attributes::load(&base, repo.git_dir(), &rel);
        let found = rules.for_path(&rel);
        let mut emit = |k: &str, v: &str| {
            if nul {
                out.extend_from_slice(format!("{path}\0{k}\0{v}\0").as_bytes());
            } else {
                out.extend_from_slice(format!("{path}: {k}: {v}\n").as_bytes());
            }
        };
        if all {
            for k in rules.order() {
                match found.get(k) {
                    Some(v) if *v != crate::cmd::attr::AttrValue::Unspecified => {
                        emit(k, v.display());
                    }
                    _ => {}
                }
            }
        } else {
            for a in &attrs {
                let v = found
                    .get(a.as_str())
                    .map(|v| v.display())
                    .unwrap_or("unspecified");
                emit(a, v);
            }
        }
    }
    io::Write::write_all(&mut io::stdout(), &out)?;
    Ok(())
}

/// `arks show-branch` — see [`crate::cmd::show_branch`].
pub fn cmd_show_branch(args: &[String]) -> CliResult<()> {
    crate::cmd::show_branch::cmd_show_branch(args)
}

/// `arks check-mailmap [--stdin] <contact>...` — map `Name <email>` through
/// `.mailmap`, `mailmap.file` and `mailmap.blob`.
/// Cite: https://git-scm.com/docs/git-check-mailmap, gitmailmap(5)
pub fn cmd_check_mailmap(args: &[String]) -> CliResult<()> {
    let mut stdin = false;
    let mut contacts: Vec<&String> = Vec::new();
    for a in args {
        match a.as_str() {
            "--stdin" => stdin = true,
            "--no-stdin" => stdin = false,
            _ if a.starts_with('-') => {
                return Err(CliError::Exit(
                    129,
                    "usage: git check-mailmap [<options>] <contact>...".into(),
                ));
            }
            _ => contacts.push(a),
        }
    }
    if contacts.is_empty() && !stdin {
        return Err(CliError::fatal("no contacts specified"));
    }
    let repo = open_repo()?;
    let map = crate::cmd::plumbing_ext::Mailmap::load(&repo);
    let mut out = String::new();
    for c in contacts {
        out.push_str(&map.check(c)?);
        out.push('\n');
    }
    print!("{out}");
    if stdin {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input)?;
        let mut o = io::stdout().lock();
        for line in input.lines() {
            let mapped = map.check(line)?;
            io::Write::write_all(&mut o, format!("{mapped}\n").as_bytes())?;
            io::Write::flush(&mut o)?;
        }
    }
    Ok(())
}

/// `arks column [--command=<name>] [--mode=<mode>] [--raw-mode=<n>] [--width=<w>]
/// [--indent=<s>] [--nl=<s>] [--padding=<n>]` — lay out stdin lines in columns.
/// Cite: https://git-scm.com/docs/git-column, git-config `column.ui`
pub fn cmd_column(args: &[String]) -> CliResult<()> {
    let mut opts = crate::cmd::plumbing_ext::ColumnOpts::default();
    let mut command: Option<String> = None;
    let mut mode_specs: Vec<String> = Vec::new();
    let mut raw_mode: Option<u32> = None;
    let mut i = 0;
    let usage = |m: &str| CliError::Exit(129, format!("error: {m}\nusage: git column [<options>]"));
    let value = |i: &mut usize, a: &str, name: &str| -> CliResult<Option<String>> {
        if let Some(v) = a.strip_prefix(&format!("--{name}=")) {
            return Ok(Some(v.to_string()));
        }
        if a == format!("--{name}") {
            let v = args.get(*i).cloned().ok_or_else(|| {
                CliError::Exit(129, format!("error: option `{name}' requires a value"))
            })?;
            *i += 1;
            return Ok(Some(v));
        }
        Ok(None)
    };
    while i < args.len() {
        let a = args[i].clone();
        i += 1;
        if a == "--mode" {
            mode_specs.push("column".into());
            continue;
        }
        if let Some(v) = a.strip_prefix("--mode=") {
            mode_specs.push(v.to_string());
            continue;
        }
        if a == "--no-mode" {
            mode_specs.clear();
            raw_mode = Some(0);
            continue;
        }
        let at = i - 1;
        if let Some(v) = value(&mut i, &a, "command")? {
            if at != 0 {
                return Err(CliError::fatal("--command must be the first argument"));
            }
            command = Some(v);
            continue;
        }
        if let Some(v) = value(&mut i, &a, "raw-mode")? {
            raw_mode = Some(
                v.parse()
                    .map_err(|_| usage("option `raw-mode' expects a numerical value"))?,
            );
            continue;
        }
        if let Some(v) = value(&mut i, &a, "width")? {
            opts.width = Some(
                v.parse()
                    .map_err(|_| usage("option `width' expects a numerical value"))?,
            );
            continue;
        }
        if let Some(v) = value(&mut i, &a, "indent")? {
            opts.indent = v;
            continue;
        }
        if let Some(v) = value(&mut i, &a, "nl")? {
            opts.nl = Some(v);
            continue;
        }
        if let Some(v) = value(&mut i, &a, "padding")? {
            opts.padding = v
                .parse()
                .map_err(|_| usage("option `padding' expects a numerical value"))?;
            continue;
        }
        match a.as_str() {
            "--no-command" => command = None,
            "--no-raw-mode" => raw_mode = None,
            "--no-width" => opts.width = None,
            "--no-indent" => opts.indent.clear(),
            "--no-nl" => opts.nl = None,
            "--no-padding" => opts.padding = 1,
            _ => {
                if a.starts_with('-') {
                    return Err(CliError::Exit(
                        129,
                        format!(
                            "error: unknown option `{}'\nusage: git column [<options>]",
                            a.trim_start_matches('-')
                        ),
                    ));
                }
                return Err(CliError::Exit(129, "usage: git column [<options>]".into()));
            }
        }
    }
    let mut layout = crate::cmd::plumbing_ext::ColumnLayout::default();
    if let Some(cmd) = &command {
        let cwd = crate::util::cwd()?;
        let cfg = arks_config::ConfigSet::load_discovered(&cwd);
        for key in ["column.ui".to_string(), format!("column.{cmd}")] {
            if let Some(v) = cfg.get(&key) {
                layout.apply(&v).map_err(|bad| {
                    CliError::Exit(129, format!("error: invalid column.{cmd} mode {bad}"))
                })?;
            }
        }
    }
    for spec in &mode_specs {
        layout
            .apply(spec)
            .map_err(|bad| CliError::Exit(129, format!("error: unsupported option '{bad}'")))?;
    }
    if let Some(r) = raw_mode {
        layout = crate::cmd::plumbing_ext::ColumnLayout::from_raw(r);
    }
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let items: Vec<&str> = input.lines().collect();
    print!(
        "{}",
        crate::cmd::plumbing_ext::render_columns(&items, &layout, &opts)
    );
    Ok(())
}

/// `arks fmt-merge-msg [-m <message>] [--into-name <branch>] [--log[=<n>] | --no-log] [-F <file>]`
/// — FETCH_HEAD-style input → merge commit message.
/// Cite: https://git-scm.com/docs/git-fmt-merge-msg
pub fn cmd_fmt_merge_msg(args: &[String]) -> CliResult<()> {
    let mut message: Option<String> = None;
    let mut into: Option<String> = None;
    let mut log: Option<usize> = None;
    let mut log_set = false;
    let mut file: Option<String> = None;
    let mut i = 0;
    let usage = || {
        CliError::Exit(
            129,
            "usage: git fmt-merge-msg [-m <message>] [--log[=<n>] | --no-log] [--file <file>]"
                .into(),
        )
    };
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        let take = |name: &str| -> CliResult<Option<String>> {
            if let Some(v) = a.strip_prefix(&format!("--{name}=")) {
                return Ok(Some(v.to_string()));
            }
            Ok(None)
        };
        if let Some(v) = take("message")? {
            message = Some(v);
        } else if let Some(v) = take("into-name")? {
            into = Some(v);
        } else if let Some(v) = take("file")? {
            file = Some(v);
        } else if let Some(v) = take("log")? {
            log = Some(v.parse().map_err(|_| usage())?);
            log_set = true;
        } else {
            match a {
                "-m" | "--message" => {
                    message = Some(args.get(i).cloned().ok_or_else(usage)?);
                    i += 1;
                }
                "--no-message" => message = None,
                "--into-name" => {
                    into = Some(args.get(i).cloned().ok_or_else(usage)?);
                    i += 1;
                }
                "--no-into-name" => into = None,
                "-F" | "--file" => {
                    file = Some(args.get(i).cloned().ok_or_else(usage)?);
                    i += 1;
                }
                "--no-file" => file = None,
                "--log" | "--summary" => {
                    log = Some(20);
                    log_set = true;
                }
                "--no-log" | "--no-summary" => {
                    log = None;
                    log_set = true;
                }
                _ if a.starts_with("-m") && a.len() > 2 => message = Some(a[2..].to_string()),
                _ if a.starts_with("-F") && a.len() > 2 => file = Some(a[2..].to_string()),
                _ => return Err(usage()),
            }
        }
    }
    let input = match &file {
        Some(f) if f != "-" => fs::read_to_string(f)
            .map_err(|e| CliError::fatal(format!("could not open '{f}' for reading: {e}")))?,
        _ => {
            let mut s = String::new();
            io::stdin().read_to_string(&mut s)?;
            s
        }
    };
    let repo = open_repo()?;
    if !log_set {
        let cwd = crate::util::cwd()?;
        let cfg = arks_config::ConfigSet::load_discovered(&cwd);
        if let Some(v) = cfg.get("merge.log") {
            log = match v.parse::<usize>() {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(_) => arks_config::parse_bool(&v).unwrap_or(false).then_some(20),
            };
        }
    }
    let text = crate::cmd::plumbing_ext::fmt_merge_msg(
        &repo,
        &input,
        message.as_deref(),
        into.as_deref(),
        log,
    )?;
    print!("{text}");
    Ok(())
}

/// `@{-N}` → the N-th previously checked out branch (HEAD reflog).
fn previous_branch(repo: &Repository, spec: &str) -> Option<String> {
    let n: usize = spec.strip_prefix("@{-")?.strip_suffix('}')?.parse().ok()?;
    let entries = crate::reflog::read_entries(repo, "HEAD");
    let mut seen = 0;
    for (_, _, msg) in entries.iter().rev() {
        if let Some(rest) = msg.strip_prefix("checkout: moving from ") {
            seen += 1;
            if seen == n {
                return rest.split(" to ").next().map(str::to_string);
            }
        }
    }
    None
}

fn attr_scratch(
    repo: &Repository,
    files: Vec<(String, Oid)>,
) -> CliResult<crate::cmd::plumbing_ext::ScratchDir> {
    let dir = std::env::temp_dir().join(format!(
        "arks-attr-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&dir)?;
    let guard = crate::cmd::plumbing_ext::ScratchDir(dir);
    for (p, oid) in files {
        let obj = repo.get_object(&oid)?;
        let dest = guard.path().join(&p);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, &obj.payload)?;
    }
    Ok(guard)
}
