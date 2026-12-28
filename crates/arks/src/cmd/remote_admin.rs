//! `remote` and its subcommands (`add`, `rename`, `remove`/`rm`,
//! `set-head`, `set-branches`, `get-url`, `set-url`, `show`, `prune`,
//! `update`), editing `[remote "<name>"]` sections of the repository
//! config the way stock git lays them out.
//!
//! Primary: <https://git-scm.com/docs/git-remote>,
//! <https://git-scm.com/docs/git-config#_configuration_file> (syntax).

mod follow;
mod known;

use crate::cmd::bre::Bre;
use crate::cmd::config::{
    Change, Key, ManyValues, bool_value, shared_config, then, then_for_a_section, value_matcher,
};
use crate::cmd::delete_ref::{delete_renamed_ref, delete_stale_ref};
use crate::cmd::extended_pattern;
use crate::cmd::fetch::configured_source;
use crate::cmd::fetched_ref::Action;
use crate::cmd::opt_parse::{Mode, Takes::*, o, parse};
use crate::cmd::remote_local::parse_refspec;
use crate::cmd::stale_refs::{dangling_after, stale_refs};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;
use follow::{Follower, rename_specs};
use known::{fetch_urls, is_known, overlapping, push_urls, remote_names};
use std::fs;

const USAGE: &str = "usage: git remote [-v | --verbose]\n   or: git remote add [-t <branch>] [-m <master>] [-f] [--tags | --no-tags] [--mirror=<fetch|push>] <name> <url>\n   or: git remote rename [--[no-]progress] <old> <new>\n   or: git remote remove <name>\n   or: git remote set-head <name> (-a | --auto | -d | --delete | <branch>)\n   or: git remote [-v | --verbose] show [-n] <name>\n   or: git remote prune [-n | --dry-run] <name>\n   or: git remote [-v | --verbose] update [-p | --prune] [(<group> | <remote>)...]\n   or: git remote set-branches [--add] <name> <branch>...\n   or: git remote get-url [--push] [--all] <name>\n   or: git remote set-url [--push] <name> <newurl> [<oldurl>]\n   or: git remote set-url --add <name> <newurl>\n   or: git remote set-url --delete <name> <url>";

/// What `rename` and `remove` say; the other commands leave out the second colon.
fn no_such(name: &str) -> CliError {
    CliError::Exit(2, format!("error: No such remote: '{name}'"))
}

fn no_such_to_change(name: &str) -> CliError {
    CliError::Exit(2, format!("error: No such remote '{name}'"))
}

fn valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains(['~', '^', ':', '?', '*', '[', '\\', ' '])
        && !name.contains("..")
        && !name.ends_with('/')
        && !name.ends_with(".lock")
}

pub fn cmd_remote(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote",
        args,
        &[o("verbose", 'v', No, true)],
        Mode {
            stop_at_non_option: true,
            ..Mode::default()
        },
    )?;
    let operands = p.operands();
    let verbose = p.count("verbose") > 0;
    let Some(sub) = operands.first() else {
        return list_remotes(verbose);
    };
    let rest = &operands[1..];
    match sub.as_str() {
        "add" => remote_add(rest),
        "rename" => remote_rename(rest),
        "remove" | "rm" => remote_remove(rest),
        "set-head" => remote_set_head(rest),
        "set-branches" => remote_set_branches(rest),
        "get-url" => remote_get_url(rest),
        "set-url" => remote_set_url(rest),
        "show" => remote_show(rest, verbose),
        "prune" => remote_prune(rest),
        "update" => remote_update(rest, verbose),
        other => Err(CliError::Exit(
            129,
            format!("error: unknown subcommand: `{other}'\n{USAGE}"),
        )),
    }
}

