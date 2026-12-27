//! `fetch`: option table, remote / group resolution and dispatch to the local
//! transport (`remote_local`) or the network client (`arks_remote`).
//!
//! Primary: <https://git-scm.com/docs/git-fetch>,
//! <https://git-scm.com/docs/fetch-options>.

use crate::cmd::fetched_ref::{Action, mover};
use crate::cmd::opt_parse::{Mode, OptDef, Parsed, Takes::*, o, parse};
use crate::cmd::remote_local::{FetchSource, LocalFetchOpts, display_url, fetch_local, short_ref};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use std::io::Read;

/// Every option `git fetch -h` lists (pin 2.39.5 plus host 2.43 additions).
pub(crate) const FETCH_OPTS: &[OptDef] = &[
    o("verbose", 'v', No, true),
    o("quiet", 'q', No, true),
    o("all", ' ', No, true),
    o("set-upstream", ' ', No, true),
    o("append", 'a', No, true),
    o("atomic", ' ', No, true),
    o("upload-pack", ' ', Req, true),
    o("force", 'f', No, true),
    o("multiple", 'm', No, true),
    o("tags", 't', No, true),
    o("-n", 'n', No, false),
    o("jobs", 'j', Req, true),
    o("prefetch", ' ', No, true),
    o("prune", 'p', No, true),
    o("prune-tags", 'P', No, true),
    o("recurse-submodules", ' ', Opt, true),
    o("dry-run", ' ', No, true),
    o("porcelain", ' ', No, true),
    o("write-fetch-head", ' ', No, true),
    o("keep", 'k', No, true),
    o("update-head-ok", 'u', No, true),
    o("progress", ' ', No, true),
    o("depth", ' ', Req, true),
    o("shallow-since", ' ', Req, true),
    o("shallow-exclude", ' ', Req, true),
    o("deepen", ' ', Req, true),
    o("unshallow", ' ', No, true),
    o("refetch", ' ', No, true),
    o("update-shallow", ' ', No, true),
    o("refmap", ' ', Req, true),
    o("server-option", 'o', Req, true),
    o("ipv4", '4', No, true),
    o("ipv6", '6', No, true),
    o("negotiation-tip", ' ', Req, true),
    o("negotiate-only", ' ', No, true),
    o("filter", ' ', Req, true),
    o("auto-maintenance", ' ', No, true),
    o("auto-gc", ' ', No, true),
    o("show-forced-updates", ' ', No, true),
    o("write-commit-graph", ' ', No, true),
    o("stdin", ' ', No, true),
    o("recurse-submodules-default", ' ', Req, true),
    o("submodule-prefix", ' ', Req, true),
];

/// Configured remote `name` (url, fetch refspecs, tagOpt) from the config set.
pub(crate) fn configured_source(cfg: &arks_config::ConfigSet, name: &str) -> Option<FetchSource> {
    let raw_url = cfg
        .get_all(&format!("remote.{name}.url"))
        .into_iter()
        .next()?;
    let url = arks_net::rewrite_url_instead_of_from_config(cfg, &raw_url, false);
    // One refspec can stand in `config` and in `config.worktree`; it counts once.
    let mut config_specs = cfg.get_all(&format!("remote.{name}.fetch"));
    let mut seen = std::collections::HashSet::new();
    config_specs.retain(|spec| seen.insert(spec.clone()));
    Some(FetchSource {
        name: Some(name.to_string()),
        url,
        config_specs,
        tag_opt: cfg.get(&format!("remote.{name}.tagopt")),
    })
}

