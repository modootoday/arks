//! `git commit`: every option of `git commit -h`.
//!
//! Message sources (`-m`, `-F`, `-C`, `-c`, `--fixup`, `--squash`, template,
//! amend, an in-progress merge), sign-off and `--trailer`, the editor
//! (`GIT_EDITOR`), `--cleanup` modes, author overrides, the commit index
//! (`-a`, `-i`, `-o`, `-p`, `--interactive`, pathspec files) and the
//! status-shaped `--dry-run` family (`--short`, `--porcelain`, `--long`,
//! `-z`, `--branch`, `-u`, `-v`).
//! Primary: <https://git-scm.com/docs/git-commit>.

use crate::cmd::commit_amend::{leaves_nothing, show_nothing};
use crate::cmd::commit_at_stop;
use crate::cmd::commit_author::GivenAuthor;
use crate::cmd::commit_cleanup;
use crate::cmd::commit_lock::CommitLock;
use crate::cmd::commit_paths::{
    check_pathspecs_known, partial_commit_blocker, stage_named_paths, unmerged_files,
};
use crate::cmd::commit_staged::{
    HookIndex, Staged, after_pre_commit, keep_tree, move_head, staged, tree_of, tree_to_commit,
};
use crate::cmd::core::{add_signoff, cmd_add, pathspec_rel, print_commit_summary_dated};
use crate::cmd::dry_run_index::{self, DryRunIndex};
use crate::cmd::hook_env::HookPlace;
use crate::cmd::hook_points;
use crate::cmd::merge_heads;
use crate::cmd::opt_parse::{Item, Mode, Parsed, parse, read_pathspec_file};
use crate::cmd::shared::{commit_signature, committer_signature, resolve_rev};
use crate::cmd::sign::{sign_commit, want_sign_commit};
use crate::cmd::trailers::{self, Cleanup, IfExists, IfMissing, NewTrailer, Where};
use crate::error::{CliError, CliResult};
use crate::util::{expand_index_if_sparse, open_repo, read_index, read_index_raw, work_tree};
use arks_index::sort_entries;
use arks_object::{Commit, ObjectKind, RawObject, Signature};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::io::Read;

/// Status-format options of commit (they imply `--dry-run`).
const STATUS_FORMATS: &[&str] = &["short", "porcelain", "long", "null"];

fn fatal(msg: impl Into<String>) -> CliError {
    CliError::fatal(msg)
}

/// Sign flags in the spelling `want_sign_commit` reads.
pub(crate) fn sign_args(p: &Parsed) -> Vec<String> {
    p.items
        .iter()
        .filter_map(|it| match it {
            Item::Opt {
                key: "gpg-sign",
                val,
                neg,
            } => Some(if *neg {
                "--no-gpg-sign".to_string()
            } else {
                match val {
                    Some(k) => format!("--gpg-sign={k}"),
                    None => "--gpg-sign".to_string(),
                }
            }),
            _ => None,
        })
        .collect()
}

fn read_commit(repo: &Repository, rev: &str) -> CliResult<(Oid, Commit)> {
    let oid =
        resolve_rev(repo, rev).map_err(|_| fatal(format!("could not lookup commit '{rev}'")))?;
    let obj = repo.get_object(&oid)?;
    if obj.kind != ObjectKind::Commit {
        return Err(fatal(format!("could not lookup commit '{rev}'")));
    }
    Ok((oid, Commit::decode(&obj.payload)?))
}

/// The commit message seed and whether the editor runs on it.
struct Seed {
    text: String,
    editor: bool,
    /// The template text (to detect an untouched template).
    template: Option<String>,
}

