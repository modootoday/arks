//! `bisect log`, `bisect replay` and `bisect visualize`.
//!
//! Cite: <https://git-scm.com/docs/git-bisect> ("Bisect log and bisect
//! replay"). How a line of the log is read was measured with git 2.43.0.

use crate::cmd::bisect::{
    Step, bisect_start, bisect_step, kind_of_mark, peeled, reset, show_terms,
};
use crate::cmd::bisect_state::{self as state, Marks, State, unquoted};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_repo::Repository;

fn error(message: impl std::fmt::Display) -> CliError {
    CliError::Exit(1, format!("error: {message}"))
}

pub(crate) fn bisect_log() -> CliResult<()> {
    match State::of(&open_repo()?).read(state::LOG) {
        Some(log) if !log.is_empty() => println!("{log}"),
        _ => return Err(error("We are not bisecting.")),
    }
    Ok(())
}

/// `replay <logfile>`: end the bisect that runs, and repeat the one in the file.
pub(crate) fn bisect_replay(args: &[String]) -> CliResult<()> {
    let [file] = args else {
        return Err(error("no logfile given"));
    };
    let path = crate::util::cwd()?.join(file);
    let log = std::fs::read_to_string(path).unwrap_or_default();
    if log.is_empty() {
        return Err(error(format!("cannot read file '{file}' for replaying")));
    }
    let mut repo = open_repo()?;
    reset(&mut repo, None)?;
    for line in log.lines() {
        replay_line(&mut repo, line)?;
    }
    match bisect_step(&mut repo)? {
        Step::OnlySkipped => Err(CliError::silent(2)),
        _ => Ok(()),
    }
}

/// Repeat one line. Lines that are no `git bisect` command say nothing.
fn replay_line(repo: &mut Repository, line: &str) -> CliResult<()> {
    let mut rest = line.trim();
    if let Some(after) = rest.strip_prefix("git-bisect") {
        rest = after;
    } else if let Some(after) = rest.strip_prefix("git") {
        let Some(after) = after.trim_start().strip_prefix("bisect") else {
            return Ok(());
        };
        rest = after;
    } else {
        return Ok(());
    }
    if !rest.starts_with(char::is_whitespace) {
        return Ok(());
    }
    let rest = rest.trim_start();
    let (word, rev) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let rev = rev.trim_start();
    let state = State::of(repo);
    let is_bad = match word {
        "start" => return bisect_start(repo, &unquoted(rev)).map(|_| ()),
        "terms" => return show_terms(&state, (!rev.is_empty()).then_some(rev)),
        "skip" => false,
        word => match kind_of_mark(&state, word)? {
            Some(is_bad) => is_bad,
            None => return Err(error(format!("'{word}'?? what are you talking about?"))),
        },
    };
    let oid =
        peeled(repo, rev).map_err(|_| error(format!("couldn't get the oid of the rev '{rev}'")))?;
    state::mark(repo, word, is_bad, &oid, rev)?;
    state.log(&format!("git bisect {word} {rev}"))
}

/// `visualize [<git command> | <git log options>]`: the commits that are left.
pub(crate) fn bisect_visualize(args: &[String]) -> CliResult<()> {
    let marks = Marks::read(&open_repo()?)?;
    let (Some(bad), false) = (marks.bad, marks.goods.is_empty()) else {
        return Err(CliError::silent(1));
    };
    let (command, options) = match args.split_first() {
        Some((command, options)) if !command.starts_with('-') => (command.as_str(), options),
        _ => ("log", args),
    };
    let mut args = options.to_vec();
    let bad = bad.to_hex();
    if let [good] = &marks.goods[..] {
        args.push(format!("{}..{bad}", good.to_hex()));
    } else {
        args.push(bad);
        args.extend(marks.goods.iter().map(|good| format!("^{}", good.to_hex())));
    }
    crate::factory::git_dispatch::dispatch_git_leaf(command, &args)
}