/// All configured remote names, in config order.
pub(crate) fn remote_names(cfg: &arks_config::ConfigSet) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in cfg.entries() {
        let Some(rest) = e.key.strip_prefix("remote.") else {
            continue;
        };
        let Some(name) = rest.strip_suffix(".url") else {
            continue;
        };
        if !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Expand a remote group (`remotes.<group>`) or return the name itself.
fn expand_group(cfg: &arks_config::ConfigSet, name: &str) -> Vec<String> {
    let group = cfg.get_all(&format!("remotes.{name}"));
    if group.is_empty() {
        vec![name.to_string()]
    } else {
        group
            .iter()
            .flat_map(|g| g.split_whitespace().map(str::to_string).collect::<Vec<_>>())
            .collect()
    }
}

pub fn cmd_fetch(args: &[String]) -> CliResult<()> {
    let p = parse("fetch", args, FETCH_OPTS, Mode::default())?;
    fetch_parsed(&p, &Action::fetch(args))
}

fn fetch_parsed(p: &Parsed, action: &Action) -> CliResult<()> {
    let operands = p.operands();
    let repo = open_repo()?;
    let cfg = crate::util::settings(&repo);
    let shallow = repo.common_dir().join("shallow");
    // SHAL-001 (M20 Cx-4) / CORR-005 (M20 Cx-6): plant shallow.lock → fetch/deepen refuse.
    // Cite: https://git-scm.com/docs/gitrepository-layout (shallow)
    let shallow_lock = repo.common_dir().join("shallow.lock");
    if shallow_lock.is_file() {
        return Err(CliError::Msg(format!(
            "Unable to create '{}' (SHAL-001 / CORR-005 — concurrent shallow rewrite / deepen refuse; lease ≠ skip)",
            shallow_lock.display()
        )));
    }
    // SHAL-004 (M20 Cx-7): shallow + grafts while peers fetch/unshallow.
    let grafts = repo.git_dir().join("info/grafts");
    let grafts_common = repo.common_dir().join("info/grafts");
    if shallow.is_file() && (grafts.is_file() || grafts_common.is_file()) {
        return Err(CliError::Msg(
            "fetch refused (SHAL-004 — shallow + grafts interaction; serialize unshallow vs shallow fetch peers)".into(),
        ));
    }
    if p.on("unshallow") && !shallow.is_file() {
        return Err(CliError::fatal(
            "--unshallow on a complete repository does not make sense",
        ));
    }
    if p.on("negotiate-only") && p.values("negotiation-tip").is_empty() {
        return Err(CliError::fatal(
            "--negotiate-only needs one or more --negotiation-tip=*",
        ));
    }
    if p.on("porcelain") && p.on("recurse-submodules") {
        return Err(CliError::fatal(
            "options '--porcelain' and '--recurse-submodules' cannot be used together",
        ));
    }
    let depth = p
        .value("depth")
        .map(|d| crate::cmd::remote::parse_depth(&d))
        .transpose()?;
    if let Some(d) = p.value("deepen") {
        crate::cmd::remote::parse_depth(&d)?;
    }
    let filter = p
        .value("filter")
        .map(|f| crate::cmd::remote::parse_filter(&f))
        .transpose()?;
    let mut positional = operands.clone();
    if p.on("stdin") {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        positional.extend(
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from),
        );
    }

    // Which remotes, and which command-line refspecs.
    let (targets, refspecs): (Vec<String>, Vec<String>) = if p.on("all") {
        if !positional.is_empty() {
            return Err(CliError::fatal(
                "fetch --all does not take a repository argument",
            ));
        }
        (remote_names(&cfg), Vec::new())
    } else if p.on("multiple") {
        (
            positional
                .iter()
                .flat_map(|n| expand_group(&cfg, n))
                .collect(),
            Vec::new(),
        )
    } else {
        let first = positional.first().cloned();
        let name = match first {
            Some(n) => n,
            None => default_remote(&repo, &cfg),
        };
        let group = expand_group(&cfg, &name);
        if group.len() > 1 || (group.len() == 1 && group[0] != name) {
            if positional.len() > 1 {
                return Err(CliError::fatal("fetch --multiple does not take refspecs"));
            }
            (group, Vec::new())
        } else {
            (vec![name], refspecs_of(positional.iter().skip(1))?)
        }
    };
    // Pin 2.39.5 fetches a remote named twice twice (later Git dedupes).

    if p.on("negotiate-only") {
        return negotiate_only(&cfg, &targets, &p.values("negotiation-tip"));
    }

    let tags = if p.on("-n") {
        Some(false)
    } else {
        p.flag("tags")
    };
    let multi = p.on("multiple") || p.on("all") || targets.len() > 1;
    if multi
        && let Some(bad) = targets
            .iter()
            .find(|t| configured_source(&cfg, t).is_none())
    {
        return Err(CliError::fatal(format!(
            "no such remote or remote group: {bad}"
        )));
    }
    let (mut first, mut failed) = (true, false);
    for target in &targets {
        let _name = arks_remote::talk_to_remote(target);
        let source = match configured_source(&cfg, target) {
            Some(s) => s,
            None if multi => {
                return Err(CliError::fatal(format!(
                    "no such remote or remote group: {target}"
                )));
            }
            None => {
                let rewritten = arks_net::rewrite_url_instead_of_from_config(&cfg, target, false);
                if arks_remote::is_local_remote(&rewritten)
                    || arks_remote::HttpRemoteUrl::parse(&rewritten).is_ok()
                    || arks_remote::SshRemoteUrl::parse(&rewritten).is_ok()
                    || arks_remote::GitDaemonUrl::parse(&rewritten).is_ok()
                {
                    FetchSource {
                        name: None,
                        url: rewritten,
                        config_specs: Vec::new(),
                        tag_opt: None,
                    }
                } else {
                    return Err(CliError::fatal(format!(
                        "'{target}' does not appear to be a git repository"
                    )));
                }
            }
        };
        let rname = source.name.clone().unwrap_or_default();
        let prune = p.flag("prune").unwrap_or_else(|| {
            cfg.get_bool(&format!("remote.{rname}.prune"))
                .or_else(|| cfg.get_bool("fetch.prune"))
                .unwrap_or(false)
        });
        let prune_tags = p.flag("prune-tags").unwrap_or_else(|| {
            cfg.get_bool(&format!("remote.{rname}.prunetags"))
                .or_else(|| cfg.get_bool("fetch.prunetags"))
                .unwrap_or(false)
        }) && (prune || p.on("prune-tags"));
        // `fetch --multiple`, groups and `--all` over several remotes announce
        // each remote on stdout.
        let announced = p.on("multiple") || targets.len() > 1;
        let opts = LocalFetchOpts {
            verbose: p.count("verbose") > 0,
            quiet: p.on("quiet"),
            porcelain: p.on("porcelain"),
            dry_run: p.on("dry-run"),
            append: p.on("append") || !first,
            write_fetch_head: p
                .flag("write-fetch-head")
                .unwrap_or_else(|| cfg.get_bool("fetch.writefetchhead").unwrap_or(true)),
            force: p.on("force"),
            tags,
            prune,
            // The refspecs of the command line stand in place of `refs/tags/*:refs/tags/*`.
            prune_tags: prune_tags && refspecs.is_empty(),
            update_head_ok: p.on("update-head-ok"),
            atomic: p.on("atomic"),
            refmap: p.flag("refmap").is_some().then(|| p.values("refmap")),
            prefetch: p.on("prefetch"),
            set_upstream: p.on("set-upstream"),
            action: action.words(target, announced.then_some(p)),
        };
        if announced && !opts.quiet && !opts.porcelain {
            println!("Fetching {target}");
        }
        first = false;
        let pre_fetch_notes = if !opts.dry_run && !opts.prefetch {
            crate::cmd::kinetic::history::snapshot_pre_fetch_notes_oid(&repo)
        } else {
            None
        };
        let res = if arks_remote::is_local_remote(&source.url) {
            if p.on("unshallow") {
                unshallow_local(&source.url)?;
            }
            fetch_local(&source, &refspecs, &opts)
        } else {
            fetch_network(&source, &refspecs, depth, filter.clone(), &opts)
        };
        match res {
            Ok(()) => {
                if !opts.dry_run
                    && !opts.prefetch
                    && let Ok(mut repo_mut) = open_repo()
                {
                    let remote_label = source.name.as_deref().unwrap_or(target.as_str());
                    crate::cmd::kinetic::history::auto_sync_notes_after_fetch(
                        &mut repo_mut,
                        remote_label,
                        &source.url,
                        pre_fetch_notes,
                    );
                }
            }
            Err(e) => failed = remote_failed(e, announced.then_some(target))?,
        }
    }
    if failed {
        return Err(CliError::silent(1));
    }
    Ok(())
}

