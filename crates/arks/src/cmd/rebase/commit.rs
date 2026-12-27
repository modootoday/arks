//! The commits a rebase makes: message, hook, editor, signature, and the list
//! for `post-rewrite`.

use super::squash::{Run, end_run, melds, squashed};
use super::state::{read_lines, read_oid, record_stopped, stopped_name};
use super::{
    Kind, Opts, Stop, edit_stop, is_squashing, put, read_commit, run_editor, sequence_editor_plain,
    set_head, stopped_at, with_line,
};
use crate::cmd::merge_heads;
use crate::cmd::patch_hooks;
use crate::cmd::shared::committer_signature;
use crate::cmd::trailers::{Cleanup, cleanup};
use crate::error::{CliError, CliResult};
use arks_object::{Commit, ObjectKind, Signature};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The message a step brings: signed with `--signoff`, unless it is added to
/// the message of another commit.
pub(super) fn step_message(dir: &Path, o: &Opts, kind: Kind, c: &Commit) -> CliResult<String> {
    let adds = match kind {
        Kind::Squash | Kind::Fixup => true,
        Kind::FixupUseMsg | Kind::FixupReword => squashed(dir),
        _ => false,
    };
    if o.signoff && !adds {
        committer_signature()?;
        return Ok(crate::cmd::core::add_signoff(&c.message, true));
    }
    Ok(c.message.clone())
}

/// Where a commit is made.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum At {
    /// In a step; does the next line meld into the same commit?
    Step { more: bool },
    /// In `--continue`.
    Continue,
}

