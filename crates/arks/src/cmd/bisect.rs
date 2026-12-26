//! `bisect start | bad | good | new | old | <term> | terms | next | skip |
//! reset | run`.
//!
//! Cite: <https://git-scm.com/docs/git-bisect>. Messages, exit codes and the
//! order of the checks were measured with git 2.43.0.

use crate::cmd::bisect_range::{Candidate, commits_to_test, count, estimate_steps, midpoint};
use crate::cmd::bisect_replay::{bisect_log, bisect_replay, bisect_visualize};
use crate::cmd::bisect_state::{self as state, Marks, State, decide_terms, described, quoted};
use crate::cmd::replay::{read_commit, resolve_commit};
use crate::cmd::shared::{commit_tree_fast, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::fs;
use std::path::{Component, Path};

const USAGE: &str = "usage: git bisect start [--term-(new|bad)=<term> --term-(old|good)=<term>]    [--no-checkout] [--first-parent] [<bad> [<good>...]] [--]    [<pathspec>...]
   or: git bisect (good|bad) [<rev>...]
   or: git bisect terms [--term-good | --term-bad]
   or: git bisect skip [(<rev>|<range>)...]
   or: git bisect next
   or: git bisect reset [<commit>]
   or: git bisect visualize
   or: git bisect replay <logfile>
   or: git bisect log
   or: git bisect run <cmd> [<arg>...]
";

pub fn cmd_bisect(args: &[String]) -> CliResult<()> {
    open_repo()?;
    let Some((sub, rest)) = args.split_first() else {
        return Err(CliError::Exit(
            129,
            format!("fatal: need a command\n\n{USAGE}"),
        ));
    };
    match sub.as_str() {
        "start" => bisect_start(&mut open_repo()?, rest).map(|_| ()),
        "terms" => bisect_terms(rest),
        "skip" => ended(skip(rest)?),
        "reset" => bisect_reset(rest),
        "run" => crate::cmd::bisect_run::bisect_run(rest),
        "next" => bisect_next(rest),
        "log" => bisect_log(),
        "replay" => bisect_replay(rest),
        "visualize" | "view" => bisect_visualize(rest),
        word => match word.strip_prefix('-') {
            Some(letter) => Err(CliError::Exit(129, unknown_option(letter))),
            None => ended(mark(word, rest)?),
        },
    }
}

fn unknown_option(rest: &str) -> String {
    let what = match rest.strip_prefix('-') {
        Some(name) => format!("option `{name}'"),
        None => format!("switch `{}'", rest.chars().take(1).collect::<String>()),
    };
    format!("error: unknown {what}\n{USAGE}")
}

/// The exit status for where a mark leads.
fn ended(step: Step) -> CliResult<()> {
    match step {
        Step::OnlySkipped => Err(CliError::silent(2)),
        _ => Ok(()),
    }
}

/// What `bisect start` was asked for.
struct Start {
    new: Option<String>,
    old: Option<String>,
    no_checkout: bool,
    first_parent: bool,
    /// The bad commit, then the good ones.
    revs: Vec<Oid>,
    /// The words from the first one on that is not a commit.
    paths: Vec<String>,
}

impl Start {
    fn parse(repo: &Repository, args: &[String]) -> CliResult<Self> {
        let mut start = Self {
            new: None,
            old: None,
            no_checkout: false,
            first_parent: false,
            revs: Vec::new(),
            paths: Vec::new(),
        };
        let separated = args.iter().any(|arg| arg == "--");
        let mut words = args.iter();
        while let Some(word) = words.next() {
            let (name, value) = match word.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (word.as_str(), None),
            };
            let mut term = || value.clone().or_else(|| words.next().cloned());
            match name {
                "--term-new" | "--term-bad" => start.new = Some(term().unwrap_or_default()),
                "--term-old" | "--term-good" => start.old = Some(term().unwrap_or_default()),
                "--no-checkout" if value.is_none() => start.no_checkout = true,
                "--first-parent" if value.is_none() => start.first_parent = true,
                "--" => {
                    start.paths = std::iter::once(word).chain(words).cloned().collect();
                    break;
                }
                _ if word.starts_with("--") => {
                    return Err(CliError::Exit(
                        1,
                        format!("error: unrecognized option: '{word}'"),
                    ));
                }
                _ => match peeled(repo, word) {
                    Ok(oid) => start.revs.push(oid),
                    Err(_) if separated => {
                        return Err(CliError::fatal(format!(
                            "'{word}' does not appear to be a valid revision"
                        )));
                    }
                    Err(_) => {
                        start.paths = std::iter::once(word).chain(words).cloned().collect();
                        break;
                    }
                },
            }
        }
        // A single word does not limit anything.
        if start.paths.len() == 1 {
            start.paths.clear();
        }
        Ok(start)
    }
}