/// `tag <name>` stands for `refs/tags/<name>:refs/tags/<name>`.
fn refspecs_of<'a>(mut words: impl Iterator<Item = &'a String>) -> CliResult<Vec<String>> {
    let mut specs = Vec::new();
    while let Some(word) = words.next() {
        specs.push(if word == "tag" {
            let name = words.next();
            let name = name.ok_or_else(|| CliError::fatal("you need to specify a tag name"))?;
            format!("refs/tags/{name}:refs/tags/{name}")
        } else {
            word.clone()
        });
    }
    Ok(specs)
}

/// What a failed remote does to the whole `fetch`: with several of them git reports it and
/// goes on with the next (`announced` names the remote), else its error is the result.
/// `Ok(true)`: the command ends with 1.
fn remote_failed(e: CliError, announced: Option<&String>) -> CliResult<bool> {
    match announced {
        Some(target) => report_failed_remote(&e, &format!("could not fetch {target}")),
        None if matches!(&e, CliError::Exit(1, text) if text.is_empty()) => {}
        None => return Err(e),
    }
    Ok(true)
}

fn report_failed_remote(e: &CliError, note: &str) {
    match e {
        CliError::Exit(_, text) if text.is_empty() => {}
        CliError::Exit(_, text) => eprintln!("{text}"),
        other => eprintln!("error: {other}"),
    }
    eprintln!("error: {note}");
}

