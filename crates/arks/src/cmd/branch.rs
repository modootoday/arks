//! Branch / checkout / switch.

mod first_checkout;
mod for_branches;
mod guess;
mod orphan;
mod start_name;

use self::orphan::{checkout_orphan, switch_orphan};
use crate::cmd::hook_points;
use crate::cmd::marked::Refusal;
use crate::cmd::operation;
use crate::cmd::opt_parse::{Mode, Parsed, parse, read_pathspec_file};
use crate::cmd::rev_spellings::branch_or_rev;
use crate::cmd::shared::resolve_rev;
use crate::cmd::unmerged_paths::{Unmerged, UnmergedPaths, check_options};
use crate::cmd::written_file::{entry_of_written, entry_without_times, record_written};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use arks_index::sort_entries;
use arks_refs::RefTarget;
use first_checkout::{first_checkout, move_files};
use for_branches::{
    is_for_branches, refuse_merge_with_force, refuse_no_commit, refuse_path_options,
    refuse_without_paths,
};
pub(crate) use guess::{guess_config, guess_for_worktree};
use guess::{guess_for_checkout, guess_remote_branch};
use start_name::{branch_after_remote, upstream_of};
pub(crate) use start_name::{full_start, is_of_a_remote};
use std::collections::{HashMap, HashSet};
use std::fs;

/// Options shared by `checkout` and `switch` once parsed.
struct SwitchOpts {
    /// `switch`, which does not leave a merge that waits; `checkout` ends it.
    is_switch: bool,
    quiet: bool,
    force: bool,
    detach: bool,
    /// `-t` / `--track[=direct|inherit]` (`Some(None)` = direct), `--no-track` = `Some(Some("no"))`.
    track: Option<Option<String>>,
    guess: bool,
    /// `--ignore-other-worktrees`: take a branch another worktree has checked out.
    ignore_other_worktrees: bool,
    /// Without a start point the index and the work tree stay as they are, a
    /// conflict too: always for `switch`, for `checkout` only when `-b <new>`
    /// is all there is, without `--`.
    keeps_tree: bool,
    /// `--no-overwrite-ignore`.
    keeps_ignored: bool,
    /// `--discard-changes` without `-f`: an untracked file is not given up.
    keeps_untracked: bool,
}

fn switch_opts(p: &Parsed, force_key: &str) -> CliResult<SwitchOpts> {
    if let Some(style) = p.value("conflict")
        && !matches!(style.as_str(), "merge" | "diff3" | "zdiff3")
    {
        return Err(CliError::fatal(format!("unknown conflict style '{style}'")));
    }
    let track = match p.last("track") {
        None if p.flag("track") == Some(false) => Some(Some("no".to_string())),
        None => None,
        Some(v) => {
            if let Some(m) = &v
                && !matches!(m.as_str(), "direct" | "inherit")
            {
                return Err(CliError::Exit(
                    129,
                    "error: option `track' expects \"direct\" or \"inherit\"".to_string(),
                ));
            }
            Some(v)
        }
    };
    let quiet = p.on("quiet");
    if quiet {
        crate::util::set_quiet_from(&["-q".to_string()]);
    }
    Ok(SwitchOpts {
        is_switch: force_key != "force",
        quiet,
        force: p.on(force_key) || p.on("force"),
        detach: p.on("detach"),
        keeps_tree: force_key != "force" || (p.opts().count() == 1 && p.value("-b").is_some()),
        keeps_ignored: p.flag("overwrite-ignore") == Some(false),
        keeps_untracked: p.on("discard-changes") && !p.on("force"),
        track,
        guess: match p.flag("guess") {
            Some(guess) => guess,
            None => guess_config()?,
        },
        ignore_other_worktrees: p.on("ignore-other-worktrees"),
    })
}

/// Before HEAD and the tree move. The index stays locked until the guard goes.
fn may_leave(
    repo: &arks_repo::Repository,
    o: &SwitchOpts,
) -> CliResult<arks_index::IndexLockGuard> {
    if o.is_switch {
        operation::refuse_switch(repo)?;
    }
    let lock = crate::index_lock::keep(repo)?;
    if !o.force {
        operation::refuse_unmerged(repo)?;
    }
    Ok(lock)
}

