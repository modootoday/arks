//! Bisect start (with custom terms, --no-checkout, --first-parent) / bad /
//! good / new / old / <term> / terms / reset / run (first-parent walk).
//!
//! Cite: <https://git-scm.com/docs/git-bisect/2.39.0>
//! `run <cmd>`: exit 0 → good; 1–127 (except 125) → bad; 125 → skip (not claimed); ≥128 → abort.

use crate::cmd::replay::{read_commit, resolve_commit};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
pub fn cmd_bisect(args: &[String]) -> CliResult<()> {
    open_repo()?;
    let sub = args
        .first()
        .ok_or_else(|| CliError::Usage("bisect start|bad|good|reset|run".into()))?;
    if sub == "start" {
        return bisect_start_opts(&args[1..]);
    }
    if sub == "terms" {
        return bisect_terms(&args[1..]);
    }
    // `run` takes a shell command that may start with `-`; allow after the verb.
    if sub.as_str() != "run" && args.iter().any(|a| a.starts_with('-')) {
        return Err(CliError::NotImplemented(
            "bisect options are not claimed".into(),
        ));
    }
    // Custom terms (`--term-new` / `--term-old`) name the bad / good marks.
    let (term_bad, term_good) = {
        let repo = open_repo()?;
        read_terms(&bisect_dir(&repo))
    };
    let kind = if *sub == term_bad || sub == "new" {
        Some("bad")
    } else if *sub == term_good || sub == "old" {
        Some("good")
    } else {
        None
    };
    if let Some(k) = kind {
        return bisect_mark(k, &args[1..]);
    }
    match sub.as_str() {
        "bad" => bisect_mark("bad", &args[1..]),
        "good" => bisect_mark("good", &args[1..]),
        "skip" => bisect_skip(&args[1..]),
        "reset" => bisect_reset(&args[1..]),
        "run" => bisect_run(&args[1..]),
        "log" if !bisect_dir(&open_repo()?).is_dir() => {
            Err(CliError::Msg("We are not bisecting.".into()))
        }
        other => Err(CliError::NotImplemented(format!(
            "bisect {other} is not claimed (Sy-5: start/bad/good/skip/reset/run; visualize N/A)"
        ))),
    }
}

/// `start [--term-{new,bad}=<t>] [--term-{old,good}=<t>] [--no-checkout]
/// [--first-parent] [<bad> [<good>...]] [-- <pathspec>...]` (this engine always walks first
/// parents and keeps the work tree when `--no-checkout` is given).
fn bisect_start_opts(args: &[String]) -> CliResult<()> {
    use crate::cmd::opt_parse::{Mode, parse};
    let p = parse(
        "bisect start",
        args,
        crate::cmd::porcelain_opts::BISECT__START,
        Mode::default(),
    )?;
    let pathspecs: Vec<String> = p.after_dashdash().to_vec();
    let new = p.value("term-new").or_else(|| p.value("term-bad"));
    let old = p.value("term-old").or_else(|| p.value("term-good"));
    for t in [&new, &old].into_iter().flatten() {
        if matches!(
            t.as_str(),
            "help"
                | "start"
                | "skip"
                | "next"
                | "reset"
                | "visualize"
                | "view"
                | "replay"
                | "log"
                | "run"
                | "terms"
        ) {
            return Err(CliError::Exit(
                1,
                format!("error: can't use the builtin command '{t}' as a term"),
            ));
        }
    }
    let pos = p.args();
    let terms = (new, old, p.on("no-checkout"));
    bisect_start_with(&pos, terms, &pathspecs)
}

fn read_terms(dir: &Path) -> (String, String) {
    let text = fs::read_to_string(dir.join("terms")).unwrap_or_default();
    let mut l = text.lines();
    (
        l.next().unwrap_or("bad").to_string(),
        l.next().unwrap_or("good").to_string(),
    )
}

/// `terms [--term-good | --term-bad]`.
fn bisect_terms(args: &[String]) -> CliResult<()> {
    use crate::cmd::opt_parse::{Mode, parse};
    let p = parse(
        "bisect terms",
        args,
        crate::cmd::porcelain_opts::BISECT__TERMS,
        Mode::default(),
    )?;
    let repo = open_repo()?;
    let dir = bisect_dir(&repo);
    if !dir.is_dir() {
        return Err(CliError::Exit(1, "error: no terms defined".into()));
    }
    let (bad, good) = read_terms(&dir);
    if p.on("term-good") || p.on("term-old") {
        println!("{good}");
    } else if p.on("term-bad") || p.on("term-new") {
        println!("{bad}");
    } else {
        println!("Your current terms are {good} for the old state\nand {bad} for the new state.");
    }
    Ok(())
}

