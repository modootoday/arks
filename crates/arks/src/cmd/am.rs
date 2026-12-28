//! `git am`: every option of `git am -h`.
//!
//! The mailbox is split into `.git/rebase-apply/0001`, `0002`, ... with
//! `next` / `last` counters; each message is applied to HEAD and committed
//! with the mail's author and date. A patch that does not apply stops the
//! run with the state on disk for `--continue` (`--resolved`), `--skip`,
//! `--abort`, `--quit` and `--show-current-patch`; with `--3way` the patch
//! is merged with its pre-image blob and conflicts land in the index.
//! Cite: <https://git-scm.com/docs/git-am> (behaviour, not code).

use crate::cmd::apply_counts::{Reading, checked};
use crate::cmd::opt_parse::{Item, Mode, Parsed, parse};
use crate::cmd::patch::parse_rfc2822_date;
use crate::cmd::patch_hooks;
use crate::cmd::rebase;
use crate::cmd::replay::{PathDelta, put_blob};
use crate::cmd::shared::{commit_signature, committer_signature};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_object::{FilePatch, MailMessage, NameRules};
use arks_object::{apply_hunks, parse_mailbox, parse_unified_diff_as};
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) mod clean_index;
mod half_way;
mod in_the_way;
mod leftover;
mod lock;
mod modes;
mod moved;
mod names;
mod three_way;

#[derive(Clone, Default)]
struct Opts {
    three_way: bool,
    quiet: bool,
    signoff: bool,
    keep: bool,
    keep_non_patch: bool,
    message_id: bool,
    scissors: bool,
    no_verify: bool,
    strip: usize,
    directory: Option<String>,
    rules: Vec<(String, bool)>,
    committer_date_is_author_date: bool,
    ignore_date: bool,
    empty: String,
    sign_args: Vec<String>,
    whitespace: Option<String>,
    reject: bool,
}

fn options(p: &Parsed) -> CliResult<Opts> {
    let mut o = Opts {
        three_way: p.on("3way"),
        quiet: p.on("quiet"),
        signoff: p.on("signoff"),
        keep: p.on("keep"),
        keep_non_patch: p.on("keep-non-patch"),
        message_id: p.on("message-id"),
        scissors: p.on("scissors"),
        no_verify: p.on("no-verify"),
        strip: 1,
        directory: p.value("directory"),
        rules: Vec::new(),
        committer_date_is_author_date: p.on("committer-date-is-author-date"),
        ignore_date: p.on("ignore-date"),
        empty: p.value("empty").unwrap_or_else(|| "stop".into()),
        sign_args: crate::cmd::commit::sign_args(p),
        whitespace: p.value("whitespace"),
        reject: p.on("reject"),
    };
    if !matches!(o.empty.as_str(), "stop" | "drop" | "keep" | "die" | "asis") {
        return Err(CliError::Exit(
            129,
            format!("error: invalid value for '--empty': '{}'", o.empty),
        ));
    }
    if let Some(q) = p.value("quoted-cr")
        && !matches!(q.as_str(), "nowarn" | "warn" | "strip")
    {
        return Err(CliError::Exit(
            129,
            format!("error: bad action '{q}' for '--quoted-cr'"),
        ));
    }
    if let Some(f) = p.value("patch-format") {
        match f.as_str() {
            "mbox" | "mboxrd" => {}
            "stgit" | "stgit-series" | "hg" => {
                return Err(CliError::NotImplemented(format!(
                    "am --patch-format={f} is not implemented"
                )));
            }
            other => {
                return Err(CliError::Exit(
                    129,
                    format!("error: invalid value for '--patch-format': '{other}'"),
                ));
            }
        }
    }
    if let Some(n) = p.value("-p") {
        o.strip = n.parse().map_err(|_| {
            CliError::Exit(129, "error: switch `p' expects a numerical value".into())
        })?;
    }
    for it in &p.items {
        if let Item::Opt {
            key: k @ ("include" | "exclude"),
            val: Some(v),
            neg: false,
        } = it
        {
            o.rules.push((v.clone(), *k == "include"));
        }
    }
    Ok(o)
}

fn state_dir(repo: &Repository) -> PathBuf {
    repo.git_dir().join("rebase-apply")
}

/// In the state directory while a change in the index has stopped a mail before it was read.
/// What is staged then is not the mail, so `--continue` must not commit it.
const NOT_BEGUN: &str = "not-begun";

