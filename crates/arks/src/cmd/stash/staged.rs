//! `--index`: the staged changes of a stash on top of the index as it is now.
//!
//! git takes the difference between the base of the stash and its index as a patch and
//! applies it to the index, as `git apply --cached` does. The context of a hunk has to
//! fit, and merge attributes do not count.
//! Primary: <https://git-scm.com/docs/git-stash> (`--index`),
//! <https://git-scm.com/docs/git-apply> (`--cached`).

use super::apply::Stop;
use super::{put, stash_repo_flags, worktree_differs};
use crate::cmd::attr::EolConfig;
use crate::cmd::attr::{AttrValue, Attributes};
use crate::cmd::core::INTENT_TO_ADD;
use crate::cmd::diffcore::xdiff;
use crate::cmd::written_file::entry_of_file;
use crate::error::CliResult;
use arks_index::{Index, IndexEntry};
use arks_object::{FilePatch, Hunk, HunkLine, ObjectKind, apply_hunks};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::path::Path;

/// Object id and file mode of an entry.
pub(super) type Blob = (Oid, u32);
pub(super) type Entries = HashMap<String, Blob>;

/// What `--index` brings back, with the index ready for it. `base` and `stashed` are the
/// two sides of the staged change of the entry.
pub(super) fn ready_index(
    repo: &mut Repository,
    [base, stashed, head]: [&Entries; 3],
    index: &mut Index,
) -> Result<Vec<(String, Option<Blob>)>, Stop> {
    let now = staged_entries(index);
    let staged = staged_changes(repo, base, stashed, &now)?;
    if !staged.is_empty() {
        make_room(repo, head, index)?;
    }
    Ok(staged)
}

/// What is staged: neither an unmerged path nor one that is only marked with `add -N`.
fn staged_entries(index: &Index) -> Entries {
    let staged = index.entries.iter().filter(|e| is_staged(e));
    staged.map(|e| (e.path.clone(), (e.oid, e.mode))).collect()
}

fn is_staged(e: &IndexEntry) -> bool {
    e.stage() == 0 && e.flags_extended.unwrap_or(0) & INTENT_TO_ADD == 0
}

/// Path and new entry of every staged change, `None` for a path that leaves the index;
/// or the refusal of git-stash(1), before anything changes.
fn staged_changes(
    repo: &mut Repository,
    base: &Entries,
    stashed: &Entries,
    index: &Entries,
) -> Result<Vec<(String, Option<Blob>)>, Stop> {
    let mut out = Vec::new();
    // The index holds exactly the staged changes already: git leaves it alone.
    if index == stashed {
        return Ok(out);
    }
    let mut paths: Vec<&String> = base.keys().chain(stashed.keys()).collect();
    paths.sort();
    paths.dedup();
    let mut refused = String::new();
    for p in paths {
        let side = |map: &Entries| map.get(p).copied();
        let (b, ours, theirs) = (side(base), side(index), side(stashed));
        if b == theirs {
            continue;
        }
        if ours == b {
            out.push((p.clone(), theirs));
            continue;
        }
        match apply_change(repo, p, b, ours, theirs)? {
            Ok(entry) => out.push((p.clone(), entry)),
            Err(reason) => refused.push_str(&reason),
        }
    }
    if refused.is_empty() {
        return Ok(out);
    }
    Err(Stop::Before(format!(
        "{refused}error: conflicts in index. Try without --index."
    )))
}

/// `--index`: put the staged changes of the stash ([`staged_changes`])
/// into the index.
pub(super) fn restore_staged(
    repo: &Repository,
    work: &Path,
    staged: &[(String, Option<Blob>)],
    eol_cfg: &EolConfig,
    index: &mut Index,
) -> CliResult<()> {
    let (check_filemode, check_symlinks) = stash_repo_flags(repo);
    for (p, side) in staged {
        index.entries.retain(|e| &e.path != p);
        let Some((o, mode)) = *side else {
            continue;
        };
        let e = entry_of_file(work, p, (o, mode), || {
            worktree_differs(
                repo,
                work,
                p,
                Some((o, mode)),
                eol_cfg,
                check_filemode,
                check_symlinks,
            )
        })?;
        index.entries.push(e);
    }
    Ok(())
}

/// Before staged changes come back, git makes the index equal to `head`. When something
/// else was staged, it refuses after that: the files stay, what was staged is gone.
fn make_room(repo: &Repository, head: &Entries, index: &mut Index) -> Result<(), Stop> {
    let before = staged_entries(index);
    index
        .entries
        .retain(|e| is_staged(e) && head.get(&e.path) == Some(&(e.oid, e.mode)));
    let mut others: Vec<&str> = before
        .keys()
        .chain(head.keys())
        .filter(|p| before.get(*p) != head.get(*p))
        .map(String::as_str)
        .collect();
    others.sort_unstable();
    others.dedup();
    for p in &others {
        if let Some((oid, mode)) = head.get(*p) {
            let entry = crate::cmd::working_tree::index_entry_for(repo, p, *oid, *mode)?;
            index.entries.push(entry);
        }
    }
    arks_index::sort_entries(&mut index.entries);
    crate::util::write_index(repo, index)?;
    if others.is_empty() {
        return Ok(());
    }
    Err(Stop::Refused(format!(
        "error: Your local changes to the following files would be overwritten by merge:\n  {}\nIndex was not unstashed.",
        others.join(" ")
    )))
}

