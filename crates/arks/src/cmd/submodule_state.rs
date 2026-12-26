//! Shared submodule dirty/ignore state inspection for classic `status` and `diff`.
//!
//! Primary: <https://git-scm.com/docs/git-status>,
//! <https://git-scm.com/docs/git-diff> (`--ignore-submodules`),
//! <https://git-scm.com/docs/gitmodules>.

use crate::cmd::status_report::{RenameChoice, Untracked, collect_inner};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// `--ignore-submodules=<when>` / `diff.ignoreSubmodules` / `submodule.<name>.ignore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoreSubmodules {
    None,
    Untracked,
    Dirty,
    All,
}

impl IgnoreSubmodules {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "none" => Some(Self::None),
            "untracked" => Some(Self::Untracked),
            "dirty" => Some(Self::Dirty),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// Effective submodule state relative to a superproject's expected gitlink OID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubmoduleState {
    pub head_oid: Option<Oid>,
    pub commit_changed: bool,
    pub has_modified: bool,
    pub has_untracked: bool,
}

impl SubmoduleState {
    pub fn is_dirty(&self) -> bool {
        self.commit_changed || self.has_modified || self.has_untracked
    }

    /// Porcelain v2 `<sub_status>` four-character field (`S...` or `SCMU`).
    pub fn porcelain_v2_field(&self) -> String {
        format!(
            "S{}{}{}",
            if self.commit_changed { 'C' } else { '.' },
            if self.has_modified { 'M' } else { '.' },
            if self.has_untracked { 'U' } else { '.' },
        )
    }

    /// Long-format `git status` parenthetical suffix when dirty (or empty if clean).
    pub fn long_suffix(&self) -> String {
        let mut parts = Vec::with_capacity(3);
        if self.commit_changed {
            parts.push("new commits");
        }
        if self.has_modified {
            parts.push("modified content");
        }
        if self.has_untracked {
            parts.push("untracked content");
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    }
}

/// Preloaded per-repo and `.gitmodules` `ignore` settings so status/diff workers
/// never re-parse `.gitmodules` or `config` per gitlink entry.
#[derive(Clone, Debug, Default)]
pub struct SubmoduleIgnoreConfig {
    diff_default: Option<IgnoreSubmodules>,
    by_name: HashMap<String, IgnoreSubmodules>,
    path_to_name: HashMap<String, String>,
    gitmodules_ignore_by_path: HashMap<String, IgnoreSubmodules>,
}

impl SubmoduleIgnoreConfig {
    pub fn load(work: &Path, cfg: &arks_config::ConfigSet) -> Self {
        let diff_default = cfg
            .get("diff.ignoreSubmodules")
            .and_then(|v| IgnoreSubmodules::parse(&v));

        let mut by_name = HashMap::new();
        for entry in cfg.entries() {
            if let Some(rest) = entry.key.strip_prefix("submodule.")
                && let Some(sub_name) = rest.strip_suffix(".ignore")
                && let Some(val) = entry.value.as_deref()
                && let Some(ig) = IgnoreSubmodules::parse(val)
            {
                by_name.insert(sub_name.to_string(), ig);
            }
        }

        let mut path_to_name = HashMap::new();
        let mut gitmodules_ignore_by_path = HashMap::new();
        if let Ok(text) = fs::read_to_string(work.join(".gitmodules")) {
            let mut cur_name: Option<String> = None;
            let mut cur_path: Option<String> = None;
            let mut cur_ignore: Option<IgnoreSubmodules> = None;
            let flush = |name: Option<String>,
                         path: Option<String>,
                         ig: Option<IgnoreSubmodules>,
                         p2n: &mut HashMap<String, String>,
                         gm_ig: &mut HashMap<String, IgnoreSubmodules>| {
                if let (Some(n), Some(p)) = (name, path) {
                    if let Some(i) = ig {
                        gm_ig.insert(p.clone(), i);
                    }
                    p2n.insert(p, n);
                }
            };
            for raw in text.lines() {
                let line = raw.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                    continue;
                }
                if line.starts_with('[') && line.ends_with(']') {
                    flush(
                        cur_name.take(),
                        cur_path.take(),
                        cur_ignore.take(),
                        &mut path_to_name,
                        &mut gitmodules_ignore_by_path,
                    );
                    let header = &line[1..line.len() - 1].trim();
                    if let Some(rest) = header.strip_prefix("submodule") {
                        let trimmed = rest.trim();
                        if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2
                        {
                            cur_name = Some(trimmed[1..trimmed.len() - 1].to_string());
                        }
                    }
                } else if cur_name.is_some()
                    && let Some((k, v)) = line.split_once('=')
                {
                    let key = k.trim();
                    let val = v.trim().trim_matches('"');
                    if key.eq_ignore_ascii_case("path") {
                        cur_path = Some(val.replace('\\', "/").trim_end_matches('/').to_string());
                    } else if key.eq_ignore_ascii_case("ignore") {
                        cur_ignore = IgnoreSubmodules::parse(val);
                    }
                }
            }
            flush(
                cur_name,
                cur_path,
                cur_ignore,
                &mut path_to_name,
                &mut gitmodules_ignore_by_path,
            );
        }