pub fn cmd_am(args: &[String]) -> CliResult<()> {
    let p = parse("am", args, crate::cmd::porcelain_opts::AM, Mode::default())?;
    let repo = open_repo()?;
    let dir = state_dir(&repo);
    let action = [
        "continue",
        "resolved",
        "skip",
        "abort",
        "quit",
        "show-current-patch",
        "allow-empty",
    ]
    .into_iter()
    .find(|a| p.flag(a).is_some() || p.last(a).is_some());
    if let Some(a) = action {
        if !leftover::check_action(&dir, a)? {
            return Ok(());
        }
        drop(repo);
        if leftover::is_rebase(&dir) && !matches!(a, "abort" | "quit") {
            return match a {
                "show-current-patch" => rebase::by_am::show(&dir, p.value(a).as_deref()),
                _ => rebase::by_am::go_on(&dir, a, p.on("quiet")),
            };
        }
        let missing = match a {
            "continue" | "resolved" | "allow-empty" => {
                Some("cannot resume: .git/rebase-apply/final-commit does not exist.")
            }
            "show-current-patch" if p.value(a).as_deref() == Some("diff") => {
                Some("failed to read '.git/rebase-apply/patch': No such file or directory")
            }
            _ => None,
        };
        if let Some(text) = missing.filter(|_| dir.join(NOT_BEGUN).exists()) {
            return Err(CliError::fatal(text));
        }
        return match a {
            "continue" | "resolved" => resume(&dir, true),
            "allow-empty" => {
                // Record the stopped (empty) patch as an empty commit.
                let repo = open_repo()?;
                let n = read_num(&dir, "next")?;
                let raw = fs::read_to_string(dir.join(format!("{n:04}")))?;
                let msgs = parse_mailbox(&raw).map_err(|e| CliError::fatal(e.to_string()))?;
                let o = read_opts(&dir);
                let head_map = crate::cmd::shared::head_blob_map(&repo)?;
                drop(repo);
                if let Some(m) = msgs.first() {
                    commit_message(m, &o, &head_map, (&[], &modes::Modes::new()), None)?;
                }
                bump(&dir)?;
                resume(&dir, false)
            }
            "skip" => {
                let repo = open_repo()?;
                let work = work_tree(&repo)?;
                clean_index::clean_index(&repo, &work, &repo.head_oid()?)?;
                bump(&dir)?;
                drop(repo);
                resume(&dir, false)
            }
            "abort" if lock::goes_back(&dir) => moved::abort(&dir),
            // Before a mail was read there is nothing to go back from: what is staged stays.
            "abort" | "quit" => Ok(fs::remove_dir_all(&dir)?),
            _ => {
                let mode = p
                    .value("show-current-patch")
                    .unwrap_or_else(|| "raw".into());
                let next = read_num(&dir, "next")?;
                let raw = fs::read_to_string(dir.join(format!("{next:04}")))?;
                match mode.as_str() {
                    "diff" => {
                        // Everything after the message: the `---` line onwards.
                        let start = raw
                            .find("\n---\n")
                            .map(|i| i + 1)
                            .or_else(|| raw.find("\ndiff --git ").map(|i| i + 1))
                            .unwrap_or(0);
                        let mut text = raw[start..].to_string();
                        if !text.ends_with('\n') {
                            text.push('\n');
                        }
                        print!("{text}");
                    }
                    "raw" => print!("{raw}"),
                    other => {
                        return Err(CliError::Exit(
                            129,
                            format!("error: invalid value for '--show-current-patch': '{other}'"),
                        ));
                    }
                }
                Ok(())
            }
        };
    }
    let o = options(&p)?;
    let interactive = p.on("interactive");
    let files = {
        let mut f = p.args();
        f.extend(p.after_dashdash());
        f
    };
    leftover::check_mails(&dir)?;
    // Read the mailbox(es).
    let mut texts = Vec::new();
    if files.is_empty() {
        texts.push(std::io::read_to_string(std::io::stdin())?);
    }
    for f in &files {
        let path = PathBuf::from(f);
        if path.is_dir() {
            return Err(CliError::NotImplemented(
                "am of a Maildir directory is not implemented".into(),
            ));
        }
        let bytes = fs::read(&path)
            .map_err(|e| CliError::fatal(format!("could not open '{f}' for reading: {e}")))?;
        texts.push(String::from_utf8_lossy(&bytes).into_owned());
    }
    // Each for itself: one that is cut off must not take in the next.
    texts.retain(|text| !text.trim().is_empty());
    if texts.is_empty() {
        // Nothing to apply: git records ORIG_HEAD and succeeds.
        if let Ok(h) = repo.head_oid() {
            let mut r = open_repo()?;
            let _ = r.refs_mut().update("ORIG_HEAD", &h, None);
        }
        return Ok(());
    }
    let mut messages = Vec::new();
    for text in &texts {
        let read =
            parse_mailbox(text).map_err(|_| CliError::fatal("Patch format detection failed."))?;
        messages.extend(read);
    }
    // Split into the state directory first, as git does.
    fs::create_dir_all(&dir)?;
    let head = repo.head_oid()?;
    fs::write(dir.join("orig-head"), format!("{}\n", head.to_hex()))?;
    for (k, m) in messages.iter().enumerate() {
        fs::write(dir.join(format!("{:04}", k + 1)), &m.raw)?;
    }
    fs::write(dir.join("next"), "1\n")?;
    fs::write(dir.join("last"), format!("{}\n", messages.len()))?;
    fs::write(dir.join("applying"), "")?;
    moved::head_is_ours(&dir, &repo)?;
    write_opts(&dir, &o)?;
    {
        let mut r = open_repo()?;
        let _ = r.refs_mut().update("ORIG_HEAD", &head, None);
    }
    // The commit where a rebase has stopped is not the one that the mails stop at.
    let _ = fs::remove_file(repo.git_dir().join("REBASE_HEAD"));
    drop(repo);
    if interactive {
        let first = &messages[0];
        println!(
            "Commit Body is:\n--------------------------\n{}\n--------------------------",
            first.message.trim_end()
        );
        print!("Apply? [y]es/[n]o/[e]dit/[v]iew patch/[a]ccept all: ");
        use std::io::Write;
        std::io::stdout().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            return Err(CliError::fatal("unable to read from stdin; aborting"));
        }
        if line.trim().starts_with('n') {
            bump(&dir)?;
        }
    }
    lock::refuse_to_begin(&open_repo()?, &dir)?;
    resume(&dir, false)
}