/// `start [--term-{new,bad}=<t>] [--term-{old,good}=<t>] [--no-checkout]
/// [--first-parent] [<bad> [<good>...]] [--] [<pathspec>...]`.
pub(crate) fn bisect_start(repo: &mut Repository, args: &[String]) -> CliResult<Step> {
    let mut start = Start::parse(repo, args)?;
    start.no_checkout |= work_tree(repo).is_err();
    let from = match started_from(repo) {
        // BISECT-001: a start during a bisect begins again from where that
        // one was started.
        Some(from) => {
            if !start.no_checkout {
                go_back(repo, &from, short(&from)).map_err(|e| {
                    let hint = "Try 'git bisect start <valid-branch>'.";
                    CliError::Exit(
                        1,
                        format!(
                            "{}\nerror: checking out '{}' failed. {hint}",
                            printed(&e),
                            short(&from)
                        ),
                    )
                })?;
            }
            from
        }
        None => match repo.head_target()? {
            RefTarget::Direct(oid) => oid.to_hex(),
            RefTarget::Symbolic(name)
                if name.starts_with("refs/heads/") && repo.refs().resolve(&name).is_ok() =>
            {
                name
            }
            RefTarget::Symbolic(_) => {
                return Err(CliError::Exit(
                    1,
                    "error: bad HEAD - strange symbolic ref".into(),
                ));
            }
        },
    };
    let state = State::of(repo);
    state.clear(repo)?;
    state.write(state::START, short(&from))?;
    if start.no_checkout {
        let head = repo.head_oid()?;
        repo.refs_mut().update(state::HEAD, &head, None)?;
    }
    if start.first_parent {
        state.write(state::FIRST_PARENT, "")?;
    }
    let paths: String = start
        .paths
        .iter()
        .map(|p| format!(" {}", quoted(p)))
        .collect();
    state.write(state::NAMES, &paths)?;
    let new = start.new.as_deref().unwrap_or("bad");
    let old = start.old.as_deref().unwrap_or("good");
    for (i, oid) in start.revs.iter().enumerate() {
        let term = if i == 0 { new } else { old };
        state::mark(repo, term, term == new, oid, &oid.to_hex())?;
    }
    if start.new.is_some() || start.old.is_some() || !start.revs.is_empty() {
        decide_terms(&state, new, old)?;
    }
    let words: String = args.iter().map(|arg| format!(" {}", quoted(arg))).collect();
    state.log(&format!("git bisect start{words}"))?;
    let step = bisect_step(repo);
    // Without a commit to test there is no bisect. git leaves the state only
    // when the paths cannot be read.
    if matches!(&step, Err(e) if !matches!(e, CliError::Exit(128, _))) {
        let _ = state.clear(repo);
    }
    step
}

/// Whether `word` marks a commit as bad or as good in this bisect. The first
/// mark decides between `bad`/`good` and `new`/`old`. `None`: it is no mark.
pub(crate) fn kind_of_mark(state: &State, word: &str) -> CliResult<Option<bool>> {
    let pair = match word {
        "bad" | "good" => Some(("bad", "good")),
        "new" | "old" => Some(("new", "old")),
        _ => None,
    };
    if state.decided_terms().is_none() {
        let Some((new, old)) = pair else {
            return Ok(None);
        };
        decide_terms(state, new, old)?;
    }
    let (new, old) = state.terms();
    if word == new || word == old {
        return Ok(Some(word == new));
    }
    if pair.is_none() {
        return Ok(None);
    }
    Err(CliError::Exit(
        1,
        format!("error: Invalid command: you're currently in a {new}/{old} bisect"),
    ))
}

