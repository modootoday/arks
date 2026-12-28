//! What stops a rebase before a step of it runs: a todo list with a line that
//! cannot run, a list that lost a commit, and a rebase that runs already.
//!
//! Cite: git-rebase(1), `rebase.missingCommitsCheck` in git-config(1),
//! <https://git-scm.com/docs/git-rebase>.

use super::state::{read_lines, write_state};
use super::{Item, Opts, Parsed};
use crate::cmd::shared::{abbrev_hex, peel_tags, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_config::ConfigSet;
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// The list as it was before the user edited it.
const BEFORE_EDIT: &str = "git-rebase-todo.backup";
/// Present while the list lacks commits and the user asked for an error.
const LACKING: &str = "dropped";

const HOW_TO_FIX: &str = "You can fix this with 'git rebase --edit-todo' and then run 'git rebase --continue'.\nOr you can abort the rebase with 'git rebase --abort'.";

/// What a command of the list takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Takes {
    Commit,
    /// A commit that goes into the one before it.
    Meld,
    Text,
    Nothing,
}

/// The full name of a command and what it takes.
fn command(word: &str) -> Option<(&'static str, Takes)> {
    Some(match word {
        "pick" | "p" => ("pick", Takes::Commit),
        "reword" | "r" => ("reword", Takes::Commit),
        "edit" | "e" => ("edit", Takes::Commit),
        "drop" | "d" => ("drop", Takes::Commit),
        "squash" | "s" => ("squash", Takes::Meld),
        "fixup" | "f" => ("fixup", Takes::Meld),
        "exec" | "x" => ("exec", Takes::Text),
        "label" | "l" => ("label", Takes::Text),
        "reset" | "t" => ("reset", Takes::Text),
        "merge" | "m" => ("merge", Takes::Text),
        "update-ref" | "u" => ("update-ref", Takes::Text),
        "break" | "b" => ("break", Takes::Nothing),
        "noop" => ("noop", Takes::Nothing),
        _ => return None,
    })
}

/// The word for the commit in the arguments of `name`.
fn commit_word<'a>(name: &str, args: &'a str) -> &'a str {
    let mut words = args.split_whitespace();
    match words.next() {
        Some("-C" | "-c") if name == "fixup" => words.next().unwrap_or(""),
        word => word.unwrap_or(""),
    }
}

/// What git says about a merge commit in a line that cannot take one.
fn refuse_merge(repo: &Repository, name: &str, takes: Takes) -> Option<String> {
    let instead = match name {
        _ if takes == Takes::Meld => {
            return Some("error: cannot squash merge commit into another commit".into());
        }
        "pick" => "replay the merge, use 'merge -C' on the commit.",
        "reword" => {
            "replay the merge and reword the commit message, use\nhint: 'merge -c' on the commit"
        }
        "edit" => {
            "replay the merge, use 'merge -C' on the commit, and then\nhint: 'break' to give the control back to you so that you can\nhint: do 'git commit --amend && git rebase --continue'."
        }
        _ => return None,
    };
    let mut said = format!("error: '{name}' does not accept merge commits");
    let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if config.get_bool("advice.rebaseTodoError") != Some(false) {
        said += &format!(
            "\nhint: '{name}' does not take a merge commit. If you wanted to\nhint: {instead}\nhint: Disable this message with \"git config set advice.rebaseTodoError false\""
        );
    }
    Some(said)
}

/// `rev` as a commit, or what git says about it.
fn commit(repo: &Repository, rev: &str) -> Result<Oid, String> {
    let unknown = || format!("error: could not parse '{rev}'");
    let named = resolve_rev(repo, rev).map_err(|_| unknown())?;
    let oid = peel_tags(repo, &named).map_err(|_| unknown())?;
    let kind = repo.get_object(&oid).map_err(|_| unknown())?.kind;
    let kind = match kind {
        ObjectKind::Blob => "blob",
        ObjectKind::Tree => "tree",
        _ => return Ok(oid),
    };
    Err(format!(
        "error: object {} is a {kind}, not a commit",
        oid.to_hex()
    ))
}

fn is_merge(repo: &Repository, oid: &Oid) -> bool {
    super::read_commit(repo, oid).is_ok_and(|c| c.parents.len() > 1)
}

/// What git says about a name that `update-ref` cannot take.
fn bad_ref(name: &str) -> Option<String> {
    if !arks_refs::is_valid_refname_allow_onelevel(name) {
        return Some(format!("error: '{name}' is not a valid refname"));
    }
    (!name.contains('/')).then(|| {
        format!("error: update-ref requires a fully qualified refname e.g. refs/heads/{name}")
    })
}