/// Commit the result of a step.
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_step(
    repo: &mut Repository,
    dir: &Path,
    oid: &Oid,
    c: &Commit,
    tree: Oid,
    head: Option<Oid>,
    kind: Kind,
    o: &Opts,
    at: At,
) -> Result<(), Stop> {
    let resumed = at == At::Continue;
    let fail = Stop::Refused;
    let squashing = is_squashing(kind);
    let head_commit = head.map(|h| read_commit(repo, &h)).transpose();
    let head_commit = head_commit.map_err(fail)?;
    // Becoming empty: drop (default), keep, or stop.
    let head_tree = head_commit.as_ref().map(|h| h.tree);
    let parent_tree = match c.parents.first() {
        Some(p) => Some(read_commit(repo, p).map_err(fail)?.tree),
        None => None,
    };
    let originally_empty = parent_tree == Some(c.tree);
    if !squashing && Some(tree) == head_tree && !originally_empty {
        let ask = o.interactive.then_some("ask");
        match o.empty.as_deref().or(ask) {
            Some("keep") => {}
            Some("ask" | "stop") if !o.apply => {
                return Err(became_empty(repo, dir, oid, c, kind, o));
            }
            _ => {
                if !o.apply {
                    eprintln!(
                        "dropping {} {} -- patch contents already upstream",
                        oid.to_hex(),
                        crate::cmd::log_format::subject_line(&c.message)
                    );
                }
                return Ok(());
            }
        }
    }
    let mut message = step_message(dir, o, kind, c).map_err(fail)?;
    if !message.ends_with('\n') {
        message.push('\n');
    }
    let mut run = None;
    let parents = if squashing {
        let h = head_commit
            .as_ref()
            .ok_or_else(|| fail(CliError::fatal("cannot 'squash' without a previous commit")))?;
        let step = || Run::with_step(dir, &h.message, kind, &message);
        run = Some(match at {
            At::Continue => Run::stopped(dir).unwrap_or_else(step),
            At::Step { .. } => step(),
        });
        h.parents.clone()
    } else {
        let sides = if resumed {
            waiting_sides(repo).map_err(fail)?
        } else {
            Vec::new()
        };
        merge_heads::parents(repo, head, sides).map_err(fail)?
    };
    let more = at == At::Step { more: true };
    // `git commit` makes these: the message goes through the editor, and what
    // a failing hook prints is all that is said about it.
    let edited =
        !o.apply && (resumed || (run.as_ref().is_some_and(|r| r.edit) && !more && o.interactive));
    if at != At::Continue && !o.apply {
        for_a_commit_by_hand(repo.git_dir(), oid, &message, run.as_ref(), edited).map_err(fail)?;
    }
    if let Some(run) = &run {
        // Before the end of a run git commits the template.
        message = if edited || more {
            run.template()
        } else {
            run.plain()
        };
    }
    if edited {
        message = offered(repo, message);
    }
    before_commit(repo, dir, o, &mut message, !edited).map_err(fail)?;
    if edited {
        edit_message(repo, o, &mut message).map_err(fail)?;
    } else if o.signoff && !o.apply && (run.is_none() || !more) {
        // As git: a signed message is cleaned, also of what the hook has added.
        message = cleanup(&message, Cleanup::Whitespace, false);
    }
    // A squash or fixup keeps the authorship of the commit it melds into.
    let mut author = match (&head_commit, squashing) {
        (Some(h), true) => h.author.clone(),
        _ => c.author.clone(),
    };
    if o.reset_author_date {
        // git takes the current time here, not GIT_AUTHOR_DATE.
        let committer = committer_signature().map_err(fail)?;
        author.timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(committer.timestamp);
        author.timezone = committer.timezone;
    }
    let verb = match kind {
        _ if resumed && !o.apply => "continue",
        Kind::Pick => "pick",
        Kind::Edit => "edit",
        Kind::Reword => "reword",
        Kind::Squash => "squash",
        Kind::Fixup | Kind::FixupUseMsg | Kind::FixupReword => "fixup",
    };
    let draft = Draft {
        tree,
        parents,
        author,
        message,
    };
    let new = create_commit(repo, draft, verb, o).map_err(fail)?;
    // The commit is made: from here on the step is over.
    match &run {
        Some(run) if more => run.save(dir).map_err(Stop::Fail)?,
        _ => end_run(dir),
    }
    record_rewritten(dir, head.filter(|_| squashing), oid, &new);
    after_commit(repo, o);
    if let (true, Some(melded)) = (squashing, head) {
        // A squash or fixup amends the commit before it.
        crate::cmd::hooks::run_post_rewrite_best_effort(repo, "amend", &[(melded, new)]);
    }
    if kind == Kind::Reword && !resumed {
        // git makes the commit first, then edits it with `git commit --amend`.
        return amend(repo, dir, o, new, tree, "reword").map_err(|e| {
            // As git: what the user stages now becomes a commit of its own.
            record_stopped(repo.git_dir(), dir, oid, c, Kind::Pick);
            let at = stopped_at(repo, oid, c);
            Stop::Fail(with_line(e, &format!("Could not apply {at}")))
        });
    }
    if edited && !o.quiet {
        // `git commit` reports it.
        crate::cmd::core::print_commit_summary_dated(repo, &new, Some(squashing))
            .map_err(Stop::Fail)?;
    }
    if kind == Kind::Edit && !resumed {
        return Err(edit_stop(repo, dir, oid, c));
    }
    Ok(())
}

/// The other sides of the merge in which git has stopped.
fn waiting_sides(repo: &Repository) -> CliResult<Vec<Oid>> {
    let sides = merge_heads::read(repo).map_err(|why| CliError::Exit(1, format!("fatal: {why}")));
    Ok(sides?.unwrap_or_default())
}

/// A step whose changes are all there already, when the user decides about it.
fn became_empty(
    repo: &Repository,
    dir: &Path,
    oid: &Oid,
    c: &Commit,
    kind: Kind,
    o: &Opts,
) -> Stop {
    let git_dir = repo.git_dir();
    record_stopped(git_dir, dir, oid, c, kind);
    let message = step_message(dir, o, kind, c).unwrap_or_else(|_| c.message.clone());
    let _ = fs::write(git_dir.join("MERGE_MSG"), message);
    eprintln!(
        "The previous cherry-pick is now empty, possibly due to conflict resolution.\nIf you wish to commit it anyway, use:\n\n    git commit --allow-empty\n\nOtherwise, please use 'git rebase --skip'"
    );
    if let Err(e) = crate::cmd::core::cmd_status(&[]) {
        return Stop::Fail(e);
    }
    // After the report, which would call this a cherry-pick.
    let _ = fs::write(
        git_dir.join("CHERRY_PICK_HEAD"),
        format!("{}\n", oid.to_hex()),
    );
    let at = stopped_at(repo, oid, c);
    Stop::Fail(CliError::Exit(1, format!("Could not apply {at}")))
}