fn canonical_bisect_dir(repo: &Repository) -> PathBuf {
    repo.git_dir().join("arks").join("state").join("bisect")
}

fn legacy_bisect_dir(repo: &Repository) -> PathBuf {
    repo.git_dir().join("arks-bisect")
}

fn bisect_dir(repo: &Repository) -> PathBuf {
    let canonical = canonical_bisect_dir(repo);
    if canonical.exists() {
        return canonical;
    }
    let legacy = legacy_bisect_dir(repo);
    if legacy.exists() {
        return legacy;
    }
    canonical
}

fn bisect_start_with(
    args: &[String],
    terms: (Option<String>, Option<String>, bool),
    pathspecs: &[String],
) -> CliResult<()> {
    let mut repo = open_repo()?;
    let dir = bisect_dir(&repo);
    // The commits are looked up first: an unknown one leaves the bisect as it is.
    let revs = args
        .iter()
        .map(|rev| resolve_commit(&repo, rev).map(|oid| oid.to_hex()))
        .collect::<CliResult<Vec<String>>>()?;
    let args = &revs[..];
    // BISECT-001: as in Git, a start during a bisect begins again from where
    // that one was started.
    if let Some(from) = started_from(&repo) {
        if !terms.2 && !dir.join("no-checkout").exists() {
            go_back(&mut repo, &from).map_err(|e| {
                let name = from.trim_start_matches("refs/heads/");
                CliError::Exit(
                    1,
                    format!(
                        "{}\nerror: checking out '{name}' failed. Try 'git bisect start <valid-branch>'.",
                        printed(&e)
                    ),
                )
            })?;
        }
        clear_state(&mut repo, &dir)?;
    }
    let dir = canonical_bisect_dir(&repo);
    // A start that fails (unknown revision, good not an ancestor of bad, a
    // checkout that would overwrite local changes) leaves no bisect behind,
    // as git-bisect(1) cleans its state: HEAD has not moved at that point.
    let started = bisect_start_state(&mut repo, &dir, args, terms, pathspecs);
    if started.is_err() {
        let _ = clear_state(&mut repo, &dir);
    }
    started
}

fn bisect_start_state(
    repo: &mut Repository,
    dir: &Path,
    args: &[String],
    terms: (Option<String>, Option<String>, bool),
    pathspecs: &[String],
) -> CliResult<()> {
    fs::create_dir_all(dir)?;
    fs::write(
        dir.join("terms"),
        format!(
            "{}\n{}\n",
            terms.0.unwrap_or_else(|| "bad".into()),
            terms.1.unwrap_or_else(|| "good".into())
        ),
    )?;
    if terms.2 {
        fs::write(dir.join("no-checkout"), "")?;
    }
    if !pathspecs.is_empty() {
        fs::write(dir.join("paths"), format!("{}\n", pathspecs.join("\n")))?;
    }
    match repo.head_target()? {
        RefTarget::Symbolic(name) => fs::write(dir.join("start"), format!("{name}\n"))?,
        RefTarget::Direct(oid) => fs::write(dir.join("start"), format!("{}\n", oid.to_hex()))?,
    }
    let mut bad_oid: Option<Oid> = None;
    if let Some(bad) = args.first() {
        let oid = resolve_commit(repo, bad)?;
        fs::write(dir.join("bad"), format!("{}\n", oid.to_hex()))?;
        record_ref(repo, "bad", &oid)?;
        bad_oid = Some(oid);
    }
    if args.len() >= 2 {
        let mut good_oids = Vec::new();
        for g in &args[1..] {
            let oid = resolve_commit(repo, g)?;
            record_ref(repo, "good", &oid)?;
            good_oids.push(oid);
        }
        // Choose the closest (shortest range to bad) good commit when multiple are given.
        let best_good = if let Some(b) = bad_oid {
            good_oids
                .iter()
                .copied()
                .min_by_key(|&g| {
                    first_parent_range(repo, g, b)
                        .map(|v| v.len())
                        .unwrap_or(usize::MAX)
                })
                .unwrap_or(good_oids[0])
        } else {
            good_oids[0]
        };
        fs::write(dir.join("good"), format!("{}\n", best_good.to_hex()))?;
    }
    bisect_step(repo)
}

