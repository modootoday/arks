//! The files of a commit in a `fast-import` stream: `M`, `D`, `R`, `C` and `deleteall`.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>, sections "filemodify", "filedelete",
//! "filecopy", "filerename" and "filedeleteall". What the page leaves open is in
//! [[sot:root/cli-surface]].

use crate::error::{CliError, CliResult};
use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::BTreeMap;

type Entry = (TreeMode, Oid);

/// Every file of a commit under its whole path. The empty path is the root.
#[derive(Default)]
pub(super) struct Files(BTreeMap<String, Entry>);

impl Files {
    pub(super) fn of_tree(repo: &Repository, tree: &Oid) -> CliResult<Self> {
        let mut files = Self::default();
        files.load(repo, tree, "")?;
        Ok(files)
    }

    fn load(&mut self, repo: &Repository, tree: &Oid, prefix: &str) -> CliResult<()> {
        let obj = repo.get_object(tree)?;
        for e in Tree::decode(&obj.payload, repo.oid_kind())?.entries {
            let path = below(prefix, &e.name);
            if e.mode == TreeMode::Tree {
                self.load(repo, &e.oid, &path)?;
            } else {
                self.0.insert(path, (e.mode, e.oid));
            }
        }
        Ok(())
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    /// Put a file at `path`, in place of what has that name.
    pub(super) fn set(&mut self, path: String, mode: TreeMode, oid: Oid) {
        self.make_room(&path);
        self.0.insert(path, (mode, oid));
    }

    /// Put a whole tree at `path`.
    pub(super) fn set_tree(&mut self, repo: &Repository, path: &str, tree: &Oid) -> CliResult<()> {
        self.make_room(path);
        self.load(repo, tree, path)
    }

    /// Take away what is at `path`, and a file that one of its directories is named after.
    fn make_room(&mut self, path: &str) {
        self.take(path);
        for (at, _) in path.match_indices('/') {
            self.0.remove(&path[..at]);
        }
    }

    /// `D <path>`. A path that is not there is no error.
    pub(super) fn delete(&mut self, line: &str) -> CliResult<()> {
        let path = last_path(line, "path", "D", line)?;
        self.take(&path);
        Ok(())
    }

    /// `R <source> SP <dest>` with `keep` false, `C <source> SP <dest>` with `keep` true.
    pub(super) fn copy(&mut self, line: &str, keep: bool) -> CliResult<()> {
        let command = if keep { "C" } else { "R" };
        let (source, rest) = first_path(line, command)?;
        let dest = last_path(rest, "dest", command, line)?;
        let files = if keep {
            self.found(&source)
        } else {
            self.take(&source)
        };
        if files.is_empty() && !source.is_empty() {
            return Err(CliError::fatal(format!("path {source} not in branch")));
        }
        for (rest, _) in &files {
            check_new_path(&dest, rest.is_empty())?;
        }
        self.make_room(&dest);
        for (rest, entry) in files {
            self.0.insert(below(&dest, &rest), entry);
        }
        Ok(())
    }

    /// The files at `path` and below it, each with the rest of its path.
    fn found(&self, path: &str) -> Vec<(String, Entry)> {
        if path.is_empty() {
            return self.0.iter().map(|(p, e)| (p.clone(), *e)).collect();
        }
        let itself = self.0.get(path).map(|e| (String::new(), *e));
        let prefix = format!("{path}/");
        let inside = self
            .0
            .range(prefix.clone()..)
            .map_while(|(p, e)| p.strip_prefix(&prefix).map(|rest| (rest.to_owned(), *e)));
        itself.into_iter().chain(inside).collect()
    }

    fn take(&mut self, path: &str) -> Vec<(String, Entry)> {
        let files = self.found(path);
        for (rest, _) in &files {
            self.0.remove(&below(path, rest));
        }
        files
    }

    pub(super) fn write(self, repo: &mut Repository) -> CliResult<Oid> {
        write_tree(repo, self.0)
    }
}

/// The object that `M` names has to be of the kind that its mode says.
pub(super) fn check_kind(
    repo: &Repository,
    mode: TreeMode,
    oid: &Oid,
    is_marked: bool,
    line: &str,
) -> CliResult<()> {
    let (wanted, name) = match mode {
        TreeMode::Tree => (ObjectKind::Tree, "tree"),
        TreeMode::Gitlink => (ObjectKind::Commit, "commit"),
        _ => (ObjectKind::Blob, "blob"),
    };
    let wrong = |why: String| CliError::fatal(format!("{why}: M {line}"));
    if !repo.store().exists(oid).unwrap_or(false) {
        // The commit of a submodule is in another repository.
        return match mode {
            TreeMode::Gitlink if !is_marked => Ok(()),
            _ => Err(wrong(format!("{name} not found"))),
        };
    }
    let kind = repo.get_object(oid)?.kind;
    if kind != wanted {
        let kind = kind.as_str();
        return Err(wrong(format!("not a {name} (actually a {kind})")));
    }
    Ok(())
}

/// The path of `M`, which is the rest of its line. `line`: all of it, for the message.
pub(super) fn path_to_modify(text: &str, line: &str, is_tree: bool) -> CliResult<String> {
    let path = last_path(text, "path", "M", line)?;
    check_new_path(&path, !is_tree)?;
    Ok(path)
}

fn below(directory: &str, rest: &str) -> String {
    match (directory, rest) {
        ("", rest) => rest.to_owned(),
        (directory, "") => directory.to_owned(),
        _ => format!("{directory}/{rest}"),
    }
}

fn check_new_path(path: &str, is_file: bool) -> CliResult<()> {
    if path.is_empty() {
        return if is_file {
            Err(CliError::fatal("root cannot be a non-directory"))
        } else {
            Ok(())
        };
    }
    if path.split('/').any(str::is_empty) {
        return Err(CliError::fatal("empty path component found in input"));
    }
    Ok(())
}

/// A path that ends at a space: the source of `R` and `C`. Gives what comes after the space.
fn first_path<'a>(line: &'a str, command: &str) -> CliResult<(String, &'a str)> {
    let wrong = |what: &str| CliError::fatal(format!("{what}: {command} {line}"));
    let (path, rest) = if line.starts_with('"') {
        quoted(line).ok_or_else(|| wrong("invalid source"))?
    } else {
        let end = line.find(' ').unwrap_or(line.len());
        (line[..end].to_owned(), &line[end..])
    };
    let rest = rest
        .strip_prefix(' ')
        .ok_or_else(|| wrong("missing space after source"))?;
    if rest.is_empty() {
        return Err(wrong("missing dest"));
    }
    Ok((path, rest))
}

