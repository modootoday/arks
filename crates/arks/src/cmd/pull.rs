//! `pull`: fetch (every fetch option passes through), pick the merge heads
//! from `FETCH_HEAD`, then merge (`merge` options pass through to
//! `cmd_merge`) or rebase onto them.
//!
//! Primary: <https://git-scm.com/docs/git-pull>,
//! <https://git-scm.com/docs/git-fmt-merge-msg> (merge message shape).

use crate::cmd::fetched_ref::Action;
use crate::cmd::merge_autostash::has_person;
use crate::cmd::merge_options::{Ff, cannot_fast_forward};
use crate::cmd::opt_parse::{Mode, OptDef, Parsed, Takes::*, o, parse};
use crate::cmd::pull_replay::{Aside, rebase_onto};
use crate::cmd::shared::is_ancestor;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;

/// Every option `git pull -h` lists (pin 2.39.5 plus host 2.43 additions).
const PULL_OPTS: &[OptDef] = &[
    o("verbose", 'v', No, true),
    o("quiet", 'q', No, true),
    o("progress", ' ', No, true),
    o("recurse-submodules", ' ', Opt, true),
    o("rebase", 'r', Opt, true),
    o("-n", 'n', No, false),
    o("stat", ' ', No, true),
    o("summary", ' ', No, true),
    o("log", ' ', Opt, true),
    o("signoff", ' ', Opt, true),
    o("squash", ' ', No, true),
    o("commit", ' ', No, true),
    o("edit", ' ', No, true),
    o("cleanup", ' ', Req, true),
    o("ff", ' ', No, true),
    o("ff-only", ' ', No, true),
    o("verify", ' ', No, true),
    o("verify-signatures", ' ', No, true),
    o("autostash", ' ', No, true),
    o("strategy", 's', Req, true),
    o("strategy-option", 'X', Req, true),
    o("gpg-sign", 'S', Opt, true),
    o("allow-unrelated-histories", ' ', No, true),
    o("all", ' ', No, true),
    o("append", 'a', No, true),
    o("upload-pack", ' ', Req, true),
    o("force", 'f', No, true),
    o("tags", 't', No, true),
    o("prune", 'p', No, true),
    o("jobs", 'j', Opt, true),
    o("dry-run", ' ', No, true),
    o("keep", 'k', No, true),
    o("depth", ' ', Req, true),
    o("shallow-since", ' ', Req, true),
    o("shallow-exclude", ' ', Req, true),
    o("deepen", ' ', Req, true),
    o("unshallow", ' ', No, true),
    o("update-shallow", ' ', No, true),
    o("refmap", ' ', Req, true),
    o("server-option", 'o', Req, true),
    o("ipv4", '4', No, true),
    o("ipv6", '6', No, true),
    o("negotiation-tip", ' ', Req, true),
    o("show-forced-updates", ' ', No, true),
    o("set-upstream", ' ', No, true),
];

/// Options handed to `fetch` unchanged.
const FETCH_KEYS: &[&str] = &[
    "verbose",
    "quiet",
    "progress",
    "recurse-submodules",
    "all",
    "append",
    "upload-pack",
    "force",
    "tags",
    "prune",
    "jobs",
    "dry-run",
    "keep",
    "depth",
    "shallow-since",
    "shallow-exclude",
    "deepen",
    "unshallow",
    "update-shallow",
    "refmap",
    "server-option",
    "ipv4",
    "ipv6",
    "negotiation-tip",
    "show-forced-updates",
    "set-upstream",
];

/// Options handed to `merge` unchanged.
const MERGE_KEYS: &[&str] = &[
    "squash",
    "commit",
    "strategy",
    "strategy-option",
    "gpg-sign",
    "allow-unrelated-histories",
    // Only from the options of the branch.
    "message",
    "file",
    "into-name",
    "no-verify",
];

/// Merge options that leave a fast-forward a fast-forward.
const FF_SAFE_KEYS: &[&str] = &[
    "commit",
    "strategy",
    "strategy-option",
    "gpg-sign",
    "allow-unrelated-histories",
    "message",
    "file",
    "into-name",
    "no-verify",
];