fn bisect_mark(kind: &str, args: &[String]) -> CliResult<()> {
    if args.len() > 1 {
        return Err(CliError::Usage(format!("bisect {kind} [<rev>]")));
    }
    let mut repo = open_repo()?;
    let dir = bisect_dir(&repo);
    if !dir.is_dir() {
        return Err(CliError::Msg("bisect is not started".into()));
    }
    let oid = match args.first() {
        Some(rev) => resolve_commit(&repo, rev)?,
        None => {
            let oid = repo.head_oid()?;
            let _ = read_commit(&repo, &oid)?;
            oid
        }
    };
    fs::write(dir.join(kind), format!("{}\n", oid.to_hex()))?;
    record_ref(&mut repo, kind, &oid)?;
    bisect_step(&mut repo)
}

fn bisect_skip(args: &[String]) -> CliResult<()> {
    let mut repo = open_repo()?;
    let dir = bisect_dir(&repo);
    if !dir.is_dir() {
        return Err(CliError::Msg("bisect is not started".into()));
    }
    let mut to_skip = Vec::new();
    if args.is_empty() {
        let oid = repo.head_oid()?;
        let _ = read_commit(&repo, &oid)?;
        to_skip.push(oid);
    } else {
        for rev in args {
            to_skip.push(resolve_commit(&repo, rev)?);
        }
    }
    let mut skipped = read_skipped(&dir);
    for oid in to_skip {
        if !skipped.contains(&oid) {
            skipped.push(oid);
        }
        record_ref(&mut repo, "skip", &oid)?;
    }
    let text: String = skipped
        .iter()
        .map(|o| format!("{}\n", o.to_hex()))
        .collect();
    fs::write(dir.join("skipped"), text)?;
    bisect_step(&mut repo)
}

