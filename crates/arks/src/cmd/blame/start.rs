//! Where a run of `blame` starts: the file, the revisions and the lines that are blamed.

use super::engine::{Engine, Origin};
use super::options::{Request, usage_err};
use crate::cmd::diffcore;
use crate::cmd::shared::{ObjKind, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use arks_object::{Commit, Signature};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::path::Path;

/// The revisions and the file of `[<rev>...] [--] <file>`, also of the old `<file> <rev>`.
pub(super) fn revisions_and_file(
    repo: &Repository,
    work: &Path,
    request: &Request,
) -> CliResult<(Vec<String>, String)> {
    if let [file, rest @ ..] = request.after.as_slice() {
        if !rest.is_empty() {
            return Err(usage_err(""));
        }
        return Ok((request.before.clone(), file.clone()));
    }
    match request.before.as_slice() {
        [] => Err(usage_err("")),
        [a, b]
            if work.join(a).exists()
                && resolve_rev(repo, b).is_ok()
                && resolve_rev(repo, a).is_err() =>
        {
            Ok((vec![b.clone()], a.clone()))
        }
        [revs @ .., file] => Ok((revs.to_vec(), file.clone())),
    }
}

/// The revisions of one run: at most one to start at, any number to stop at.
pub(super) struct Range {
    /// As it was written, and its commit.
    pub(super) positive: Option<(String, Oid)>,
    pub(super) negative: Vec<Oid>,
}

impl Range {
    pub(super) fn of(repo: &Repository, revs: &[String]) -> CliResult<Self> {
        let mut positive: Vec<(String, Oid)> = Vec::new();
        let mut negative: Vec<Oid> = Vec::new();
        let resolve_commit = |r: &str| -> CliResult<Oid> {
            let oid =
                resolve_rev(repo, r).map_err(|_| CliError::fatal(format!("bad revision '{r}'")))?;
            peel_to_kind(repo, &oid, ObjKind::Commit, r)
                .map_err(|_| CliError::fatal(format!("bad revision '{r}'")))
        };
        for r in revs {
            if let Some((a, b)) = r.split_once("..") {
                if b.starts_with('.') {
                    return Err(CliError::fatal(format!("bad revision '{r}'")));
                }
                let a = if a.is_empty() { "HEAD" } else { a };
                let b = if b.is_empty() { "HEAD" } else { b };
                negative.push(resolve_commit(a)?);
                positive.push((b.to_string(), resolve_commit(b)?));
            } else if let Some(n) = r.strip_prefix('^') {
                negative.push(resolve_commit(n)?);
            } else {
                positive.push((r.clone(), resolve_commit(r)?));
            }
        }
        if positive.len() > 1 {
            return Err(CliError::fatal("cannot handle more than one rev."));
        }
        Ok(Range {
            positive: positive.pop(),
            negative,
        })
    }

    fn start(&self) -> Option<Oid> {
        self.positive.as_ref().map(|(_, oid)| *oid)
    }
}

/// Reads the commits of `--ignore-rev` and `--ignore-revs-file`.
pub(super) fn read_ignored(
    eng: &mut Engine<'_>,
    work: &Path,
    cfg: &arks_config::ConfigSet,
    request: &Request,
) -> CliResult<()> {
    let repo = eng.repo;
    let mut files = request.ignore_files.clone();
    if files.is_empty() && !request.without_ignore_files {
        files = cfg.get_all("blame.ignoreRevsFile");
    }
    for f in &files {
        let text = std::fs::read_to_string(work.join(f))
            .or_else(|_| std::fs::read_to_string(f))
            .map_err(|_| CliError::fatal(format!("could not open object name list: {f}")))?;
        for l in text.lines() {
            let l = l.split('#').next().unwrap_or("").trim();
            if l.is_empty() {
                continue;
            }
            let o = resolve_rev(repo, l)
                .map_err(|_| CliError::fatal(format!("invalid object name: {l}")))?;
            eng.ignored.insert(o);
        }
    }
    for r in &request.ignore_revs {
        let o = resolve_rev(repo, r)
            .ok()
            .and_then(|o| peel_to_kind(repo, &o, ObjKind::Commit, r).ok())
            .ok_or_else(|| CliError::fatal(format!("cannot find revision {r} to ignore")))?;
        eng.ignored.insert(o);
    }
    Ok(())
}

/// Reads the parents that the file of `-S` gives to commits.
pub(super) fn read_grafts(eng: &mut Engine<'_>, file: &str) -> CliResult<()> {
    let text = std::fs::read_to_string(file).map_err(|e| {
        CliError::fatal(format!(
            "reading graft file '{file}' failed: {}",
            match e.kind() {
                std::io::ErrorKind::NotFound => "No such file or directory".to_string(),
                std::io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
                _ => e.to_string(),
            }
        ))
    })?;
    for l in text.lines() {
        let mut it = l.split_whitespace();
        let Some(c) = it.next().and_then(|h| Oid::from_hex(h).ok()) else {
            continue;
        };
        let ps: Vec<Oid> = it.filter_map(|h| Oid::from_hex(h).ok()).collect();
        eng.grafts.insert(c, ps);
    }
    Ok(())
}

/// The origin that owns every line at the start.
pub(super) fn first_origin(
    eng: &mut Engine<'_>,
    work: &Path,
    request: &Request,
    range: &Range,
    revs: &[String],
    now: i64,
) -> CliResult<usize> {
    if request.rev.reverse {
        if request.contents.is_some() {
            return Err(CliError::fatal(
                "--contents and --reverse do not blend well.",
            ));
        }
        return start_of_reverse(eng, request, range, revs);
    }
    let path = eng.target_path.clone();
    match &range.positive {
        Some((name, oid)) if request.contents.is_none() => {
            let blob = eng
                .blob_in(*oid, &path)?
                .ok_or_else(|| CliError::fatal(format!("no such path {path} in {name}")))?;
            eng.get_origin(*oid, &path, blob)
        }
        _ => start_without_commit(eng, work, request.contents.as_deref(), range.start(), now),
    }
}

/// `--reverse`: the walk goes from the oldest commit of the range to its children.
fn start_of_reverse(
    eng: &mut Engine<'_>,
    request: &Request,
    range: &Range,
    revs: &[String],
) -> CliResult<usize> {
    let repo = eng.repo;
    let path = eng.target_path.clone();
    let (bottom, top) = match (range.negative.first(), range.start()) {
        (Some(b), Some(t)) => (*b, t),
        (Some(b), None) => (*b, repo.head_oid()?),
        (None, Some(t)) => (t, repo.head_oid()?),
        (None, None) => {
            return Err(CliError::fatal(
                "--reverse and --first-parent together require specified latest commit",
            ));
        }
    };
    // Children within bottom..top.
    let mut children: HashMap<Oid, Vec<Oid>> = HashMap::new();
    let excluded = arks_repo::ancestor_set(repo, bottom)?;
    let mut list: Vec<(i64, Oid)> = Vec::new();
    for c in arks_repo::ancestor_set(repo, top)? {
        if excluded.contains(&c) {
            continue;
        }
        list.push((eng.date(c)?, c));
    }
    list.sort_by_key(|x| std::cmp::Reverse(x.0));
    for (_, c) in &list {
        let mut ps = eng.commit(*c)?.parents.clone();
        if request.rev.first_parent {
            ps.truncate(1);
        }
        for pp in ps {
            children.entry(pp).or_default().push(*c);
        }
    }
    eng.children = Some(children);
    eng.uninteresting.clear();
    eng.reverse_bottom = Some(bottom);
    eng.first_parent = false;
    let blob = eng
        .blob_in(bottom, &path)?
        .ok_or_else(|| CliError::fatal(format!("no such path {path} in {}", revs.join(" "))))?;
    eng.get_origin(bottom, &path, blob)
}

/// The file of the work tree, or of `--contents`, on top of `HEAD` or the given revision.
fn start_without_commit(
    eng: &mut Engine<'_>,
    work: &Path,
    contents: Option<&str>,
    start: Option<Oid>,
    now: i64,
) -> CliResult<usize> {
    let repo = eng.repo;
    let path = eng.target_path.clone();
    let parent = start.or_else(|| repo.head_oid().ok());
    let content = match contents {
        Some("-") => {
            let mut b = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut b)?;
            b
        }
        Some(f) => {
            std::fs::read(f).map_err(|_| CliError::fatal(format!("cannot open or read '{f}'")))?
        }
        None => std::fs::read(work.join(&path))
            .map_err(|_| CliError::fatal(format!("no such path '{path}' in HEAD")))?,
    };
    // The name by which the attributes choose a program that makes text of it.
    let named = match contents {
        Some("-") => None,
        Some(f) => Some(name_of_contents(work, f)),
        None if work.join(&path).is_symlink() => None,
        None => Some(path.clone()),
    };
    if contents.is_none() {
        let head_blob = match parent {
            Some(h) => eng.blob_in(h, &path)?,
            None => None,
        };
        if head_blob.is_none()
            && !crate::util::read_index(repo)?
                .entries
                .iter()
                .any(|e| e.path == path)
        {
            return Err(CliError::fatal(format!("no such path '{path}' in HEAD")));
        }
        // Clean working-tree short-circuit: if worktree bytes equal HEAD's blob bytes,
        // start directly at HEAD (skipping fake "Not Committed Yet" + initial full diff).
        if start.is_none()
            && let (Some(h), Some(hb)) = (parent, head_blob)
        {
            let head_obj = repo.store().get_shared(&hb)?;
            if head_obj.payload == content {
                return eng.get_origin_from_object(h, &path, hb, head_obj);
            }
        }
    }
    let hexlen = parent.map(|o| o.to_hex().len()).unwrap_or(40);
    let fake =
        Oid::from_hex(&"0".repeat(hexlen)).map_err(|_| CliError::fatal("bad object format"))?;
    let commit = commit_of_no_one(repo, &path, contents, parent, fake, now);
    eng.commits.insert(fake, commit);
    eng.fake = Some(fake);
    eng.origins.push(Origin {
        commit: fake,
        path: path.clone(),
        blob: None,
        lines: eng.lines_of(named.as_deref(), content)?,
        previous: None,
    });
    let origin = eng.origins.len() - 1;
    eng.by_key.insert((fake, path), origin);
    eng.seen_commits.insert(fake);
    Ok(origin)
}