/// Re-spell one parsed occurrence as a long option.
fn respell((key, value, neg): (&str, Option<&str>, bool)) -> String {
    let key = match key.strip_prefix('-') {
        Some(short) => match short {
            "4" => "ipv4",
            "6" => "ipv6",
            k => k,
        },
        None => key,
    };
    match (value, neg) {
        (_, true) => format!("--no-{key}"),
        (Some(v), false) => format!("--{key}={v}"),
        (None, false) => format!("--{key}"),
    }
}

/// One `FETCH_HEAD` line marked for merge.
struct MergeHead {
    oid: Oid,
    desc: String,
}

fn read_merge_heads(repo: &arks_repo::Repository) -> Vec<MergeHead> {
    let text = std::fs::read_to_string(repo.git_dir().join("FETCH_HEAD")).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let oid = Oid::from_hex(parts.next()?).ok()?;
            let flag = parts.next()?;
            let desc = parts.next().unwrap_or("").to_string();
            flag.is_empty().then_some(MergeHead { oid, desc })
        })
        .collect()
}

/// Another process has the index: a rebase stops before the stash, and before an ignored file
/// gives way.
fn refuse_beside_a_lock(repo: &Repository, edited: bool) -> CliResult<()> {
    let index = repo.index_path();
    if !arks_index::index_locked_by_another(&index) {
        return Ok(());
    }
    if edited {
        return Err(CliError::fatal("Cannot autostash"));
    }
    let lock = arks_index::index_lock_path(&index);
    let is_there = crate::index_lock::is_there(lock.display());
    let text = format!("error: {is_there}\nerror: could not detach HEAD");
    Err(CliError::Exit(1, text))
}