/// The branch `@{-n}` names (n-th previous `checkout: moving from X to Y`).
pub(crate) fn previous_branch(repo: &arks_repo::Repository, n: usize) -> Option<String> {
    crate::reflog::read_entries(repo, "HEAD")
        .iter()
        .rev()
        .filter_map(|(_, _, msg)| {
            msg.strip_prefix("checkout: moving from ")
                .and_then(|r| r.split_once(" to "))
                .map(|(from, _)| from.to_string())
        })
        .nth(n - 1)
}

/// `-` / `@{-N}`: the previously checked-out branch name (or commit).
fn expand_previous(name: &str) -> CliResult<String> {
    let n = if name == "-" {
        1
    } else if let Some(n) = name
        .strip_prefix("@{-")
        .and_then(|r| r.strip_suffix('}'))
        .and_then(|n| n.parse::<usize>().ok())
    {
        n
    } else {
        return Ok(name.to_string());
    };
    let repo = open_repo()?;
    let spec = format!("@{{-{n}}}");
    match previous_branch(&repo, n) {
        Some(b)
            if repo.refs().resolve(&branch_ref(&b)).is_ok() || resolve_rev(&repo, &b).is_ok() =>
        {
            Ok(b)
        }
        _ => Err(CliError::fatal(format!("invalid reference: {spec}"))),
    }
}

/// Record `branch.<name>.remote` / `.merge` for `start` (a local or
/// remote-tracking branch) and return git's "set up to track" line.
pub(crate) fn set_upstream(
    repo: &arks_repo::Repository,
    name: &str,
    start: &str,
    mode: Option<&str>,
) -> CliResult<Option<String>> {
    let short = name.trim_start_matches("refs/heads/");
    if mode == Some("inherit") {
        let cfg = crate::util::settings(repo);
        let src = start.trim_start_matches("refs/heads/");
        let (Some(r), Some(m)) = (
            cfg.get(&format!("branch.{src}.remote")),
            cfg.get(&format!("branch.{src}.merge")),
        ) else {
            return Ok(None);
        };
        crate::cmd::config::set_upstream(short, &r, &m)?;
        let shown = if r == "." {
            m.trim_start_matches("refs/heads/").to_string()
        } else {
            format!("{r}/{}", m.trim_start_matches("refs/heads/"))
        };
        return Ok(Some(format!("branch '{short}' set up to track '{shown}'.")));
    }
    let (remote, merge, shown) = upstream_of(repo, start)?;
    crate::cmd::config::set_upstream(short, &remote, &merge)?;
    Ok(Some(format!("branch '{short}' set up to track '{shown}'.")))
}