/// Every line of `text` that cannot run. `started`: a step has run already,
/// so there is a commit to meld into.
fn faults(repo: &Repository, text: &str, started: bool) -> Vec<String> {
    let mut found = Vec::new();
    let mut previous = started;
    let mut rest = text;
    let mut number = 0;
    while !rest.is_empty() {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let here = std::mem::replace(&mut rest, after);
        number += 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (word, args) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let args = args.trim_start();
        let fault = match command(word) {
            None => Some(format!("error: invalid command '{word}'")),
            Some((_, Takes::Nothing)) if args.is_empty() => None,
            Some((name, Takes::Nothing)) => {
                // git quotes everything from there on.
                let from = here.find(args).unwrap_or(0);
                Some(format!(
                    "error: {name} does not accept arguments: '{}'",
                    &here[from..]
                ))
            }
            Some((name, _)) if args.is_empty() => {
                Some(format!("error: missing arguments for {name}"))
            }
            Some(("update-ref", _)) => bad_ref(args),
            Some((_, Takes::Text)) => None,
            Some((name, takes)) => match commit(repo, commit_word(name, args)) {
                Err(said) => Some(said),
                Ok(oid) if is_merge(repo, &oid) => refuse_merge(repo, name, takes),
                Ok(_) => None,
            },
        };
        if let Some(fault) = fault {
            found.push(format!("{fault}\nerror: invalid line {number}: {line}"));
            continue;
        }
        match command(word) {
            Some((name, Takes::Meld)) if !previous => {
                found.push(format!("error: cannot '{name}' without a previous commit"))
            }
            Some(("drop" | "noop", _)) => {}
            _ => previous = true,
        }
    }
    found
}

/// The commits that the lines name, in their order.
fn commits(repo: &Repository, lines: &[String]) -> Vec<Oid> {
    lines
        .iter()
        .filter_map(|line| {
            let (word, args) = line.split_once(char::is_whitespace)?;
            match command(word)? {
                (name, Takes::Commit | Takes::Meld) => commit(repo, commit_word(name, args)).ok(),
                _ => None,
            }
        })
        .collect()
}

/// `rebase.missingCommitsCheck`: `None` to ignore, else whether it is an error.
fn missing_is_error(repo: &Repository) -> Option<bool> {
    let value =
        arks_config::ConfigSet::load(Some(repo.common_dir())).get("rebase.missingCommitsCheck")?;
    match value.to_ascii_lowercase().as_str() {
        "warn" => Some(false),
        "error" => Some(true),
        "ignore" => None,
        _ => {
            eprintln!(
                "warning: unrecognized setting {value} for option rebase.missingCommitsCheck. Ignoring."
            );
            None
        }
    }
}

/// The commits that are in the list from before the edit and not in this one.
fn lacking(repo: &Repository, dir: &Path) -> CliResult<Option<String>> {
    let kept: HashSet<Oid> = commits(repo, &read_lines(&dir.join("git-rebase-todo")))
        .into_iter()
        .collect();
    let mut out = String::new();
    for oid in commits(repo, &read_lines(&dir.join(BEFORE_EDIT)))
        .iter()
        .rev()
        .filter(|oid| !kept.contains(*oid))
    {
        let c = super::read_commit(repo, oid)?;
        let subject = crate::cmd::log_format::subject_line(&c.message);
        out.push_str(&format!(" - {} {subject}\n", abbrev_hex(repo, oid, 7)));
    }
    Ok((!out.is_empty()).then(|| {
        format!(
            "Warning: some commits may have been dropped accidentally.\nDropped commits (newer to older):\n{out}To avoid this message, use \"drop\" to explicitly remove a commit.\n\nUse 'git config rebase.missingCommitsCheck' to change the level of warnings.\nThe possible behaviours are: ignore, warn, error.\n\n{HOW_TO_FIX}"
        )
    }))
}

/// Check the list that the user edited; `text` is it without comments.
fn edited(dir: &Path, text: &str) -> CliResult<()> {
    let repo = open_repo()?;
    let mut found = faults(&repo, text, dir.join("done").exists());
    if !found.is_empty() {
        found.push(HOW_TO_FIX.into());
        return Err(CliError::Exit(1, found.join("\n")));
    }
    let _ = fs::remove_file(dir.join(LACKING));
    let Some(error) = missing_is_error(&repo) else {
        return Ok(());
    };
    match lacking(&repo, dir)? {
        Some(said) if error => {
            fs::write(dir.join(LACKING), "")?;
            Err(CliError::Exit(1, said))
        }
        Some(said) => {
            eprintln!("{said}");
            Ok(())
        }
        None => Ok(()),
    }
}