fn list_remotes(verbose: bool) -> CliResult<()> {
    let repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    let mut out = String::new();
    for name in remote_names(&cfg) {
        if verbose {
            match fetch_urls(&cfg, &name).first() {
                Some(url) => {
                    let filter = cfg.get(&format!("remote.{name}.partialclonefilter"));
                    let filter = filter.map_or(String::new(), |filter| format!(" [{filter}]"));
                    out.push_str(&format!("{name}\t{url} (fetch){filter}\n"));
                }
                None => out.push_str(&format!("{name}\t\n")),
            }
            for url in push_urls(&cfg, &name) {
                out.push_str(&format!("{name}\t{url} (push)\n"));
            }
        } else {
            out.push_str(&format!("{name}\n"));
        }
    }
    print!("{out}");
    Ok(())
}

/// The refspec for one branch of the remote `name`. A mirror has the refs of the remote under
/// their own names.
fn spec_of(name: &str, branch: &str, mirror: bool) -> String {
    match mirror {
        true => format!("+refs/{branch}:refs/{branch}"),
        false => format!("+refs/heads/{branch}:refs/remotes/{name}/{branch}"),
    }
}

fn remote_add(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote add",
        args,
        &[
            o("fetch", 'f', No, true),
            o("tags", ' ', No, true),
            o("track", 't', Req, true),
            o("master", 'm', Req, true),
            o("mirror", ' ', Opt, true),
        ],
        Mode::default(),
    )?;
    let operands = p.operands();
    if operands.len() != 2 {
        return Err(CliError::Exit(129, USAGE.into()));
    }
    let (name, url) = (&operands[0], &operands[1]);
    let mirror = match p.opts().rev().find(|(key, _, _)| *key == "mirror") {
        Some((_, _, true)) => None,
        Some((_, value, false)) => match value {
            None | Some("fetch") => Some("fetch"),
            Some("push") => Some("push"),
            Some(o) => return Err(CliError::fatal(format!("unknown mirror argument: {o}"))),
        },
        None => None,
    };
    if mirror.is_some() && (!p.values("track").is_empty() || p.value("master").is_some()) {
        return Err(CliError::fatal(
            "specifying branches to track makes sense only with fetch mirrors",
        ));
    }
    let repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    if is_known(&cfg, name) {
        return Err(CliError::Exit(
            3,
            format!("error: remote {name} already exists."),
        ));
    }
    if !valid_remote_name(name) {
        return Err(CliError::fatal(format!(
            "'{name}' is not a valid remote name"
        )));
    }
    if let Some(why) = overlapping(&cfg, name) {
        return Err(CliError::fatal(why));
    }
    let mut cf =
        Change::of_settings(&shared_config(&repo)).map_err(|why| not_set(why, name, "url", url))?;
    let key = |key: &str| Key::of("remote", name, key);
    cf.add(&key("url"), url);
    let tracks = p.values("track");
    match mirror {
        Some("fetch") => cf.add(&key("fetch"), "+refs/*:refs/*"),
        Some(_) => cf.add(&key("mirror"), "true"),
        None if tracks.is_empty() => cf.add(&key("fetch"), &spec_of(name, "*", false)),
        None => {
            for branch in tracks {
                cf.add(&key("fetch"), &spec_of(name, &branch, false));
            }
        }
    }
    match p.flag("tags") {
        Some(true) => cf.add(&key("tagOpt"), "--tags"),
        Some(false) => cf.add(&key("tagOpt"), "--no-tags"),
        None => {}
    }
    cf.save_changes()?;
    if p.on("fetch") {
        println!("Updating {name}");
        crate::cmd::fetch::fetch_added(name)?;
    }
    if let Some(m) = p.value("master") {
        let mut repo = open_repo()?;
        repo.refs_mut().set_symbolic(
            &format!("refs/remotes/{name}/HEAD"),
            &format!("refs/remotes/{name}/{m}"),
        )?;
    }
    Ok(())
}