pub fn cmd_pull(args: &[String]) -> CliResult<()> {
    let p = parse("pull", args, PULL_OPTS, Mode::default())?;
    let operands = p.operands();
    let repo = open_repo()?;
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let rebase_mode = match p.opts().rev().find(|(key, _, _)| *key == "rebase") {
        Some((_, _, true)) => Some("false".to_string()),
        Some((_, value, false)) => Some(value.unwrap_or("true").to_string()),
        None => None,
    };
    if let Some(m) = &rebase_mode
        && !matches!(
            m.as_str(),
            "true" | "false" | "merges" | "interactive" | "i" | "m"
        )
    {
        return Err(CliError::fatal(format!(
            "invalid value for '--rebase': '{m}'"
        )));
    }
    let current = match repo.head_target()? {
        RefTarget::Symbolic(s) => s.strip_prefix("refs/heads/").map(String::from),
        RefTarget::Direct(_) => None,
    };
    let rebase = match rebase_mode.as_deref() {
        Some(m) => m != "false",
        None => current
            .as_deref()
            .and_then(|b| cfg.get_bool(&format!("branch.{b}.rebase")))
            .or_else(|| cfg.get_bool("pull.rebase"))
            .unwrap_or(false),
    };
    // What `pull` itself was told; the options of the branch and `merge.ff` come after that.
    let ff = match Ff::asked(&p) {
        Some(ff) => Some(ff),
        None => Ff::of_pulls(&cfg)?,
    };
    let reconcile_chosen =
        rebase_mode.is_some() || cfg.get("pull.rebase").is_some() || ff.is_some();

    // `--autostash`, else `rebase.autoStash`, for the rebase path.
    let rebase_autostash = p
        .flag("autostash")
        .unwrap_or_else(|| cfg.get_bool("rebase.autostash").unwrap_or(false));
    crate::cmd::merge_unfinished::refuse_pull(&repo)?;
    if rebase {
        // git-pull --rebase refuses a dirty tree before fetching.
        if repo.head_oid().is_err() && !crate::util::read_index(&repo)?.entries.is_empty() {
            return Err(CliError::fatal(
                "Updating an unborn branch with changes added to the index.",
            ));
        }
        refuse_dirty_for_rebase(&repo, rebase_autostash)?;
    }

    // Fetch.
    let mut fetch_args: Vec<String> = p
        .opts()
        .filter(|(key, _, _)| FETCH_KEYS.contains(key) || ["-4", "-6"].contains(key))
        .map(respell)
        .collect();
    fetch_args.push("--update-head-ok".into());
    fetch_args.extend(operands.iter().cloned());
    crate::cmd::fetch::fetch_within(&fetch_args, &Action::pull(args))?;
    if p.on("dry-run") {
        return Ok(());
    }

    let repo = open_repo()?;
    let heads = read_merge_heads(&repo);
    if heads.is_empty() {
        return Err(no_merge_candidates(&operands, &repo));
    }
    if p.on("verify-signatures") {
        refuse_unsigned(&repo, &heads)?;
    }
    let head = head_if_born(&repo)?;
    if head.is_none() {
        return match heads.as_slice() {
            [one] => start_branch(&repo, &one.oid),
            _ => Err(CliError::fatal(
                "Cannot merge multiple branches into empty head.",
            )),
        };
    }

    crate::cmd::start_directory::go_to_the_top()?;
    if rebase {
        if heads.len() > 1 {
            return Err(CliError::fatal("Cannot rebase onto multiple branches."));
        }
        let onto = heads[0].oid;
        return rebase_branch(repo, head, onto, current.as_deref(), rebase_autostash);
    }

    let told = ff;
    refuse_divergent(&repo, &cfg, head, &heads, told, reconcile_chosen)?;

    let of_branch = crate::cmd::merge_options::of_branch(&repo, &cfg)?;
    let p = Parsed {
        items: of_branch.into_iter().chain(p.items).collect(),
    };
    if let Some(op) = crate::cmd::merge_options::operation(&p) {
        return Err(crate::cmd::merge_options::takes_no_arguments(op));
    }
    let ff = told
        .or_else(|| Ff::asked(&p))
        .unwrap_or_else(|| Ff::of_merges(&cfg));
    let (ff_only, no_ff) = (ff == Ff::Only, ff == Ff::Never);

    let msg = message_of(&p, &repo, &cfg, &heads)?;
    if let Some(mode) = p.value("cleanup")
        && !matches!(
            mode.as_str(),
            "strip" | "whitespace" | "verbatim" | "scissors" | "default"
        )
    {
        return Err(CliError::fatal(format!("Invalid cleanup mode {mode}")));
    }
    let autostash = p
        .flag("autostash")
        .unwrap_or_else(|| cfg.get_bool("merge.autostash").unwrap_or(false));
    crate::cmd::merge_unfinished::refuse_merge(&repo)?;
    let (up_to_date, fast_forward) = how_heads_relate(&repo, head.as_ref(), &heads, no_ff)?;
    let squash = p.on("squash") && !up_to_date;
    let merge = || merge_heads(&p, &repo, &heads, head, &msg, ff_only, no_ff);
    crate::cmd::merge_autostash::after_a_squash(squash, || {
        if !autostash || up_to_date || (ff_only && !fast_forward) {
            return merge();
        }
        crate::cmd::merge_autostash::around(squash && !fast_forward, merge)
    })
}

const HOW_TO_RECONCILE: &str = "hint: You have divergent branches and need to specify how to reconcile them.\nhint: You can do so by running one of the following commands sometime before\nhint: your next pull:\nhint: \nhint:   git config pull.rebase false  # merge\nhint:   git config pull.rebase true   # rebase\nhint:   git config pull.ff only       # fast-forward only\nhint: \nhint: You can replace \"git config\" with \"git config --global\" to set a default\nhint: preference for all repositories. You can also pass --rebase, --no-rebase,\nhint: or --ff-only on the command line to override the configured default per\nhint: invocation.\nfatal: Need to specify how to reconcile divergent branches.";

/// Divergent history needs an explicit choice. Several branches count as divergent as soon as
/// one of them has a commit that HEAD lacks, and are never a fast-forward.
/// Cite: <https://git-scm.com/docs/git-pull>; the rule for several was measured with git 2.43.0
/// and 2.56.1.
fn refuse_divergent(
    repo: &arks_repo::Repository,
    cfg: &arks_config::ConfigSet,
    head: Option<Oid>,
    heads: &[MergeHead],
    told: Option<Ff>,
    is_chosen: bool,
) -> CliResult<()> {
    let Some(head) = head else {
        return Ok(());
    };
    let several = heads.len() > 1;
    let ff_only = told == Some(Ff::Only);
    if several && ff_only {
        return Err(CliError::fatal("Cannot fast-forward to multiple branches."));
    }
    let mut up_to_date = true;
    for h in heads {
        up_to_date = up_to_date && is_ancestor(repo, &h.oid, &head)?;
    }
    if up_to_date || (!several && is_ancestor(repo, &head, &heads[0].oid)?) {
        return Ok(());
    }
    if !is_chosen {
        return Err(CliError::Exit(128, HOW_TO_RECONCILE.into()));
    }
    if ff_only {
        return Err(cannot_fast_forward(cfg));
    }
    Ok(())
}