/// The apply backend begins with a commit: `applypatch-msg` may refuse it.
pub(super) fn begin_patch(
    repo: &Repository,
    dir: &Path,
    oid: &Oid,
    c: &Commit,
    o: &Opts,
) -> CliResult<()> {
    let mut message = step_message(dir, o, Kind::Pick, c)?;
    if !message.ends_with('\n') {
        message.push('\n');
    }
    patch_hooks::before_patch(repo, dir, false, &message)
        .inspect_err(|_| record_stopped(repo.git_dir(), dir, oid, c, Kind::Pick))?;
    if !o.quiet {
        println!("Applying: {}", patch_subject(dir, c));
    }
    Ok(())
}

/// The subject of the patch, which `applypatch-msg` can have changed.
pub(super) fn patch_subject(dir: &Path, c: &Commit) -> String {
    let left = patch_hooks::message(dir);
    let message = left.as_ref().unwrap_or(&c.message);
    message.split('\n').next().unwrap_or_default().to_owned()
}

/// The hooks before a commit; `named` says that git names the failing hook.
fn before_commit(
    repo: &Repository,
    dir: &Path,
    o: &Opts,
    message: &mut String,
    named: bool,
) -> CliResult<()> {
    if !o.apply {
        return prepare_message(repo, message, "message", named);
    }
    if let Some(left) = patch_hooks::message(dir) {
        *message = left;
    }
    // `rebase` ends with 1 where `am` ends with 128.
    patch_hooks::before_commit(repo, false).map_err(|e| match e {
        CliError::Exit(128, why) => CliError::Exit(1, why),
        e => e,
    })
}

fn after_commit(repo: &Repository, o: &Opts) {
    if o.apply {
        patch_hooks::after_commit(repo);
    } else {
        crate::cmd::hooks::run_post_commit_hook_best_effort(repo, false, &[]);
    }
}

/// A commit without its committer.
struct Draft {
    tree: Oid,
    parents: Vec<Oid>,
    author: Signature,
    message: String,
}

/// Make the commit and move HEAD (`old`) to it.
fn create_commit(repo: &mut Repository, draft: Draft, verb: &str, o: &Opts) -> CliResult<Oid> {
    let mut committer = committer_signature()?;
    if o.committer_date_is_author_date {
        committer.timestamp = draft.author.timestamp;
        committer.timezone = draft.author.timezone.clone();
    }
    let mut commit = Commit {
        tree: draft.tree,
        parents: draft.parents,
        author: draft.author,
        committer,
        gpgsig: None,
        message: draft.message,
    };
    let (do_sign, key) = crate::cmd::sign::want_sign_commit(&o.sign_args, repo)?;
    if do_sign && let Err(e) = crate::cmd::sign::sign_commit(repo, &mut commit, key.as_deref()) {
        let kind = if o.apply { "fatal" } else { "error" };
        return Err(CliError::Exit(
            1,
            format!("{e}\n{kind}: failed to write commit object"),
        ));
    }
    let new = put(repo, ObjectKind::Commit, commit.encode()?)?;
    // The reflog has the first line, not the whole subject.
    let subject = commit.message.lines().next().unwrap_or_default();
    let action = match o.by_am {
        true => "am".to_owned(),
        false => format!("rebase ({verb})"),
    };
    set_head(repo, &new, &format!("{action}: {subject}"))?;
    remove_commit_files(repo);
    Ok(new)
}