/// `terms [--term-good | --term-bad]`.
fn bisect_terms(args: &[String]) -> CliResult<()> {
    let refuse = |message: String| Err(CliError::Exit(1, format!("error: {message}")));
    if args.len() > 1 {
        return refuse("'git bisect terms' requires 0 or 1 argument".into());
    }
    show_terms(&State::of(&open_repo()?), args.first().map(String::as_str))
}

pub(crate) fn show_terms(state: &State, which: Option<&str>) -> CliResult<()> {
    let Some((new, old)) = state.decided_terms() else {
        return Err(CliError::Exit(1, "error: no terms defined".into()));
    };
    match which {
        None => {
            println!("Your current terms are {old} for the old state\nand {new} for the new state.")
        }
        Some("--term-good" | "--term-old") => println!("{old}"),
        Some("--term-bad" | "--term-new") => println!("{new}"),
        Some(other) => {
            return Err(CliError::Exit(
                1,
                format!(
                    "error: invalid argument {other} for 'git bisect terms'.\nSupported options are: --term-good|--term-old and --term-bad|--term-new."
                ),
            ));
        }
    }
    Ok(())
}

/// Refuse when no bisect is under way.
fn require_started(state: &State) -> CliResult<()> {
    if state.started() {
        return Ok(());
    }
    let hint = if state.older().is_some() {
        "An older arks began the bisect here. End it with \"arks bisect reset\"."
    } else {
        "You need to start by \"git bisect start\""
    };
    Err(CliError::Exit(1, format!("{hint}\n")))
}

/// Mark commits, or the one under test, with the word of either state.
pub(crate) fn mark(word: &str, args: &[String]) -> CliResult<Step> {
    let mut repo = open_repo()?;
    let state = State::of(&repo);
    let unknown = |e: String| {
        CliError::Exit(
            129,
            format!("{e}\nfatal: unknown command: '{word}'\n\n{USAGE}"),
        )
    };
    let is_bad = match kind_of_mark(&state, word) {
        Ok(Some(is_bad)) => is_bad,
        Ok(None) => {
            let Some((new, old)) = state.decided_terms() else {
                require_started(&state)?;
                return Err(CliError::silent(1));
            };
            return Err(unknown(format!(
                "error: Invalid command: you're currently in a {new}/{old} bisect"
            )));
        }
        Err(CliError::Exit(_, message)) => return Err(unknown(message)),
        Err(other) => return Err(other),
    };
    require_started(&state)?;
    if is_bad && args.len() > 1 {
        return Err(CliError::Exit(
            1,
            format!("error: 'git bisect {word}' can take only one argument."),
        ));
    }
    let oids = if args.is_empty() {
        vec![commit_under_test(&repo)?]
    } else {
        args.iter()
            .map(|rev| resolve_mark(&repo, rev))
            .collect::<CliResult<Vec<Oid>>>()?
    };
    mark_all(&mut repo, word, is_bad, &oids)?;
    bisect_step(&mut repo)
}

/// Mark commits in the refs and in the log.
fn mark_all(repo: &mut Repository, term: &str, is_bad: bool, oids: &[Oid]) -> CliResult<()> {
    let state = State::of(repo);
    let expected = state.read(state::EXPECTED);
    for oid in oids {
        let hex = oid.to_hex();
        state::mark(repo, term, is_bad, oid, &hex)?;
        state.log(&format!("git bisect {term} {hex}"))?;
        // Another commit than the one under test: look at the ends again.
        if expected.as_ref() != Some(&hex) {
            state.remove(state::ANCESTORS_OK)?;
            state.remove(state::EXPECTED)?;
        }
    }
    Ok(())
}