        Self {
            diff_default,
            by_name,
            path_to_name,
            gitmodules_ignore_by_path,
        }
    }

    pub fn resolve(&self, cli: Option<IgnoreSubmodules>, sub_path: &str) -> IgnoreSubmodules {
        if let Some(c) = cli {
            return c;
        }
        let norm = sub_path.trim_end_matches('/');
        if let Some(name) = self.path_to_name.get(norm)
            && let Some(&ig) = self.by_name.get(name)
        {
            return ig;
        }
        if let Some(&ig) = self.gitmodules_ignore_by_path.get(norm) {
            return ig;
        }
        self.diff_default.unwrap_or(IgnoreSubmodules::None)
    }
}

/// Open a submodule repository anchored cleanly at `sub_dir` without walking up
/// into the superproject if `.git` is missing or broken.
pub fn open_submodule_repo(sub_dir: &Path) -> Option<Repository> {
    let dot_git = sub_dir.join(".git");
    if !dot_git.exists() {
        return None;
    }
    if dot_git.is_dir() {
        return Repository::open(&dot_git).ok();
    }
    if dot_git.is_file()
        && let Ok(text) = fs::read_to_string(&dot_git)
        && let Some(raw) = text.trim().strip_prefix("gitdir:")
    {
        let rel = PathBuf::from(raw.trim());
        let resolved = if rel.is_absolute() {
            rel
        } else {
            sub_dir.join(rel)
        };
        if resolved.is_dir() {
            return Repository::discover(sub_dir)
                .ok()
                .filter(|r| r.work_tree().is_some());
        }
    }
    None
}

/// Refuse to remove the submodules among `targets` where a file stands in the place of one, or
/// where its `.git` names no repository, so that nobody can tell what is in it.
pub(crate) fn refuse_to_remove(
    work: &Path,
    entries: &[arks_index::IndexEntry],
    targets: &[String],
) -> crate::error::CliResult<()> {
    let links = gitlink_paths(entries);
    for path in targets.iter().filter(|t| links.contains(*t)) {
        let dir = work.join(path);
        let why = match fs::symlink_metadata(&dir) {
            Ok(meta) if !meta.is_dir() => format!("could not remove '{path}'"),
            Ok(_) if dir.join(".git").is_file() && open_submodule_repo(&dir).is_none() => {
                format!("not a git repository: {path}/.git")
            }
            _ => continue,
        };
        return Err(crate::error::CliError::fatal(why));
    }
    Ok(())
}

/// The paths of the submodules in an index.
pub(crate) fn gitlink_paths(entries: &[arks_index::IndexEntry]) -> HashSet<String> {
    let links = entries.iter().filter(|e| e.mode == 0o160000);
    links.map(|e| e.path.clone()).collect()
}