fn remote_rename(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote rename",
        args,
        &[o("progress", ' ', No, true)],
        Mode::default(),
    )?;
    let operands = p.operands();
    if operands.len() != 2 {
        return Err(CliError::Exit(129, USAGE.into()));
    }
    let (old, new) = (&operands[0], &operands[1]);
    let mut repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    if !is_known(&cfg, old) {
        return Err(no_such(old));
    }
    if is_known(&cfg, new) {
        return Err(CliError::Exit(
            3,
            format!("error: remote {new} already exists."),
        ));
    }
    if !valid_remote_name(new) {
        return Err(CliError::fatal(format!(
            "'{new}' is not a valid remote name"
        )));
    }
    let not_renamed =
        format!("error: Could not rename config section 'remote.{old}' to 'remote.{new}'");
    let mut cf = Change::of_settings(&shared_config(&repo))
        .map_err(|why| then_for_a_section(why, 1, &not_renamed))?;
    let section = |name: &str| format!("remote.{name}");
    if !cf.edit_section(&section(old), Some(&section(new))) {
        return Err(CliError::Exit(1, not_renamed));
    }
    let specs = cfg.get_all(&format!("remote.{old}.fetch"));
    rename_specs(&mut cf, &specs, old, new);
    for follower in Follower::all(&cfg, old) {
        if follower.rename(&mut cf, new).is_err() {
            // Measured: what was changed before this stays.
            cf.save_changes()?;
            let why = format!("fatal: could not set '{}' to '{new}'", follower.typed());
            return Err(CliError::Exit(128, why));
        }
    }
    cf.save_changes()?;
    let from = format!("refs/remotes/{old}/");
    let to = format!("refs/remotes/{new}/");
    let refs = repo.refs().list_refs(&from)?;
    let head_target = match repo.refs().read(&format!("{from}HEAD")) {
        Ok(arks_refs::RefTarget::Symbolic(t)) => Some(t),
        _ => None,
    };
    for (n, oid) in refs {
        if n == format!("{from}HEAD") {
            continue;
        }
        let renamed = format!("{to}{}", &n[from.len()..]);
        repo.refs_mut().update(&renamed, &oid, None)?;
        delete_renamed_ref(&mut repo, &n)?;
    }
    if let Some(t) = head_target {
        let _ = fs::remove_file(repo.common_dir().join(format!("{from}HEAD")));
        repo.refs_mut()
            .set_symbolic(&format!("{to}HEAD"), &t.replacen(&from, &to, 1))?;
    }
    Ok(())
}

fn remote_remove(args: &[String]) -> CliResult<()> {
    let p = parse("remote remove", args, &[], Mode::default())?;
    let operands = p.operands();
    if operands.len() != 1 {
        return Err(CliError::Exit(129, USAGE.into()));
    }
    let name = &operands[0];
    let mut repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    if !is_known(&cfg, name) {
        return Err(no_such(name));
    }
    let specs = cfg.get_all(&format!("remote.{name}.fetch"));
    let mut cf =
        Change::of_settings(&shared_config(&repo)).map_err(|why| not_removed(why, &cfg, name))?;
    for follower in Follower::all(&cfg, name) {
        follower.remove(&mut cf);
    }
    // It is not there if the remote stands in the `config.worktree`. The refs go also then.
    let there = cf.edit_section(&format!("remote.{name}"), None);
    cf.save_changes()?;
    // Drop the refs this remote's refspecs stored.
    let local = repo.refs().list_refs("refs/")?;
    for spec in specs.iter().map(|spec| parse_refspec(spec)) {
        for (n, _) in &local {
            let maps = spec.map_dst(n).is_some() || spec.dst.as_deref() == Some(n.as_str());
            if maps && n.starts_with("refs/remotes/") {
                delete_stale_ref(&mut repo, n)?;
            }
        }
    }
    if !there {
        let why = format!("error: Could not remove config section 'remote.{name}'");
        return Err(CliError::Exit(1, why));
    }
    Ok(())
}

/// The peer's `HEAD` branch (local peers only).
fn remote_head_branch(url: &str) -> Option<String> {
    let peer = arks_remote::open_local_remote(url).ok()?;
    match peer.head_target() {
        Ok(arks_refs::RefTarget::Symbolic(s)) => s.strip_prefix("refs/heads/").map(String::from),
        _ => None,
    }
}