/// The result of a step is staged. As in git, `commit` finds the message and the author
/// of the step from here on, also when the process ends before it has made the commit.
fn for_a_commit_by_hand(
    git_dir: &Path,
    oid: &Oid,
    message: &str,
    run: Option<&Run>,
    edited: bool,
) -> CliResult<()> {
    let id = format!("{}\n", oid.to_hex());
    fs::write(git_dir.join("MERGE_MSG"), message)?;
    match run {
        None => fs::write(git_dir.join("CHERRY_PICK_HEAD"), &id)?,
        Some(run) if edited => {
            fs::write(git_dir.join("SQUASH_MSG"), run.template())?;
            fs::write(git_dir.join("REBASE_HEAD"), &id)?;
        }
        Some(_) => {}
    }
    Ok(())
}

/// What a stop leaves for a commit by hand. A `MERGE_HEAD` that stays would make a merge of the
/// next commit.
pub(super) fn remove_commit_files(repo: &Repository) {
    for f in [
        "MERGE_MSG",
        "SQUASH_MSG",
        "CHERRY_PICK_HEAD",
        "MERGE_HEAD",
        "MERGE_MODE",
    ] {
        let _ = fs::remove_file(repo.git_dir().join(f));
    }
}

/// Run `prepare-commit-msg`; `named` says that git names the failing hook.
fn prepare_message(
    repo: &Repository,
    message: &mut String,
    source: &str,
    named: bool,
) -> CliResult<()> {
    crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(
        repo,
        false,
        message,
        source,
        (source == "commit").then_some("HEAD"),
        &[],
    )
    .map_err(|_| {
        let text = if named {
            "error: 'prepare-commit-msg' hook failed"
        } else {
            ""
        };
        CliError::Exit(1, text.into())
    })
}

/// The message as the user gets it in the editor, if there is one. A line that the hook or
/// the editor adds at the end starts a paragraph of its own. `commit.status = false` leaves
/// out the notes, and with them the empty line.
fn offered(repo: &Repository, message: String) -> String {
    let has_notes = arks_config::ConfigSet::load(Some(repo.common_dir())).get_bool("commit.status")
        != Some(false);
    match sequence_editor_plain() {
        Some(_) if has_notes => crate::cmd::commit::with_notes(&message, Cleanup::Strip),
        _ => message,
    }
}

/// Let the user edit the message, as `git commit` does.
fn edit_message(repo: &Repository, o: &Opts, message: &mut String) -> CliResult<()> {
    let Some(ed) = sequence_editor_plain() else {
        if message.starts_with("# This is a combination of ") {
            *message = cleanup(message, Cleanup::Strip, true);
        }
        return Ok(());
    };
    let path = repo.git_dir().join("COMMIT_EDITMSG");
    fs::write(&path, &*message)?;
    run_editor(&ed, &path).map_err(|_| {
        CliError::Exit(
            1,
            format!(
                "error: There was a problem with the editor '{ed}'.\nPlease supply the message using either -m or -F option."
            ),
        )
    })?;
    *message = cleanup(&fs::read_to_string(&path)?, Cleanup::Strip, true);
    if message.trim().is_empty() && !o.allow_empty_message {
        return Err(CliError::Exit(
            1,
            "Aborting commit due to empty commit message.".into(),
        ));
    }
    Ok(())
}

/// A stop in a run ended without a commit: the step was skipped, or brought no
/// change. If no line goes on with the run, its last commit still needs the
/// message. `at` is that commit, if the stop recorded it. With `by_hand` a
/// commit of the user stands for the step, and its message stays in the run.
pub(super) fn settle_run(
    repo: &mut Repository,
    dir: &Path,
    o: &Opts,
    at: Option<Oid>,
    by_hand: bool,
) -> CliResult<()> {
    let Some(run) = Run::unfinished(dir) else {
        return Ok(());
    };
    let todo = read_lines(&dir.join("git-rebase-todo"));
    let goes_on = todo.first().is_some_and(|l| melds(l));
    let head = repo.head_oid()?;
    let c = read_commit(repo, &head)?;
    if at.map_or(c.message != run.template(), |at| at != head) {
        if by_hand
            && goes_on
            && let Some(stopped) = Run::stopped(dir)
        {
            stopped.save(dir)?;
        }
        return Ok(());
    }
    if goes_on {
        return Ok(());
    }
    let mut message = if run.edit {
        offered(repo, run.template())
    } else {
        run.plain()
    };
    prepare_message(repo, &mut message, "message", !run.edit)?;
    if run.edit {
        edit_message(repo, o, &mut message)?;
    }
    let draft = Draft {
        tree: c.tree,
        parents: c.parents,
        author: c.author,
        message,
    };
    let new = create_commit(repo, draft, "continue", o)?;
    end_run(dir);
    follow_rewritten(dir, &head, &new);
    crate::cmd::hooks::run_post_commit_hook_best_effort(repo, false, &[]);
    crate::cmd::hooks::run_post_rewrite_best_effort(repo, "amend", &[(head, new)]);
    if run.edit && !o.quiet {
        crate::cmd::core::print_commit_summary_dated(repo, &new, Some(true))?;
    }
    Ok(())
}