fn editor_command() -> Option<String> {
    ["ARKS_EDITOR", "GIT_EDITOR", "EDITOR"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
}

/// `seed` as the user gets it in the editor: an empty line and the notes follow.
pub(crate) fn with_notes(seed: &str, cleanup: Cleanup) -> String {
    let mut text = seed.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    // Lines with `#` stay in the message here, so the notes stand below the line that ends it.
    if cleanup == Cleanup::Scissors {
        // A command that stopped may have written them.
        if !text.contains(&commit_cleanup::cut_line()) {
            text.push('\n');
            text.push_str(&commit_cleanup::cut_line());
        }
        return text;
    }
    text.push_str("\n# Please enter the commit message for your changes.");
    if matches!(cleanup, Cleanup::Strip | Cleanup::Default) {
        text.push_str(" Lines starting\n# with '#' will be ignored, and an empty message aborts the commit.\n");
    } else {
        text.push_str(" Lines starting\n# with '#' will be kept; you may remove them yourself if you want to.\n# An empty message aborts the commit.\n");
    }
    text
}

/// Run the editor on `seed` through `.git/COMMIT_EDITMSG`; returns the file.
fn run_editor(repo: &Repository, seed: &str, cleanup: Cleanup) -> CliResult<String> {
    let path = repo.git_dir().join("COMMIT_EDITMSG");
    let text = with_notes(seed, cleanup);
    fs::write(&path, &text)?;
    let Some(editor) = editor_command() else {
        return Ok(text);
    };
    if editor == ":" {
        return Ok(text);
    }
    let mut command = crate::cmd::hooks::shell_command();
    command
        .arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg(&editor)
        .arg(crate::cmd::hooks::shell_path_arg(&path));
    HookPlace::of(repo).apply_to_editor(&mut command);
    let status = command
        .status()
        .map_err(|e| CliError::Msg(format!("could not launch editor '{editor}': {e}")))?;
    if !status.success() {
        return Err(CliError::Exit(
            1,
            "error: There was a problem with the editor.\nPlease supply the message using either -m or -F option.".into(),
        ));
    }
    Ok(fs::read_to_string(&path)?)
}

/// Parsed commit options in one place.
struct Opts {
    messages: Vec<String>,
    file: Option<String>,
    reuse: Option<(String, bool)>,
    fixup: Option<String>,
    squash: Option<String>,
    template: Option<String>,
    edit: Option<bool>,
    cleanup: Cleanup,
    signoff: bool,
    trailers: Vec<String>,
    author: Option<String>,
    date: Option<String>,
    reset_author: bool,
    amend: bool,
    all: bool,
    include: bool,
    patch: bool,
    interactive: bool,
    allow_empty: bool,
    allow_empty_message: bool,
    no_verify: bool,
    quiet: bool,
    dry_run: bool,
    pathspecs: Vec<String>,
}

fn opts_from(p: &Parsed) -> CliResult<Opts> {
    // `-c` / `-C`: the last one wins; `-c` edits.
    let mut reuse = None;
    for it in &p.items {
        if let Item::Opt { key, val, neg } = it {
            match (*key, *neg) {
                ("reuse-message", false) => reuse = val.clone().map(|v| (v, false)),
                ("reedit-message", false) => reuse = val.clone().map(|v| (v, true)),
                ("reuse-message" | "reedit-message", true) => reuse = None,
                _ => {}
            }
        }
    }
    let file = p.value("file");
    let messages = p.values("message");
    let fixup = p.value("fixup");
    let squash = p.value("squash");
    let sources = [file.is_some(), reuse.is_some(), fixup.is_some()];
    if sources.iter().filter(|b| **b).count() > 1 {
        return Err(fatal("Only one of -c/-C/-F/--fixup can be used."));
    }
    if !messages.is_empty() && (file.is_some() || reuse.is_some()) {
        return Err(fatal("Option -m cannot be combined with -c/-C/-F."));
    }
    if squash.is_some() && fixup.is_some() {
        return Err(fatal(
            "options '--squash' and '--fixup' cannot be used together",
        ));
    }
    let amend = p.on("amend");
    let reset_author = p.on("reset-author");
    let picking = || open_repo().and_then(|repo| commit_at_stop::picked(&repo));
    if reset_author && reuse.is_none() && !amend && picking()?.is_none() {
        return Err(fatal(
            "--reset-author can be used only with -C, -c or --amend.",
        ));
    }
    let config = crate::util::settings(&open_repo()?);
    let cleanup = commit_cleanup::mode(&config, p.value("cleanup").as_deref())?;
    let mut pathspecs = p.args();
    pathspecs.extend(p.after_dashdash());
    if let Some(f) = p.value("pathspec-from-file") {
        if !pathspecs.is_empty() {
            return Err(fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        pathspecs = read_pathspec_file(&f, p.on("pathspec-file-nul"))?;
    } else if p.on("pathspec-file-nul") {
        return Err(fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    let (all, include, only, patch, interactive) = (
        p.on("all"),
        p.on("include"),
        p.on("only"),
        p.on("patch"),
        p.on("interactive"),
    );
    if [all, include, only, interactive, patch]
        .iter()
        .filter(|b| **b)
        .count()
        > 1
    {
        return Err(fatal(
            "Only one of --include/--only/--all/--interactive/--patch can be used.",
        ));
    }
    if all && !pathspecs.is_empty() {
        return Err(fatal(format!(
            "paths '{} ...' with -a does not make sense",
            pathspecs[0]
        )));
    }
    let allow_empty = p.on("allow-empty");
    if pathspecs.is_empty() && (include || (only && !allow_empty && !amend)) {
        return Err(fatal("No paths with --include/--only does not make sense."));
    }
    let dry_run = p.on("dry-run") || STATUS_FORMATS.iter().any(|k| p.on(k));
    Ok(Opts {
        messages,
        file,
        reuse,
        fixup,
        squash,
        template: p.value("template"),
        edit: p.flag("edit"),
        cleanup,
        signoff: p.on("signoff"),
        trailers: p.values("trailer"),
        author: p.value("author"),
        date: p.value("date"),
        reset_author,
        amend,
        all,
        include,
        patch,
        interactive,
        allow_empty,
        allow_empty_message: p.on("allow-empty-message"),
        no_verify: p.on("no-verify"),
        quiet: p.on("quiet"),
        dry_run,
        pathspecs,
    })
}

/// The texts of `-m`, each a paragraph of its own. A text that ends its last line gets no second
/// line end, and an empty one leaves a blank line, as measured with git.
fn paragraphs(texts: &[String]) -> String {
    let mut all = String::new();
    for text in texts {
        if !all.is_empty() {
            all.push('\n');
        }
        all.push_str(text);
        if !all.is_empty() && !all.ends_with('\n') {
            all.push('\n');
        }
    }
    all
}

/// Build the message seed (before sign-off, trailers, editor and cleanup).
fn message_seed(repo: &Repository, o: &Opts, prev: Option<&Commit>) -> CliResult<Option<Seed>> {
    let joined = (!o.messages.is_empty()).then(|| paragraphs(&o.messages));
    let editor_if = |default: bool| o.edit.unwrap_or(default);
    if let Some(spec) = &o.fixup {
        let (kind, rev) = match spec.split_once(':') {
            Some(("amend", r)) => ("amend", r),
            Some(("reword", r)) => ("reword", r),
            _ => ("fixup", spec.as_str()),
        };
        let (_, c) = read_commit(repo, rev)?;
        let subject = crate::cmd::log_format::subject_line(&c.message);
        if kind == "fixup" {
            let mut text = format!("fixup! {subject}\n");
            if let Some(m) = &joined {
                text.push('\n');
                text.push_str(m);
            }
            return Ok(Some(Seed {
                text,
                editor: editor_if(false),
                template: None,
            }));
        }
        if joined.is_some() {
            return Err(fatal(format!(
                "options '-m' and '--fixup={kind}' cannot be used together"
            )));
        }
        // The amend! message carries the target's whole message as its body.
        let text = format!("amend! {subject}\n\n{}", c.message);
        return Ok(Some(Seed {
            text,
            editor: editor_if(true),
            template: None,
        }));
    }
    if let Some(m) = &joined {
        let mut text = String::new();
        if let Some(rev) = &o.squash {
            let (_, c) = read_commit(repo, rev)?;
            text.push_str(&format!(
                "squash! {}\n\n",
                crate::cmd::log_format::subject_line(&c.message)
            ));
        }
        text.push_str(m);
        return Ok(Some(Seed {
            text,
            editor: editor_if(false),
            template: None,
        }));
    }
    if let Some(f) = &o.file {
        let mut text = String::new();
        if f == "-" {
            std::io::stdin().read_to_string(&mut text)?;
        } else {
            text = fs::read_to_string(f)
                .map_err(|e| fatal(format!("could not read log file '{f}': {e}")))?;
        }
        return Ok(Some(Seed {
            text,
            editor: editor_if(false),
            template: None,
        }));
    }
    if let Some((rev, reedit)) = &o.reuse {
        let (_, c) = read_commit(repo, rev)?;
        return Ok(Some(Seed {
            text: c.message,
            editor: editor_if(*reedit),
            template: None,
        }));
    }
    if let Some(rev) = &o.squash {
        let (_, c) = read_commit(repo, rev)?;
        return Ok(Some(Seed {
            text: format!(
                "squash! {}\n\n",
                crate::cmd::log_format::subject_line(&c.message)
            ),
            editor: editor_if(true),
            template: None,
        }));
    }
    if let Some(prev) = prev {
        return Ok(Some(Seed {
            text: prev.message.clone(),
            editor: editor_if(true),
            template: None,
        }));
    }
    // A squash leaves its message, and a conflict adds to it.
    let left = |name| fs::read_to_string(repo.git_dir().join(name)).ok();
    let (squash, merge) = (left("SQUASH_MSG"), left("MERGE_MSG"));
    if squash.is_some() || merge.is_some() {
        return Ok(Some(Seed {
            text: squash.unwrap_or_default() + &merge.unwrap_or_default(),
            editor: editor_if(true),
            template: None,
        }));
    }
    let template_path = o.template.clone().or_else(|| {
        let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
        cfg.get("commit.template")
    });
    let template = match template_path {
        Some(t) => {
            Some(fs::read_to_string(&t).map_err(|e| fatal(format!("could not read '{t}': {e}")))?)
        }
        None => None,
    };
    if o.edit == Some(false) {
        return Ok(None);
    }
    Ok(Some(Seed {
        text: template.clone().unwrap_or_default(),
        editor: true,
        template,
    }))
}

/// Where the message comes from, as `prepare-commit-msg` is told (githooks(5)).
fn message_source<'a>(
    repo: &Repository,
    o: &'a Opts,
    seed: &Seed,
) -> (&'static str, Option<&'a str>) {
    let left = |name| repo.git_dir().join(name).is_file();
    if !o.messages.is_empty() || o.file.is_some() || o.fixup.is_some() {
        ("message", None)
    } else if let Some((rev, _)) = &o.reuse {
        ("commit", Some(rev.as_str()))
    } else if o.amend {
        ("commit", Some("HEAD"))
    } else if seed.template.is_some() {
        ("template", None)
    } else if left("SQUASH_MSG") {
        // Also after a conflict, which leaves `MERGE_MSG` beside it.
        ("squash", None)
    } else if left("MERGE_MSG") {
        ("merge", None)
    } else {
        ("", None)
    }
}

/// `prepare-commit-msg <file> [<source> [<commit>]]`: before the editor, and not skipped
/// by `--no-verify` (githooks(5)).
fn prepare_message(repo: &Repository, o: &Opts, seed: &Seed, text: &mut String) -> CliResult<()> {
    let (source, sha) = message_source(repo, o, seed);
    crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(repo, false, text, source, sha, &[])
}

fn author_before_options(
    repo: &Repository,
    o: &Opts,
    picked: Option<&Commit>,
    prev: Option<&Commit>,
) -> CliResult<Signature> {
    Ok(match (&o.reuse, picked, prev) {
        _ if o.reset_author => commit_signature()?,
        // The author of a stopped pick stays, also with `-C`.
        (_, Some(c), _) => c.author.clone(),
        (Some((rev, _)), None, _) => read_commit(repo, rev)?.1.author,
        (None, None, Some(c)) => c.author.clone(),
        _ => commit_signature()?,
    })
}

fn index_map(entries: &[arks_index::IndexEntry]) -> std::collections::BTreeMap<String, Oid> {
    entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), e.oid))
        .collect()
}

pub(super) fn tree_map(
    repo: &Repository,
    commit: Option<&Oid>,
) -> CliResult<std::collections::BTreeMap<String, Oid>> {
    let mut v = Vec::new();
    if let Some(c) = commit {
        let tree = crate::cmd::log_format::read_commit(repo, c)?.tree;
        crate::cmd::plumbing::flatten_tree_to_index(repo, &tree, "", &mut v)?;
    }
    Ok(v.into_iter().map(|e| (e.path, e.oid)).collect())
}

/// Paths named to `commit` are taken from the work tree even when marked
/// assume-unchanged, and lose the bit, as Git (#1013).
fn clear_assume_unchanged(pathspecs: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let mut index = read_index_raw(&repo)?;
    if !index.entries.iter().any(|e| e.is_assume_unchanged()) {
        return Ok(());
    }
    let work = work_tree(&repo)?;
    let specs = pathspecs
        .iter()
        .map(|p| pathspec_rel(&work, p))
        .collect::<CliResult<Vec<_>>>()?;
    let mut changed = false;
    for e in &mut index.entries {
        if e.is_assume_unchanged() && crate::cmd::log_format::path_in_specs(&e.path, &specs) {
            e.flags &= !arks_index::CE_VALID;
            changed = true;
        }
    }
    if changed {
        crate::util::write_index(&repo, &index)?;
    }
    Ok(())
}

/// Stage what the commit takes and return the index entries to commit (plus the
/// original `Index` when committing the full stage-0 index cleanly for `TREE` stamping).
///
/// `lock` gets the one of the commit; a dry run has none.
fn prepare_index(o: &Opts, lock: &mut Option<CommitLock>) -> CliResult<Staged> {
    // `--only` (the default with paths) commits HEAD plus the named paths: what
    // the merge brought into the other files would be missing from the result
    // while both parents are recorded. Git refuses too (git-commit(1)).
    if !o.pathspecs.is_empty()
        && !o.include
        && !o.patch
        && !o.interactive
        && let Some(op) = partial_commit_blocker(open_repo()?.git_dir())
    {
        return Err(fatal(format!("cannot do a partial commit during a {op}.")));
    }
    if !o.pathspecs.is_empty() && !o.include && !o.patch && !o.interactive {
        check_pathspecs_known(&o.pathspecs)?;
    }
    let repo = open_repo()?;
    if o.dry_run {
        dry_run_index::refuse_locked(&repo)?;
    } else {
        *lock = Some(CommitLock::new(&repo, stages(o))?);
    }
    if o.all {
        cmd_add(&["-u".into()])?;
    }
    if o.patch {
        let mut a = vec!["-p".to_string(), "--".to_string()];
        a.extend(o.pathspecs.iter().cloned());
        cmd_add(&a)?;
    } else if o.interactive {
        // Paths only narrow the `add -i` listing; the commit takes the
        // index as the session left it (observed pin 2.39.5).
        let mut a = vec!["-i".to_string(), "--".to_string()];
        a.extend(o.pathspecs.iter().cloned());
        cmd_add(&a)?;
    } else if !o.pathspecs.is_empty() {
        clear_assume_unchanged(&o.pathspecs)?;
        stage_named_paths(&o.pathspecs, o.include)?;
    }
    let repo = open_repo()?;
    let mut index = if o.pathspecs.is_empty() || o.include || o.patch || o.interactive {
        read_index_raw(&repo)?
    } else {
        read_index(&repo)?
    };
    // An unmerged path has no stage-0 entry, so committing now would record
    // it as deleted (#1003). Git refuses the same way (git-commit(1)), except
    // for `--dry-run`, which shows the status, and for named paths, which are
    // committed on top of HEAD while the other paths stay unmerged.
    let only = !o.pathspecs.is_empty() && !o.include && !o.patch && !o.interactive;
    if !only && !o.dry_run && index.entries.iter().any(|e| e.stage() != 0) {
        return Err(unmerged_files());
    }
    if only {
        // `--only` (the default with paths): HEAD plus the named paths.
        let work = work_tree(&repo)?;
        let specs = o
            .pathspecs
            .iter()
            .map(|p| pathspec_rel(&work, p))
            .collect::<CliResult<Vec<_>>>()?;
        let named =
            |e: &arks_index::IndexEntry| crate::cmd::log_format::path_in_specs(&e.path, &specs);
        if index.entries.iter().any(|e| e.stage() != 0 && named(e)) {
            return Err(unmerged_files());
        }
        if !o.quiet {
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
        }
        let mut entries = Vec::new();
        if let Ok(head) = repo.head_oid() {
            let tree = crate::cmd::log_format::read_commit(&repo, &head)?.tree;
            crate::cmd::plumbing::flatten_tree_to_index(&repo, &tree, "", &mut entries)?;
        }
        entries.retain(|e| !named(e));
        entries.extend(index.entries.iter().filter(|e| named(e)).cloned());
        sort_entries(&mut entries);
        index.entries = entries;
    }
    Ok(staged(index, o.pathspecs.is_empty()))
}

/// Can the editor run for the message?
fn may_ask_editor(o: &Opts) -> bool {
    let given = !o.messages.is_empty() || o.file.is_some();
    o.edit.unwrap_or(!given)
}

/// Does the commit stage something itself?
fn stages(o: &Opts) -> bool {
    o.all || o.patch || o.interactive || !o.pathspecs.is_empty()
}

/// `--dry-run` and the status formats: show what would be committed and exit 1
/// when nothing would be. What it stages goes into an index of its own.
fn dry_run(p: &Parsed, o: &Opts) -> CliResult<()> {
    let repo = open_repo()?;
    let stages = stages(o);
    dry_run_index::refuse_locked(&repo)?;
    let _own_index = stages.then(|| DryRunIndex::new(&repo)).transpose()?;
    let committable = (|| -> CliResult<bool> {
        let (entries, _) = prepare_index(o, &mut None)?;
        let repo = open_repo()?;
        let mut index = read_index_raw(&repo)?;
        let has_sparse = entries.iter().any(arks_index::IndexEntry::is_sparse_dir);
        index.entries = entries;
        if !has_sparse
            && index.is_sparse()
            && !o.pathspecs.is_empty()
            && !o.include
            && !o.patch
            && !o.interactive
        {
            index.set_sparse_marker(false);
        }
        // Without an index file Git makes one here.
        if stages || !repo.index_path().exists() {
            crate::util::write_index(&repo, &index)?;
        }
        let head = repo.head_oid().ok();
        let base = if o.amend {
            head.and_then(|h| {
                crate::cmd::log_format::read_commit(&repo, &h)
                    .ok()
                    .and_then(|c| c.parents.first().copied())
            })
        } else {
            head
        };
        let mut check_index = index.clone();
        let _ = expand_index_if_sparse(&repo, &mut check_index)?;
        // Something can be committed when a path that is not unmerged differs.
        let mut before = tree_map(&repo, base.as_ref())?;
        for e in check_index.entries.iter().filter(|e| e.stage() != 0) {
            before.remove(&e.path);
        }
        let committable = before != index_map(&check_index.entries);
        let mut st: Vec<String> = Vec::new();
        for it in &p.items {
            if let Item::Opt { key, val, neg } = it {
                let k = *key;
                if matches!(
                    k,
                    "short" | "porcelain" | "long" | "null" | "branch" | "ahead-behind" | "verbose"
                ) {
                    st.push(if *neg {
                        format!("--no-{k}")
                    } else {
                        format!("--{k}")
                    });
                } else if k == "untracked-files" {
                    st.push(match (neg, val) {
                        (true, _) => "--no-untracked-files".into(),
                        (false, Some(v)) => format!("--untracked-files={v}"),
                        (false, None) => "--untracked-files".into(),
                    });
                }
            }
        }
        if o.amend {
            crate::cmd::core::amend_status(&st)?;
        } else {
            crate::cmd::core::cmd_status(&st)?;
        }
        Ok(committable)
    })()?;
    if committable {
        Ok(())
    } else {
        Err(CliError::silent(1))
    }
}

const MAX_COMMIT_SECRET_FINDINGS: usize = 64;

fn should_secret_scan_commit(repo: &Repository) -> bool {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if let Some(explicit) = cfg.get_bool("arks.secretScan") {
        return explicit;
    }
    if let Ok(raw) = std::env::var("ARKS_SECRET_SCAN")
        && let Some(env_val) = arks_config::parse_bool(&raw)
    {
        return env_val;
    }
    let argv0 = std::env::args().next();
    let personality = crate::factory::personality::resolve_personality(argv0.as_deref())
        .unwrap_or(crate::factory::Personality::Arks);
    personality == crate::factory::Personality::Arks
}

/// A commit that the user makes, also with `--continue`, may not add a key or a
/// password: `tree` is looked at where it differs from `head`.
pub(super) fn scan_staged_commit_secrets(
    repo: &Repository,
    tree: &Oid,
    head: Option<&Oid>,
) -> CliResult<()> {
    if !should_secret_scan_commit(repo) {
        return Ok(());
    }
    let mut new_entries = Vec::new();
    crate::cmd::plumbing::flatten_tree_to_index(repo, tree, "", &mut new_entries)?;
    let new_blobs: std::collections::BTreeMap<String, Oid> =
        new_entries.into_iter().map(|e| (e.path, e.oid)).collect();
    let head_blobs = tree_map(repo, head)?;

    let wt = work_tree(repo).ok();
    let mut policy =
        arks_object::secret_scan::SecretScanPolicy::load_for_repo(repo.common_dir(), wt.as_deref());
    if let Some(allow_oid) = new_blobs.get(arks_object::secret_scan::ALLOWLIST_FILENAME)
        && let Ok(raw) = repo.get_object(allow_oid)
        && raw.kind == ObjectKind::Blob
        && let Ok(text) = std::str::from_utf8(&raw.payload)
    {
        policy.load_allowlist_text(text);
    }

    let mut findings = Vec::new();
    for (path, oid) in &new_blobs {
        if findings.len() >= MAX_COMMIT_SECRET_FINDINGS {
            break;
        }
        if head_blobs.get(path) == Some(oid) {
            continue;
        }
        let Ok(raw) = repo.get_object(oid) else {
            continue;
        };
        if raw.kind != ObjectKind::Blob {
            continue;
        }
        let mut scanner = arks_object::secret_scan::StreamingSecretScanner::new(path, &policy);
        for chunk in raw
            .payload
            .chunks(arks_object::secret_scan::STREAM_CHUNK_BYTES)
        {
            scanner.push_chunk(chunk);
        }
        let mut blob_findings = scanner.finish();
        let remaining = MAX_COMMIT_SECRET_FINDINGS.saturating_sub(findings.len());
        blob_findings.truncate(remaining);
        findings.extend(blob_findings);
    }

    if findings.is_empty() {
        return Ok(());
    }
    if let Some(reason) = arks_object::secret_scan::SecretScanPolicy::bypass_reason_from_env() {
        eprintln!(
            "warning: [secret-scan] bypassed {} finding(s) via ARKS_SECRET_SCAN_BYPASS (reason: {reason})",
            findings.len()
        );
        return Ok(());
    }
    Err(fatal(arks_object::secret_scan::format_remediation_message(
        &findings,
    )))
}

/// `seed` with its trailers, after the hooks and the editor and before the clean-up.
fn message_of(repo: &Repository, o: &Opts, seed: &Seed) -> CliResult<String> {
    // What is added to the message stands above a line with scissors, in every mode.
    let (text, below) = commit_cleanup::at_the_cut(&seed.text);
    let mut text = text.to_string();
    if o.signoff {
        text = add_signoff(&text, false);
    }
    if !o.trailers.is_empty() {
        let new = o
            .trailers
            .iter()
            .map(|t| {
                let (token, value) = trailers::split_arg(t)?;
                Ok(NewTrailer {
                    token,
                    value,
                    place: Where::End,
                    if_exists: IfExists::AddIfDifferentNeighbor,
                    if_missing: IfMissing::Add,
                })
            })
            .collect::<CliResult<Vec<_>>>()?;
        text = trailers::process(&text, &new, &trailers::Opts::default());
    }
    text.push_str(below);
    prepare_message(repo, o, seed, &mut text)?;
    if seed.editor {
        let raw = run_editor(repo, &text, o.cleanup)?;
        text = raw;
    }
    // The hook gets the message with its comments; the clean-up comes last.
    crate::cmd::hooks::run_commit_msg_hook(repo, o.no_verify, &mut text)?;
    Ok(text)
}

/// The message as the commit has it, or a refusal when there is none.
fn clean_message(o: &Opts, seed: &Seed, text: &str) -> CliResult<String> {
    let edited = seed.editor && editor_command().is_some();
    let message = trailers::cleanup(text, o.cleanup, edited);
    if message.trim().is_empty() && !o.allow_empty_message {
        return Err(CliError::Exit(
            1,
            "Aborting commit due to empty commit message.".into(),
        ));
    }
    if let Some(t) = &seed.template
        && !t.trim().is_empty()
        && message == trailers::cleanup(t, o.cleanup, edited)
    {
        return Err(CliError::Exit(
            1,
            "Aborting commit; you did not edit the message.".into(),
        ));
    }
    Ok(message)
}

/// REF-009 (M20 Cx-4): early refuse when reflog lock held (commit appends logs).
fn refuse_locked_logs(repo: &Repository) -> CliResult<()> {
    crate::reflog::refuse_if_reflog_locked(repo, "HEAD")?;
    if let Ok(RefTarget::Symbolic(name)) = repo.head_target() {
        crate::reflog::refuse_if_reflog_locked(repo, &name)?;
    }
    Ok(())
}

pub fn cmd_commit(args: &[String]) -> CliResult<()> {
    let p = parse(
        "commit",
        args,
        crate::cmd::porcelain_opts::COMMIT,
        Mode::default(),
    )?;
    let o = opts_from(&p)?;
    if o.amend {
        commit_at_stop::refuse_amend(&open_repo()?)?;
    }
    refuse_locked_logs(&open_repo()?)?;
    if o.dry_run {
        return dry_run(&p, &o);
    }
    // The commit goes on top of this one, also when a hook moves `HEAD`.
    let head = open_repo()?.head_oid().ok();
    if o.amend && head.is_none() {
        return Err(fatal("You have nothing to amend."));
    }
    // A bad `--author` or `--date` counts before the hook.
    let given = GivenAuthor::read(o.author.as_deref(), o.date.as_deref())?;
    let reword = o.fixup.as_deref().is_some_and(|f| f.starts_with("reword:"));
    // What `-a` or paths stage is in `index.lock` until there is a commit (#1017).
    let mut lock = None;
    let (entries, index) = if reword {
        // `--fixup=reword:` records only a message: the tree stays HEAD's.
        let repo = open_repo()?;
        dry_run_index::refuse_locked(&repo)?;
        let mut v = Vec::new();
        if let Ok(h) = repo.head_oid() {
            let tree = crate::cmd::log_format::read_commit(&repo, &h)?.tree;
            crate::cmd::plumbing::flatten_tree_to_index(&repo, &tree, "", &mut v)?;
        }
        (v, None)
    } else {
        prepare_index(&o, &mut lock)?
    };
    let mut repo = open_repo()?;
    let merge_heads = merge_heads::read(&repo);
    let is_merge = merge_heads != Ok(None);
    let first = tree_of(&mut repo, &entries)?;
    if let Some(index) = &index {
        keep_tree(&repo, index, &first);
    }
    let lock = lock.and_then(CommitLock::after_writing);
    let may_be_empty = is_merge || o.allow_empty || reword;
    let paths = !o.pathspecs.is_empty() && !o.include && !o.patch && !o.interactive;
    let whole = o.pathspecs.is_empty();
    let staged_now = !reword && stages(&o);
    let only = paths.then_some(&entries[..]);
    let mut for_hooks = HookIndex::new(&repo, (o.no_verify, may_ask_editor(&o)), only, staged_now)?;
    let after = after_pre_commit(&repo, o.no_verify, &mut for_hooks, whole)?;
    let prev = match head.filter(|_| o.amend) {
        Some(h) => Some(crate::cmd::log_format::read_commit(&repo, &h)?),
        None => None,
    };
    // A file or a commit that cannot be read counts before "nothing to commit".
    let seed = message_seed(&repo, &o, prev.as_ref())?;
    // What was staged before the hook, against the commit that is there now.
    let nothing = !may_be_empty
        && leaves_nothing(&repo, head.filter(|_| o.amend), first.0, entries.is_empty())?;
    if nothing {
        // git prints the status (what is not staged) and exits 1. For named paths that
        // is the state on top of HEAD; it goes with the lock.
        if paths {
            let mut index = read_index(&repo)?;
            index.entries = entries;
            crate::util::write_index(&repo, &index)?;
        }
        show_nothing(o.amend)?;
        return Err(CliError::silent(1));
    }
    let after = after.filter(|_| !reword);
    let tree = tree_to_commit(&mut repo, first, after, &entries)?;
    scan_staged_commit_secrets(&repo, &tree, head.as_ref())?;
    // Message.
    let Some(seed) = seed else {
        return Err(CliError::Exit(
            1,
            "Aborting commit due to empty commit message.".into(),
        ));
    };
    let text = message_of(&repo, &o, &seed)?;
    // Git reads `MERGE_HEAD` here, behind the hooks and the editor.
    let sides = merge_heads.map_err(CliError::fatal)?.unwrap_or_default();
    let parents: Vec<Oid> = match &prev {
        Some(c) => c.parents.clone(),
        None => merge_heads::parents(&repo, head, sides)?,
    };
    let message = clean_message(&o, &seed, &text)?;
    // Author.
    let picked = commit_at_stop::picked(&repo)?;
    let mut author = author_before_options(&repo, &o, picked.as_ref(), prev.as_ref())?;
    given.apply(&mut author);
    let committer = committer_signature()?;
    let subject = message.lines().next().unwrap_or("").to_owned();
    let (do_sign, sign_key) = want_sign_commit(&sign_args(&p), &repo)?;
    let mut commit = Commit {
        tree,
        parents: parents.clone(),
        author,
        committer,
        gpgsig: None,
        message,
    };
    if do_sign {
        sign_commit(&repo, &mut commit, sign_key.as_deref())?;
    }
    let cobj = RawObject::new(ObjectKind::Commit, commit.encode()?);
    let format = repo.object_format();
    let coid = repo.store_mut().put(format, &cobj)?;
    let what = if prev.is_some() {
        "commit (amend)"
    } else if is_merge {
        "commit (merge)"
    } else if picked.is_some() {
        "commit (cherry-pick)"
    } else if parents.is_empty() {
        "commit (initial)"
    } else {
        "commit"
    };
    let reflog_msg = format!("{what}: {subject}");
    move_head(&mut repo, head.as_ref(), &coid, &reflog_msg)?;
    drop(for_hooks);
    if let Some(lock) = lock {
        lock.keep()?;
    }
    crate::cmd::rerere::auto_rerere(&repo, None)?;
    crate::cmd::pick::leave(&repo, false);
    crate::cmd::operation::forget_merge(&repo);
    if !o.quiet {
        // Git shows the date of the author when it was given or comes from a commit.
        let taken = o.reuse.is_some() || prev.is_some() || picked.is_some();
        let show = o.date.is_some() || taken && !o.reset_author;
        print_commit_summary_dated(&repo, &coid, Some(show))?;
    }
    hook_points::after_commit(&repo, head.as_ref().filter(|_| o.amend), &coid);
    crate::cmd::merge_autostash::bring_back(&repo)
}
