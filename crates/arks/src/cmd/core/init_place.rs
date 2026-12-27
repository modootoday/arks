//! `init`: where the repository goes, and whether it is a bare one.
//!
//! Cite: <https://git-scm.com/docs/git-init> (`GIT_DIR`, `--bare`),
//! <https://git-scm.com/docs/git> (`--git-dir`, `--work-tree`, `--bare`). What a path without a
//! `--bare` stands for, and every refusal, was measured with git 2.43.0 and 2.56.1.

use crate::cmd::{git_file, pathspec_args::shown};
use crate::error::{CliError, CliResult};
use crate::util::{asked_git_dir, asked_work_tree, is_bare_asked};
use std::path::{Path, PathBuf};

pub(super) struct InitPlace {
    pub(super) git_dir: PathBuf,
    pub(super) is_bare: bool,
    /// What `core.worktree` has to say, when the work tree is not where `git_dir` tells.
    pub(super) work_tree: Option<PathBuf>,
}

/// The options that `init` got itself.
pub(super) struct Asked<'a> {
    /// `<directory>`, or the current one. It exists.
    pub(super) dir: &'a Path,
    pub(super) is_dir_named: bool,
    pub(super) is_bare: bool,
    pub(super) is_separate: bool,
}

impl InitPlace {
    pub(super) fn find(asked: &Asked<'_>) -> CliResult<Self> {
        let is_bare = asked.is_bare || is_bare_asked();
        let (given, tree) = (asked_git_dir(), asked_work_tree());
        if tree.is_some() && (is_bare || given.is_none()) {
            return Err(CliError::fatal(
                "GIT_WORK_TREE (or --work-tree=<directory>) not allowed without specifying \
                 GIT_DIR (or --git-dir=<directory>)",
            ));
        }
        let Some(given) = given else {
            return Ok(Self {
                git_dir: match is_bare {
                    true => asked.dir.to_path_buf(),
                    false => asked.dir.join(".git"),
                },
                is_bare,
                work_tree: None,
            });
        };
        // With `--bare` the named directory is the repository, whatever GIT_DIR says.
        if is_bare && asked.is_dir_named {
            return Ok(Self {
                git_dir: asked.dir.to_path_buf(),
                is_bare,
                work_tree: None,
            });
        }
        let names_dot_git = is_dot_git(&given);
        if asked.is_separate && !names_dot_git {
            let why = "--separate-git-dir incompatible with bare repository";
            return Err(CliError::fatal(why));
        }
        if given.as_os_str().is_empty() || tree.as_ref().is_some_and(|t| t.as_os_str().is_empty()) {
            return Err(CliError::fatal("The empty string is not a valid path"));
        }
        let dir = real(asked.dir);
        let git_dir = dir.join(&given);
        if names_dot_git && !is_bare {
            let beside = git_dir.parent().unwrap_or(&dir);
            let (tree, named) = match &tree {
                Some(tree) => (dir.join(tree), tree.display().to_string()),
                None => (beside.to_path_buf(), shown(beside)),
            };
            if !tree.is_dir() {
                return Err(CliError::fatal(format!(
                    "Cannot access work tree '{named}': No such file or directory"
                )));
            }
            let is_beside = real(&tree) == real(beside);
            return Ok(Self {
                git_dir: git_dir.clone(),
                is_bare: false,
                work_tree: (!is_beside).then(|| real(&tree)),
            });
        }
        refuse_missing_parent(&git_dir, &given)?;
        Ok(Self {
            git_dir,
            is_bare: tree.is_none(),
            work_tree: tree.map(|tree| real(&dir.join(tree))),
        })
    }

    /// The directory of the repository. With `--separate-git-dir` it is that one, and the place
    /// gets a file that names it; such a file that is there already is followed.
    pub(super) fn make_git_dir(&self, separate: Option<&str>) -> CliResult<PathBuf> {
        let Some(separate) = separate else {
            return Ok(match self.git_dir.is_file() {
                true => arks_repo::read_git_file(&self.git_dir)?,
                false => self.git_dir.clone(),
            });
        };
        let git_dir = crate::util::cwd()?.join(separate);
        std::fs::create_dir_all(&git_dir)?;
        let git_dir = real(&git_dir);
        // The place is a `.git` here: `find` refuses every other one.
        let beside = self.git_dir.parent().unwrap_or(Path::new(""));
        git_file::write(beside, &git_dir)?;
        Ok(git_dir)
    }
}

/// Write `core.bare`, and `core.worktree` where there is something to say, to the configuration
/// of `git_dir`. That of a linked work tree is not its own.
pub(super) fn set_kind(git_dir: &Path, is_bare: bool, work_tree: Option<&Path>) -> CliResult<()> {
    // A configuration that cannot be read ends here, before anything changes.
    arks_repo::Repository::open(git_dir)?;
    // A link there stays: `--file` would put a new file in its place.
    let config = arks_config::link_target(&git_dir.join("config"));
    if git_dir.join("commondir").is_file() {
        return Ok(());
    }
    let set = |key: &str, value: &str| crate::cmd::config::set_in_file(&config, key, value);
    // Always: an empty value and `yes` become `false` and `true` as well.
    set("core.bare", if is_bare { "true" } else { "false" })?;
    if let Some(work_tree) = work_tree {
        set("core.worktree", &shown(work_tree))?;
    }
    Ok(())
}

/// The configuration of a new repository. What the disk can do is tried in `git_dir`.
pub(super) fn first_config(
    git_dir: &Path,
    is_bare: bool,
    object_format: &str,
    shared: Option<&str>,
) -> CliResult<String> {
    let disk = arks_repo::DiskAbilities::of(git_dir)?;
    let is_sha256 = object_format == "sha256";
    let mut text = format!(
        "[core]\n\trepositoryformatversion = {}\n\tfilemode = {}\n\tbare = {is_bare}\n",
        u8::from(is_sha256),
        disk.filemode()
    );
    if let Some(shared) = shared {
        text += &format!("\tsharedrepository = {shared}\n");
    }
    text += "\tlogallrefupdates = true\n";
    for (name, value) in disk.exceptions() {
        text += &format!("\t{name} = {value}\n");
    }
    if is_sha256 {
        text += "[extensions]\n\tobjectFormat = sha256\n";
    }
    if shared.is_some() {
        text += "[receive]\n\tdenyNonFastforwards = true\n";
    }
    Ok(text)
}

/// Git takes a repository for a bare one unless its path ends in `.git`, letter by letter:
/// `./.git` does, `.git/` and `a.git` do not.
fn is_dot_git(path: &Path) -> bool {
    let path = path.as_os_str().to_string_lossy();
    path.strip_suffix(".git")
        .is_some_and(|before| before.is_empty() || before.ends_with(is_separator))
}

fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// Only the last directory of `git_dir` is made. A path that ends in a slash has to be there.
fn refuse_missing_parent(git_dir: &Path, given: &Path) -> CliResult<()> {
    let is_whole = given.as_os_str().to_string_lossy().ends_with(is_separator);
    let mut parts: Vec<&Path> = git_dir.ancestors().collect();
    parts.reverse();
    if !is_whole {
        parts.pop();
    }
    match parts.into_iter().find(|part| !part.is_dir()) {
        Some(missing) => Err(CliError::fatal(format!(
            "Invalid path '{}': No such file or directory",
            shown(missing)
        ))),
        None => Ok(()),
    }
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}
