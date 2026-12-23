//! What the refs of a repository still reach, for the expiry of reflogs.
//!
//! Everything here tells "there is nothing" apart from "it could not be read": a log must
//! never lose entries because a ref, `packed-refs` or an object was unreadable.
//!
//! Cite: <https://git-scm.com/docs/git-reflog>, "packed-refs" in
//! <https://git-scm.com/docs/gitrepository-layout>.

use crate::error::{CliError, CliResult};
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_refs::{RefTarget, RefsError};
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// What a ref names now.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tip {
    At(Oid),
    /// There is no such ref, or it is symbolic and names one that does not exist.
    Gone,
    /// The ref is there and cannot be read.
    Unreadable,
}

pub(crate) fn tip_of(repo: &Repository, refname: &str) -> Tip {
    match repo.refs().resolve(refname) {
        Ok(oid) => Tip::At(oid),
        Err(RefsError::NotFound(_)) => Tip::Gone,
        // A directory in the place of the file, left over from deleted refs.
        Err(_) if ref_path(repo, &followed(repo, refname)).is_dir() => Tip::Gone,
        Err(_) => Tip::Unreadable,
    }
}

/// The file of `refname`: in the git directory of the worktree or in the common one.
pub(crate) fn ref_path(repo: &Repository, refname: &str) -> PathBuf {
    let of_worktree = ["refs/bisect/", "refs/worktree/", "refs/rewritten/"]
        .iter()
        .any(|space| refname.starts_with(space));
    if refname.starts_with("refs/") && !of_worktree {
        repo.common_dir().join(refname)
    } else {
        repo.git_dir().join(refname)
    }
}

/// `path` as messages show it: `.git/...` for the repository of a work tree.
pub(crate) fn shown(repo: &Repository, path: &Path) -> String {
    shown_below(repo.work_tree(), path)
}

/// `path` with slashes, and from `top` on if it is below it.
pub(crate) fn shown_below(top: Option<&Path>, path: &Path) -> String {
    // On Windows one of the two may be in the form `\\?\C:\...`.
    let plain = |path: &Path| {
        let text = path.display().to_string();
        let text = text.replace(std::path::MAIN_SEPARATOR, "/");
        text.strip_prefix("//?/").unwrap_or(&text).to_string()
    };
    let path = plain(path);
    let below = top.and_then(|top| path.strip_prefix(&plain(top))?.strip_prefix('/'));
    below.unwrap_or(&path).to_string()
}

/// Stops with status 128 when `HEAD` or `packed-refs` cannot be read, since then nothing is
/// known about any ref.
pub(crate) fn check_refs(repo: &Repository) -> CliResult<()> {
    if let Err(RefsError::Corrupt(_) | RefsError::InvalidRefname(_)) = repo.refs().read("HEAD") {
        return Err(CliError::fatal(
            "not a git repository (or any of the parent directories): .git",
        ));
    }
    packed_refs(repo).map(drop)
}

/// The refs in `packed-refs`. A line that is none, an end without a newline and a file that
/// cannot be read are errors.
fn packed_refs(repo: &Repository) -> CliResult<BTreeMap<String, Oid>> {
    let mut refs = BTreeMap::new();
    let path = repo.common_dir().join("packed-refs");
    if repo.refs().is_reftable() {
        return Ok(refs);
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(refs),
        Err(e) => {
            let why = reason(&e);
            let path = shown(repo, &path);
            return Err(CliError::fatal(format!("couldn't read {path}: {why}")));
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let bad = |what: &str, line: &str| {
        let path = shown(repo, &path);
        CliError::fatal(format!("{what} line in {path}: {line}"))
    };
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let Some(line) = line.strip_suffix('\n') else {
            return Err(bad("unterminated", line));
        };
        if line.starts_with('^') || i == 0 && line.starts_with("# pack-refs with:") {
            continue;
        }
        let entry = line
            .split_once(|c: char| c.is_ascii_whitespace())
            .and_then(|(id, name)| Some((Oid::from_hex(id).ok()?, name)));
        let (oid, name) = entry.ok_or_else(|| bad("unexpected", line))?;
        refs.insert(name.to_string(), oid);
    }
    Ok(refs)
}

/// The text of an I/O error as the system words it, without its number.
pub(crate) fn reason(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error ") {
        Some(end) => text[..end].to_string(),
        None => text,
    }
}

/// The loose refs. One whose name is not UTF-8 cannot be asked for by its name, so there is
/// the id in its file.
#[derive(Default)]
struct LooseRefs {
    names: BTreeSet<String>,
    ids: HashSet<Oid>,
}

impl LooseRefs {
    /// Add those in the directory `dir`, which is called `name`. `utf8` says whether that is
    /// its whole name.
    fn add(&mut self, dir: &Path, name: &str, utf8: bool) -> Result<(), String> {
        let failed = |e: &std::io::Error| format!("cannot read {name}: {}", reason(e));
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(failed(&e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| failed(&e))?;
            let file = entry.file_name();
            let utf8 = utf8 && file.to_str().is_some();
            let file = file.to_string_lossy();
            if file.ends_with(".lock") || file.starts_with('.') {
                continue;
            }
            let child = format!("{name}/{file}");
            if entry.path().is_dir() {
                self.add(&entry.path(), &child, utf8)?;
            } else if utf8 {
                self.names.insert(child);
            } else {
                self.ids.extend(id_in(&entry.path(), &child)?);
            }
        }
        Ok(())
    }
}