fn without_comments(dir: &Path) -> String {
    let lines = read_lines(&dir.join("git-rebase-todo"));
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Before the first step of `rebase -i`; `before` is the list that the user
/// was given.
pub(super) fn first(dir: &Path, before: &str) -> CliResult<()> {
    write_state(dir, BEFORE_EDIT, before)?;
    edited(dir, &without_comments(dir))
}

/// Before `--continue` and `--skip` go on. Nobody edits the list of the apply backend: a step
/// that cannot be read stops it when its turn comes.
pub(super) fn go_on(dir: &Path) -> CliResult<()> {
    if dir.ends_with("rebase-apply") {
        return Ok(());
    }
    let repo = open_repo()?;
    let text = fs::read_to_string(dir.join("git-rebase-todo")).unwrap_or_default();
    let mut found = faults(&repo, &text, dir.join("done").exists());
    if !found.is_empty() {
        found.push("error: please fix this using 'git rebase --edit-todo'.".into());
        return Err(CliError::Exit(1, found.join("\n")));
    }
    if dir.join(LACKING).exists() {
        if let Some(said) = lacking(&repo, dir)? {
            return Err(CliError::Exit(1, said));
        }
        fs::remove_file(dir.join(LACKING))?;
    }
    Ok(())
}

/// `--edit-todo`. A list that was wrong before is still compared with the one
/// before that.
pub(super) fn edit_todo(dir: &Path) -> CliResult<()> {
    // As git: any rebase of the merge backend, started with `-i` or not.
    if dir.ends_with("rebase-apply") {
        return Err(CliError::fatal(
            "The --edit-todo action can only be used during interactive rebase.",
        ));
    }
    let path = dir.join("git-rebase-todo");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let found = faults(&open_repo()?, &text, dir.join("done").exists());
    for fault in &found {
        eprintln!("{fault}");
    }
    if found.is_empty() && !dir.join(LACKING).exists() {
        write_state(dir, BEFORE_EDIT, &text)?;
    }
    if let Some(editor) = super::sequence_editor()
        && let Err(e) = super::run_editor(&editor, &path)
    {
        write_state(dir, "git-rebase-todo", &text)?;
        return Err(e);
    }
    edited(dir, &without_comments(dir))
}

/// The backend that the last of `--apply`, `--merge` and `--interactive` names.
pub(super) fn backend(p: &Parsed) -> Option<&'static str> {
    p.items.iter().rev().find_map(|it| match it {
        Item::Opt {
            key, neg: false, ..
        } => ["apply", "merge", "interactive"]
            .into_iter()
            .find(|name| name == key),
        _ => None,
    })
}

/// Does `rebase.backend` ask for the apply backend? It counts where no option names or needs
/// one of the two. Cite: <https://git-scm.com/docs/git-config>.
pub(super) fn is_apply_by_setting(p: &Parsed, config: &ConfigSet) -> CliResult<bool> {
    let needs_merge = ["empty", "strategy", "strategy-option", "exec"]
        .iter()
        .any(|name| !p.values(name).is_empty())
        || ["keep-empty", "reapply-cherry-picks"]
            .iter()
            .any(|name| p.flag(name).is_some())
        || [
            "ignore-whitespace",
            "update-refs",
            "rebase-merges",
            "autosquash",
        ]
        .iter()
        .any(|name| p.on(name))
        || (p.on("root") && p.value("onto").is_none());
    if backend(p).is_some() || needs_merge {
        return Ok(false);
    }
    match config.get("rebase.backend").as_deref() {
        None | Some("merge") => Ok(false),
        Some("apply") => Ok(true),
        Some(name) => Err(CliError::fatal(format!("Unknown rebase backend: {name}"))),
    }
}

/// `am` keeps its state where the apply backend does.
pub(super) fn refuse_during_am(repo: &Repository) -> CliResult<()> {
    if repo.git_dir().join("rebase-apply/applying").exists() {
        return Err(CliError::fatal(
            "It looks like 'git am' is in progress. Cannot rebase.",
        ));
    }
    Ok(())
}

/// Refuse to start while a rebase runs.
pub(super) fn refuse_second(repo: &Repository, p: &Parsed, o: &Opts) -> CliResult<()> {
    refuse_during_am(repo)?;
    let Some(dir) = super::state_dir(repo) else {
        return Ok(());
    };
    let applies = dir.ends_with("rebase-apply");
    match backend(p) {
        Some("apply") if !applies => {}
        Some("merge" | "interactive") if applies => {}
        _ if applies && o.keep_empty => {
            return Err(CliError::fatal("--keep-empty requires the merge backend"));
        }
        _ => {
            let work = work_tree(repo)?;
            let shown = dir.strip_prefix(&work).unwrap_or(&dir).display();
            let name = if applies {
                "rebase-apply"
            } else {
                "rebase-merge"
            };
            return Err(CliError::fatal(format!(
                "It seems that there is already a {name} directory, and\nI wonder if you are in the middle of another rebase.  If that is the\ncase, please try\n\tgit rebase (--continue | --abort | --skip)\nIf that is not the case, please\n\trm -fr \"{shown}\"\nand run me again.  I am stopping in case you still have something\nvaluable there.\n"
            )));
        }
    }
    Err(CliError::fatal(
        "apply options and merge options cannot be used together",
    ))
}