/// `switch --discard-changes` gives up edits, not a file that git does not know: refuse where
/// one stands in the place of a submodule of the commit `to`. An ignored file counts only with
/// `ignored_too`.
pub(crate) fn refuse_untracked(
    repo: &Repository,
    to: &str,
    ignored_too: bool,
) -> crate::error::CliResult<()> {
    let Ok(to) = crate::cmd::shared::resolve_rev(repo, &format!("{to}^{{commit}}")) else {
        return Ok(());
    };
    let work = crate::util::work_tree(repo)?;
    let known = crate::util::read_index(repo)?.entries;
    let files = crate::cmd::switch_tree::commit_files(repo, &to)?;
    let links = files.iter().filter(|(_, f)| f.mode == 0o160000);
    let mut taken: Vec<&String> = links
        .map(|(path, _)| path)
        .filter(|path| !known.iter().any(|e| e.path == **path))
        .filter(|path| in_directories(&work, path))
        .filter(|path| fs::symlink_metadata(work.join(path)).is_ok_and(|m| !m.is_dir()))
        .collect();
    if !ignored_too && !taken.is_empty() {
        let mut rules = crate::cmd::ignore::Ignore::new(&work);
        let mut ignored = |p: &str| {
            rules
                .matching_with_parents(p, false)
                .is_some_and(|m| m.excluded)
        };
        taken.retain(|path| !ignored(path));
    }
    taken.sort();
    taken.first().map_or(Ok(()), |path| {
        Err(crate::error::CliError::Exit(
            128,
            format!("error: Untracked working tree file '{path}' would be overwritten by merge."),
        ))
    })
}

/// Replace a file in the place of a submodule by a directory.
pub(crate) fn make_room<'a>(
    work: &Path,
    links: impl Iterator<Item = (&'a String, &'a Oid)>,
) -> std::io::Result<()> {
    for (path, oid) in links {
        let place = work.join(path);
        if in_directories(work, path) && fs::symlink_metadata(&place).is_ok_and(|m| !m.is_dir()) {
            write_gitlink_dir(&place, oid, true, true)?;
        }
    }
    Ok(())
}

/// Whether something else than a submodule stands at `dir`: a file, or files without a `.git`.
pub(crate) fn holds_other_files(dir: &Path) -> bool {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {
            let filled = fs::read_dir(dir).is_ok_and(|mut all| all.next().is_some());
            filled && fs::symlink_metadata(dir.join(".git")).is_err()
        }
        found => found.is_ok(),
    }
}

/// Whether every parent of `path` in the work tree is a directory itself.
pub(crate) fn in_directories(work: &Path, path: &str) -> bool {
    let mut parents = path.match_indices('/').map(|(end, _)| &path[..end]);
    parents.all(|dir| fs::symlink_metadata(work.join(dir)).is_ok_and(|m| m.is_dir()))
}

/// Whether one of `paths` lies below `dir`.
pub(crate) fn any_below<'a>(dir: &str, mut paths: impl Iterator<Item = &'a String>) -> bool {
    paths.any(|p| p.strip_prefix(dir).is_some_and(|r| r.starts_with('/')))
}

/// Take the directory of a submodule that leaves the work tree away, when it is empty. What is
/// in it, or a file in its place, belongs to the user and stays, with git's warning; only a
/// file goes where a directory is `needed`. Whether the place is free now.
pub(crate) fn remove_gitlink_dir(work: &Path, path: &str, needed: bool) -> bool {
    use std::io::ErrorKind;
    let place = work.join(path);
    if !in_directories(work, path) {
        return false;
    }
    let why = match fs::symlink_metadata(&place) {
        Err(e) => return e.kind() == ErrorKind::NotFound,
        Ok(meta) if !meta.is_dir() => "Not a directory".to_string(),
        Ok(_) => match fs::remove_dir(&place) {
            Ok(()) => return true,
            Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => "Directory not empty".to_string(),
            Err(e) => e.to_string(),
        },
    };
    eprintln!("warning: unable to rmdir '{path}': {why}");
    needed && clear_place(work, path)
}

