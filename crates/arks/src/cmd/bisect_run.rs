//! `bisect run <cmd> [<args>...]`.
//!
//! Cite: <https://git-scm.com/docs/git-bisect> ("Bisect run"): exit 0 → good;
//! 1–127 (except 125) → bad; 125 → skip; ≥128 → abort.

use crate::cmd::bisect::{Step, check_out, commit_under_test, mark, printed, skip};
use crate::cmd::bisect_state::{Marks, State, quoted};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use std::process::Command;

/// `bisect run <cmd> [args...]`: mark by the exit status of the command until
/// the first bad commit is known.
pub(crate) fn bisect_run(args: &[String]) -> CliResult<()> {
    if args.is_empty() {
        return Err(CliError::Exit(
            1,
            "error: 'git bisect run' failed: no command provided.".into(),
        ));
    }
    let repo = open_repo()?;
    let state = State::of(&repo);
    let marks = Marks::read(&repo)?;
    if !state.started() || marks.bad.is_none() || marks.goods.is_empty() {
        return Err(CliError::silent(1));
    }
    let words: Vec<String> = args.iter().map(|word| quoted(word)).collect();
    let command = words.join(" ");
    let mut first = true;
    loop {
        let code = run_once(args, &command)?;
        if first && matches!(code, 126 | 127) {
            check_command_on_good(args, &command)?;
        }
        first = false;
        let (term_bad, term_good) = state.terms();
        let (term, marked) = match code {
            0 => (term_good.clone(), mark(&term_good, &[])),
            125 => ("skip".to_string(), skip(&[])),
            1..=127 => (term_bad.clone(), mark(&term_bad, &[])),
            _ => {
                return Err(CliError::Exit(
                    code.wrapping_neg().to_le_bytes()[0],
                    format!(
                        "error: bisect run failed: exit code {code} from {command} is < 0 or >= 128"
                    ),
                ));
            }
        };
        let step = marked.map_err(|e| {
            let n = if let CliError::Exit(n, _) = e { n } else { 1 };
            let why = format!("'git bisect {term}' exited with error code -{n}");
            CliError::Exit(
                n,
                format!("{}\nerror: bisect run failed: {why}", printed(&e)),
            )
        })?;
        match step {
            Step::Test => {}
            Step::Found => {
                println!("bisect found first '{}' commit", state.terms().0);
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
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("{}: Permission denied", args[0]);
            return Ok(126);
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
/// It is run once more on a good commit: the same code there, or one that
/// stops a run, ends it.
fn check_command_on_good(args: &[String], command: &str) -> CliResult<()> {
    let mut repo = open_repo()?;
    let tested = commit_under_test(&repo)?;
    let marks = Marks::read(&repo)?;
    let Some(good) = marks.goods.first() else {
        return Ok(());
    };
    check_out(&mut repo, good)?;
    let code = run_once(args, command)?;
    let refused = match code {
        126 | 127 => Some(format!("bogus exit code {code} for good revision")),
        0..=127 => None,
        _ => Some(format!("unable to verify {command} on good revision")),
    };
    if let Some(why) = &refused {
        eprintln!("error: {why}");
    }
    check_out(&mut repo, &tested)?;
    match refused {
        Some(_) => Err(CliError::silent(1)),
        None => Ok(()),
    }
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
            .arg(crate::cmd::hooks::shell_path_arg(std::path::Path::new(
                prog,
            )))
            .args(&args[1..])
            .status(),
        Err(e) => Err(e),
    }
}