fn remote_set_head(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote set-head",
        args,
        &[o("auto", 'a', No, true), o("delete", 'd', No, true)],
        Mode::default(),
    )?;
    let operands = p.operands();
    let Some(name) = operands.first() else {
        return Err(CliError::Exit(129, USAGE.into()));
    };
    let mut repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    let head_ref = format!("refs/remotes/{name}/HEAD");
    if p.on("delete") {
        let path = repo.common_dir().join(&head_ref);
        if path.is_file() {
            fs::remove_file(path)?;
        }
        return Ok(());
    }
    let branch = if p.on("auto") {
        let src = configured_source(&cfg, name).ok_or_else(|| no_such(name))?;
        match remote_head_branch(&src.url) {
            Some(b) => b,
            None => {
                return Err(CliError::Exit(
                    1,
                    "error: Cannot determine remote HEAD".into(),
                ));
            }
        }
    } else {
        match operands.get(1) {
            Some(b) => b.clone(),
            None => return Err(CliError::Exit(129, USAGE.into())),
        }
    };
    let target = format!("refs/remotes/{name}/{branch}");
    if repo.refs().resolve(&target).is_err() {
        return Err(CliError::Exit(
            1,
            format!("error: Not a valid ref: {target}"),
        ));
    }
    repo.refs_mut().set_symbolic(&head_ref, &target)?;
    if p.on("auto") {
        println!("{name}/HEAD set to {branch}");
    }
    Ok(())
}

fn remote_set_branches(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote set-branches",
        args,
        &[o("add", ' ', No, true)],
        Mode::default(),
    )?;
    let operands = p.operands();
    let Some(name) = operands.first() else {
        return Err(CliError::Exit(129, USAGE.into()));
    };
    let repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    if !is_known(&cfg, name) {
        return Err(no_such_to_change(name));
    }
    let mirror = cfg
        .get(&format!("remote.{name}.mirror"))
        .is_some_and(|value| bool_value(Some(&value)) == Some(true));
    let mut cf =
        Change::of_settings(&shared_config(&repo)).map_err(|why| match operands.get(1) {
            Some(b) if p.on("add") => not_set(why, name, "fetch", &spec_of(name, b, mirror)),
            _ => match why {
                CliError::Exit(255, words) => CliError::Exit(1, words),
                other => other,
            },
        })?;
    let key = Key::of("remote", name, "fetch");
    if !p.on("add") && cf.unset_all(&key, None) == 0 {
        // Measured: git ends here without a word.
        return Err(CliError::silent(1));
    }
    for b in &operands[1..] {
        cf.add(&key, &spec_of(name, b, mirror));
    }
    cf.save_changes()
}

fn remote_get_url(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote get-url",
        args,
        &[o("push", ' ', No, true), o("all", ' ', No, true)],
        Mode::default(),
    )?;
    let operands = p.operands();
    let Some(name) = operands.first() else {
        return Err(CliError::Exit(129, USAGE.into()));
    };
    let repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    if !is_known(&cfg, name) {
        return Err(no_such_to_change(name));
    }
    let mut list = match p.on("push") {
        true => push_urls(&cfg, name),
        false => fetch_urls(&cfg, name),
    };
    if list.is_empty() {
        // Measured: a remote without a URL has its name as the URL.
        list.push(name.clone());
    }
    let shown: Vec<String> = if p.on("all") {
        list
    } else {
        list.into_iter().take(1).collect()
    };
    for u in shown {
        println!("{u}");
    }
    Ok(())
}