fn read_skipped(dir: &Path) -> Vec<Oid> {
    fs::read_to_string(dir.join("skipped"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| Oid::from_hex(l.trim()).ok())
        .collect()
}

fn read_pathspecs(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("paths"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn commit_touches_pathspecs(repo: &Repository, oid: &Oid, pathspecs: &[String]) -> bool {
    if pathspecs.is_empty() {
        return true;
    }
    let Ok(commit) = read_commit(repo, oid) else {
        return true;
    };
    let Ok(cur) = crate::cmd::shared::tree_blob_map(repo, &commit.tree) else {
        return true;
    };
    let parent_map = commit
        .parents
        .first()
        .and_then(|p| read_commit(repo, p).ok())
        .and_then(|pc| crate::cmd::shared::tree_blob_map(repo, &pc.tree).ok())
        .unwrap_or_default();
    for ps in pathspecs {
        let prefix = ps.trim_end_matches('/');
        for (k, v) in &cur {
            if (k == prefix || k.starts_with(&format!("{prefix}/"))) && parent_map.get(k) != Some(v)
            {
                return true;
            }
        }
        for k in parent_map.keys() {
            if (k == prefix || k.starts_with(&format!("{prefix}/"))) && !cur.contains_key(k) {
                return true;
            }
        }
    }
    false
}

fn bisect_reset(args: &[String]) -> CliResult<()> {
    if args.len() > 1 {
        return Err(CliError::Usage("bisect reset [<commit>]".into()));
    }
    let mut repo = open_repo()?;
    let dir = bisect_dir(&repo);
    if !dir.is_dir() {
        println!("We are not bisecting.");
        return Ok(());
    }
    let target_spec = if let Some(explicit) = args.first() {
        let branch_ref = format!("refs/heads/{explicit}");
        if repo.refs().resolve(&branch_ref).is_ok() {
            branch_ref
        } else {
            resolve_commit(&repo, explicit)?.to_hex()
        }
    } else {
        fs::read_to_string(dir.join("start"))?.trim().to_string()
    };
    let start = target_spec.as_str();
    if !dir.join("no-checkout").exists() {
        go_back(&mut repo, start).map_err(|e| {
            let name = start.trim_start_matches("refs/heads/");
            CliError::Exit(
                1,
                format!(
                    "{}\nerror: could not check out original HEAD '{name}'. Try 'git bisect reset <commit>'.",
                    printed(&e)
                ),
            )
        })?;
    }
    clear_state(&mut repo, &dir)
}

/// An error as it is printed.
fn printed(e: &CliError) -> String {
    match e {
        CliError::Exit(_, message) => message.clone(),
        other => format!("error: {other}"),
    }
}

/// The branch ref or the commit that the bisect in this worktree goes back to,
/// also of one that Git began.
fn started_from(repo: &Repository) -> Option<String> {
    if let Ok(start) = fs::read_to_string(bisect_dir(repo).join("start")) {
        return Some(start.trim().to_string());
    }
    // Git keeps the short name of the branch, or a commit.
    let name = fs::read_to_string(repo.git_dir().join("BISECT_START")).ok()?;
    let branch = format!("refs/heads/{}", name.trim());
    if repo.refs().resolve(&branch).is_ok() {
        Some(branch)
    } else {
        Some(name.trim().to_string())
    }
}

/// Remove `refs/bisect/*`, `BISECT_HEAD` and the state directory, and the
/// `BISECT_*` files of a bisect that Git began.
fn clear_state(repo: &mut Repository, dir: &Path) -> CliResult<()> {
    for (name, oid) in repo.refs().list_refs("refs/bisect/")? {
        let _ = repo.refs_mut().delete(&name, Some(&oid));
    }
    if let Ok(oid) = repo.refs().resolve("BISECT_HEAD") {
        let _ = repo.refs_mut().delete("BISECT_HEAD", Some(&oid));
    }
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    for entry in fs::read_dir(repo.git_dir())?.flatten() {
        if entry.file_name().to_string_lossy().starts_with("BISECT_") {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Switch to `start`, a branch ref or a commit, with local changes carried
/// over, and report it as Git does. A refused switch changes nothing.
fn go_back(repo: &mut Repository, start: &str) -> CliResult<()> {
    let target = if start.starts_with("refs/") {
        repo.refs().resolve(start)?
    } else {
        Oid::from_hex(start)?
    };
    let before = repo.head_target()?;
    let at = repo.head_oid().ok();
    let describe = |repo: &Repository, oid: &Oid| {
        let subject = read_commit(repo, oid)
            .map(|c| crate::cmd::log_format::subject_line(&c.message))
            .unwrap_or_default();
        format!("{} {subject}", crate::cmd::shared::abbrev_hex(repo, oid, 7))
    };
    switch_tree_keeping_local_edits(repo, &target)?;
    let name = start.trim_start_matches("refs/heads/");
    if start.starts_with("refs/") {
        repo.refs_mut().set_symbolic("HEAD", start)?;
    } else {
        repo.refs_mut().update("HEAD", &target, None)?;
    }
    if matches!(&before, RefTarget::Symbolic(b) if b == start) {
        eprintln!("Already on '{name}'");
        return Ok(());
    }
    if let (RefTarget::Direct(_), Some(at)) = (&before, at)
        && at != target
    {
        eprintln!("Previous HEAD position was {}", describe(repo, &at));
    }
    if start.starts_with("refs/") {
        eprintln!("Switched to branch '{name}'");
    } else {
        eprintln!("HEAD is now at {}", describe(repo, &target));
    }
    Ok(())
}

/// Roughly how many more tests a range of `all` candidates needs.
fn estimate_steps(all: usize) -> usize {
    if all < 3 {
        return 0;
    }
    let n = usize::BITS as usize - 1 - all.leading_zeros() as usize;
    let e = 1usize << n;
    let x = all - e;
    if e < 3 * x { n } else { n - 1 }
}

fn bisect_step(repo: &mut Repository) -> CliResult<()> {
    let dir = bisect_dir(repo);
    let bad = read_oid_file(&dir.join("bad"))?;
    let good = read_oid_file(&dir.join("good"))?;
    let (term_bad, _) = read_terms(&dir);
    let (bad, good) = match (bad, good) {
        (Some(bad), Some(good)) => (bad, good),
        (None, None) => {
            println!("status: waiting for both good and bad commits");
            return Ok(());
        }
        (Some(_), None) => {
            println!("status: waiting for good commit(s), bad commit known");
            return Ok(());
        }
        (None, Some(_)) => {
            println!("status: waiting for bad commit, 1 good commit known");
            return Ok(());
        }
    };
    let full_list = first_parent_range(repo, good, bad)?;
    if full_list.is_empty() {
        return Err(CliError::Msg("bisect range is empty".into()));
    }
    let pathspecs = read_pathspecs(&dir);
    let filtered: Vec<Oid> = if pathspecs.is_empty() {
        full_list.clone()
    } else {
        let f: Vec<Oid> = full_list
            .iter()
            .copied()
            .filter(|o| commit_touches_pathspecs(repo, o, &pathspecs))
            .collect();
        if f.is_empty() { full_list.clone() } else { f }
    };
    let skipped = read_skipped(&dir);
    let list: Vec<Oid> = filtered
        .iter()
        .copied()
        .filter(|o| !skipped.contains(o))
        .collect();
    if list.is_empty() {
        println!("There are only 'skip'ped commits left to test.");
        println!("The first {term_bad} commit could be any of:");
        for o in &filtered {
            println!("{}", o.to_hex());
        }
        return Ok(());
    }
    let all = list.len();
    if all == 1 {
        println!("{} is the first {term_bad} commit", list[0].to_hex());
        use std::io::Write;
        std::io::stdout().flush()?;
        return crate::cmd::cmd_show(&["--stat".to_string(), list[0].to_hex()]);
    }
    // The commit to test: `all / 2` commits of the range below it (observed
    // on stock git for linear ranges; three candidates test the middle one).
    let weight = if all == 3 { 2 } else { all / 2 };
    let pick = list[weight - 1];
    let left = all - weight - 1;
    let steps = estimate_steps(all);
    println!(
        "Bisecting: {left} revision{} left to test after this (roughly {steps} step{})",
        if left == 1 { "" } else { "s" },
        if steps == 1 { "" } else { "s" }
    );
    detach_at(repo, &pick)?;
    let subj = read_commit(repo, &pick)
        .map(|c| crate::cmd::log_format::subject_line(&c.message))
        .unwrap_or_default();
    println!("[{}] {subj}", pick.to_hex());
    Ok(())
}

/// git's refs for marked commits: `refs/bisect/bad`, `refs/bisect/good-<oid>`, `refs/bisect/skip-<oid>`.
fn record_ref(repo: &mut Repository, kind: &str, oid: &Oid) -> CliResult<()> {
    let name = if kind == "bad" {
        "refs/bisect/bad".to_string()
    } else if kind == "skip" {
        format!("refs/bisect/skip-{}", oid.to_hex())
    } else {
        format!("refs/bisect/good-{}", oid.to_hex())
    };
    let old = repo.refs().resolve(&name).ok();
    repo.refs_mut().update(&name, oid, old.as_ref())?;
    Ok(())
}

/// M16 Sy-5 + P1: `bisect run <cmd> [args...]` — drive good/bad/skip(125) from command exit status.
fn bisect_run(args: &[String]) -> CliResult<()> {
    if args.is_empty() {
        return Err(CliError::Usage("bisect run <cmd> [<args>...]".into()));
    }
    let repo = open_repo()?;
    let dir = bisect_dir(&repo);
    if !dir.is_dir() {
        return Err(CliError::Msg("bisect is not started".into()));
    }
    drop(repo);
    loop {
        {
            let repo = open_repo()?;
            let dir = bisect_dir(&repo);
            let bad = read_oid_file(&dir.join("bad"))?;
            let good = read_oid_file(&dir.join("good"))?;
            let (bad, good) = match (bad, good) {
                (Some(b), Some(g)) => (b, g),
                _ => {
                    return Err(CliError::Msg(
                        "bisect run: need both good and bad marked".into(),
                    ));
                }
            };
            let skipped = read_skipped(&dir);
            let list: Vec<Oid> = first_parent_range(&repo, good, bad)?
                .into_iter()
                .filter(|o| !skipped.contains(o))
                .collect();
            if list.len() <= 1 {
                if let Some(first) = list.first() {
                    println!("{} is the first bad commit", first.to_hex());
                }
                return Ok(());
            }
        }
        let status = run_bisect_command(args)
            .map_err(|e| CliError::Msg(format!("bisect run: failed to spawn {}: {e}", args[0])))?;
        let code = status.code().unwrap_or(128);
        if code == 0 {
            bisect_mark("good", &[])?;
        } else if code == 125 {
            bisect_skip(&[])?;
        } else if (1..128).contains(&code) {
            bisect_mark("bad", &[])?;
        } else {
            return Err(CliError::Msg(format!(
                "bisect run: command aborted with status {code}"
            )));
        }
        // Re-check termination after mark/skip.
        let repo = open_repo()?;
        let dir = bisect_dir(&repo);
        let bad = read_oid_file(&dir.join("bad"))?.unwrap();
        let good = read_oid_file(&dir.join("good"))?.unwrap();
        let skipped = read_skipped(&dir);
        let list: Vec<Oid> = first_parent_range(&repo, good, bad)?
            .into_iter()
            .filter(|o| !skipped.contains(o))
            .collect();
        if list.len() <= 1 {
            if let Some(first) = list.first() {
                println!("{} is the first bad commit", first.to_hex());
            }
            return Ok(());
        }
    }
}

fn first_parent_range(repo: &Repository, good: Oid, bad: Oid) -> CliResult<Vec<Oid>> {
    if good == bad {
        let (b, g) = read_terms(&bisect_dir(repo));
        return Err(CliError::Exit(
            1,
            format!("{} was both {g} and {b}", bad.to_hex()),
        ));
    }
    let mut newest = Vec::new();
    let mut oid = bad;
    loop {
        if oid == good {
            break;
        }
        newest.push(oid);
        let commit = read_commit(repo, &oid)?;
        match commit.parents.first() {
            Some(parent) => oid = *parent,
            None => {
                return Err(CliError::Msg(
                    "good is not a first-parent ancestor of bad".into(),
                ));
            }
        }
    }
    newest.reverse();
    Ok(newest)
}

fn detach_at(repo: &mut Repository, oid: &Oid) -> CliResult<()> {
    if bisect_dir(repo).join("no-checkout").exists() {
        // --no-checkout: record the commit to test without touching HEAD.
        repo.refs_mut().update("BISECT_HEAD", oid, None)?;
        return Ok(());
    }
    switch_tree_keeping_local_edits(repo, oid)?;
    repo.refs_mut().update("HEAD", oid, None)?;
    Ok(())
}

/// Move the index and working tree from `HEAD` to `oid` the way a branch
/// switch does: local changes are carried over, and the move is refused before
/// anything changes when it would overwrite one (#997; git-bisect(1) checks
/// out each candidate with `git checkout`). Call before `HEAD` is moved.
fn switch_tree_keeping_local_edits(repo: &Repository, oid: &Oid) -> CliResult<()> {
    let work = work_tree(repo)?;
    match repo.head_oid().ok() {
        Some(head) => {
            let _lock =
                crate::index_lock::hold(repo).map_err(|e| CliError::Exit(1, e.to_string()))?;
            crate::cmd::switch_tree::two_way_switch(repo, &work, Some(&head), oid)?;
        }
        None => arks_remote::checkout_commit(repo, &work, oid)?,
    }
    Ok(())
}

fn read_oid_file(path: &Path) -> CliResult<Option<Oid>> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(Oid::from_hex(text)?))
}

fn run_bisect_command(args: &[String]) -> std::io::Result<std::process::ExitStatus> {
    arks_index::forget_seen_indexes();
    let prog = &args[0];
    if cfg!(windows) && matches!(prog.as_str(), "sh" | "sh.exe" | "/bin/sh") {
        return crate::cmd::hooks::shell_command().args(&args[1..]).status();
    }
    let mut cmd = Command::new(prog);
    cmd.args(&args[1..]);
    crate::util::export_named_repository(&mut cmd);
    crate::cmd::hooks::apply_windows_shell_path(&mut cmd);
    match cmd.status() {
        Ok(st) => Ok(st),
        #[cfg(windows)]
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !prog.contains('/')
                && !prog.contains('\\')
                && let Some(resolved) = crate::cmd::hooks::resolve_windows_program(prog)
            {
                let mut c = Command::new(resolved);
                c.args(&args[1..]);
                crate::util::export_named_repository(&mut c);
                crate::cmd::hooks::apply_windows_shell_path(&mut c);
                return c.status();
            }
            Err(e)
        }
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(193) => crate::cmd::hooks::shell_command()
            .arg(crate::cmd::hooks::shell_path_arg(Path::new(prog)))
            .args(&args[1..])
            .status(),
        Err(e) => Err(e),
    }
}