/// The commit that `rev` names, also through a tag.
pub(crate) fn peeled(repo: &Repository, rev: &str) -> CliResult<Oid> {
    resolve_commit(repo, &format!("{rev}^{{commit}}"))
}

fn resolve_mark(repo: &Repository, rev: &str) -> CliResult<Oid> {
    peeled(repo, rev).map_err(|_| match resolve_rev(repo, rev) {
        Ok(_) => CliError::fatal(format!("Bad rev input (not a commit): {rev}")),
        Err(_) => CliError::Exit(1, format!("error: Bad rev input: {rev}")),
    })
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
    require_started(&State::of(&repo))?;
    let marks = Marks::read(&repo)?;
    match (marks.bad.is_some(), !marks.goods.is_empty()) {
        (true, true) => {}
        (true, false) => ask_for_only_a_bad_one()?,
        (false, false) => return Err(CliError::silent(1)),
        (false, true) => {
            return Err(CliError::Exit(
                1,
                "error: You need to give me at least one bad|new and good|old revision.\nYou can use \"git bisect bad|new\" and \"git bisect good|old\" for that.".into(),
            ));
        }
    }
    ended(test_middle(&mut repo, &marks)?)
}

/// Everything before the bad commit is a candidate then: ask on a terminal.
fn ask_for_only_a_bad_one() -> CliResult<()> {
    use std::io::{IsTerminal, Write};
    eprintln!("warning: bisecting only with a bad commit");
    if !std::io::stdin().is_terminal() {
        return Ok(());
    }
    print!("Are you sure [Y/n]? ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer)? == 0 {
        return Err(CliError::fatal("could not read an answer"));
    }
    if answer.to_lowercase().starts_with('n') {
        return Err(CliError::silent(1));
    }
    Ok(())
}

/// The commit a mark without a revision is about.
pub(crate) fn commit_under_test(repo: &Repository) -> CliResult<Oid> {
    let oid = if State::of(repo).has(state::HEAD) {
        repo.refs().resolve(state::HEAD)?
    } else {
        repo.head_oid()?
    };
    read_commit(repo, &oid)?;
    Ok(oid)
}

pub(crate) fn skip(args: &[String]) -> CliResult<Step> {
    let mut repo = open_repo()?;
    let state = State::of(&repo);
    require_started(&state)?;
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
    mark_all(&mut repo, "skip", false, &oids)?;
    bisect_step(&mut repo)
}

fn bisect_reset(args: &[String]) -> CliResult<()> {
    if args.len() > 1 {
        return Err(CliError::Exit(
            1,
            "error: 'git bisect reset' requires either no argument or a commit".into(),
        ));
    }
    reset(&mut open_repo()?, args.first().map(String::as_str))
}

/// Go back to `to`, or to where the bisect was started, and end the bisect.
pub(crate) fn reset(repo: &mut Repository, to: Option<&str>) -> CliResult<()> {
    let state = State::of(repo);
    let start = match to {
        Some(rev) => {
            let branch = format!("refs/heads/{rev}");
            if repo.refs().resolve(&branch).is_ok() {
                branch
            } else {
                let oid = peeled(repo, rev).map_err(|_| {
                    CliError::Exit(1, format!("error: '{rev}' is not a valid commit"))
                })?;
                oid.to_hex()
            }
        }
        None => match started_from(repo) {
            Some(start) => start,
            None => {
                println!("We are not bisecting.");
                return Ok(());
            }
        },
    };
    let stayed = |dir: std::path::PathBuf| dir.join("no-checkout").exists();
    if !state.has(state::HEAD) && !state.older().is_some_and(stayed) {
        go_back(repo, &start, to.unwrap_or(short(&start))).map_err(|e| {
            CliError::Exit(
                1,
                format!(
                    "{}\nerror: could not check out original HEAD '{}'. Try 'git bisect reset <commit>'.",
                    printed(&e),
                    short(&start)
                ),
            )
        })?;
    }
    state.clear(repo)
}

/// An error as it is printed.
pub(crate) fn printed(e: &CliError) -> String {
    match e {
        CliError::Exit(_, message) => message.trim_end().to_string(),
        other => format!("error: {other}"),
    }
}