/// A path that goes to the end of the line, with every space in it, or that is in quotes.
fn last_path(text: &str, what: &str, command: &str, line: &str) -> CliResult<String> {
    if !text.starts_with('"') {
        return Ok(text.to_owned());
    }
    let wrong = |why: &str| CliError::fatal(format!("{why}: {command} {line}"));
    let (path, rest) = quoted(text).ok_or_else(|| wrong(&format!("invalid {what}")))?;
    if !rest.is_empty() {
        return Err(wrong(&format!("garbage after {what} in")));
    }
    Ok(path)
}

/// The path in the quotes that `text` begins with, and what comes after them.
fn quoted(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 1;
    loop {
        match *bytes.get(at)? {
            b'"' => break,
            b'\\' => {
                at += 1;
                out.push(match *bytes.get(at)? {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    same @ (b'\\' | b'"') => same,
                    // Three octal digits, one byte. No path has a NUL in it.
                    b'0'..=b'3' => {
                        let digits = text.get(at..at + 3)?;
                        at += 2;
                        u8::from_str_radix(digits, 8).ok().filter(|&b| b != 0)?
                    }
                    _ => return None,
                });
            }
            other => out.push(other),
        }
        at += 1;
    }
    Some((String::from_utf8_lossy(&out).into_owned(), &text[at + 1..]))
}

fn write_tree(repo: &mut Repository, entries: BTreeMap<String, Entry>) -> CliResult<Oid> {
    let mut direct = Vec::new();
    let mut subdirs: BTreeMap<String, BTreeMap<String, Entry>> = BTreeMap::new();
    for (path, (mode, oid)) in entries {
        if let Some((head, tail)) = path.split_once('/') {
            subdirs
                .entry(head.to_string())
                .or_default()
                .insert(tail.to_string(), (mode, oid));
        } else {
            direct.push(TreeEntry {
                mode,
                name: path,
                oid,
            });
        }
    }
    for (dir_name, child_map) in subdirs {
        let sub_oid = write_tree(repo, child_map)?;
        direct.push(TreeEntry {
            mode: TreeMode::Tree,
            name: dir_name,
            oid: sub_oid,
        });
    }
    let tree = Tree::new(direct).map_err(|e| CliError::Msg(e.to_string()))?;
    let payload = tree.encode().map_err(|e| CliError::Msg(e.to_string()))?;
    let format = repo.object_format();
    let obj = RawObject::new(ObjectKind::Tree, payload);
    repo.store_mut()
        .put(format, &obj)
        .map_err(|e| CliError::Msg(e.to_string()))
}