fn remote_set_url(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote set-url",
        args,
        &[
            o("push", ' ', No, true),
            o("add", ' ', No, true),
            o("delete", ' ', No, true),
        ],
        Mode::default(),
    )?;
    let operands = p.operands();
    let push = p.on("push");
    let key = if push { "pushurl" } else { "url" };
    let n = operands.len();
    if (p.on("add") || p.on("delete")) && n != 2 || !(2..=3).contains(&n) {
        return Err(CliError::Exit(129, USAGE.into()));
    }
    let name = &operands[0];
    let repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    if !is_known(&cfg, name) {
        return Err(no_such_to_change(name));
    }
    let current = cfg.get_all(&format!("remote.{name}.{key}"));
    let new = &operands[1];
    // What git refuses without looking at the lock.
    let old = if p.on("delete") {
        Some(new)
    } else {
        operands.get(2)
    };
    if let Some(old) = old {
        if !extended_pattern::is_valid(old) {
            return Err(CliError::fatal(format!("Invalid old URL pattern: {old}")));
        }
        let pattern = Bre::with_mode(old, false, true);
        let taken = |url: &&String| {
            let url = arks_net::rewrite_url_instead_of_from_config(&cfg, url, false);
            pattern.is_match(url.as_bytes())
        };
        let matching = current.iter().filter(taken).count();
        if matching == 0 && !p.on("delete") {
            return Err(CliError::fatal(format!("No such URL found: {old}")));
        }
        if p.on("delete") && !push && matching > 0 && matching == current.len() {
            return Err(CliError::fatal("Will not delete all non-push URLs"));
        }
    }
    let of_config = Key::of("remote", name, key);
    let old = old.map(|old| value_matcher(old, false));
    if p.on("delete") {
        let not_unset = format!("fatal: could not unset 'remote.{name}.{key}'");
        let mut cf =
            Change::of_settings(&shared_config(&repo)).map_err(|why| then(why, 128, &not_unset))?;
        // The URL can stand in another file.
        if cf.unset_all(&of_config, old.as_ref()) == 0 {
            return Err(CliError::Exit(128, not_unset));
        }
        return cf.save_changes();
    }
    let mut cf =
        Change::of_settings(&shared_config(&repo)).map_err(|why| not_set(why, name, key, new))?;
    if p.on("add") {
        cf.add(&of_config, new);
    } else if let Err(ManyValues) = cf.set(&of_config, new, old.as_ref()) {
        let why = format!("warning: {} has multiple values", of_config.lower());
        return Err(not_set(CliError::Exit(255, why), name, key, new));
    }
    cf.save_changes()
}

/// How git ends a command that could not set `remote.<name>.<key>`.
fn not_set(why: CliError, name: &str, key: &str, value: &str) -> CliError {
    let next = format!("fatal: could not set 'remote.{name}.{key}' to '{value}'");
    then(why, 128, &next)
}

/// How git ends `remote remove`: it changes the branches that follow the remote first.
fn not_removed(why: CliError, cfg: &arks_config::ConfigSet, name: &str) -> CliError {
    let follows = |e: &arks_config::ConfigEntry| {
        let branch = e.key.strip_prefix("branch.")?.strip_suffix(".remote")?;
        let last = cfg.get(&e.key)?;
        (last == name).then(|| branch.to_string())
    };
    match cfg.entries().iter().find_map(follows) {
        Some(branch) => {
            let next = format!("fatal: could not unset 'branch.{branch}.remote'");
            then(why, 128, &next)
        }
        None => {
            let next = format!("error: Could not remove config section 'remote.{name}'");
            then_for_a_section(why, 1, &next)
        }
    }
}

fn peer_refs(url: &str) -> CliResult<Vec<(String, Oid)>> {
    if arks_remote::is_local_remote(url) {
        let peer =
            arks_remote::open_local_remote(url).map_err(|e| CliError::fatal(e.to_string()))?;
        return Ok(peer.refs().list_refs("refs/")?);
    }
    Ok(arks_remote::ls_remote(url)
        .map_err(|e| CliError::fatal(e.to_string()))?
        .into_iter()
        .filter(|r| r.name.starts_with("refs/") && !r.name.ends_with("^{}"))
        .map(|r| (r.name, r.oid))
        .collect())
}

fn remote_prune(args: &[String]) -> CliResult<()> {
    let p = parse(
        "remote prune",
        args,
        &[o("dry-run", 'n', No, true)],
        Mode::default(),
    )?;
    let operands = p.operands();
    if operands.is_empty() {
        return Err(CliError::Exit(129, USAGE.into()));
    }
    let mut repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    for name in &operands {
        let src = configured_source(&cfg, name).ok_or_else(|| no_such(name))?;
        let remote_refs = peer_refs(&src.url)?;
        let stale = stale_refs(&repo, &src.config_specs, &remote_refs)?;
        if stale.is_empty() {
            continue;
        }
        println!("Pruning {name}");
        println!("URL: {}", src.url);
        let dangling = dangling_after(&repo, &stale, p.on("dry-run"))?;
        for n in &stale {
            let short = n.strip_prefix("refs/remotes/").unwrap_or(n);
            if p.on("dry-run") {
                println!(" * [would prune] {short}");
            } else {
                delete_stale_ref(&mut repo, n)?;
                println!(" * [pruned] {short}");
            }
        }
        for line in dangling {
            println!(" {line}");
        }
    }
    Ok(())
}

