//! Bisect start (with custom terms, --no-checkout, --first-parent) / bad /
//! good / new / old / <term> / terms / skip / reset / run.
//!
//! Cite: <https://git-scm.com/docs/git-bisect/2.39.0>
//! `run <cmd>`: exit 0 → good; 1–127 (except 125) → bad; 125 → skip; ≥128 → abort.

use crate::cmd::bisect_range::{Candidate, commits_to_test, count, estimate_steps, midpoint};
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
    if let Some(kind) = kind_of_mark(sub)? {
        return bisect_mark(kind, &args[1..]);
    }
    match sub.as_str() {
        "log" if !bisect_dir(&open_repo()?).is_dir() => {
            Err(CliError::Msg("We are not bisecting.".into()))
        }
        "skip" => bisect_skip(&args[1..]),
        "reset" => bisect_reset(&args[1..]),
        "run" => bisect_run(&args[1..]),
        "next" => bisect_next(&args[1..]),
        "log" | "replay" | "visualize" | "view" => Err(CliError::NotImplemented(format!(
            "bisect {sub} is not claimed (Sy-5: start/bad/good/skip/reset/run; visualize N/A)"
        ))),
        other => Err(unknown_command(other)?),
    }
}

/// `start [--term-{new,bad}=<t>] [--term-{old,good}=<t>] [--no-checkout]
/// [--first-parent] [<bad> [<good>...]] [-- <pathspec>...]`.
fn bisect_start_opts(args: &[String]) -> CliResult<()> {
    use crate::cmd::opt_parse::{Mode, parse};
    let p = parse(
        "bisect start",
        args,
        crate::cmd::porcelain_opts::BISECT__START,
        Mode::default(),
    )?;
    let work = work_tree(&open_repo()?)?;
    let pathspecs = p
        .after_dashdash()
        .iter()
        .map(|spec| path_to_record(&work, spec))
        .collect::<CliResult<Vec<String>>>()?;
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
    if new.as_deref().unwrap_or("bad") == old.as_deref().unwrap_or("good") {
        return Err(CliError::Exit(
            1,
            "error: please use two different terms".into(),
        ));
    }
    let repo = open_repo()?;
    let words = p.args();
    let known = |word: &String| resolve_commit(&repo, word).ok().map(|oid| oid.to_hex());
    let revs: Vec<String> = words.iter().map_while(known).collect();
    let mut paths = pathspecs;
    if let Some(first) = words.get(revs.len()) {
        if args.iter().any(|a| a == "--") {
            return Err(CliError::fatal(format!(
                "'{first}' does not appear to be a valid revision"
            )));
        }
        // Without `--` the words from the first unknown one on are paths. As
        // in Git, a single one does not limit anything.
        let rest = &words[revs.len()..];
        if rest.len() > 1 {
            for word in rest {
                paths.push(path_to_record(&work, word)?);
            }
        }
    }
    let start = Start {
        terms: (new, old),
        no_checkout: p.on("no-checkout"),
        first_parent: p.on("first-parent"),
        paths,
    };
    bisect_start_with(&revs, start)
}

/// What `bisect start` was asked for, besides the commits.
struct Start {
    terms: (Option<String>, Option<String>),
    no_checkout: bool,
    first_parent: bool,
    paths: Vec<String>,
}