fn read_num(dir: &Path, name: &str) -> CliResult<usize> {
    fs::read_to_string(dir.join(name))?
        .trim()
        .parse()
        .map_err(|_| CliError::Msg(format!("corrupt rebase-apply/{name}")))
}

fn bump(dir: &Path) -> CliResult<()> {
    patch_hooks::forget(dir);
    let _ = fs::remove_file(dir.join(NOT_BEGUN));
    let n = read_num(dir, "next")?;
    fs::write(dir.join("next"), format!("{}\n", n + 1))?;
    Ok(())
}

fn write_opts(dir: &Path, o: &Opts) -> CliResult<()> {
    let mut s = String::new();
    let mut flag = |k: &str, v: bool| {
        if v {
            s.push_str(&format!("{k}\n"));
        }
    };
    flag("3way", o.three_way);
    flag("quiet", o.quiet);
    flag("signoff", o.signoff);
    flag("keep", o.keep);
    flag("keep-non-patch", o.keep_non_patch);
    flag("message-id", o.message_id);
    flag("scissors", o.scissors);
    flag("no-verify", o.no_verify);
    flag(
        "committer-date-is-author-date",
        o.committer_date_is_author_date,
    );
    flag("ignore-date", o.ignore_date);
    flag("reject", o.reject);
    if let Some(w) = &o.whitespace {
        s.push_str(&format!("whitespace={w}\n"));
    }
    s.push_str(&format!("strip={}\n", o.strip));
    if let Some(d) = &o.directory {
        s.push_str(&format!("directory={d}\n"));
    }
    for (g, inc) in &o.rules {
        s.push_str(&format!(
            "{}={g}\n",
            if *inc { "include" } else { "exclude" }
        ));
    }
    s.push_str(&format!("empty={}\n", o.empty));
    for a in &o.sign_args {
        s.push_str(&format!("sign={a}\n"));
    }
    fs::write(dir.join("arks-opts"), s)?;
    Ok(())
}

fn read_opts(dir: &Path) -> Opts {
    let mut o = Opts {
        strip: 1,
        empty: "stop".into(),
        ..Opts::default()
    };
    let text = fs::read_to_string(dir.join("arks-opts")).unwrap_or_default();
    for l in text.lines() {
        match l.split_once('=') {
            Some(("strip", v)) => o.strip = v.parse().unwrap_or(1),
            Some(("directory", v)) => o.directory = Some(v.to_string()),
            Some(("include", v)) => o.rules.push((v.to_string(), true)),
            Some(("exclude", v)) => o.rules.push((v.to_string(), false)),
            Some(("empty", v)) => o.empty = v.to_string(),
            Some(("sign", v)) => o.sign_args.push(v.to_string()),
            Some(("whitespace", v)) => o.whitespace = Some(v.to_string()),
            _ => match l {
                "3way" => o.three_way = true,
                "quiet" => o.quiet = true,
                "signoff" => o.signoff = true,
                "keep" => o.keep = true,
                "keep-non-patch" => o.keep_non_patch = true,
                "message-id" => o.message_id = true,
                "scissors" => o.scissors = true,
                "no-verify" => o.no_verify = true,
                "committer-date-is-author-date" => o.committer_date_is_author_date = true,
                "ignore-date" => o.ignore_date = true,
                "reject" => o.reject = true,
                _ => {}
            },
        }
    }
    o
}