/// [`remove_gitlink_dir`] for the submodules among `changes` that are left out, before the rest
/// is written.
pub(crate) fn remove_gitlink_dirs<T>(
    work: &Path,
    links: &HashSet<String>,
    changes: &[(String, Option<T>)],
) {
    let new = || changes.iter().filter(|(_, v)| v.is_some()).map(|(p, _)| p);
    for (path, _) in changes
        .iter()
        .filter(|(p, v)| v.is_none() && links.contains(p))
    {
        remove_gitlink_dir(work, path, any_below(path, new()));
    }
}

/// `restore` from a source with the paths `source`, none of them the submodule at `path`.
pub(crate) fn restore_without<'a>(
    work: &Path,
    path: &str,
    source: impl Iterator<Item = &'a String>,
) {
    if any_below(path, source) {
        clear_place(work, path);
    } else {
        remove_gitlink_dir(work, path, false);
    }
}

/// Take away what stands at `path` itself where a directory has to be, as git does.
pub(crate) fn clear_place(work: &Path, path: &str) -> bool {
    let place = work.join(path);
    in_directories(work, path)
        && fs::symlink_metadata(&place).is_ok_and(|m| !m.is_dir())
        && (fs::remove_file(&place).is_ok() || fs::remove_dir(&place).is_ok())
}

/// Write the gitlink `oid` to `dir`: a submodule is a directory here, and what it contains is
/// left alone. `false` when something else is in the way and `force` is not given.
pub(crate) fn write_gitlink_dir(
    dir: &Path,
    oid: &Oid,
    force: bool,
    create: bool,
) -> std::io::Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {
            let head = open_submodule_repo(dir).and_then(|sub| sub.head_oid().ok());
            Ok(force || head.is_none_or(|head| head == *oid))
        }
        Ok(_) if !force => Ok(false),
        Ok(_) => {
            fs::remove_file(dir)?;
            fs::create_dir(dir).map(|()| true)
        }
        Err(_) if create => fs::create_dir_all(dir).map(|()| true),
        Err(_) => Ok(true),
    }
}

/// Inspect one initialized submodule directory relative to `expected_oid`.
pub fn inspect_submodule(
    sub_dir: &Path,
    expected_oid: Oid,
    ignore: IgnoreSubmodules,
    depth: u8,
) -> SubmoduleState {
    if ignore == IgnoreSubmodules::All || depth >= 4 {
        return SubmoduleState::default();
    }
    let Some(sub_repo) = open_submodule_repo(sub_dir) else {
        return SubmoduleState::default();
    };
    let head_oid = sub_repo.head_oid().ok();
    let commit_changed = head_oid.is_some_and(|h| h != expected_oid);
    if ignore == IgnoreSubmodules::Dirty {
        return SubmoduleState {
            head_oid,
            commit_changed,
            has_modified: false,
            has_untracked: false,
        };
    }
    let untracked_mode = if ignore == IgnoreSubmodules::Untracked {
        Untracked::No
    } else {
        Untracked::Normal
    };
    let (has_modified, has_untracked) = match collect_inner(
        &sub_repo,
        untracked_mode,
        Some(IgnoreSubmodules::None),
        depth + 1,
        false,
        RenameChoice::default(),
    ) {
        Ok(st) => (
            !st.staged.is_empty() || !st.unstaged.is_empty() || !st.unmerged.is_empty(),
            ignore != IgnoreSubmodules::Untracked && !st.untracked.is_empty(),
        ),
        Err(_) => (false, false),
    };
    SubmoduleState {
        head_oid,
        commit_changed,
        has_modified,
        has_untracked,
    }
}