/// Whether `word` marks a commit in this bisect, and as what. The first mark
/// decides between `bad`/`good` and `new`/`old`.
fn kind_of_mark(word: &str) -> CliResult<Option<&'static str>> {
    let dir = bisect_dir(&open_repo()?);
    let pair = match word {
        "bad" | "good" => Some(("bad", "good")),
        "new" | "old" => Some(("new", "old")),
        _ => None,
    };
    if !dir.is_dir() {
        return Ok(pair.map(|_| "bad"));
    }
    if let Some((bad, good)) = pair
        && !dir.join("terms").exists()
    {
        fs::write(dir.join("terms"), format!("{bad}\n{good}\n"))?;
    }
    let (bad, good) = read_terms(&dir);
    if word == bad {
        Ok(Some("bad"))
    } else if word == good {
        Ok(Some("good"))
    } else if pair.is_some() {
        Err(unknown_command(word)?)
    } else {
        Ok(None)
    }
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
    if !dir.join("terms").is_file() {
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

fn bisect_dir(repo: &Repository) -> PathBuf {
    repo.git_dir().join("arks-bisect")
}

fn bisect_start_with(args: &[String], start: Start) -> CliResult<()> {
    let mut repo = open_repo()?;
    let dir = bisect_dir(&repo);
    // BISECT-001: as in Git, a start during a bisect begins again from where
    // that one was started.
    if let Some(from) = started_from(&repo) {
        if !start.no_checkout && !dir.join("no-checkout").exists() {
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
    let dir = bisect_dir(&repo);
    // A start that fails (unknown revision, good not an ancestor of bad, a
    // checkout that would overwrite local changes) leaves no bisect behind,
    // as git-bisect(1) cleans its state: HEAD has not moved at that point.
    let started = bisect_start_state(&mut repo, &dir, args, start);
    if started.is_err() {
        let _ = clear_state(&mut repo, &dir);
    }
    started
}

fn bisect_start_state(
    repo: &mut Repository,
    dir: &Path,
    args: &[String],
    start: Start,
) -> CliResult<()> {
    fs::create_dir_all(dir)?;
    let named = start.terms.0.is_some() || start.terms.1.is_some();
    if named || !args.is_empty() {
        let bad = start.terms.0.as_deref().unwrap_or("bad");
        let good = start.terms.1.as_deref().unwrap_or("good");
        fs::write(dir.join("terms"), format!("{bad}\n{good}\n"))?;
    }
    if start.no_checkout {
        fs::write(dir.join("no-checkout"), "")?;
    }
    if start.first_parent {
        fs::write(dir.join("first-parent"), "")?;
    }
    if !start.paths.is_empty() {
        fs::write(dir.join("paths"), format!("{}\n", start.paths.join("\n")))?;
    }
    match repo.head_target()? {
        RefTarget::Symbolic(name) => fs::write(dir.join("start"), format!("{name}\n"))?,
        RefTarget::Direct(oid) => fs::write(dir.join("start"), format!("{}\n", oid.to_hex()))?,
    }
    if let Some((bad, goods)) = args.split_first() {
        let bad = resolve_commit(repo, bad)?;
        let goods = goods
            .iter()
            .map(|good| resolve_commit(repo, good))
            .collect::<CliResult<Vec<Oid>>>()?;
        record_mark(repo, "bad", &[bad])?;
        if !goods.is_empty() {
            record_mark(repo, "good", &goods)?;
        }
    }
    bisect_step(repo).map(|_| ())
}

/// The error for a word that is neither a term nor a subcommand.
fn unknown_command(word: &str) -> CliResult<CliError> {
    let dir = bisect_dir(&open_repo()?);
    if !dir.is_dir() {
        return Ok(not_started());
    }
    let (bad, good) = read_terms(&dir);
    Ok(CliError::Exit(
        129,
        format!(
            "error: Invalid command: you're currently in a {bad}/{good} bisect\nfatal: unknown command: '{word}'"
        ),
    ))
}

fn not_started() -> CliError {
    CliError::Exit(1, "You need to start by \"git bisect start\"\n".into())
}

fn bisect_mark(kind: &str, args: &[String]) -> CliResult<()> {
    match mark(kind, args)? {
        Step::OnlySkipped => Err(CliError::silent(2)),
        _ => Ok(()),
    }
}

fn mark(kind: &str, args: &[String]) -> CliResult<Step> {
    let mut repo = open_repo()?;
    let dir = bisect_dir(&repo);
    if !dir.is_dir() {
        return Err(not_started());
    }
    if kind == "bad" && args.len() > 1 {
        let (bad, _) = read_terms(&dir);
        return Err(CliError::Exit(
            1,
            format!("error: 'git bisect {bad}' can take only one argument."),
        ));
    }
    let oids = if args.is_empty() {
        vec![commit_under_test(&repo)?]
    } else {
        args.iter()
            .map(|rev| resolve_mark(&repo, rev))
            .collect::<CliResult<Vec<Oid>>>()?
    };
    record_mark(&mut repo, kind, &oids)?;
    bisect_step(&mut repo)
}

fn resolve_mark(repo: &Repository, rev: &str) -> CliResult<Oid> {
    resolve_commit(repo, rev).map_err(|_| CliError::Exit(1, format!("error: Bad rev input: {rev}")))
}

/// `bisect next`: check the commit to test out again.
fn bisect_next(args: &[String]) -> CliResult<()> {
    if !args.is_empty() {
        return Err(CliError::Exit(
            1,
            "error: 'git bisect next' requires 0 arguments".into(),
        ));
    }
    let mut repo = open_repo()?;
    let dir = bisect_dir(&repo);
    if !dir.is_dir() {
        return Err(not_started());
    }
    let marked = |kind: &str| dir.join(kind).is_file();
    if !marked("bad") && !marked("good") {
        return Err(CliError::silent(1));
    }
    if !marked("bad") || !marked("good") {
        return Err(CliError::Exit(
            1,
            "error: You need to give me at least one bad|new and good|old revision.\nYou can use \"git bisect bad|new\" and \"git bisect good|old\" for that.".into(),
        ));
    }
    match bisect_step(&mut repo)? {
        Step::OnlySkipped => Err(CliError::silent(2)),
        _ => Ok(()),
    }
}

/// The commit a mark without a revision is about.
fn commit_under_test(repo: &Repository) -> CliResult<Oid> {
    let oid = if bisect_dir(repo).join("no-checkout").exists() {
        repo.refs().resolve("BISECT_HEAD")?
    } else {
        repo.head_oid()?
    };
    read_commit(repo, &oid)?;
    Ok(oid)
}

fn bisect_skip(args: &[String]) -> CliResult<()> {
    match skip(args)? {
        Step::OnlySkipped => Err(CliError::silent(2)),
        _ => Ok(()),
    }
}

fn skip(args: &[String]) -> CliResult<Step> {
    let mut repo = open_repo()?;
    if !bisect_dir(&repo).is_dir() {
        return Err(not_started());
    }
    let mut oids = Vec::new();
    if args.is_empty() {
        oids.push(commit_under_test(&repo)?);
    }
    for rev in args {
        if rev.contains("..") {
            let mut range = crate::cmd::revwalk::RevOpts::default();
            range.push_rev(rev);
            let tips = crate::cmd::revwalk::resolve_tips(&repo, &range, None)?;
            let walked = crate::cmd::revwalk::walk(&repo, &range, &tips)?;
            oids.extend(walked.iter().map(|w| w.oid));
        } else {
            oids.push(resolve_mark(&repo, rev)?);
        }
    }
    record_mark(&mut repo, "skip", &oids)?;
    bisect_step(&mut repo)
}

/// The commits in a file of the bisect state, one on each line.
fn read_oids(path: &Path) -> Vec<Oid> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| Oid::from_hex(l.trim()).ok())
        .collect()
}

fn may_lead_out(path: &str) -> bool {
    Path::new(path).is_absolute() || path.split('/').any(|part| part == "..")
}

/// `path` from the top of the work tree, or as given where it leads out: git refuses that one
/// when it looks for the next commit, not before.
fn path_to_record(work: &Path, path: &str) -> CliResult<String> {
    let found = crate::cmd::core::pathspec_rel(work, path);
    if found.is_err() && may_lead_out(path) {
        return Ok(path.to_string());
    }
    found
}

/// Refuse a path that [`path_to_record`] recorded as given.
fn refuse_paths_that_lead_out(repo: &Repository, paths: &[String]) -> CliResult<()> {
    for path in paths.iter().filter(|path| may_lead_out(path)) {
        crate::cmd::core::pathspec_rel(&work_tree(repo)?, path)?;
    }
    Ok(())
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

/// Where a bisect stands after a mark.
enum Step {
    /// A good or a bad commit is missing.
    Waiting,
    /// The commit to test is checked out.
    Test,
    Found,
    OnlySkipped,
}

fn bisect_step(repo: &mut Repository) -> CliResult<Step> {
    let dir = bisect_dir(repo);
    let mut goods = read_oids(&dir.join("good"));
    goods.sort_by_key(Oid::to_hex);
    let (term_bad, term_good) = read_terms(&dir);
    let bad = match (read_oids(&dir.join("bad")).first(), goods.len()) {
        (Some(bad), 1..) => *bad,
        (Some(_), 0) => {
            println!("status: waiting for good commit(s), bad commit known");
            return Ok(Step::Waiting);
        }
        (None, 0) => {
            println!("status: waiting for both good and bad commits");
            return Ok(Step::Waiting);
        }
        (None, n) => {
            let s = if n == 1 { "" } else { "s" };
            println!("status: waiting for bad commit, {n} good commit{s} known");
            return Ok(Step::Waiting);
        }
    };
    let skipped = read_oids(&dir.join("skipped"));
    let related = dir.join("goods-related");
    if !related.exists() {
        if let Some(base) = merge_base_to_test(repo, &bad, &goods, &skipped)? {
            println!("Bisecting: a merge base must be tested");
            test_next(repo, &base)?;
            return Ok(Step::Test);
        }
        fs::write(related, "")?;
    }
    let first_parent = dir.join("first-parent").exists();
    let paths = read_pathspecs(&dir);
    refuse_paths_that_lead_out(repo, &paths)?;
    let range = commits_to_test(repo, &bad, &goods, first_parent, &paths)?;
    if range.is_empty() {
        return Err(CliError::Exit(
            1,
            format!("{} was both {term_good} and {term_bad}", bad.to_hex()),
        ));
    }
    let Some((middle, next)) = next_to_test(&range, &skipped) else {
        return Err(CliError::Exit(
            4,
            "No testable commit found.\nMaybe you started with bad path arguments?".into(),
        ));
    };
    if next.oid == bad {
        let left: Vec<&Candidate> = by_distance(&range)
            .into_iter()
            .filter(|c| skipped.contains(&c.oid))
            .collect();
        if !left.is_empty() {
            println!("There are only 'skip'ped commits left to test.");
            println!("The first {term_bad} commit could be any of:");
            for c in left {
                println!("{}", c.oid.to_hex());
            }
            println!("{}\nWe cannot bisect more!", bad.to_hex());
            return Ok(Step::OnlySkipped);
        }
        println!("{} is the first {term_bad} commit", bad.to_hex());
        use std::io::Write;
        std::io::stdout().flush()?;
        // A first commit, and one that changes nothing, are not shown.
        let commit = read_commit(repo, &bad)?;
        let before = commit.parents.first().map(|p| read_commit(repo, p));
        if commit.parents.len() > 1 || before.transpose()?.is_some_and(|p| p.tree != commit.tree) {
            crate::cmd::cmd_show(&["--stat".to_string(), "--summary".to_string(), bad.to_hex()])?;
        }
        return Ok(Step::Found);
    }
    // As in Git, the count is that of the middle, also when it is skipped.
    let total = count(&range);
    let left = total as i64 - middle.reach as i64 - 1;
    let steps = estimate_steps(total);
    println!(
        "Bisecting: {left} revision{} left to test after this (roughly {steps} step{})",
        if left == 1 { "" } else { "s" },
        if steps == 1 { "" } else { "s" }
    );
    let next = next.oid;
    test_next(repo, &next)?;
    Ok(Step::Test)
}

fn by_distance(range: &[Candidate]) -> Vec<&Candidate> {
    let mut sorted: Vec<&Candidate> = range.iter().filter(|c| c.counts).collect();
    sorted.sort_by_cached_key(|c| (std::cmp::Reverse(c.distance), c.oid.to_hex()));
    sorted
}

/// The middle of the range and the commit to test. Those differ when the
/// middle is skipped: then it is the best commit that is not.
fn next_to_test<'a>(
    range: &'a [Candidate],
    skipped: &[Oid],
) -> Option<(&'a Candidate, &'a Candidate)> {
    if skipped.is_empty() {
        let middle = midpoint(range)?;
        return Some((middle, middle));
    }
    let sorted = by_distance(range);
    let next = sorted.iter().find(|c| !skipped.contains(&c.oid))?;
    Some((*sorted.first()?, *next))
}

/// Check `oid` out as the commit to test.
fn test_next(repo: &mut Repository, oid: &Oid) -> CliResult<()> {
    let expected = bisect_dir(repo).join("expected");
    fs::write(expected, format!("{}\n", oid.to_hex()))?;
    check_out(repo, oid)
}

fn check_out(repo: &mut Repository, oid: &Oid) -> CliResult<()> {
    detach_at(repo, oid)?;
    let subj = read_commit(repo, oid)
        .map(|c| crate::cmd::log_format::subject_line(&c.message))
        .unwrap_or_default();
    println!("[{}] {subj}", oid.to_hex());
    Ok(())
}

/// A good commit that is not in the bad one says nothing about their merge
/// base, so that is tested first (git-bisect-lk2009, "Checking merge bases").
fn merge_base_to_test(
    repo: &Repository,
    bad: &Oid,
    goods: &[Oid],
    skipped: &[Oid],
) -> CliResult<Option<Oid>> {
    let dir = bisect_dir(repo);
    let in_bad = arks_repo::ancestor_set(repo, *bad)?;
    if goods.iter().all(|good| in_bad.contains(good)) {
        return Ok(None);
    }
    let mut bases = Vec::new();
    for good in goods {
        for base in crate::cmd::revwalk::merge_bases(repo, bad, good)? {
            if !bases.contains(&base) {
                bases.push(base);
            }
        }
    }
    // Only the best ones: a base that another base contains says less.
    let mut inner: Vec<Oid> = Vec::new();
    for base in &bases {
        let below = arks_repo::ancestor_set(repo, *base)?;
        inner.extend(bases.iter().filter(|b| *b != base && below.contains(*b)));
    }
    bases.retain(|base| !inner.contains(base));
    // As in Git, the newest one is tested first.
    bases.sort_by_cached_key(|base| {
        let commit = read_commit(repo, base);
        std::cmp::Reverse(commit.map_or(0, |c| c.committer.timestamp))
    });
    let (term_bad, term_good) = read_terms(&dir);
    let hex: Vec<String> = goods.iter().map(Oid::to_hex).collect();
    let all_goods = hex.join(" ");
    for base in bases {
        if base == *bad {
            if read_oids(&dir.join("expected")) != [*bad] {
                return Err(CliError::Exit(
                    1,
                    format!(
                        "Some {term_good} revs are not ancestors of the {term_bad} rev.\ngit bisect cannot work properly in this case.\nMaybe you mistook {term_good} and {term_bad} revs?\n"
                    ),
                ));
            }
            let base = base.to_hex();
            let what = match (term_bad.as_str(), term_good.as_str()) {
                ("bad", "good") => "This means the bug has been fixed".to_string(),
                ("new", "old") => "The property has changed".to_string(),
                _ => format!("This means the first '{term_good}' commit is"),
            };
            return Err(CliError::Exit(
                3,
                format!(
                    "The merge base {base} is {term_bad}.\n{what} between {base} and [{all_goods}].\n"
                ),
            ));
        }
        if skipped.contains(&base) {
            let (bad, base) = (bad.to_hex(), base.to_hex());
            eprintln!(
                "warning: the merge base between {bad} and [{all_goods}] must be skipped.\nSo we cannot be sure the first {term_bad} commit is between {base} and {bad}.\nWe continue anyway."
            );
        } else if !goods.contains(&base) {
            return Ok(Some(base));
        }
    }
    Ok(None)
}

/// Record marked commits in the bisect state and as `refs/bisect/<bad>`,
/// `refs/bisect/<good>-<oid>` and `refs/bisect/skip-<oid>`, with the terms of
/// this bisect.
fn record_mark(repo: &mut Repository, kind: &str, oids: &[Oid]) -> CliResult<()> {
    let dir = bisect_dir(repo);
    let (term_bad, term_good) = read_terms(&dir);
    let (file, term) = match kind {
        "bad" => ("bad", term_bad),
        "good" => ("good", term_good),
        _ => ("skipped", "skip".to_string()),
    };
    let mut all = if kind == "bad" {
        Vec::new()
    } else {
        read_oids(&dir.join(file))
    };
    // A mark on another commit than the one to test: look at the ends again.
    let expected = read_oids(&dir.join("expected"));
    if oids.iter().any(|oid| !expected.contains(oid)) {
        let _ = fs::remove_file(dir.join("goods-related"));
    }
    for oid in oids {
        let name = if kind == "bad" {
            format!("refs/bisect/{term}")
        } else {
            format!("refs/bisect/{term}-{}", oid.to_hex())
        };
        let old = repo.refs().resolve(&name).ok();
        repo.refs_mut().update(&name, oid, old.as_ref())?;
        if !all.contains(oid) {
            all.push(*oid);
        }
    }
    let text: String = all.iter().map(|o| format!("{}\n", o.to_hex())).collect();
    fs::write(dir.join(file), text)?;
    Ok(())
}

/// `bisect run <cmd> [args...]`: mark by the exit status of the command until
/// the first bad commit is known.
fn bisect_run(args: &[String]) -> CliResult<()> {
    if args.is_empty() {
        return Err(CliError::Exit(
            1,
            "error: 'git bisect run' failed: no command provided.".into(),
        ));
    }
    let dir = bisect_dir(&open_repo()?);
    if !dir.is_dir() {
        return Err(not_started());
    }
    if !dir.join("bad").is_file() || !dir.join("good").is_file() {
        return Err(CliError::Msg(
            "bisect run: need both good and bad marked".into(),
        ));
    }
    let quoted: Vec<String> = args
        .iter()
        .map(|a| format!("'{}'", a.replace('\'', r"'\''").replace('!', r"'\!'")))
        .collect();
    let command = quoted.join(" ");
    let mut first = true;
    loop {
        let code = run_once(args, &command)?;
        if first && matches!(code, 126 | 127) {
            check_command_on_good(args, &command)?;
        }
        first = false;
        let (term_bad, term_good) = read_terms(&dir);
        let (term, marked) = match code {
            0 => (term_good, mark("good", &[])),
            125 => ("skip".to_string(), skip(&[])),
            1..=127 => (term_bad, mark("bad", &[])),
            _ => {
                return Err(CliError::Exit(
                    code.wrapping_neg().to_le_bytes()[0],
                    format!(
                        "error: bisect run failed: exit code {code} from {command} is < 0 or >= 128"
                    ),
                ));
            }
        };
        let step = marked.map_err(|e| match e {
            CliError::Exit(n, m) => CliError::Exit(
                n,
                format!(
                    "{}
error: bisect run failed: 'git bisect {term}' exited with error code -{n}",
                    m.trim_end()
                ),
            ),
            other => other,
        })?;
        match step {
            Step::Test => {}
            Step::Found => {
                println!("bisect found first bad commit");
                return Ok(());
            }
            Step::OnlySkipped => {
                return Err(CliError::Exit(
                    2,
                    "error: bisect run cannot continue any more".into(),
                ));
            }
            Step::Waiting => return Err(CliError::silent(1)),
        }
    }
}

fn run_once(args: &[String], command: &str) -> CliResult<i32> {
    println!("running {command}");
    let status = match run_bisect_command(args) {
        Ok(status) => status,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("{}: not found", args[0]);
            return Ok(127);
        }
        Err(e) => {
            return Err(CliError::Msg(format!(
                "bisect run: failed to spawn {}: {e}",
                args[0]
            )));
        }
    };
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Ok(128 + signal);
    }
    Ok(status.code().unwrap_or(128))
}

/// A first exit code of 126 or 127 may mean that the command itself is wrong.
/// It is run once more on a good commit: the same code there ends the run.
fn check_command_on_good(args: &[String], command: &str) -> CliResult<()> {
    let mut repo = open_repo()?;
    let tested = commit_under_test(&repo)?;
    let mut goods = read_oids(&bisect_dir(&repo).join("good"));
    goods.sort_by_key(Oid::to_hex);
    let Some(good) = goods.first() else {
        return Ok(());
    };
    check_out(&mut repo, good)?;
    let code = run_once(args, command)?;
    let bogus = matches!(code, 126 | 127);
    if bogus {
        eprintln!("error: bogus exit code {code} for good revision");
    }
    check_out(&mut repo, &tested)?;
    if bogus {
        return Err(CliError::silent(1));
    }
    Ok(())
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