/// `git commit --amend` of HEAD with `tree`; the author stays.
pub(super) fn amend(
    repo: &mut Repository,
    dir: &Path,
    o: &Opts,
    head: Oid,
    tree: Oid,
    verb: &str,
) -> CliResult<()> {
    let c = read_commit(repo, &head)?;
    let mut message = offered(repo, c.message.clone());
    prepare_message(repo, &mut message, "commit", false)?;
    edit_message(repo, o, &mut message)?;
    let mut new = head;
    if message != c.message || tree != c.tree {
        let draft = Draft {
            tree,
            parents: c.parents,
            author: c.author,
            message,
        };
        new = create_commit(repo, draft, verb, o)?;
        follow_rewritten(dir, &head, &new);
        crate::cmd::hooks::run_post_commit_hook_best_effort(repo, false, &[]);
        crate::cmd::hooks::run_post_rewrite_best_effort(repo, "amend", &[(head, new)]);
    }
    if !o.quiet {
        crate::cmd::core::print_commit_summary_dated(repo, &new, Some(true))?;
    }
    Ok(())
}

/// Note `old -> new` for `post-rewrite`. A squash or fixup replaces the
/// commit it melds into (`melded`), so the entries that pointed there follow.
fn record_rewritten(dir: &Path, melded: Option<Oid>, old: &Oid, new: &Oid) {
    if let Some(m) = melded {
        follow_rewritten(dir, &m, new);
    }
    let path = dir.join("rewritten-list");
    let mut lines = read_lines(&path);
    lines.push(format!("{} {}", old.to_hex(), new.to_hex()));
    let _ = fs::write(&path, lines.join("\n") + "\n");
}

/// A stop ended without a commit of its own: the step was skipped, or the user made the commit.
/// `post-rewrite` is told that the stopped commit became the one that HEAD is at now. `at` is
/// where HEAD was at the stop, if the stop recorded it.
pub(super) fn record_left_out(repo: &Repository, dir: &Path, at: Option<&Oid>) {
    let Ok(head) = repo.head_oid() else { return };
    if let Some(at) = at {
        follow_rewritten(dir, at, &head);
    }
    if let Some(old) = read_oid(&dir.join(stopped_name(dir))) {
        record_rewritten(dir, None, &old, &head);
    }
}

/// The commits that `post-rewrite` is told: the old and the new id of each.
pub(super) fn rewritten(dir: &Path) -> Vec<(Oid, Oid)> {
    read_lines(&dir.join("rewritten-list"))
        .iter()
        .filter_map(|l| {
            let (old, new) = l.split_once(' ')?;
            Some((Oid::from_hex(old).ok()?, Oid::from_hex(new).ok()?))
        })
        .collect()
}

/// The rewritten commit `from` was replaced by `to`.
pub(super) fn follow_rewritten(dir: &Path, from: &Oid, to: &Oid) {
    let suffix = format!(" {}", from.to_hex());
    let path = dir.join("rewritten-list");
    let text: String = read_lines(&path)
        .iter()
        .map(|l| match l.strip_suffix(&suffix) {
            Some(first) => format!("{first} {}\n", to.to_hex()),
            None => format!("{l}\n"),
        })
        .collect();
    if !text.is_empty() {
        let _ = fs::write(&path, text);
    }
}