/// The fetch of `remote add -f`, which ends with 1 when it fails.
pub(crate) fn fetch_added(name: &String) -> CliResult<()> {
    cmd_fetch(std::slice::from_ref(name)).map_err(|e| {
        report_failed_remote(&e, &format!("Could not fetch {name}"));
        CliError::silent(1)
    })
}

/// `fetch` inside `pull` and `remote update`, which end with 1 also where `fetch` alone ends
/// with 128. The reflogs say `action`.
pub(crate) fn fetch_within(args: &[String], action: &Action) -> CliResult<()> {
    let p = parse("fetch", args, FETCH_OPTS, Mode::default());
    p.and_then(|p| fetch_parsed(&p, action))
        .map_err(|e| match e {
            CliError::Exit(128, text) => CliError::Exit(1, text),
            other => other,
        })
}

/// Remote of the current branch (`branch.<b>.remote`), else `origin`.
pub(crate) fn default_remote(repo: &arks_repo::Repository, cfg: &arks_config::ConfigSet) -> String {
    if let Ok(arks_refs::RefTarget::Symbolic(s)) = repo.head_target()
        && let Some(b) = s.strip_prefix("refs/heads/")
        && let Some(r) = cfg.get(&format!("branch.{b}.remote"))
    {
        return r;
    }
    "origin".into()
}

/// `--unshallow` from a local peer: copy the history behind every shallow
/// boundary, then drop `.git/shallow`.
fn unshallow_local(url: &str) -> CliResult<()> {
    let src = arks_remote::open_local_remote(url).map_err(|e| CliError::fatal(e.to_string()))?;
    let mut repo = open_repo()?;
    let shallow = repo.common_dir().join("shallow");
    let text = std::fs::read_to_string(&shallow).unwrap_or_default();
    let mut tips = Vec::new();
    for l in text.lines() {
        let Ok(oid) = arks_oid::Oid::from_hex(l.trim()) else {
            continue;
        };
        if let Ok(obj) = src.get_object(&oid)
            && let Ok(c) = arks_object::Commit::decode(&obj.payload)
        {
            tips.extend(c.parents);
        }
    }
    crate::cmd::other_format::refuse_fetch(&repo, &src)?;
    arks_remote::copy_objects(&src, &mut repo, &tips).map_err(|e| CliError::Msg(e.to_string()))?;
    let _ = std::fs::remove_file(shallow);
    Ok(())
}