/// The message of the merge: the title, the shortlog and the sign-off that were asked for.
fn message_of(
    p: &Parsed,
    repo: &arks_repo::Repository,
    cfg: &arks_config::ConfigSet,
    heads: &[MergeHead],
) -> CliResult<String> {
    let log_n = match p.opts().rev().find(|(key, _, _)| *key == "log") {
        Some((_, _, true)) => None,
        Some((_, value, false)) => Some(value.and_then(|v| v.parse().ok()).unwrap_or(20usize)),
        None => cfg.get("merge.log").and_then(|v| {
            v.parse::<usize>()
                .ok()
                .or_else(|| arks_config::parse_bool(&v).and_then(|b| b.then_some(20)))
        }),
    };
    let lines: String = heads
        .iter()
        .map(|h| format!("{}\t\t{}\n", h.oid.to_hex(), h.desc))
        .collect();
    let log_n = log_n.filter(|n| *n > 0);
    let msg = crate::cmd::plumbing_ext::fmt_merge_msg(repo, &lines, None, None, log_n)?;
    let mut msg = msg.trim_end().to_string();
    if p.on("signoff") {
        let who = crate::cmd::shared::committer_signature()?;
        msg.push_str(&format!("\n\nSigned-off-by: {} <{}>", who.name, who.email));
    }
    Ok(msg)
}

/// Whether there is nothing to merge, and whether HEAD can fast-forward.
fn how_heads_relate(
    repo: &arks_repo::Repository,
    head: Option<&arks_oid::Oid>,
    heads: &[MergeHead],
    no_ff: bool,
) -> CliResult<(bool, bool)> {
    use crate::cmd::shared::is_ancestor;
    Ok(match (head, heads) {
        (Some(h), [one]) => (
            is_ancestor(repo, &one.oid, h)?,
            !no_ff && is_ancestor(repo, h, &one.oid)?,
        ),
        (head, _) => (false, head.is_none()),
    })
}

/// `--verify-signatures`: every commit to merge has a signature.
fn refuse_unsigned(repo: &arks_repo::Repository, heads: &[MergeHead]) -> CliResult<()> {
    for h in heads {
        let obj = repo.get_object(&h.oid)?;
        let has_sig = String::from_utf8_lossy(&obj.payload)
            .lines()
            .take_while(|l| !l.is_empty())
            .any(|l| l.starts_with("gpgsig"));
        if !has_sig {
            return Err(CliError::fatal(format!(
                "Commit {} does not have a GPG signature.",
                crate::cmd::shared::abbrev_hex(repo, &h.oid, 7)
            )));
        }
    }
    Ok(())
}

/// True when the index or a tracked work-tree file differs from `HEAD`.
fn worktree_dirty(repo: &arks_repo::Repository) -> CliResult<bool> {
    Ok(refuse_dirty_for_rebase(repo, false).is_err())
}