fn remote_update(args: &[String], verbose: bool) -> CliResult<()> {
    let p = parse(
        "remote update",
        args,
        &[o("prune", 'p', No, true)],
        Mode::default(),
    )?;
    let operands = p.operands();
    let mut fetch: Vec<String> = Vec::new();
    let mut words = None;
    if verbose {
        fetch.push("-v".into());
    }
    if p.on("prune") {
        fetch.push("--prune".into());
    }
    if operands.is_empty() {
        let repo = open_repo()?;
        let cfg = crate::util::settings(&repo);
        if !cfg.get_all("remotes.default").is_empty() {
            fetch.push("--multiple".into());
            fetch.push("default".into());
        } else {
            let names: Vec<String> = remote_names(&cfg)
                .into_iter()
                .filter(|n| {
                    !cfg.get_bool(&format!("remote.{n}.skipdefaultupdate"))
                        .unwrap_or(false)
                })
                .collect();
            if names.len() == 1 {
                // What git runs, for the reflogs.
                let all = ["--multiple", "--all"].map(String::from);
                words = Some(fetch.iter().rev().cloned().chain(all).collect::<Vec<_>>());
                fetch.push(names[0].clone());
            } else {
                fetch.push("--multiple".into());
                fetch.extend(names);
            }
        }
    } else {
        fetch.push("--multiple".into());
        fetch.extend(operands.iter().cloned());
    }
    crate::cmd::fetch::fetch_within(&fetch, &Action::fetch(words.as_ref().unwrap_or(&fetch)))
}