/// `--negotiate-only`: print the negotiation tips' commits the peer has.
fn negotiate_only(
    cfg: &arks_config::ConfigSet,
    targets: &[String],
    tips: &[String],
) -> CliResult<()> {
    let repo = open_repo()?;
    let url = targets
        .first()
        .map(|t| {
            configured_source(cfg, t)
                .map(|s| s.url)
                .unwrap_or_else(|| t.clone())
        })
        .unwrap_or_default();
    if !arks_remote::is_local_remote(&url) {
        return Err(CliError::NotImplemented(
            "fetch --negotiate-only is claimed for local-path remotes only".into(),
        ));
    }
    let src = arks_remote::open_local_remote(&url).map_err(|e| CliError::fatal(e.to_string()))?;
    // Every commit behind the tips that the peer also has, newest first.
    let mut seen = std::collections::HashSet::new();
    let mut queue: Vec<(i64, arks_oid::Oid)> = Vec::new();
    let date = |o: &arks_oid::Oid| -> i64 {
        repo.get_object(o)
            .ok()
            .and_then(|obj| arks_object::Commit::decode(&obj.payload).ok())
            .and_then(|c| c.committer.timestamp.to_string().parse().ok())
            .unwrap_or(0)
    };
    for t in tips {
        let oid = crate::cmd::shared::resolve_rev(&repo, t)?;
        if seen.insert(oid) {
            queue.push((date(&oid), oid));
        }
    }
    let mut common = Vec::new();
    while !queue.is_empty() {
        queue.sort_by_key(|(d, _)| *d);
        let (_, c) = queue.pop().expect("non-empty");
        if src.get_object(&c).is_ok() {
            common.push(c);
        }
        if let Ok(obj) = repo.get_object(&c)
            && let Ok(commit) = arks_object::Commit::decode(&obj.payload)
        {
            for par in commit.parents {
                if seen.insert(par) {
                    queue.push((date(&par), par));
                }
            }
        }
    }
    for c in oidset_order(&common) {
        println!("{}", c.to_hex());
    }
    Ok(())
}

/// Order in which stock git lists an oid set (an open-addressing hash table
/// keyed by the first four oid bytes, quadratic probing, power-of-two growth
/// at a 0.77 load factor), simulated for insertion order `items`.
fn oidset_order(items: &[arks_oid::Oid]) -> Vec<arks_oid::Oid> {
    fn place(table: &mut [Option<arks_oid::Oid>], o: arks_oid::Oid) {
        let b = o.as_bytes();
        let h = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let mask = table.len() - 1;
        let (mut i, mut step) = (h & mask, 0);
        while table[i].is_some() {
            step += 1;
            i = (i + step) & mask;
        }
        table[i] = Some(o);
    }
    let mut table: Vec<Option<arks_oid::Oid>> = Vec::new();
    let mut upper = 0usize;
    for (n, o) in items.iter().enumerate() {
        if n >= upper {
            let size = (table.len() + 1).next_power_of_two().max(4);
            let old: Vec<arks_oid::Oid> = table.iter().flatten().copied().collect();
            table = vec![None; size];
            upper = (size as f64 * 0.77 + 0.5) as usize;
            for x in old {
                place(&mut table, x);
            }
        }
        place(&mut table, *o);
    }
    table.into_iter().flatten().collect()
}