/// The id in the file of a ref. What a symbolic ref names is a ref of its own.
fn id_in(file: &Path, name: &str) -> Result<Option<Oid>, String> {
    let text = match fs::read(file) {
        Ok(text) => String::from_utf8_lossy(&text).into_owned(),
        // Packed or deleted meanwhile.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {name}: {}", reason(&e))),
    };
    if text.starts_with("ref:") {
        return Ok(None);
    }
    let id = Oid::from_hex(text.trim_end());
    id.map(Some).map_err(|e| format!("cannot read {name}: {e}"))
}

/// What every ref names, or why that is not known. A symbolic ref to a branch that does not
/// exist names nothing.
fn all_tips(repo: &Repository) -> Result<HashSet<Oid>, String> {
    let known = |oids: Vec<(String, Oid)>| oids.into_iter().map(|(_, oid)| oid).collect();
    if repo.refs().is_reftable() {
        let refs = repo.refs().list_refs("refs/");
        return refs.map(known).map_err(|e| e.to_string());
    }
    // `pack-refs` writes the packed ref before it removes the file. In this order a ref
    // that moves meanwhile is seen in one of the two places.
    let mut loose = LooseRefs::default();
    loose.add(&repo.common_dir().join("refs"), "refs", true)?;
    if repo.git_dir() != repo.common_dir() {
        loose.add(&repo.git_dir().join("refs"), "refs", true)?;
    }
    let packed = packed_refs(repo).map_err(|e| e.to_string())?;
    let mut tips = loose.ids;
    for name in &loose.names {
        match repo.refs().resolve(name) {
            Ok(oid) => drop(tips.insert(oid)),
            Err(
                RefsError::NotFound(_) | RefsError::InvalidRefname(_) | RefsError::SymbolicLoop(_),
            ) => {}
            Err(e) => return Err(format!("cannot read {name}: {e}")),
        }
    }
    let only_packed = packed
        .iter()
        .filter(|(name, _)| !loose.names.contains(*name));
    tips.extend(only_packed.map(|(_, oid)| *oid));
    Ok(tips)
}

/// What the entries in the log of `refname` have to be reachable from: what the ref names,
/// nothing when it is gone, or for `HEAD` what every ref names (git does not count a
/// detached `HEAD`). An error says what could not be read.
pub(crate) fn tips_of(repo: &Repository, refname: &str) -> Result<HashSet<Oid>, String> {
    if refname == "HEAD" {
        return all_tips(repo);
    }
    match tip_of(repo, refname) {
        Tip::At(oid) => Ok(HashSet::from([oid])),
        Tip::Gone => Ok(HashSet::new()),
        Tip::Unreadable => Err(format!("cannot read {refname}")),
    }
}

/// What `tips`, those of [`tips_of`], reach beyond `known`: the commits that entries in the log
/// of `refname` may name as well. `known` has the history of each commit in it, so only what
/// is new is read. An error says what could not be read, or that there is more than `most`.
pub(crate) fn beyond(
    repo: &Repository,
    refname: &str,
    tips: &HashSet<Oid>,
    known: &HashSet<Oid>,
    most: usize,
) -> Result<HashSet<Oid>, String> {
    let mut found = HashSet::new();
    let mut todo = Vec::new();
    for oid in tips.iter().filter(|oid| !known.contains(oid)) {
        let commit = match refname {
            "HEAD" => crate::cmd::shared::peel_tags(repo, oid).map_err(|e| e.to_string()),
            _ => Ok(*oid),
        };
        let kind = commit.and_then(|commit| {
            let object = repo.get_object(&commit).map_err(|e| e.to_string())?;
            Ok((commit, object.kind))
        });
        match kind.map_err(|e| format!("cannot read {oid}: {e}"))? {
            (commit, ObjectKind::Commit) => todo.push(commit),
            _ if refname == "HEAD" => {}
            _ => {
                eprintln!("error: Object {oid} not a commit");
                found.insert(*oid);
            }
        }
    }
    while let Some(oid) = todo.pop() {
        if known.contains(&oid) || !found.insert(oid) || repo.is_shallow_commit(&oid) {
            continue;
        }
        if found.len() > most {
            return Err(format!("{refname} has more than {most} new commits"));
        }
        let object = repo.get_object(&oid);
        let object = object.map_err(|e| format!("cannot read {oid}: {e}"))?;
        let commit = Commit::decode(&object.payload);
        todo.extend(
            commit
                .map_err(|e| format!("cannot read {oid}: {e}"))?
                .parents,
        );
    }
    Ok(found)
}

/// The last name that the symbolic ref `refname` leads to; the name itself for any other.
pub(crate) fn followed(repo: &Repository, refname: &str) -> String {
    let mut name = refname.to_string();
    for _ in 0..5 {
        match repo.refs().read(&name) {
            Ok(RefTarget::Symbolic(next)) => name = next,
            _ => break,
        }
    }
    name
}
