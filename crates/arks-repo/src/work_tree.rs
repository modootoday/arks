//! Work-tree resolution for a git directory, as git(1) and git-config(1) describe it.
//!
//! - git(1) `--git-dir`: specifying the git directory "turns off the repository discovery
//!   ... and tells Git that you are at the top level of the working tree".
//!   <https://git-scm.com/docs/git#Documentation/git.txt---git-dirltpathgt>
//! - git-config(1) `core.worktree`: "can be overridden by the GIT_WORK_TREE environment
//!   variable and the --work-tree command-line option. The value can be an absolute path or
//!   relative to the path to the .git directory ... If --git-dir or GIT_DIR is specified but
//!   none of --work-tree, GIT_WORK_TREE and core.worktree is specified, the current working
//!   directory is regarded as the top level of your working tree." "If GIT_COMMON_DIR
//!   environment variable is set, core.worktree is ignored".
//!   <https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreworktree>
//! - git-config(1) `core.bare`: "If true this repository is assumed to be bare and has no
//!   working directory associated with it."
//!   <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corebare>
//!
//! Details the documents leave open follow stock git 2.43.0 as measured on the host
//! (advisory): `core.bare = true` with `core.worktree` warns and stays bare;
//! `GIT_WORK_TREE` wins over `core.bare = true`; the repository config's `core.bare` and
//! `core.worktree` are ignored for a git directory with a `commondir` file (a linked
//! worktree), while `config.worktree` (with `extensions.worktreeConfig`) is read for every
//! git directory; a repository is bare when `core.bare` is not `false` and no work tree
//! was found.

use std::path::{Path, PathBuf};

/// How the git directory was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDirReached {
    /// Named by `GIT_DIR` or `--git-dir`.
    Explicit,
    /// Found by discovery as `<dir>/.git` (a directory or a `gitdir:` file).
    DiscoveredIn(PathBuf),
    /// Found by discovery as a directory that is itself a git directory.
    DiscoveredGitDir,
}

/// `core.bare` and `core.worktree` as they apply to one git directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreLayout {
    pub bare: Option<bool>,
    pub worktree: Option<String>,
}

/// What the command line and the environment say about the work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkTreeRequest {
    /// `--work-tree` or `GIT_WORK_TREE`, already made absolute against `cwd`.
    pub work_tree: Option<PathBuf>,
    /// False under `--bare` (or `GIT_IMPLICIT_WORK_TREE=0`): an explicit git directory
    /// without a configured work tree then has none, instead of the current directory.
    pub implicit_work_tree: bool,
    /// `--bare`: `core.bare` defaults to true when the configuration does not set it.
    pub bare_option: bool,
    /// The current directory, the work tree of last resort for an explicit git directory.
    pub cwd: PathBuf,
}

impl WorkTreeRequest {
    /// No command-line or environment input; for opening a repository found by discovery.
    pub fn discovery_only(cwd: PathBuf) -> Self {
        Self {
            work_tree: None,
            implicit_work_tree: true,
            bare_option: false,
            cwd,
        }
    }
}

/// The resolved work tree, and whether the configuration combined `core.bare = true`
/// with `core.worktree` (stock git warns "core.bare and core.worktree do not make sense").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkTree {
    pub work_tree: Option<PathBuf>,
    pub core: CoreLayout,
    pub bare_and_worktree_conflict: bool,
}

/// Resolve the work tree of `git_dir` (absolute) reached as `reached`.
pub fn resolve_work_tree(
    git_dir: &Path,
    reached: &GitDirReached,
    core: &CoreLayout,
    request: &WorkTreeRequest,
) -> ResolvedWorkTree {
    let mut core = core.clone();
    if core.bare.is_none() && request.bare_option {
        core.bare = Some(true);
    }
    let bare_cfg = core.bare == Some(true);
    let mut conflict = false;
    let explicit = matches!(reached, GitDirReached::Explicit)
        || request.work_tree.is_some()
        || core.worktree.is_some();
    let work_tree = if explicit {
        if let Some(wt) = &request.work_tree {
            Some(wt.clone())
        } else if bare_cfg {
            conflict = core.worktree.is_some();
            None
        } else if let Some(cfg) = &core.worktree {
            Some(join_config_path(git_dir, cfg))
        } else if request.implicit_work_tree {
            Some(request.cwd.clone())
        } else {
            None
        }
    } else {
        match reached {
            GitDirReached::DiscoveredIn(dir) if !bare_cfg => Some(dir.clone()),
            _ => None,
        }
    };
    ResolvedWorkTree {
        work_tree,
        core,
        bare_and_worktree_conflict: conflict,
    }
}