/// Fast-forward when possible, else hand the merge to `cmd_merge`.
fn merge_heads(
    p: &crate::cmd::opt_parse::Parsed,
    repo: &arks_repo::Repository,
    heads: &[MergeHead],
    head: Option<Oid>,
    msg: &str,
    ff_only: bool,
    no_ff: bool,
) -> CliResult<()> {
    let operands = p.operands();
    let msg = msg.to_string();
    let quiet = p.on("quiet");
    let stat =
        !(quiet || p.on("-n") || p.flag("stat") == Some(false) || p.flag("summary") == Some(false));
    // A fast-forward needs no merge machinery: `--no-commit`, a strategy,
    // signing and `--allow-unrelated-histories` do not stop it (git-merge
    // OPTIONS); `--squash` fast-forwards the index and work tree only.
    let squash = p.flag("squash") == Some(true);
    let passthrough = p.opts().any(|(key, _, _)| {
        MERGE_KEYS.contains(&key)
            && !matches!(key, "edit" | "squash")
            && !(FF_SAFE_KEYS.contains(&key))
    });
    if let (Some(h), [one], false, false) = (head, heads, no_ff, passthrough) {
        if h == one.oid || is_ancestor(repo, &one.oid, &h)? {
            if !quiet {
                println!("Already up to date.");
            }
            return Ok(());
        }
        if is_ancestor(repo, &h, &one.oid)? {
            let label = format!("pull {}", operands.join(" "));
            if squash {
                return squash_fast_forward(repo, &h, &one.oid, quiet, stat);
            }
            return fast_forward(repo, &h, &one.oid, label.trim_end(), quiet, stat);
        }
    }
    let mut merge_args: Vec<String> = vec!["--no-edit".into()];
    if ff_only {
        merge_args.push("--ff-only".into());
    } else if no_ff {
        merge_args.push("--no-ff".into());
    } else {
        // Settled here: `merge.ff` does not count again.
        merge_args.push("--ff".into());
    }
    if p.on("quiet") {
        merge_args.push("-q".into());
    }
    if p.on("-n") || p.flag("stat") == Some(false) || p.flag("summary") == Some(false) {
        merge_args.push("--no-stat".into());
    }
    merge_args.extend(
        p.opts()
            .filter(|(key, _, _)| MERGE_KEYS.contains(key) && *key != "edit")
            .map(respell),
    );
    // A message in the options of the branch takes the place of the one that is made here.
    if !p
        .opts()
        .any(|(key, _, _)| ["message", "file"].contains(&key))
    {
        merge_args.push("-m".into());
        merge_args.push(msg);
    }
    merge_args.extend(heads.iter().map(|h| h.oid.to_hex()));
    let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
    crate::cmd::merge::merge_after(Vec::new(), &merge_args, &config)
}

/// The refusal of a switch in the words of a merge; the lines with files stay as they are.
fn of_a_merge(e: CliError) -> CliError {
    let text = e.to_string();
    let lines = text.lines().map(|line| match line.strip_prefix('\t') {
        Some(_) => line.to_string(),
        None => line
            .replace("by checkout", "by merge")
            .replace("switch branches", "merge"),
    });
    CliError::Msg(lines.collect::<Vec<_>>().join("\n"))
}

/// Rebase the branch `current` onto the commit `onto` that was fetched.
fn rebase_branch(
    repo: arks_repo::Repository,
    head: Option<arks_oid::Oid>,
    onto: arks_oid::Oid,
    current: Option<&str>,
    autostash: bool,
) -> CliResult<()> {
    let up_to_date = matches!(head, Some(h) if is_ancestor(&repo, &onto, &h)?);
    let say_so = || {
        let branch = current.unwrap_or("HEAD");
        println!("Current branch {branch} is up to date.");
        Ok(())
    };
    // git sets the edits aside before it looks. The commit with them needs a person here.
    let edited = autostash && worktree_dirty(&repo)?;
    if up_to_date && !(edited && current.is_some() && has_person()) {
        return say_so();
    }
    // Another process has the index: stop before the stash, and before an
    // ignored file gives way.
    refuse_beside_a_lock(&repo, edited)?;
    // Local changes are set aside for the rebase and restored afterwards
    // (#1001), also when it was refused and nothing has moved. When it
    // stopped later, they become an entry of the stash.
    let aside = match autostash {
        true => Aside::take(&repo, &onto)?,
        false => None,
    };
    drop(repo);
    let res = match up_to_date {
        true => say_so(),
        false => rebase_onto(&onto.to_hex(), aside.as_ref()),
    };
    if let Some(aside) = aside {
        let back = res.is_ok() || open_repo()?.head_oid().ok() == head;
        if !aside.end(back)? {
            eprintln!(
                "The rebase did not finish; your local changes are kept in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
            );
        }
    }
    res
}