/// Network fetch through `arks_remote` (http(s), ssh, git://): remote-tracking
/// refs from the claimed client, then `FETCH_HEAD`.
fn fetch_network(
    source: &FetchSource,
    refspecs: &[String],
    depth: Option<u32>,
    filter: Option<String>,
    o: &LocalFetchOpts,
) -> CliResult<()> {
    let name = source.name.clone().ok_or_else(|| {
        CliError::NotImplemented(
            "fetch from a bare network URL without a configured remote is not claimed".into(),
        )
    })?;
    let mut repo = open_repo()?;
    if o.dry_run {
        return Err(CliError::NotImplemented(
            "fetch --dry-run is claimed for local-path remotes only".into(),
        ));
    }
    // `--tags` / `--no-tags` win over `remote.<name>.tagOpt`; neither means
    // auto-follow (git-fetch TAG AUTO-FOLLOWING).
    let tags = o.tags.or(match source.tag_opt.as_deref() {
        Some("--tags") => Some(true),
        Some("--no-tags") => Some(false),
        _ => None,
    });
    let (tag_specs, refspecs): (Vec<String>, Vec<String>) =
        refspecs.iter().cloned().partition(|spec| takes_tags(spec));
    let opts = arks_remote::FetchOptions {
        depth,
        filter,
        tags,
        tag_specs,
        force: o.force,
        pack_flush: crate::cmd::plumbing_ext::flush_setting(Some(repo.common_dir())),
        move_ref: Some(mover(&repo, o.action.clone())?),
        ..Default::default()
    };
    let result = arks_remote::fetch_remote_with(&mut repo, &source.url, &name, &opts)?;
    let mut updated = result.updated;
    let mut kept_tags = result.kept_tags;
    if !refspecs.is_empty() {
        let head_ref = match repo.head_target() {
            Ok(arks_refs::RefTarget::Symbolic(s)) => Some(s),
            _ => None,
        };
        for raw_spec in &refspecs {
            let (forced, rest) = match raw_spec.strip_prefix('+') {
                Some(r) => (true, r),
                None => (false, raw_spec.as_str()),
            };
            let Some((src, dst)) = rest.split_once(':') else {
                continue;
            };
            if src.is_empty() || dst.is_empty() || src.contains('*') || dst.contains('*') {
                continue;
            }
            let find =
                |own: String, theirs: String| Some((repo.refs().resolve(&own).ok()?, theirs));
            let (src_oid, theirs) = if src.starts_with("refs/tags/") {
                find(src.into(), src.into())
            } else {
                let short = src.strip_prefix("refs/heads/").unwrap_or(src);
                find(
                    format!("refs/remotes/{name}/{short}"),
                    format!("refs/heads/{short}"),
                )
                .or_else(|| find(format!("refs/tags/{short}"), format!("refs/tags/{short}")))
                .or_else(|| find(src.into(), src.into()))
            }
            .ok_or_else(|| CliError::fatal(format!("couldn't find remote ref {src}")))?;

            let dst_ref = if dst.starts_with("refs/") {
                dst.to_string()
            } else {
                format!("refs/heads/{dst}")
            };
            if !o.update_head_ok && head_ref.as_deref() == Some(dst_ref.as_str()) {
                return Err(CliError::fatal(format!(
                    "Refusing to fetch into current branch {dst_ref} of non-bare repository"
                )));
            }
            if let Ok(old_oid) = repo.refs().resolve(&dst_ref)
                && old_oid != src_oid
                && !forced
                && !o.force
            {
                if dst_ref.starts_with("refs/tags/") {
                    kept_tags.push(arks_remote::KeptTag {
                        source: src.to_string(),
                        name: dst_ref,
                        old: old_oid,
                        new: src_oid,
                    });
                    continue;
                }
                let is_ff = arks_repo::ancestor_set(&repo, src_oid)
                    .map(|s| s.contains(&old_oid))
                    .unwrap_or(false);
                if !is_ff {
                    return Err(CliError::fatal(format!(
                        "rejected non-fast-forward update for ref '{dst_ref}' (use '+' or --force)"
                    )));
                }
            }
            opts.store(&mut repo, &theirs, &dst_ref, &src_oid)?;
            if !updated.iter().any(|(n, _)| n == &dst_ref) {
                updated.push((dst_ref, src_oid));
            }
        }
    }
    for (n, oid) in updated {
        if o.porcelain {
            println!("* {} {} {n}", "0".repeat(oid.to_hex().len()), oid.to_hex());
        } else if !o.quiet {
            println!("{n}: {}", oid.to_hex());
        }
    }
    super::unreadable_refs::refuse_fetch(&repo)?;
    if o.write_fetch_head {
        crate::cmd::remote::write_fetch_head(
            &repo,
            &name,
            &source.url,
            &refspecs,
            &result.asked_tags,
        )?;
    }
    if kept_tags.is_empty() {
        return Ok(());
    }
    if !o.quiet && !o.porcelain {
        eprintln!("From {}", display_url(&source.url));
    }
    for tag in &kept_tags {
        let (old, new, name) = (tag.old.to_hex(), tag.new.to_hex(), &tag.name);
        if o.porcelain {
            println!("! {old} {new} {name}");
        } else if !o.quiet {
            let (source, name) = (short_ref(&tag.source), short_ref(name));
            eprintln!(" ! [rejected] {source:<10} -> {name}  (would clobber existing tag)");
        }
    }
    Err(CliError::silent(1))
}

/// A refspec from tags of the remote to tags here. Any other one is held to the rules of a branch.
fn takes_tags(spec: &str) -> bool {
    let spec = spec.strip_prefix('+').unwrap_or(spec);
    let parts = spec.split_once(':');
    parts.is_some_and(|(from, to)| from.starts_with("refs/tags/") && to.starts_with("refs/tags/"))
}