/// Apply the change from `b` to `t` to the entry `ours`, which is another one than `b`.
/// The inner error is what git says when the change does not fit.
fn apply_change(
    repo: &mut Repository,
    path: &str,
    b: Option<Blob>,
    ours: Option<Blob>,
    t: Option<Blob>,
) -> CliResult<Result<Option<Blob>, String>> {
    let Some(b) = b else {
        return Ok(Err(format!("error: {path}: already exists in index\n")));
    };
    let Some(ours) = ours else {
        return Ok(Err(format!("error: {path}: does not exist in index\n")));
    };
    let kind = |mode: u32| mode & 0o170000;
    if kind(ours.1) != kind(b.1) || t.is_some_and(|t| kind(t.1) != kind(b.1)) {
        return Ok(Err(format!("error: {path}: wrong type\n")));
    }
    if ours.1 != b.1 {
        eprintln!("warning: {path} has type {:o}, expected {:o}", ours.1, b.1);
    }
    // A change of the mode counts, otherwise the mode in the index stays.
    let mode = t.map_or(ours.1, |t| if t.1 == b.1 { ours.1 } else { t.1 });
    if ours.0 == b.0 {
        return Ok(Ok(t.map(|t| (t.0, mode))));
    }
    if t.is_some_and(|t| t.0 == b.0) {
        return Ok(Ok(Some((ours.0, mode))));
    }
    if kind(b.1) == 0o160000 {
        return Ok(Err(does_not_fit(path, 1)));
    }
    let old = repo.get_object(&b.0)?.payload;
    let new = match t {
        Some(t) => repo.get_object(&t.0)?.payload,
        None => Vec::new(),
    };
    if is_binary(repo, path, &old, &new) {
        return Ok(Err(format!(
            "error: the patch applies to '{path}' ({}), which does not match the current contents.\nerror: {path}: patch does not apply\n",
            ours.0.to_hex()
        )));
    }
    let current = repo.get_object(&ours.0)?.payload;
    let applied = match apply_hunks(&current, &patch(path, &old, &new)) {
        Ok(applied) => applied,
        Err(line) => return Ok(Err(does_not_fit(path, line))),
    };
    if t.is_none() {
        // A deletion covers the whole file, so only an empty file gets here with content.
        return Ok(if applied.is_empty() {
            Ok(None)
        } else {
            Err(format!(
                "error: removal patch leaves file contents\nerror: {path}: patch does not apply\n"
            ))
        });
    }
    Ok(Ok(Some((put(repo, ObjectKind::Blob, applied)?, mode))))
}

fn does_not_fit(path: &str, line: usize) -> String {
    format!("error: patch failed: {path}:{line}\nerror: {path}: patch does not apply\n")
}

fn is_binary(repo: &Repository, path: &str, old: &[u8], new: &[u8]) -> bool {
    let content = || xdiff::is_binary(old) || xdiff::is_binary(new);
    let Some(work) = repo.work_tree() else {
        return content();
    };
    let attributes = Attributes::load(work, repo.common_dir(), path).for_path(path);
    match attributes.get("diff") {
        Some(AttrValue::Unset) => true,
        Some(AttrValue::Set) => false,
        Some(AttrValue::Value(name)) => {
            let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
            cfg.get_bool(&format!("diff.{name}.binary")) == Some(true) || content()
        }
        _ => content(),
    }
}

/// The line difference as a patch with three lines of context.
fn patch(path: &str, old: &[u8], new: &[u8]) -> FilePatch {
    let (a, b) = (xdiff::split_lines(old), xdiff::split_lines(new));
    let ops = xdiff::diff_lines(&a, &b, &xdiff::LineOpts::default());
    let context = xdiff::HunkOpts {
        context: 3,
        inter: 0,
        function_context: false,
    };
    let hunks = xdiff::hunks(&ops, &a, context, &|_, _| false, &|_| false)
        .iter()
        .map(|h| {
            let (mut i, mut j) = (h.a0, h.b0);
            let mut lines = Vec::with_capacity(h.end - h.start);
            for op in &ops[h.start..h.end] {
                match op {
                    xdiff::Op::Eq => {
                        lines.push(HunkLine::Context(a[i].to_vec()));
                        (i, j) = (i + 1, j + 1);
                    }
                    xdiff::Op::Del => {
                        lines.push(HunkLine::Del(a[i].to_vec()));
                        i += 1;
                    }
                    xdiff::Op::Ins => {
                        lines.push(HunkLine::Add(b[j].to_vec()));
                        j += 1;
                    }
                }
            }
            // An empty side is numbered from the line before it.
            Hunk {
                old_start: h.a0 + usize::from(h.a_len > 0),
                old_count: h.a_len,
                new_start: h.b0 + usize::from(h.b_len > 0),
                new_count: h.b_len,
                lines,
                text: Vec::new(),
            }
        })
        .collect();
    FilePatch {
        unidiff_zero: false,
        old_path: Some(path.to_string()),
        new_path: Some(path.to_string()),
        new_mode: None,
        hunks,
        binary: false,
        index_oids: None,
        quoted_copy: false,
        old_mode: None,
    }
}
