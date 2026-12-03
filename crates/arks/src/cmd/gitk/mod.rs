//! Native `arks gitk`: terminal 3-pane TUI and `--web` local SVG DAG viewer.
//!
//! Zero Tcl/Tk or external desktop GUI toolkit dependencies; compatible across
//! all static targets and `#![deny(unsafe_code)]`.

#![deny(unsafe_code)]
#![allow(dead_code)] // Wired by factory::git_dispatch in Layer 4a.

pub mod model;
pub mod tui;
pub mod web;

use crate::cmd::diffcore::options::Args;
use crate::cmd::revwalk::RevOpts;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;

pub const GITK_USAGE: &str = "\
usage: gitk [<options>] [<revision-range>] [-- <path>...]

    --web                 start local HTTP DAG graph viewer on 127.0.0.1
    --port <n>            port for --web listener (0 for ephemeral)
    --no-browser          do not attempt to open a web browser in --web mode
    --select-commit=<rev> select the given commit on startup
    -S <string>           look for differences changing occurrences of <string>
    --all                 show all refs
    --branches[=<pat>]    show branch refs matching <pat>
    --tags[=<pat>]        show tag refs matching <pat>
    --remotes[=<pat>]     show remote-tracking refs matching <pat>
    -n, --max-count=<n>   limit the number of commits to show
    --since=<date>        show commits more recent than a specific date
    --until=<date>        show commits older than a specific date
    --author=<pattern>    limit commits to matching authors
    --grep=<pattern>      limit commits to matching log messages
    --first-parent        follow only the first parent commit on merges
    --merges              show only merge commits
    --no-merges           do not show merge commits
    --version             show arks gitk version
    -h, --help            show this help";

#[derive(Clone, Debug, Default)]
pub struct GitkOpts {
    pub web: bool,
    pub port: Option<u16>,
    pub no_browser: bool,
    pub pickaxe: Option<String>,
    pub select_commit: Option<String>,
    pub rev: RevOpts,
}

#[derive(Clone, Debug)]
pub enum GitkAction {
    Run(Box<GitkOpts>),
    Version,
    Help,
}

/// Parse `gitk(1)`-compatible CLI options and revision filters.
pub fn parse_args(args: &[String]) -> CliResult<GitkAction> {
    let mut opts = GitkOpts::default();
    let dashdash = args.iter().position(|a| a == "--");
    let (head, tail) = match dashdash {
        Some(idx) => (&args[..idx], &args[idx + 1..]),
        None => (args, &[][..]),
    };
    opts.rev.specs.extend(tail.iter().cloned());

    let mut a = Args::new(head);
    while a.i < head.len() {
        let cur = a.cur().to_string();
        if cur == "--version" {
            return Ok(GitkAction::Version);
        }
        if cur == "-h" || cur == "--help" {
            return Ok(GitkAction::Help);
        }
        if cur == "--web" {
            opts.web = true;
            a.i += 1;
            continue;
        }
        if cur == "--no-browser" {
            opts.no_browser = true;
            a.i += 1;
            continue;
        }
        if let Some(v) = a.long_req("--port")? {
            let port: u16 = v
                .parse()
                .map_err(|_| CliError::Exit(129, format!("invalid port '{v}'\n{GITK_USAGE}")))?;
            opts.port = Some(port);
            a.i += 1;
            continue;
        }
        if let Some(v) = a.long_req("--select-commit")? {
            opts.select_commit = Some(v);
            a.i += 1;
            continue;
        }
        if let Some(v) = a.short_req('S')? {
            opts.pickaxe = Some(v);
            a.i += 1;
            continue;
        }
        if opts.rev.take(&mut a)? {
            a.i += 1;
            continue;
        }
        if cur.starts_with('-') && cur.len() > 1 {
            return Err(CliError::Exit(
                129,
                format!("unknown option: {cur}\n{GITK_USAGE}"),
            ));
        }
        opts.rev.push_rev(&cur);
        a.i += 1;
    }
    Ok(GitkAction::Run(Box::new(opts)))
}

/// Entrypoint for `arks gitk` / `git gitk`.
pub fn cmd_gitk(args: &[String]) -> CliResult<()> {
    match parse_args(args)? {
        GitkAction::Version => {
            println!("arks gitk version {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        GitkAction::Help => {
            println!("{GITK_USAGE}");
            Ok(())
        }
        GitkAction::Run(opts) => {
            let repo = open_repo()?;
            let mut model = model::GitkModel::load(repo, &opts)?;
            if opts.web {
                web::run(&mut model, &opts)
            } else {
                tui::run(&mut model, &opts)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn parse_args_version_and_help() {
        assert!(matches!(
            parse_args(&s(&["--version"])).unwrap(),
            GitkAction::Version
        ));
        assert!(matches!(parse_args(&s(&["-h"])).unwrap(), GitkAction::Help));
        assert!(matches!(
            parse_args(&s(&["--help"])).unwrap(),
            GitkAction::Help
        ));
    }

    #[test]
    fn parse_args_supports_gitk_and_web_flags() {
        let act = parse_args(&s(&[
            "--web",
            "--port",
            "8787",
            "--no-browser",
            "--all",
            "--branches=feat/*",
            "--tags",
            "--remotes",
            "-n",
            "15",
            "--since=2025-01-01",
            "--until=2026-12-31",
            "--author=Alice",
            "--grep=fix",
            "-S",
            "needle",
            "--select-commit=HEAD~1",
            "--first-parent",
            "--no-merges",
            "main..HEAD",
            "--",
            "src/lib.rs",
        ]))
        .unwrap();
        let GitkAction::Run(opts) = act else {
            panic!("expected Run");
        };
        assert!(opts.web);
        assert_eq!(opts.port, Some(8787));
        assert!(opts.no_browser);
        assert_eq!(opts.pickaxe.as_deref(), Some("needle"));
        assert_eq!(opts.select_commit.as_deref(), Some("HEAD~1"));
        assert_eq!(opts.rev.max_count, Some(15));
        assert!(opts.rev.first_parent);
        assert_eq!(opts.rev.max_parents, Some(1));
        assert_eq!(opts.rev.authors, vec!["Alice"]);
        assert_eq!(opts.rev.greps, vec!["fix"]);
        assert_eq!(opts.rev.specs, vec!["src/lib.rs"]);
        assert!(opts.rev.has_ref_selection());
        assert!(opts.rev.revs.iter().any(|r| r == "main..HEAD"));
    }

    #[test]
    fn parse_args_rejects_unknown_and_bad_port() {
        let err = parse_args(&s(&["--unknown-gitk-flag"])).unwrap_err();
        assert!(matches!(err, CliError::Exit(129, _)));
        let bad_port = parse_args(&s(&["--web", "--port=abc"])).unwrap_err();
        assert!(matches!(bad_port, CliError::Exit(129, _)));
    }
}