/// `checkout -b/-B` and `switch -c/-C`: create (or reset) `name` at `start`
/// and switch to it.
fn create_and_switch(
    name: &str,
    start: Option<&str>,
    force_create: bool,
    o: &SwitchOpts,
) -> CliResult<()> {
    let mut repo = open_repo()?;
    let head = repo.head_oid().ok();
    let full = branch_ref(name);
    if start.is_none() && head.is_none() {
        if repo.refs().check_tables("HEAD").is_err() {
            return Err(CliError::fatal("You are on a branch yet to be born"));
        }
        let existed = repo.refs().resolve(&full).is_ok();
        if existed && !force_create {
            return Err(CliError::fatal(format!(
                "a branch named '{name}' already exists"
            )));
        }
        repo.refs_mut().set_symbolic("HEAD", &full)?;
        if !crate::util::quiet() {
            eprintln!("Switched to a new branch '{name}'");
        }
        return Ok(());
    }
    let oid = match start {
        Some(s) => crate::cmd::shared::peel_to_kind(
            &repo,
            &resolve_rev(&repo, s)?,
            crate::cmd::shared::ObjKind::Commit,
            s,
        )?,
        None => head.ok_or_else(|| CliError::Msg("HEAD has no commit".into()))?,
    };
    let existed = repo.refs().resolve(&full).is_ok();
    if existed && !force_create {
        return Err(CliError::fatal(format!(
            "a branch named '{name}' already exists"
        )));
    }
    // The ref of the start, while `HEAD` still names the old branch. What cannot be an upstream
    // is refused before the branch is there.
    let start_ref = full_start(&repo, start.unwrap_or("HEAD"));
    let is_direct = |mode: &Option<String>| mode.as_deref().is_none_or(|mode| mode == "direct");
    if o.track.as_ref().is_some_and(is_direct) {
        upstream_of(&repo, start.unwrap_or("HEAD"))?;
    }
    if o.is_switch {
        operation::refuse_switch(&repo)?;
    }
    if existed && !o.ignore_other_worktrees {
        refuse_branch_held_elsewhere(&repo, name, &full)?;
    }
    // Two-way switch first: refuse without moving refs when local changes conflict.
    let work = work_tree(&repo)?;
    let only_a_name = start.is_none() && o.keeps_tree;
    let lock = match only_a_name {
        true => None,
        false => Some(crate::index_lock::keep(&repo)?),
    };
    let carried = if only_a_name {
        Vec::new()
    } else if o.force {
        give_up_edits(&repo, &work, &oid, o)?;
        Vec::new()
    } else {
        operation::refuse_unmerged(&repo)?;
        move_files(&repo, &work, head.as_ref(), &oid, o.keeps_ignored)?
    };
    drop(lock);
    let from = crate::reflog::head_label(&repo);
    let old_tip = repo.refs().resolve(&full).ok();
    repo.refs_mut().update(&full, &oid, None)?;
    repo.refs_mut().set_symbolic("HEAD", &full)?;
    let start_label = start.unwrap_or("HEAD");
    let _ = crate::reflog::append_reflog(
        &repo,
        &full,
        old_tip.as_ref(),
        &oid,
        &format!("branch: Created from {start_label}"),
    );
    let _ = crate::reflog::append_reflog(
        &repo,
        "HEAD",
        head.as_ref(),
        &oid,
        &format!("checkout: moving from {from} to {name}"),
    );
    // Tracking: explicit `--track`, or a remote-tracking start point
    // (branch.autoSetupMerge default).
    let track_line = match &o.track {
        Some(Some(mode)) if mode == "no" => None,
        Some(mode) => set_upstream(&repo, name, &start_ref, mode.as_deref())?,
        None if is_of_a_remote(&repo, &start_ref) => set_upstream(&repo, name, &start_ref, None)?,
        None => None,
    };
    if !o.quiet {
        for l in &carried {
            println!("{l}");
        }
        if let Some(l) = track_line {
            println!("{l}");
        }
        if existed {
            eprintln!("Switched to and reset branch '{name}'");
        } else {
            eprintln!("Switched to a new branch '{name}'");
        }
    }
    operation::end(&repo, !o.quiet)
}

/// Restore paths for `checkout [<tree-ish>] [--] <pathspec>...`: from the tree, or from the
/// index.
fn checkout_paths(
    paths: &[String],
    source: Option<&str>,
    overlay: bool,
    unmerged: Unmerged,
    marked: bool,
) -> CliResult<()> {
    hook_points::checks_out_paths();
    let refs: Vec<&String> = paths.iter().collect();
    let staged = source.is_some();
    restore_paths_mode(&refs, staged, true, source, overlay, unmerged, marked)
}