/// git(1) `is_bare_repository`: bare unless `core.bare` is `false` or a work tree exists.
pub fn is_bare(core_bare: Option<bool>, work_tree: Option<&Path>) -> bool {
    core_bare != Some(false) && work_tree.is_none()
}

/// `core.worktree` is absolute or relative to the git directory.
fn join_config_path(git_dir: &Path, value: &str) -> PathBuf {
    let p = Path::new(value);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    normalize_lexically(&git_dir.join(p))
}

/// Remove `.` and resolve `..` without touching the filesystem, so a relative
/// `core.worktree` such as `../view` names the directory beside the git directory even
/// when it does not exist.
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Parse a git-config boolean (git-config(1) "Values": `true`/`yes`/`on`/`1` and
/// `false`/`no`/`off`/`0`/empty, case-insensitive). A key with no `=` is true.
pub(crate) fn parse_config_bool(value: Option<&str>) -> Option<bool> {
    let Some(v) = value else {
        return Some(true);
    };
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" | "" => Some(false),
        other => other.parse::<i64>().ok().map(|n| n != 0),
    }
}

/// Apply the `[core]` `bare` and `worktree` keys of a config file's text to `core`
/// (later values win, as for any single-valued key).
pub(crate) fn read_core_layout(text: &str, core: &mut CoreLayout) {
    let mut in_core = false;
    for raw in text.lines() {
        let line = crate::repo::strip_config_inline_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_core = line[1..line.len() - 1].trim().eq_ignore_ascii_case("core");
            continue;
        }
        if !in_core {
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim().trim_matches('"'))),
            None => (line, None),
        };
        if key.eq_ignore_ascii_case("bare") {
            if let Some(b) = parse_config_bool(value) {
                core.bare = Some(b);
            }
        } else if key.eq_ignore_ascii_case("worktree")
            && let Some(v) = value
        {
            core.worktree = Some(v.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs(p: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{}", p.replace('/', "\\")))
        } else {
            PathBuf::from(p)
        }
    }

    fn req(work_tree: Option<&str>) -> WorkTreeRequest {
        WorkTreeRequest {
            work_tree: work_tree.map(abs),
            implicit_work_tree: true,
            bare_option: false,
            cwd: abs("/cwd"),
        }
    }

    fn core(bare: Option<bool>, worktree: Option<&str>) -> CoreLayout {
        CoreLayout {
            bare,
            worktree: worktree.map(str::to_string),
        }
    }

    fn wt(reached: &GitDirReached, c: &CoreLayout, r: &WorkTreeRequest) -> Option<PathBuf> {
        resolve_work_tree(&abs("/r/v.git"), reached, c, r).work_tree
    }

    #[test]
    fn explicit_git_dir_order_is_env_then_config_then_cwd() {
        let e = GitDirReached::Explicit;
        assert_eq!(
            wt(&e, &core(Some(false), None), &req(None)),
            Some(abs("/cwd"))
        );
        assert_eq!(wt(&e, &core(None, None), &req(None)), Some(abs("/cwd")));
        assert_eq!(
            wt(&e, &core(Some(false), Some("/r/v")), &req(None)),
            Some(abs("/r/v"))
        );
        assert_eq!(
            wt(&e, &core(Some(false), Some("../v")), &req(None)),
            Some(abs("/r/v"))
        );
        assert_eq!(
            wt(&e, &core(Some(false), Some("/r/other")), &req(Some("/r/v"))),
            Some(abs("/r/v"))
        );
    }

    #[test]
    fn core_bare_true_stays_bare_unless_the_work_tree_is_given() {
        let e = GitDirReached::Explicit;
        let r = resolve_work_tree(&abs("/r/b.git"), &e, &core(Some(true), None), &req(None));
        assert_eq!(r.work_tree, None);
        assert!(!r.bare_and_worktree_conflict);
        let r = resolve_work_tree(
            &abs("/r/b.git"),
            &e,
            &core(Some(true), Some("/r/b")),
            &req(None),
        );
        assert_eq!(r.work_tree, None);
        assert!(r.bare_and_worktree_conflict);
        assert_eq!(
            wt(&e, &core(Some(true), None), &req(Some("/r/b"))),
            Some(abs("/r/b"))
        );
    }

    #[test]
    fn bare_option_turns_off_the_implicit_work_tree() {
        let e = GitDirReached::Explicit;
        let mut r = req(None);
        r.bare_option = true;
        r.implicit_work_tree = false;
        let out = resolve_work_tree(&abs("/r/v.git"), &e, &core(None, None), &r);
        assert_eq!(out.work_tree, None);
        assert!(is_bare(out.core.bare, out.work_tree.as_deref()));
        // `core.bare = false` in the configuration wins over `--bare`.
        let out = resolve_work_tree(&abs("/r/v.git"), &e, &core(Some(false), None), &r);
        assert_eq!(out.work_tree, None);
        assert!(!is_bare(out.core.bare, out.work_tree.as_deref()));
        // `--work-tree` still applies.
        r.work_tree = Some(abs("/r/v"));
        assert_eq!(wt(&e, &core(None, None), &r), Some(abs("/r/v")));
    }

    #[test]
    fn discovered_dot_git_uses_its_parent_unless_configured_otherwise() {
        let d = GitDirReached::DiscoveredIn(abs("/r/c"));
        assert_eq!(wt(&d, &core(None, None), &req(None)), Some(abs("/r/c")));
        assert_eq!(wt(&d, &core(Some(true), None), &req(None)), None);
        assert_eq!(
            wt(&d, &core(Some(false), Some("/r/out")), &req(None)),
            Some(abs("/r/out"))
        );
        assert_eq!(
            wt(&d, &core(None, None), &req(Some("/r/out"))),
            Some(abs("/r/out"))
        );
    }

    #[test]
    fn discovered_git_dir_has_no_work_tree_unless_configured() {
        let d = GitDirReached::DiscoveredGitDir;
        assert_eq!(wt(&d, &core(None, None), &req(None)), None);
        assert_eq!(wt(&d, &core(Some(false), None), &req(None)), None);
        assert_eq!(
            wt(&d, &core(Some(false), Some("/r/v")), &req(None)),
            Some(abs("/r/v"))
        );
    }

    #[test]
    fn bareness_follows_core_bare_and_the_work_tree() {
        assert!(is_bare(None, None));
        assert!(is_bare(Some(true), None));
        assert!(!is_bare(Some(false), None));
        assert!(!is_bare(None, Some(Path::new("/w"))));
        assert!(!is_bare(Some(true), Some(Path::new("/w"))));
    }

    #[test]
    fn core_layout_reads_bare_and_worktree() {
        let mut c = CoreLayout::default();
        read_core_layout(
            "[core]\n\tbare = false\n\tworktree = \"/v\" ; note\n[other]\n\tbare = true\n",
            &mut c,
        );
        assert_eq!(c, core(Some(false), Some("/v")));
        read_core_layout("[Core]\n\tBare\n", &mut c);
        assert_eq!(c.bare, Some(true));
        read_core_layout("[core]\nbare = off\n", &mut c);
        assert_eq!(c.bare, Some(false));
        assert_eq!(parse_config_bool(Some("YES")), Some(true));
        assert_eq!(parse_config_bool(Some("")), Some(false));
        assert_eq!(parse_config_bool(Some("maybe")), None);
    }
}