/// The commit of `HEAD`, or `None` for a branch without any. A branch that is there and
/// cannot be read is an error.
pub(crate) fn head_if_born(repo: &arks_repo::Repository) -> CliResult<Option<Oid>> {
    match repo.refs().resolve("HEAD") {
        Ok(oid) => Ok(Some(oid)),
        Err(arks_refs::RefsError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The first commits of a branch without any: it starts at `theirs`, whatever the
/// options say about a merge or a rebase. Staged files that `theirs` lacks stay.
pub(crate) fn start_branch(repo: &arks_repo::Repository, theirs: &Oid) -> CliResult<()> {
    let work = crate::util::work_tree(repo)?;
    crate::cmd::in_the_way::refuse_ignored(repo, &work, (None, theirs), ("merge", "merge"))?;
    crate::cmd::switch_tree::two_way_switch(repo, &work, None, theirs).map_err(of_a_merge)?;
    let mut repo_mut = open_repo()?;
    let mut branch = "HEAD".to_string();
    while let Ok(RefTarget::Symbolic(next)) = repo.refs().read(&branch) {
        branch = next;
    }
    repo_mut.refs_mut().update_if_absent(&branch, theirs)?;
    crate::reflog::append_head_and_branch(repo, &branch, None, theirs, "initial pull")
}

/// Fast-forward the current branch (index and work tree carried like a
/// two-way checkout), then git-merge's `Updating` / `Fast-forward` report.
fn fast_forward(
    repo: &arks_repo::Repository,
    head: &Oid,
    theirs: &Oid,
    label: &str,
    quiet: bool,
    stat: bool,
) -> CliResult<()> {
    let mut repo_mut = open_repo()?;
    let work = crate::util::work_tree(repo)?;
    let lock = crate::cmd::merge::hold_to_move(repo, head, theirs, quiet)?;
    crate::cmd::switch_tree::two_way_switch(repo, &work, Some(head), theirs).map_err(of_a_merge)?;
    drop(lock);
    match repo.head_target()? {
        RefTarget::Symbolic(branch) => {
            repo_mut.refs_mut().update(&branch, theirs, Some(head))?;
            let _ = crate::reflog::append_head_and_branch(
                repo,
                &branch,
                Some(head),
                theirs,
                &format!("{label}: Fast-forward"),
            );
        }
        RefTarget::Direct(_) => repo_mut.refs_mut().update("HEAD", theirs, Some(head))?,
    }
    if quiet {
        return Ok(());
    }
    println!(
        "Updating {}..{}",
        crate::cmd::shared::abbrev_hex(repo, head, 7),
        crate::cmd::shared::abbrev_hex(repo, theirs, 7)
    );
    println!("Fast-forward");
    if stat {
        crate::cmd::merge::print_merge_diffstat(repo, head, theirs)?;
    }
    Ok(())
}

/// `pull --squash` on a fast-forward: index and work tree move to `theirs`,
/// `HEAD` stays, and SQUASH_MSG is left for the next commit.
fn squash_fast_forward(
    repo: &arks_repo::Repository,
    head: &Oid,
    theirs: &Oid,
    quiet: bool,
    stat: bool,
) -> CliResult<()> {
    let work = crate::util::work_tree(repo)?;
    let lock = crate::cmd::merge::hold_to_move(repo, head, theirs, quiet)?;
    crate::cmd::switch_tree::two_way_switch(repo, &work, Some(head), theirs).map_err(of_a_merge)?;
    drop(lock);
    let mut msg = String::from("Squashed commit of the following:\n");
    let mut cur = Some(*theirs);
    while let Some(c) = cur.filter(|c| c != head) {
        let obj = repo.get_object(&c)?;
        let commit =
            arks_object::Commit::decode(&obj.payload).map_err(|e| CliError::Msg(e.to_string()))?;
        msg.push_str(&format!(
            "\ncommit {}\nAuthor: {} <{}>\nDate:   {}\n\n",
            c.to_hex(),
            commit.author.name,
            commit.author.email,
            crate::cmd::log_format::DateMode::Default.format(&commit.author)
        ));
        for line in commit.message.trim_end_matches('\n').lines() {
            msg.push_str(&format!("    {line}\n"));
        }
        cur = commit.parents.first().copied();
    }
    std::fs::write(repo.git_dir().join("SQUASH_MSG"), msg)?;
    if quiet {
        return Ok(());
    }
    println!(
        "Updating {}..{}",
        crate::cmd::shared::abbrev_hex(repo, head, 7),
        crate::cmd::shared::abbrev_hex(repo, theirs, 7)
    );
    println!("Fast-forward");
    println!("Squash commit -- not updating HEAD");
    if stat {
        crate::cmd::merge::print_merge_diffstat(repo, head, theirs)?;
    }
    Ok(())
}

fn refuse_dirty_for_rebase(repo: &arks_repo::Repository, autostash: bool) -> CliResult<()> {
    if autostash {
        return Ok(());
    }
    let head = match repo.head_oid() {
        Ok(h) => crate::cmd::switch_tree::commit_files(repo, &h)?,
        Err(_) => Default::default(),
    };
    let index = crate::util::read_index(repo)?;
    let work = crate::util::work_tree(repo)?;
    let mut staged = index.entries.iter().filter(|e| e.stage() == 0).any(|e| {
        head.get(&e.path)
            .is_none_or(|f| f.oid != e.oid || f.mode != e.mode)
    });
    staged |= head.len() != index.entries.iter().filter(|e| e.stage() == 0).count();
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let unstaged = index.entries.iter().filter(|e| e.stage() == 0).any(|e| {
        let abs = work.join(&e.path);
        match std::fs::symlink_metadata(&abs) {
            Ok(meta) if crate::cmd::merge_helpers::executable_bit_changed(repo, e, &meta) => true,
            Ok(meta) if crate::cmd::shared::index_stat_matches(e, &meta) => false,
            Ok(meta) if meta.file_type().is_symlink() => {
                crate::cmd::shared::read_link_git_bytes(&abs)
                    .ok()
                    .and_then(|b| {
                        arks_object::RawObject::new(arks_object::ObjectKind::Blob, b)
                            .oid(repo.object_format())
                            .ok()
                    })
                    != Some(e.oid)
            }
            Ok(_) => match std::fs::read(&abs) {
                Ok(b) => {
                    eol_cfg
                        .worktree_blob_oid(repo, &work, &e.path, Some(&e.oid), &b)
                        .ok()
                        != Some(e.oid)
                }
                Err(_) => true,
            },
            Err(_) => true,
        }
    });
    if !staged && !unstaged {
        return Ok(());
    }
    let mut msg = String::new();
    if unstaged {
        msg.push_str("error: cannot pull with rebase: You have unstaged changes.\n");
        if staged {
            msg.push_str("error: additionally, your index contains uncommitted changes.\n");
        }
    } else {
        msg.push_str("error: cannot pull with rebase: Your index contains uncommitted changes.\n");
    }
    msg.push_str("error: Please commit or stash them.");
    Err(CliError::Exit(128, msg))
}

fn no_merge_candidates(args: &[String], repo: &arks_repo::Repository) -> CliError {
    let current = crate::cmd::shared::current_branch_name(repo).ok();
    let b = current.as_deref().unwrap_or("<branch>");
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let remote = cfg.get(&format!("branch.{b}.remote"));
    if let (Some(remote), Some(merge)) = (remote, cfg.get(&format!("branch.{b}.merge")))
        && current.is_some()
        && args.first().is_none_or(|named| *named == remote)
        && args.len() < 2
    {
        return CliError::Exit(
            1,
            format!(
                "Your configuration specifies to merge with the ref '{merge}'\nfrom the remote, but no such ref was fetched."
            ),
        );
    }
    match args.first() {
        Some(remote) if args.len() == 1 => CliError::Exit(
            1,
            format!(
                "You asked to pull from the remote '{remote}', but did not specify\na branch. Because this is not the default configured remote\nfor your current branch, you must specify a branch on the command line."
            ),
        ),
        Some(_) => CliError::Exit(
            1,
            "There are no candidates for merging among the refs that you just fetched.\nGenerally this means that you provided a wildcard refspec which had no\nmatches on the remote end.".into(),
        ),
        None => CliError::Exit(
            1,
            format!(
                "There is no tracking information for the current branch.\nPlease specify which branch you want to merge with.\nSee git-pull(1) for details.\n\n    git pull <remote> <branch>\n\nIf you wish to set tracking information for this branch you can do so with:\n\n    git branch --set-upstream-to=origin/<branch> {b}\n"
            ),
        ),
    }
}