fn pathspecs_from(p: &Parsed, mut paths: Vec<String>) -> CliResult<Vec<String>> {
    if let Some(f) = p.value("pathspec-from-file") {
        if !paths.is_empty() {
            return Err(CliError::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        paths = read_pathspec_file(&f, p.on("pathspec-file-nul"))?;
    } else if p.on("pathspec-file-nul") {
        return Err(CliError::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    Ok(paths)
}

pub fn cmd_checkout(args: &[String]) -> CliResult<()> {
    guess_config()?;
    hook_points::with_post_checkout(|| checkout_inner(args))
}

pub(crate) fn checkout_inner(args: &[String]) -> CliResult<()> {
    // Every option of `git checkout -h`; branch switching shares the two-way
    // switch with `switch`, path mode shares `restore`.
    // Cite: https://git-scm.com/docs/git-checkout
    let p = parse(
        "checkout",
        args,
        crate::cmd::porcelain_opts::CHECKOUT,
        Mode::default(),
    )?;
    let mut o = switch_opts(&p, "force")?;
    let unmerged = Unmerged::from_options(&p, o.force)?;
    let mut positional = p.args();
    let dashdash = args.iter().any(|a| a == "--");
    o.keeps_tree &= !dashdash;
    let from_file = p.value("pathspec-from-file").is_some();
    let picks_side = unmerged.picks_side();
    let repo = open_repo()?;
    let remote = guess_for_checkout(&repo, &p, &o, picks_side, dashdash)?;
    let mut for_branches = remote.is_some() || is_for_branches(&repo, &p, &o, picks_side)?;
    if p.on("pathspec-file-nul") && !from_file {
        // `pathspecs_from` refuses it.
        pathspecs_from(&p, Vec::new())?;
    }
    if dashdash && !for_branches {
        refuse_no_commit(&repo, &p)?;
    }
    if p.on("patch") {
        let mut a = vec!["-p".to_string()];
        a.extend(positional);
        a.push("--".to_string());
        a.extend(p.after_dashdash());
        return crate::cmd::interactive_patch::cmd_checkout_patch(&a);
    }
    let overlay = p.flag("overlay") != Some(false);
    let marked = p.on("ignore-skip-worktree-bits");
    if !for_branches && !from_file && p.after_dashdash().is_empty() {
        for_branches = dashdash;
        refuse_without_paths(&repo, &p, picks_side, dashdash)?;
    }
    if !for_branches && (dashdash || from_file || picks_side) {
        let known = positional
            .first()
            .is_some_and(|rev| resolve_rev(&repo, rev).is_ok());
        let names_tree = dashdash || known && (from_file || positional.len() > 1);
        let source = positional.first().filter(|_| names_tree);
        let source = source.map(|rev| expand_previous(rev)).transpose()?;
        let skip = usize::from(names_tree);
        let mut paths: Vec<String> = positional.iter().skip(skip).cloned().collect();
        paths.extend(p.after_dashdash());
        let paths = pathspecs_from(&p, paths)?;
        if paths.is_empty() {
            return Err(CliError::fatal("you must specify path(s) to restore"));
        }
        check_options(&p, source.is_some())?;
        return checkout_paths(&paths, source.as_deref(), overlay, unmerged, marked);
    }
    drop(repo);
    if let Some(remote) = remote {
        return create_and_switch(&positional[0], Some(&remote), false, &o);
    }
    if let Some(name) = p.value("orphan") {
        return checkout_orphan(&name, positional.first().map(String::as_str), &o);
    }
    let create = p
        .value("-b")
        .map(|n| (n, false))
        .or(p.value("-B").map(|n| (n, true)));
    if let Some((name, force_create)) = create {
        let start = positional.first().cloned();
        return create_and_switch(&name, start.as_deref(), force_create, &o);
    }
    if o.track.is_some() {
        // `checkout --track <remote>/<branch>` creates the local branch.
        let Some(start) = positional.first().cloned() else {
            return Err(CliError::fatal("--track needs a branch name"));
        };
        let short = branch_after_remote(&start)
            .ok_or_else(|| CliError::fatal("missing branch name; try -b"))?;
        return create_and_switch(short, Some(&start), false, &o);
    }
    if o.detach {
        return detach_to(positional.first().map(String::as_str), &o);
    }
    if positional.is_empty() {
        return stay_on_head(&o);
    }
    if positional[0] == "-" || positional[0].starts_with("@{-") {
        match expand_previous(&positional[0]) {
            Ok(name) => positional[0] = name,
            Err(_) => {
                return Err(CliError::Exit(
                    1,
                    format!(
                        "error: pathspec '{}' did not match any file(s) known to git",
                        positional[0]
                    ),
                ));
            }
        }
    }
    if positional.len() == 1 && positional[0] == "HEAD" {
        // `checkout [-f] HEAD`: stay on the current branch.
        return stay_on_head(&o);
    }
    // git-checkout: an argument that names no branch or commit but a path is a
    // pathspec (`checkout <path>` == `checkout -- <path>`).
    let repo = open_repo()?;
    let first = positional[0].clone();
    let is_rev =
        repo.refs().resolve(&branch_ref(&first)).is_ok() || resolve_rev(&repo, &first).is_ok();
    if !is_rev {
        crate::cmd::core::refuse_empty_pathspec(&first)?;
        let work = work_tree(&repo)?;
        let index = read_index(&repo)?;
        let tracked = crate::cmd::core::pathspec_rel(&work, &first).is_ok_and(|rel| {
            let below = format!("{rel}/");
            let hit = |path: &str| rel.is_empty() || path == rel || path.starts_with(&below);
            index.entries.iter().any(|e| hit(&e.path))
        });
        if tracked {
            check_options(&p, false)?;
            return checkout_paths(&positional, None, overlay, unmerged.counted(), marked);
        }
        return Err(CliError::Exit(
            1,
            format!("error: pathspec '{first}' did not match any file(s) known to git"),
        ));
    } else if positional.len() > 1 {
        check_options(&p, true)?;
        return checkout_paths(&positional[1..], Some(&first), overlay, unmerged, marked);
    }
    refuse_path_options(&p, picks_side, true)?;
    let is_branch = repo.refs().resolve(&branch_ref(&first)).is_ok();
    drop(repo);
    // A commit-ish that is not a branch name detaches HEAD (git-checkout).
    if !is_branch {
        return detach_to(Some(&first), &o);
    }
    switch_branch(&first, &o)
}

/// `checkout` with no branch: the files stay, unless there is no index yet. `-f` throws local
/// changes to tracked files away.
fn stay_on_head(o: &SwitchOpts) -> CliResult<()> {
    let repo = open_repo()?;
    let _lock = may_leave(&repo, o)?;
    if let Ok(head) = repo.head_oid() {
        let work = work_tree(&repo)?;
        if o.force {
            crate::cmd::working_tree::hard_reset_tree(&repo, &work, &head, Refusal::First)?;
        } else {
            first_checkout(&repo, &work, Some(&head), &head, false)?;
        }
    }
    operation::end(&repo, !o.quiet)
}

pub fn cmd_switch(args: &[String]) -> CliResult<()> {
    guess_config()?;
    hook_points::with_post_checkout(|| switch_inner(args))
}

fn switch_inner(args: &[String]) -> CliResult<()> {
    // Every option of `git switch -h`. Cite: https://git-scm.com/docs/git-switch
    let p = parse(
        "switch",
        args,
        crate::cmd::porcelain_opts::SWITCH,
        Mode::default(),
    )?;
    let o = switch_opts(&p, "discard-changes")?;
    let mut positional = p.args();
    positional.extend(p.after_dashdash());
    let is_known = |name: &String| {
        let repo = open_repo()?;
        CliResult::Ok(expand_previous(name).is_ok_and(|name| branch_or_rev(&repo, &name).is_ok()))
    };
    // A name that is unknown is told first.
    if positional.first().map_or(Ok(true), is_known)? {
        refuse_merge_with_force(&p)?;
    }
    if let Some(name) = p.value("orphan") {
        if !positional.is_empty() {
            return Err(CliError::fatal("'--orphan' cannot take <start-point>"));
        }
        return switch_orphan(&name);
    }
    let create = p
        .value("create")
        .map(|n| (n, false))
        .or(p.value("force-create").map(|n| (n, true)));
    if positional.len() > 1 {
        return Err(CliError::Exit(
            129,
            "usage: git switch [<options>] [<branch>]".into(),
        ));
    }
    if let Some((name, force_create)) = create {
        let start = positional.first().cloned();
        return create_and_switch(&name, start.as_deref(), force_create, &o);
    }
    let Some(first) = positional.first().cloned() else {
        if o.detach {
            return detach_to(None, &o);
        }
        return Err(CliError::fatal("missing branch or commit argument"));
    };
    let name = expand_previous(&first)?;
    if o.detach {
        return detach_to(Some(&name), &o);
    }
    let repo = open_repo()?;
    if o.track.is_some() {
        let short = branch_after_remote(&name)
            .ok_or_else(|| CliError::fatal("missing branch name; try -c"))?;
        drop(repo);
        return create_and_switch(short, Some(&name), false, &o);
    }
    if repo.refs().resolve(&branch_ref(&name)).is_ok() {
        drop(repo);
        return switch_branch(&name, &o);
    }
    if resolve_rev(&repo, &name).is_ok() {
        let kind = if repo.refs().resolve(&format!("refs/tags/{name}")).is_ok() {
            "tag"
        } else if repo.refs().resolve(&format!("refs/remotes/{name}")).is_ok() {
            "remote-tracking branch"
        } else {
            "commit"
        };
        return Err(CliError::fatal(format!(
            "a branch is expected, got {kind} '{name}'\nhint: If you want to detach HEAD at the commit, try again with the --detach option."
        )));
    }
    if o.guess
        && let Some(remote) = guess_remote_branch(&repo, &name, true)?
    {
        refuse_merge_with_force(&p)?;
        drop(repo);
        return create_and_switch(&name, Some(&remote), false, &o);
    }
    Err(CliError::fatal(format!("invalid reference: {name}")))
}

pub(crate) fn branch_ref(name: &str) -> String {
    if name.starts_with("refs/heads/") {
        name.to_string()
    } else {
        format!("refs/heads/{name}")
    }
}

/// Refuse to attach `HEAD` to a branch another worktree has checked out: two
/// checkouts of one branch leave the other one stale after a commit
/// (git-checkout: "fatal: '<name>' is already used by worktree at '<path>'").
pub(super) fn refuse_branch_held_elsewhere(
    repo: &arks_repo::Repository,
    name: &str,
    full: &str,
) -> CliResult<()> {
    // `HEAD` already is on this branch: nothing is taken from the other one.
    if matches!(repo.head_target(), Ok(RefTarget::Symbolic(s)) if s == full) {
        return Ok(());
    }
    match crate::cmd::worktree::branch_held_by_other_worktree(repo, full)? {
        Some(at) => Err(CliError::fatal(format!(
            "'{name}' is already used by worktree at '{}'",
            at.display()
        ))),
        None => Ok(()),
    }
}

/// The files of the commit `to`, whatever was edited: `-f` and `--discard-changes`.
fn give_up_edits(
    repo: &arks_repo::Repository,
    work: &std::path::Path,
    to: &arks_oid::Oid,
    o: &SwitchOpts,
) -> CliResult<()> {
    if o.keeps_untracked {
        crate::cmd::in_the_way::refuse_untracked(repo, work, to, o.keeps_ignored)?;
    }
    crate::cmd::working_tree::hard_reset_tree(repo, work, to, Refusal::First)
}

fn switch_branch(name: &str, o: &SwitchOpts) -> CliResult<()> {
    let mut repo = open_repo()?;
    let full = branch_ref(name);
    let oid = repo.refs().resolve(&full)?;
    if o.is_switch {
        operation::refuse_switch(&repo)?;
    }
    if !o.ignore_other_worktrees {
        refuse_branch_held_elsewhere(&repo, name, &full)?;
    }
    let _lock = crate::index_lock::keep(&repo)?;
    if !o.force {
        operation::refuse_unmerged(&repo)?;
    }
    // Same-commit switch (e.g. `branch topic` then `checkout topic`): update
    // HEAD only — skip worktree/index rewrite (git short-circuit class; M17).
    // Without an index the files still have to be written: unbundle/fetch can advance
    // `refs/heads/<name>` while HEAD already points there (G13 bundle→checkout).
    let same_oid = repo.head_oid().ok() == Some(oid);
    let index_populated = arks_index::Index::entry_count_path(&repo.index_path())
        .map(|n| n > 0)
        .unwrap_or(false);
    // TOCTOU-003 (M19 Cx-2): refuse checkouts that would overwrite local edits — now
    // per path via the two-way switch (git semantics: non-conflicting changes carry over).
    let mut carried = Vec::new();
    if o.force {
        let work = work_tree(&repo)?;
        give_up_edits(&repo, &work, &oid, o)?;
    } else if !(same_oid && index_populated) {
        let work = work_tree(&repo)?;
        let head = repo.head_oid().ok();
        if !first_checkout(&repo, &work, head.as_ref(), &oid, o.keeps_ignored)? {
            carried = crate::cmd::switch_tree::two_way_switch(&repo, &work, head.as_ref(), &oid)?;
        }
    }
    let was_current = matches!(repo.head_target(), Ok(RefTarget::Symbolic(ref s)) if *s == full);
    let from = crate::reflog::head_label(&repo);
    let old_head = repo.head_oid().ok();
    repo.refs_mut().set_symbolic("HEAD", &full)?;
    let _ = crate::reflog::append_reflog(
        &repo,
        "HEAD",
        old_head.as_ref(),
        &oid,
        &format!("checkout: moving from {from} to {name}"),
    );
    for l in carried.iter().filter(|_| !crate::util::quiet()) {
        println!("{l}");
    }
    if was_current {
        if !crate::util::quiet() {
            eprintln!("Already on '{name}'");
        }
    } else {
        if !crate::util::quiet() {
            eprintln!("Switched to branch '{name}'");
        }
    }
    operation::end(&repo, !o.quiet)
}

/// `checkout --detach <rev>` / `switch --detach <rev>` with a two-way switch.
fn detach_to(rev: Option<&str>, o: &SwitchOpts) -> CliResult<()> {
    let keeps_tree = rev.is_none() && o.keeps_tree;
    let rev = rev.unwrap_or("HEAD");
    let mut repo = open_repo()?;
    let oid = crate::cmd::shared::peel_to_kind(
        &repo,
        &branch_or_rev(&repo, rev)?,
        crate::cmd::shared::ObjKind::Commit,
        rev,
    )?;
    let head = repo.head_oid().ok();
    let _lock = if keeps_tree {
        operation::refuse_switch(&repo)?;
        None
    } else {
        Some(may_leave(&repo, o)?)
    };
    // The two-way switch also reports carried local changes for a same-commit detach.
    let work = work_tree(&repo)?;
    let carried = if keeps_tree {
        Vec::new()
    } else if o.force {
        give_up_edits(&repo, &work, &oid, o)?;
        Vec::new()
    } else {
        move_files(&repo, &work, head.as_ref(), &oid, o.keeps_ignored)?
    };
    let from = crate::reflog::head_label(&repo);
    repo.refs_mut().update("HEAD", &oid, None)?;
    let _ = crate::reflog::append_reflog(
        &repo,
        "HEAD",
        head.as_ref(),
        &oid,
        &format!("checkout: moving from {from} to {rev}"),
    );
    for l in carried.iter().filter(|_| !crate::util::quiet()) {
        println!("{l}");
    }
    let subject = crate::cmd::log_format::read_commit(&repo, &oid)
        .map(|c| c.subject().to_string())
        .unwrap_or_default();
    if !crate::util::quiet() {
        eprintln!("HEAD is now at {} {subject}", &oid.to_hex()[..7]);
    }
    operation::end(&repo, !o.quiet)
}

/// git-restore core (also `checkout -- <path>`): copy `<pathspec>` matches
/// from the source (`--source`, else HEAD for `--staged`, else the index)
/// into the index and/or working tree; `overlay` (git-checkout default) never removes paths
/// missing from the source. Files marked with `--skip-worktree` are taken too with `marked`.
pub(crate) fn restore_paths_mode(
    paths: &[&String],
    staged: bool,
    worktree: bool,
    source: Option<&str>,
    overlay: bool,
    how: Unmerged,
    marked: bool,
) -> CliResult<()> {
    for p in paths {
        crate::cmd::core::refuse_empty_pathspec(p)?;
    }
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    let _lock = crate::index_lock::hold(&repo)?;
    let mut index = read_index(&repo)?;
    crate::cmd::marked::look_at_present_files(&repo, &work, &mut index.entries);
    let idx_map: HashMap<String, (arks_oid::Oid, u32)> = index
        .entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), (e.oid, e.mode)))
        .collect();
    let mut src_map: HashMap<String, (arks_oid::Oid, u32)> = if source.is_some() || staged {
        let tree = crate::cmd::restore_source::tree_of(&repo, source)?;
        crate::cmd::switch_tree::commit_files(&repo, &tree)?
            .into_iter()
            .map(|(k, f)| (k, (f.oid, f.mode)))
            .collect()
    } else {
        idx_map.clone()
    };
    let tree = (source.is_some() || staged).then_some(&src_map);
    let unmerged = UnmergedPaths::of(&index, tree, overlay);
    let left_alone = match marked {
        true => HashSet::new(),
        false => super::restore_paths::left_alone(&index, tree),
    };
    let mut matched: Vec<String> = Vec::new();
    for p in paths {
        let rel = crate::cmd::core::pathspec_rel(&work, p)?;
        let prefix = format!("{rel}/");
        let hit = |k: &String| {
            (rel.is_empty() || *k == rel || k.starts_with(&prefix)) && !left_alone.contains(k)
        };
        let before = matched.len();
        let known = src_map.keys().chain(unmerged.paths());
        matched.extend(known.filter(|k| hit(k)).cloned());
        let dest_known: Vec<String> = if overlay {
            Vec::new()
        } else if staged {
            idx_map.keys().filter(|k| hit(k)).cloned().collect()
        } else {
            // Work-tree restore from a tree also drops tracked paths absent there.
            idx_map
                .keys()
                .filter(|k| source.is_some() && hit(k))
                .cloned()
                .collect()
        };
        matched.extend(dest_known);
        if matched.len() == before {
            return Err(CliError::Exit(
                1,
                format!("error: pathspec '{p}' did not match any file(s) known to git"),
            ));
        }
    }
    matched.sort();
    matched.dedup();
    let to_index = staged.then_some(&mut index);
    unmerged.settle(&repo, how, overlay, &mut matched, &mut src_map, to_index)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let symlinks_enabled = arks_config::ConfigSet::load(Some(repo.common_dir()))
        .get_bool("core.symlinks")
        .unwrap_or(true);
    let mut written = Vec::new();
    for rel in matched {
        let abs = work.join(&rel);
        match src_map.get(&rel) {
            Some((oid, mode)) => {
                if worktree && *mode == 0o160000 {
                    crate::cmd::switch_tree::verify_no_symlink_ancestors(&work, &rel)?;
                    crate::cmd::submodule_state::write_gitlink_dir(&abs, oid, true, true)?;
                } else if worktree {
                    let blob = repo.get_object(oid)?;
                    if let Some(parent) = abs.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    if *mode == 0o120000 {
                        if let Ok(meta) = fs::symlink_metadata(&abs) {
                            if meta.file_type().is_dir() {
                                fs::remove_dir_all(&abs)?;
                            } else {
                                fs::remove_file(&abs)?;
                            }
                        }
                        if symlinks_enabled {
                            #[cfg(unix)]
                            {
                                let target = String::from_utf8_lossy(&blob.payload).into_owned();
                                std::os::unix::fs::symlink(target, &abs)?;
                            }
                            #[cfg(windows)]
                            {
                                let target = String::from_utf8_lossy(&blob.payload).into_owned();
                                match std::os::windows::fs::symlink_file(&target, &abs) {
                                    Ok(()) => {}
                                    Err(e)
                                        if e.kind() == std::io::ErrorKind::PermissionDenied
                                            || e.raw_os_error() == Some(1314) =>
                                    {
                                        fs::write(&abs, &blob.payload)?;
                                    }
                                    Err(e) => return Err(e.into()),
                                }
                            }
                        } else {
                            fs::write(&abs, &blob.payload)?;
                        }
                    } else {
                        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
                            fs::remove_file(&abs)?;
                        }
                        let payload =
                            arks_remote::smudge_worktree_blob(&repo, &work, &rel, &blob.payload)?;
                        let payload =
                            eol_cfg.normalize_checkout(&work, repo.common_dir(), &rel, &payload);
                        fs::write(&abs, payload.as_ref())?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let perm = if *mode == 0o100755 { 0o755 } else { 0o644 };
                            fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
                        }
                    }
                    if !staged && idx_map.get(&rel) != Some(&(*oid, *mode)) {
                        written.push(entry_of_written(&work, &rel, *oid, *mode)?);
                    }
                }
                if staged && !super::restore_paths::has_entry(&index, &rel, oid, *mode) {
                    // The size is a hint; a submodule has no object here.
                    let size = repo.get_object(oid).map_or(0, |o| o.payload.len());
                    index.entries.retain(|e| e.path != rel);
                    let size = size.min(u32::MAX as usize) as u32;
                    index
                        .entries
                        .push(entry_without_times(&rel, *oid, *mode, size));
                }
            }
            None => {
                if worktree && idx_map.get(&rel).is_some_and(|(_, m)| *m == 0o160000) {
                    crate::cmd::submodule_state::restore_without(&work, &rel, src_map.keys());
                } else if worktree && (abs.is_file() || abs.is_symlink()) {
                    fs::remove_file(&abs)?;
                    crate::cmd::start_directory::remove_empty_parents(&work, &abs);
                }
                if staged {
                    index.entries.retain(|e| e.path != rel);
                }
            }
        }
    }
    let refreshed = record_written(&mut index.entries, written);
    if staged || refreshed {
        sort_entries(&mut index.entries);
        write_index(&repo, &index)?;
    }
    Ok(())
}