/// Apply messages `next..=last`; `commit_stopped` first commits the index
/// for the stopped message (`--continue`).
fn resume(dir: &Path, commit_stopped: bool) -> CliResult<()> {
    let o = read_opts(dir);
    if commit_stopped {
        let mut repo = open_repo()?;
        let index = read_index(&repo)?;
        if index.entries.iter().any(|e| e.stage() != 0) {
            return Err(CliError::Exit(
                128,
                "You still have unmerged paths in your index.\nYou should 'git add' each file with resolved conflicts to mark them as such.\nYou might run `git rm` on a file to accept \"deleted by them\" for it.".into(),
            ));
        }
        let n = read_num(dir, "next")?;
        let raw = fs::read_to_string(dir.join(format!("{n:04}")))?;
        let msgs = parse_mailbox(&raw).map_err(|e| CliError::fatal(e.to_string()))?;
        let Some(msg) = msgs.first() else {
            return Err(CliError::fatal("corrupt rebase-apply patch"));
        };
        let head_map = crate::cmd::shared::head_blob_map(&repo)?;
        let staged: std::collections::HashMap<String, arks_oid::Oid> = index
            .entries
            .iter()
            .map(|e| (e.path.clone(), e.oid))
            .collect();
        let is_same = |head| {
            let staged = crate::cmd::merge_strategies::staged_changes(&repo, &head);
            staged.map(|paths| paths.is_empty())
        };
        if staged == head_map && repo.head_oid().map_or(Ok(true), is_same)? {
            return Err(CliError::Exit(
                128,
                format!(
                    "Applying: {}\nNo changes - did you forget to use 'git add'?\nIf there is nothing left to stage, chances are that something else\nalready introduced the same changes; you might want to skip this patch.",
                    message_subject(msg, &o)
                ),
            ));
        }
        let format = repo.object_format();
        let tree =
            crate::write_tree::write_tree_from_index(repo.store_mut(), &index.entries, format)?;
        let head = repo.head_oid().ok();
        crate::cmd::commit::scan_staged_commit_secrets(&repo, &tree, head.as_ref())?;
        let mut deltas = Vec::new();
        let mut paths: Vec<&String> = head_map.keys().chain(staged.keys()).collect();
        paths.sort();
        paths.dedup();
        for p in paths {
            if head_map.get(p) != staged.get(p) {
                deltas.push(PathDelta {
                    path: p.clone(),
                    base: head_map.get(p).copied(),
                    tip: staged.get(p).copied(),
                });
            }
        }
        drop(repo);
        if !o.quiet {
            println!("Applying: {}", message_subject(msg, &o));
        }
        commit_message(msg, &o, &head_map, (&deltas, &modes::Modes::new()), None)?;
        bump(dir)?;
    }
    let last = read_num(dir, "last")?;
    loop {
        let n = read_num(dir, "next")?;
        if n > last {
            break;
        }
        let raw = fs::read_to_string(dir.join(format!("{n:04}")))?;
        let msgs = parse_mailbox(&raw).map_err(|e| CliError::fatal(e.to_string()))?;
        if let Some(msg) = msgs.first() {
            let applied = am_one(msg, n, &o);
            // Also at a stop: `--continue` or the user may have moved `HEAD` before it.
            let noted = moved::head_is_ours(dir, &open_repo()?);
            applied?;
            noted?;
        }
        bump(dir)?;
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

/// The commit subject: `[PATCH ...]` stripped unless `-k`.
fn message_subject(msg: &MailMessage, o: &Opts) -> String {
    if (o.keep || o.keep_non_patch)
        && let Some(line) = raw_subject(&msg.raw)
    {
        if o.keep {
            return line;
        }
        // --keep-non-patch: strip only the `[PATCH ...]` bracket.
        let mut s = line.as_str();
        while let Some(rest) = s.strip_prefix('[') {
            match rest.split_once(']') {
                Some((tag, after)) if tag.contains("PATCH") => s = after.trim_start(),
                _ => break,
            }
        }
        return s.to_string();
    }
    crate::cmd::log_format::subject_line(&msg.message)
}

fn raw_subject(raw: &str) -> Option<String> {
    let mut out: Option<String> = None;
    for l in raw.lines().skip(1) {
        if l.is_empty() {
            break;
        }
        if let Some(rest) = l.strip_prefix("Subject: ") {
            out = Some(rest.to_string());
        } else if let (Some(s), true) = (&mut out, l.starts_with(' ') || l.starts_with('\t')) {
            s.push(' ');
            s.push_str(l.trim());
        } else if out.is_some() {
            break;
        }
    }
    out
}

/// The full commit message for one mail.
fn full_message(msg: &MailMessage, o: &Opts) -> CliResult<String> {
    let subject = message_subject(msg, o);
    let mut body = match msg.message.split_once('\n') {
        Some((_, rest)) => rest.trim_start_matches('\n').to_string(),
        None => String::new(),
    };
    if o.scissors
        && let Some(i) = body
            .lines()
            .position(|l| l.contains("-- >8 --") || l.contains("-- 8< --"))
    {
        body = body.lines().skip(i + 1).collect::<Vec<_>>().join("\n");
        body = body.trim_start_matches('\n').to_string();
    }
    let mut m = crate::cmd::trailers::stripspace(&format!("{subject}\n\n{body}"), false);
    if o.message_id
        && let Some(id) = msg.raw.lines().take_while(|l| !l.is_empty()).find_map(|l| {
            l.strip_prefix("Message-ID: ")
                .or_else(|| l.strip_prefix("Message-Id: "))
        })
    {
        m = format!("{}\n\nMessage-ID: {id}\n", m.trim_end_matches('\n'));
    }
    if o.signoff {
        m = crate::cmd::core::add_signoff(&m, true);
    }
    Ok(m)
}

/// A file that the user deleted comes back with the patch, as in git.
fn deleted(work: &std::path::Path, path: &str) -> bool {
    let at = |rel: &std::path::Path| fs::symlink_metadata(work.join(rel));
    let mut above = std::path::Path::new(path).ancestors().skip(1);
    at(path.as_ref()).is_err() && above.all(|dir| at(dir).map_or(true, |m| m.is_dir()))
}

/// What the patch of a mail changes; the same patches are refused as by `apply`.
fn read_patch(msg: &MailMessage, o: &Opts) -> Result<Vec<FilePatch>, String> {
    let reading = Reading {
        name: ".git/rebase-apply/patch",
        recount: false,
        is_applied: true,
    };
    let text = checked(msg.patch.as_bytes(), reading)?;
    if text.is_empty() {
        let error = "error: No valid patches in input (allow with \"--allow-empty\")";
        return Err(error.into());
    }
    let names = NameRules {
        strip: o.strip,
        directory: o.directory.as_deref(),
    };
    let files = parse_unified_diff_as(&text, &names).map_err(|e| format!("error: {e}"));
    let mut files = files?;
    files.retain(|fp| crate::cmd::apply::path_selected(fp.display_path(), &o.rules));
    crate::cmd::apply::refuse_quoted_copy(&files).map_err(|e| format!("error: {e}"))?;
    Ok(files)
}

/// Whether every file of the patch can be changed as it is in `HEAD`, and nothing is in the place
/// of a new one but a directory that the patch empties. With `over_directories` no directory in
/// its place counts.
fn applies(
    repo: &Repository,
    files: &[FilePatch],
    head_map: &std::collections::HashMap<String, arks_oid::Oid>,
    over_directories: bool,
) -> CliResult<bool> {
    let frees = |path: &String| {
        let mut others = files.iter().filter(|fp| fp.old_path.as_ref() == Some(path));
        others.any(|fp| fp.new_path.as_ref() != Some(path))
    };
    let gone = files.iter().filter(|fp| fp.new_path.is_none());
    let gone: HashSet<&str> = gone.filter_map(|fp| fp.old_path.as_deref()).collect();
    let is_deleted = |path: &str| head_map.contains_key(path) && gone.contains(path);
    let work = work_tree(repo)?;
    for fp in files {
        let is_taken = |new: &&String| {
            if head_map.contains_key(*new) {
                return fp.old_path.as_ref() != Some(new) && !frees(new);
            }
            let found = work.join(new).symlink_metadata();
            let goes = || over_directories || in_the_way::is_emptied(&work, new, &is_deleted);
            found.is_ok_and(|m| !(m.is_dir() && goes()))
        };
        let base = fp.old_path.as_ref().and_then(|p| head_map.get(p));
        if fp.binary
            || fp.old_path.is_some() && base.is_none()
            || fp.new_path.as_ref().is_some_and(|new| is_taken(&new))
        {
            return Ok(false);
        }
        let bytes = match base {
            Some(oid) => repo.get_object(oid)?.payload,
            None => Vec::new(),
        };
        match apply_hunks(&bytes, fp) {
            Ok(new) if fp.new_path.is_some() || new.is_empty() => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// The files of the patch that are not as the index records them, also when size and time are.
fn edited_files(repo: &Repository, work: &Path, patch: &[FilePatch]) -> CliResult<HashSet<String>> {
    let records = crate::cmd::file_record::FileRecords::load(repo)?;
    let names: HashSet<&String> = patch.iter().filter_map(|fp| fp.old_path.as_ref()).collect();
    let entries = read_index(repo)?.entries;
    let files = entries
        .into_iter()
        .filter(|e| e.stage() == 0 && names.contains(&e.path));
    let mut edited = HashSet::new();
    for entry in files {
        if crate::cmd::merge_engine::touched(repo, work, &entry, records)? {
            edited.insert(entry.path);
        }
    }
    Ok(edited)
}

/// A staged change or a conflict stops `am` before it reads a mail.
fn check_index(repo: &Repository, index: &arks_index::Index) -> CliResult<()> {
    let dirty = match repo.head_oid() {
        Ok(head) => crate::cmd::merge_strategies::staged_changes(repo, &head)?,
        Err(_) => index.entries.iter().map(|e| e.path.clone()).collect(),
    };
    if !dirty.is_empty() {
        let mut unmerged: Vec<&str> = index
            .entries
            .iter()
            .filter(|e| e.stage() != 0)
            .map(|e| e.path.as_str())
            .collect();
        unmerged.dedup();
        for path in unmerged {
            println!("{path}: needs merge");
        }
        // The mails stay for `--skip`, `--abort` and `--quit`.
        fs::write(state_dir(repo).join(NOT_BEGUN), "")?;
        return Err(CliError::fatal(format!(
            "Dirty index: cannot apply patches (dirty: {})",
            dirty.join(" ")
        )));
    }
    Ok(())
}

/// Apply and commit one mailbox message on top of HEAD.
fn am_one(msg: &MailMessage, n: usize, o: &Opts) -> CliResult<()> {
    let mut repo = open_repo()?;
    let head_map = crate::cmd::shared::head_blob_map(&repo)?;
    let index = read_index(&repo)?;
    check_index(&repo, &index)?;
    // The file that an error names, and that the user can look at or apply by hand.
    fs::write(state_dir(&repo).join("patch"), &msg.patch)?;
    let subject = message_subject(msg, o);
    if !o.quiet {
        println!("Applying: {subject}");
    }
    if let Some(w) = &o.whitespace {
        // git checks the whitespace action when it applies the first patch.
        if !matches!(
            w.as_str(),
            "nowarn" | "warn" | "fix" | "strip" | "error" | "error-all"
        ) {
            return Err(CliError::Exit(
                129,
                format!("error: unrecognized whitespace option '{w}'"),
            ));
        }
    }
    let stop_hints = |out: &str| {
        format!(
            "{out}Patch failed at {n:04} {subject}\nWhen you have resolved this problem, run \"git am --continue\".\nIf you prefer to skip this patch, run \"git am --skip\" instead.\nTo restore the original branch and stop patching, run \"git am --abort\"."
        )
    };
    if msg.patch.is_empty() {
        match o.empty.as_str() {
            "drop" => return Ok(()),
            "keep" => {}
            _ => {
                println!("Patch is empty.");
                return Err(CliError::Exit(
                    128,
                    "When you have resolved this problem, run \"git am --continue\".\nIf you prefer to skip this patch, run \"git am --skip\" instead.\nTo record the empty patch as an empty commit, run \"git am --allow-empty\".\nTo restore the original branch and stop patching, run \"git am --abort\".".into(),
                ));
            }
        }
    }
    let message = full_message(msg, o)?;
    patch_hooks::before_patch(&repo, &state_dir(&repo), o.no_verify, &message)?;
    let files = if msg.patch.is_empty() {
        Vec::new()
    } else {
        read_patch(msg, o).map_err(|e| {
            eprintln!("{e}");
            println!("{}", stop_hints(""));
            CliError::Exit(
                128,
                "hint: Use 'git am --show-current-patch=diff' to see the failed patch".into(),
            )
        })?
    };
    // A file the patch touches must match the index: the patched result is
    // written over the working-tree file, so a local edit there would be lost
    // (#1000). Git stops the same way (git-am(1), git-apply(1) `--index`).
    let unstaged =
        crate::cmd::status_report::collect(&repo, crate::cmd::status_report::Untracked::No)?
            .unstaged;
    let work = work_tree(&repo)?;
    let edited_by_record = edited_files(&repo, &work, &files)?;
    let mut mismatched: Vec<&String> = files
        .iter()
        .flat_map(|fp| [fp.old_path.as_ref(), fp.new_path.as_ref()])
        .flatten()
        .filter(|p| unstaged.contains_key(*p) || edited_by_record.contains(*p))
        .filter(|p| !deleted(&work, p))
        .collect();
    mismatched.sort();
    mismatched.dedup();
    // With `-3` the merge finds out which of them it would write over.
    let edited = !mismatched.is_empty();
    if edited && !o.three_way {
        for p in &mismatched {
            eprintln!("error: {p}: does not match index");
        }
        println!("{}", stop_hints(""));
        return Err(CliError::Exit(
            128,
            "hint: Use 'git am --show-current-patch=diff' to see the failed patch".into(),
        ));
    }
    let fits = |repo: &Repository| Ok(!edited && applies(repo, &files, &head_map, true)?);
    if let Some(errors) = half_way::stop(&mut repo, &head_map, &files, msg, &fits, o)? {
        println!("{}", stop_hints(""));
        let hint = "hint: Use 'git am --show-current-patch=diff' to see the failed patch";
        return Err(CliError::Exit(128, format!("{errors}\n{hint}")));
    }
    if o.three_way && (edited || !applies(&repo, &files, &head_map, false)?) {
        let stopped = |errors: String| {
            println!("{}", stop_hints(""));
            let hint = "hint: Use 'git am --show-current-patch=diff' to see the failed patch";
            CliError::Exit(128, format!("{errors}\n{hint}"))
        };
        return match three_way::merge(&mut repo, &files, &subject, o.quiet)? {
            three_way::Merged::Nothing => Ok(()),
            three_way::Merged::Stopped(errors) => Err(stopped(errors)),
            three_way::Merged::Clean(change) => {
                drop(repo);
                let write = || {
                    let Err(errors) = change.write()? else {
                        return Ok(());
                    };
                    let mut repo = open_repo()?;
                    if in_the_way::stops_at(&repo, &head_map, &files, false)?.is_some()
                        && fits(&repo)?
                    {
                        half_way::write(&mut repo, &head_map, &files, msg.patch.as_bytes())?;
                    }
                    Err(stopped(errors))
                };
                commit_message(
                    msg,
                    o,
                    &head_map,
                    (&change.deltas, &modes::Modes::new()),
                    Some(&write),
                )
            }
        };
    }
    let modes = modes::after(&files, &index);
    let mut deltas = Vec::new();
    for fp in &files {
        let shown = fp.display_path().to_string();
        let base = fp.old_path.as_ref().and_then(|p| head_map.get(p)).copied();
        let base_bytes = match base {
            Some(o) => repo.get_object(&o)?.payload,
            None => Vec::new(),
        };
        let applied = if fp.binary || (fp.old_path.is_some() && base.is_none()) {
            Err(0)
        } else {
            apply_hunks(&base_bytes, fp)
        };
        let is_left = |content: &[u8]| fp.new_path.is_none() && !content.is_empty();
        let new_bytes = match applied {
            Ok(b) if is_left(&b) => return Err(leaves_contents(&shown, &stop_hints(""))),
            Ok(b) => b,
            Err(line) => {
                if o.reject && fp.new_path.is_none() {
                    eprintln!("error: patch failed: {shown}:{line}");
                    return Err(leaves_contents(&shown, &stop_hints("")));
                }
                if o.reject {
                    let _lock = crate::index_lock::hold(&repo)?;
                    reject_file(&repo, fp, &base_bytes, &shown)?;
                }
                eprintln!(
                    "error: patch failed: {shown}:{line}\nerror: {shown}: patch does not apply"
                );
                println!("{}", stop_hints(""));
                return Err(CliError::Exit(
                    128,
                    "hint: Use 'git am --show-current-patch=diff' to see the failed patch".into(),
                ));
            }
        };
        let tip = match &fp.new_path {
            Some(_) => Some(put_blob(&mut repo, &new_bytes)?),
            None => None,
        };
        match (&fp.old_path, &fp.new_path) {
            (Some(op), Some(np)) if op != np => {
                deltas.push(PathDelta {
                    path: op.clone(),
                    base,
                    tip: None,
                });
                deltas.push(PathDelta {
                    path: np.clone(),
                    base: head_map.get(np).copied(),
                    tip,
                });
            }
            _ => {
                if base != tip || modes::is_changed(&shown, &modes, &index) {
                    deltas.push(PathDelta {
                        path: shown.clone(),
                        base,
                        tip,
                    });
                }
            }
        }
    }
    drop(repo);
    names::keep_taken(&mut deltas);
    commit_message(msg, o, &head_map, (&deltas, &modes), None)
}

fn commit_message(
    msg: &MailMessage,
    o: &Opts,
    head_map: &std::collections::HashMap<String, arks_oid::Oid>,
    (deltas, modes): (&[PathDelta], &modes::Modes),
    write: Option<&dyn Fn() -> CliResult<()>>,
) -> CliResult<()> {
    let mut author = commit_signature()?;
    if let (Some(name), Some(email)) = (&msg.author_name, &msg.author_email) {
        author.name = name.clone();
        author.email = email.clone();
    }
    let mut committer = committer_signature()?;
    // git am records the mail's Date: header as the author date.
    if !o.ignore_date {
        if let Some((ts, tz)) = msg.date.as_deref().and_then(parse_rfc2822_date) {
            author.timestamp = ts;
            author.timezone = tz;
        }
    } else {
        // git takes the current time here, not GIT_AUTHOR_DATE.
        author.timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(committer.timestamp);
        author.timezone = committer.timezone.clone();
    }
    if o.committer_date_is_author_date {
        committer.timestamp = author.timestamp;
        committer.timezone = author.timezone.clone();
    }
    let repo = open_repo()?;
    let message = match patch_hooks::message(&state_dir(&repo)) {
        Some(message) => message,
        None => full_message(msg, o)?,
    };
    drop(repo);
    let no_verify = o.no_verify;
    let pre_applypatch = move || patch_hooks::before_commit(&open_repo()?, no_verify);
    let post_applypatch = || {
        if let Ok(repo) = open_repo() {
            patch_hooks::after_commit(&repo);
        }
    };
    // git am reports `Applying: <subject>` instead of a commit summary.
    crate::util::set_quiet_from(&["-q".to_string()]);
    if !o.sign_args.is_empty() {
        let repo = open_repo()?;
        let (do_sign, _) = crate::cmd::sign::want_sign_commit(&o.sign_args, &repo)?;
        if do_sign {
            return Err(CliError::NotImplemented(
                "am -S: signing am commits is not implemented".into(),
            ));
        }
    }
    if let Some(write) = write {
        write()?;
    }
    if deltas.is_empty() {
        // `write` changed modes only, or every file was filtered out (--include / --exclude).
        pre_applypatch()?;
        crate::cmd::replay::commit_tree(head_map, message, author, committer)?;
        post_applypatch();
        return Ok(());
    }
    crate::cmd::replay::apply_checked_before_commit(
        head_map,
        deltas,
        modes,
        message,
        author,
        committer,
        Some(&pre_applypatch),
    )?;
    post_applypatch();
    Ok(())
}

/// A patch removes the file `path`, but not all of its lines: nothing is written.
fn leaves_contents(path: &str, stop_hints: &str) -> CliError {
    eprintln!("error: removal patch leaves file contents\nerror: {path}: patch does not apply");
    println!("{stop_hints}");
    CliError::Exit(
        128,
        "hint: Use 'git am --show-current-patch=diff' to see the failed patch".into(),
    )
}

/// `--reject`: apply the hunks that apply to the work tree and write the
/// others to `<path>.rej`.
fn reject_file(
    repo: &Repository,
    fp: &arks_object::FilePatch,
    current: &[u8],
    path: &str,
) -> CliResult<()> {
    let work = work_tree(repo)?;
    let mut content = current.to_vec();
    let mut rej = format!("diff a/{path} b/{path}\t(rejected hunks)\n");
    for h in &fp.hunks {
        let single = arks_object::FilePatch {
            hunks: vec![h.clone()],
            ..fp.clone()
        };
        match apply_hunks(&content, &single) {
            Ok(n) => content = n,
            Err(_) => {
                rej.push_str(&format!(
                    "@@ -{},{} +{},{} @@\n",
                    h.old_start, h.old_count, h.new_start, h.new_count
                ));
                for l in &h.lines {
                    let (c, b) = match l {
                        arks_object::HunkLine::Context(b) => (' ', b),
                        arks_object::HunkLine::Del(b) => ('-', b),
                        arks_object::HunkLine::Add(b) => ('+', b),
                    };
                    rej.push(c);
                    rej.push_str(&String::from_utf8_lossy(b));
                    if !b.ends_with(b"\n") {
                        rej.push('\n');
                    }
                }
            }
        }
    }
    fs::write(work.join(path), content)?;
    fs::write(work.join(format!("{path}.rej")), rej)?;
    Ok(())
}