fn remote_show(args: &[String], verbose: bool) -> CliResult<()> {
    let p = parse(
        "remote show",
        args,
        &[o("-n", 'n', No, false)],
        Mode::default(),
    )?;
    let operands = p.operands();
    if operands.is_empty() {
        return list_remotes(verbose);
    }
    let repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    let no_query = p.on("-n");
    let mut out = String::new();
    for name in &operands {
        let Some(src) = configured_source(&cfg, name) else {
            return Err(CliError::fatal(format!(
                "'{name}' does not appear to be a git repository\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists."
            )));
        };
        let urls = cfg.get_all(&format!("remote.{name}.url"));
        let push = cfg.get_all(&format!("remote.{name}.pushurl"));
        out.push_str(&format!("* remote {name}\n"));
        out.push_str(&format!("  Fetch URL: {}\n", src.url));
        for u in if push.is_empty() { &urls } else { &push } {
            out.push_str(&format!("  Push  URL: {u}\n"));
        }
        let tracked_local: Vec<String> = {
            let local = repo.refs().list_refs("refs/remotes/")?;
            let specs: Vec<_> = src.config_specs.iter().map(|s| parse_refspec(s)).collect();
            let mut v: Vec<String> = local
                .iter()
                .filter_map(|(n, _)| specs.iter().find_map(|s| s.map_dst(n)))
                .filter_map(|s| s.strip_prefix("refs/heads/").map(String::from))
                .filter(|b| b != "HEAD")
                .collect();
            v.sort();
            v
        };
        let pulls = branches_merging(&cfg, name);
        if no_query {
            out.push_str("  HEAD branch: (not queried)\n");
            if !tracked_local.is_empty() {
                out.push_str(&format!(
                    "  Remote {}: (status not queried)\n",
                    if tracked_local.len() == 1 {
                        "branch"
                    } else {
                        "branches"
                    }
                ));
                for b in &tracked_local {
                    out.push_str(&format!("    {b}\n"));
                }
            }
            push_pull_section(&mut out, &pulls);
            out.push_str("  Local ref configured for 'git push' (status not queried):\n");
            out.push_str("    (matching) pushes to (matching)\n");
            continue;
        }
        let remote_refs = peer_refs(&src.url)?;
        let head = remote_head_branch(&src.url);
        out.push_str(&format!(
            "  HEAD branch: {}\n",
            head.as_deref().unwrap_or("(unknown)")
        ));
        let specs: Vec<_> = src.config_specs.iter().map(|s| parse_refspec(s)).collect();
        let mut rows: Vec<(String, String)> = Vec::new();
        for (n, _) in &remote_refs {
            let Some(b) = n.strip_prefix("refs/heads/") else {
                continue;
            };
            let Some(dst) = specs.iter().find_map(|s| s.map_src(n)) else {
                continue;
            };
            let status = if repo.refs().resolve(&dst).is_ok() {
                "tracked".to_string()
            } else {
                format!(
                    "new (next fetch will store in {})",
                    dst.strip_prefix("refs/")
                        .and_then(|d| d.rsplit_once('/'))
                        .map(|(a, _)| a.to_string())
                        .unwrap_or_default()
                )
            };
            rows.push((b.to_string(), status));
        }
        for s in stale_refs(&repo, &src.config_specs, &remote_refs)? {
            if let Some(b) = specs.iter().find_map(|sp| sp.map_dst(&s)) {
                let b = b.strip_prefix("refs/heads/").unwrap_or(&b).to_string();
                rows.push((b, "stale (use 'git remote prune' to remove)".into()));
            }
        }
        rows.sort();
        if !rows.is_empty() {
            out.push_str(&format!(
                "  Remote {}:\n",
                if rows.len() == 1 {
                    "branch"
                } else {
                    "branches"
                }
            ));
            let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
            for (b, s) in &rows {
                out.push_str(&format!("    {b:<w$} {s}\n"));
            }
        }
        push_pull_section(&mut out, &pulls);
        // Matching push: local branches that also exist on the peer.
        let local = repo.refs().list_refs("refs/heads/")?;
        let mut pushes = Vec::new();
        for (n, oid) in &local {
            let Some((_, roid)) = remote_refs.iter().find(|(r, _)| r == n) else {
                continue;
            };
            let b = n.trim_start_matches("refs/heads/").to_string();
            let status = if oid == roid {
                "up to date"
            } else if repo.get_object(roid).is_ok()
                && crate::cmd::shared::is_ancestor(&repo, roid, oid)?
            {
                "fast-forwardable"
            } else {
                "local out of date"
            };
            pushes.push((b, status));
        }
        if !pushes.is_empty() {
            out.push_str(&format!(
                "  Local {} configured for 'git push':\n",
                if pushes.len() == 1 { "ref" } else { "refs" }
            ));
            let w = pushes.iter().map(|r| r.0.len()).max().unwrap_or(0);
            for (b, s) in &pushes {
                out.push_str(&format!("    {b:<w$} pushes to {b:<w$} ({s})\n"));
            }
        }
    }
    print!("{out}");
    Ok(())
}

/// `branch.<b>.remote == name` branches with their merge targets.
fn branches_merging(cfg: &arks_config::ConfigSet, name: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = cfg
        .subsections("branch", "remote")
        .into_iter()
        .filter(|(_, r)| r == name)
        .filter_map(|(b, _)| {
            cfg.get(&format!("branch.{b}.merge"))
                .map(|m| (b.clone(), m.trim_start_matches("refs/heads/").to_string()))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn push_pull_section(out: &mut String, pulls: &[(String, String)]) {
    if pulls.is_empty() {
        return;
    }
    out.push_str(&format!(
        "  Local {} configured for 'git pull':\n",
        if pulls.len() == 1 {
            "branch"
        } else {
            "branches"
        }
    ));
    let w = pulls.iter().map(|r| r.0.len()).max().unwrap_or(0);
    for (b, m) in pulls {
        out.push_str(&format!("    {b:<w$} merges with remote {m}\n"));
    }
}