/// The commit that stands for lines which are in none.
fn commit_of_no_one(
    repo: &Repository,
    path: &str,
    contents: Option<&str>,
    parent: Option<Oid>,
    fake: Oid,
    now: i64,
) -> Commit {
    let (who, mail, src) = match contents {
        Some(f) => ("External file (--contents)", "external.file", f),
        None => ("Not Committed Yet", "not.committed.yet", path),
    };
    let sig = Signature {
        name: who.into(),
        email: mail.into(),
        timestamp: now,
        timezone: crate::cmd::date_text::system_zone(now),
    };
    let tree = parent
        .and_then(|h| crate::cmd::shared::commit_tree_fast(repo, &h).ok())
        .unwrap_or(fake);
    Commit {
        tree,
        parents: parent.into_iter().collect(),
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: format!("Version of {path} from {src}\n"),
    }
}

/// The name of the file of `--contents` as the attributes know it: from the top of the work tree,
/// the last part alone for a file elsewhere.
fn name_of_contents(work: &Path, file: &str) -> String {
    let file = Path::new(file);
    let name = file.file_name().unwrap_or_default();
    let directory = match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let whole = diffcore::normalize_for_prefix(directory).join(name);
    let below = diffcore::relative_work_path(&whole, &diffcore::normalize_for_prefix(work));
    below.unwrap_or_else(|| name.to_string_lossy().into_owned())
}