/// A branch by its name, a commit by its id.
fn short(start: &str) -> &str {
    start.strip_prefix("refs/heads/").unwrap_or(start)
}

/// The branch ref or the commit that the bisect in this work tree goes back to.
fn started_from(repo: &Repository) -> Option<String> {
    let state = State::of(repo);
    let started = state.read(state::START).filter(|start| !start.is_empty());
    let Some(name) = started else {
        let start = fs::read_to_string(state.older()?.join("start")).ok()?;
        return Some(start.trim().to_string());
    };
    let branch = format!("refs/heads/{name}");
    let is_commit = repo.refs().resolve(&branch).is_err() && Oid::from_hex(&name).is_ok();
    Some(if is_commit { name } else { branch })
}

/// What `branch` names as the start of the bisect that runs here.
pub(crate) fn shown_start(repo: &Repository) -> Option<String> {
    let start = started_from(repo)?;
    Some(match Oid::from_hex(&start) {
        Ok(oid) => crate::cmd::shared::abbrev_hex(repo, &oid, 7),
        Err(_) => short(&start).to_string(),
    })
}

/// Switch to `start`, a branch ref or a commit, with local changes carried
/// over, and report it as Git does; `asked` is its name in the reflog. A refused switch changes nothing.
fn go_back(repo: &mut Repository, start: &str, asked: &str) -> CliResult<()> {
    let target = if start.starts_with("refs/") {
        let missing = |_| CliError::fatal(format!("invalid reference: {}", short(start)));
        repo.refs().resolve(start).map_err(missing)?
    } else {
        Oid::from_hex(start)?
    };
    let before = repo.head_target()?;
    let from = crate::reflog::head_label(repo);
    let at = repo.head_oid().ok();
    let describe = |repo: &Repository, oid: &Oid| {
        let subject = read_commit(repo, oid)
            .map(|c| crate::cmd::log_format::subject_line(&c.message))
            .unwrap_or_default();
        format!("{} {subject}", crate::cmd::shared::abbrev_hex(repo, oid, 7))
    };
    for change in switch_tree_keeping_local_edits(repo, &target)? {
        println!("{change}");
    }
    let name = start.trim_start_matches("refs/heads/");
    if start.starts_with("refs/") {
        repo.refs_mut().set_symbolic("HEAD", start)?;
    } else {
        repo.refs_mut().update("HEAD", &target, None)?;
    }
    note_move(repo, at.as_ref(), &target, &from, asked);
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
pub(crate) enum Step {
    /// A good or a bad commit is missing.
    Waiting,
    /// The commit to test is checked out.
    Test,
    Found,
    OnlySkipped,
}

/// Look at the marks: print what is missing, the next commit or the result.
pub(crate) fn bisect_step(repo: &mut Repository) -> CliResult<Step> {
    let marks = Marks::read(repo)?;
    let status = match (marks.bad.is_some(), marks.goods.len()) {
        (true, 1..) => return test_middle(repo, &marks),
        (true, 0) => "waiting for good commit(s), bad commit known".to_string(),
        (false, 0) => "waiting for both good and bad commits".to_string(),
        (false, 1) => "waiting for bad commit, 1 good commit known".to_string(),
        (false, n) => format!("waiting for bad commit, {n} good commits known"),
    };
    println!("status: {status}");
    State::of(repo).log(&format!("# status: {status}"))?;
    Ok(Step::Waiting)
}

/// Find the commit to test between the marks and check it out.
fn test_middle(repo: &mut Repository, marks: &Marks) -> CliResult<Step> {
    let state = State::of(repo);
    let Marks { goods, skipped, .. } = marks;
    let Some(bad) = marks.bad else {
        return Ok(Step::Waiting);
    };
    let (term_bad, term_good) = state.terms();
    if !state.has(state::ANCESTORS_OK) {
        if let Some(base) = merge_base_to_test(repo, &bad, goods, skipped)? {
            println!("Bisecting: a merge base must be tested");
            test_next(repo, &base)?;
            return Ok(Step::Test);
        }
        if !goods.is_empty() {
            state.mark_ancestors_ok()?;
        }
    }
    let first_parent = state.has(state::FIRST_PARENT);
    let paths = path_specs(repo, &state.path_words()?)?;
    let range = commits_to_test(repo, &bad, goods, first_parent, &paths)?;
    if range.is_empty() {
        return Err(CliError::Exit(
            1,
            format!("{} was both {term_good} and {term_bad}", bad.to_hex()),
        ));
    }
    let Some((middle, next)) = next_to_test(&range, skipped) else {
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
            for c in left.iter().filter(|c| c.oid != bad) {
                println!("{}", c.oid.to_hex());
            }
            println!("{}\nWe cannot bisect more!", bad.to_hex());
            state.log("# only skipped commits left to test")?;
            for c in range.iter().filter(|c| c.counts) {
                let commit = described(repo, &c.oid);
                state.log(&format!("# possible first {term_bad} commit: {commit}"))?;
            }
            return Ok(Step::OnlySkipped);
        }
        println!("{} is the first {term_bad} commit", bad.to_hex());
        let commit = described(repo, &bad);
        state.log(&format!("# first {term_bad} commit: {commit}"))?;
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
/// middle is skipped. The neighbours of a commit that cannot be tested often
/// cannot be tested either, so the next one is drawn by chance then, more
/// likely one near the middle (git-bisect-lk2009, "Skip algorithm").
fn next_to_test<'a>(
    range: &'a [Candidate],
    skipped: &[Oid],
) -> Option<(&'a Candidate, &'a Candidate)> {
    if skipped.is_empty() {
        let middle = midpoint(range)?;
        return Some((middle, middle));
    }
    let sorted = by_distance(range);
    let middle = *sorted.first()?;
    let left: Vec<&Candidate> = sorted
        .iter()
        .filter(|c| !skipped.contains(&c.oid))
        .copied()
        .collect();
    // The bad commit is the last one: it is no test, but the result.
    let tests = left.len().saturating_sub(1);
    if !skipped.contains(&middle.oid) || tests == 0 {
        return Some((middle, left.first().or(sorted.last())?));
    }
    let chance = drawn(skipped);
    let place = (chance * chance.sqrt() * tests as f64) as usize;
    Some((middle, *left.get(place)?))
}

/// A number from 0 to below 1 that depends on the skipped commits only, so
/// that `bisect next` and `bisect replay` come to the same commit.
fn drawn(skipped: &[Oid]) -> f64 {
    let bits = |oid: &Oid| u32::from_str_radix(&oid.to_hex()[..8], 16).unwrap_or(0);
    let mixed = skipped.iter().fold(0, |all, oid| all ^ bits(oid));
    f64::from(mixed) / (f64::from(u32::MAX) + 1.0)
}

/// Check `oid` out as the commit to test.
fn test_next(repo: &mut Repository, oid: &Oid) -> CliResult<()> {
    State::of(repo).write(state::EXPECTED, &oid.to_hex())?;
    check_out(repo, oid)
}

/// The path words as paths from the top of the work tree. git counts them
/// from there also when the bisect is started below it.
fn path_specs(repo: &Repository, words: &[String]) -> CliResult<Vec<String>> {
    let top = work_tree(repo).unwrap_or_default();
    let mut paths = Vec::new();
    for word in words {
        if word.is_empty() {
            return Err(CliError::fatal(
                "empty string is not a valid pathspec. please use . instead if you meant to match all paths",
            ));
        }
        let path = Path::new(word.strip_prefix(":/").unwrap_or(word));
        let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
        let mut inside = true;
        for part in path.strip_prefix(&top).unwrap_or(path).components() {
            match part {
                Component::Normal(name) => parts.push(name),
                Component::CurDir => {}
                Component::ParentDir => inside &= parts.pop().is_some(),
                Component::RootDir | Component::Prefix(_) => inside = false,
            }
        }
        if !inside {
            return Err(CliError::fatal(format!(
                "{word}: '{word}' is outside repository at '{}'",
                top.display()
            )));
        }
        let parts: Vec<_> = parts.iter().map(|part| part.to_string_lossy()).collect();
        paths.push(parts.join("/"));
    }
    // The top itself limits nothing.
    if paths.iter().any(String::is_empty) {
        paths.clear();
    }
    Ok(paths)
}

pub(crate) fn check_out(repo: &mut Repository, oid: &Oid) -> CliResult<()> {
    detach_at(repo, oid)?;
    println!("{}", described(repo, oid));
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
    let state = State::of(repo);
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
    let (term_bad, term_good) = state.terms();
    let hex: Vec<String> = goods.iter().map(Oid::to_hex).collect();
    let all_goods = hex.join(" ");
    for base in bases {
        if base == *bad {
            if state.read(state::EXPECTED) != Some(bad.to_hex()) {
                return Err(CliError::Exit(
                    1,
                    format!(
                        "Some {term_good} revs are not ancestors of the {term_bad} rev.\ngit bisect cannot work properly in this case.\nMaybe you mistook {term_good} and {term_bad} revs?"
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
                    "The merge base {base} is {term_bad}.\n{what} between {base} and [{all_goods}]."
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

fn detach_at(repo: &mut Repository, oid: &Oid) -> CliResult<()> {
    if State::of(repo).has(state::HEAD) {
        // --no-checkout: record the commit to test without touching HEAD.
        repo.refs_mut().update(state::HEAD, oid, None)?;
        return Ok(());
    }
    switch_tree_keeping_local_edits(repo, oid)?;
    let from = crate::reflog::head_label(repo);
    let at = repo.head_oid().ok();
    repo.refs_mut().update("HEAD", oid, None)?;
    let to = oid.to_hex();
    if from != to {
        note_move(repo, at.as_ref(), oid, &from, &to);
    }
    Ok(())
}

/// The reflog entry of `HEAD` for a checkout.
fn note_move(repo: &Repository, old: Option<&Oid>, new: &Oid, from: &str, to: &str) {
    let what = format!("checkout: moving from {from} to {to}");
    let _ = crate::reflog::append_reflog(repo, "HEAD", old, new, &what);
}

/// The first tree in `tree`, or `tree` itself, that the repository does not have.
fn missing_tree(repo: &Repository, tree: Oid) -> Option<Oid> {
    let object = match repo.store().get_shared(&tree) {
        Ok(object) => object,
        Err(arks_store::StoreError::NotFound(_)) => return Some(tree),
        Err(_) => return None,
    };
    let entries = arks_object::Tree::decode(&object.payload, repo.oid_kind()).ok()?;
    let below = entries.entries.into_iter();
    below
        .filter(|e| e.mode == arks_object::TreeMode::Tree)
        .find_map(|e| missing_tree(repo, e.oid))
}

/// Move the index and working tree from `HEAD` to `oid` the way a branch
/// switch does: local changes are carried over, and the move is refused before
/// anything changes when it would overwrite one (#997; git-bisect(1) checks
/// out each candidate with `git checkout`). Call before `HEAD` is moved.
/// Returns the changes that were carried over.
fn switch_tree_keeping_local_edits(repo: &Repository, oid: &Oid) -> CliResult<Vec<String>> {
    let work = work_tree(repo)?;
    match repo.head_oid().ok() {
        Some(head) => {
            let _lock =
                crate::index_lock::hold(repo).map_err(|e| CliError::Exit(1, e.to_string()))?;
            crate::cmd::switch_tree::two_way_switch(repo, &work, Some(&head), oid).map_err(|e| {
                match commit_tree_fast(repo, oid).map(|tree| missing_tree(repo, tree)) {
                    Ok(Some(tree)) => {
                        let said = format!("fatal: unable to read tree {}", tree.to_hex());
                        CliError::Exit(1, said)
                    }
                    _ => e,
                }
            })
        }
        None => {
            arks_remote::checkout_commit(repo, &work, oid)?;
            Ok(Vec::new())
        }
    }
}
