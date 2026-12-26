//! Shared discovery / index helpers for Wave L commands.

use crate::error::{CliError, CliResult};
use arks_index::{Checksum, Index, IndexError, IndexForm};
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use arks_store::ObjectFormat;
use std::env;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::OnceLock;

/// Default object format for non-repo contexts (e.g. standalone index-pack).
pub const FORMAT: ObjectFormat = ObjectFormat::Sha1;

/// Process-wide `-q` / `--quiet` for porcelain progress lines on stderr.
static QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Record `-q`/`--quiet` from `args` (call once per command).
pub fn set_quiet_from(args: &[String]) {
    if args.iter().any(|a| a == "-q" || a == "--quiet") {
        QUIET.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn quiet() -> bool {
    QUIET.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn cwd() -> CliResult<PathBuf> {
    env::current_dir().map_err(|e| CliError::Msg(e.to_string()))
}

/// Safe process-wide overrides set by global CLI flags (`--git-dir`, `--work-tree`, `--bare`).
static CLI_GIT_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static CLI_WORK_TREE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static CLI_BARE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_cli_git_dir(path: PathBuf) {
    arks_config::name_git_dir(&path);
    if let Ok(mut g) = CLI_GIT_DIR.lock() {
        *g = Some(path);
    }
}

pub fn set_cli_work_tree(path: PathBuf) {
    if let Ok(mut g) = CLI_WORK_TREE.lock() {
        *g = Some(path);
    }
}

/// `--bare`: git(1) "Treat the repository as a bare repository": `core.bare` defaults to
/// true and an explicit git directory gets no implicit work tree.
pub fn set_cli_bare() {
    CLI_BARE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `--bare` stood before the command.
pub(crate) fn is_bare_asked() -> bool {
    CLI_BARE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `--git-dir` or `GIT_DIR` as it is given, which may be an empty path.
pub(crate) fn asked_git_dir() -> Option<PathBuf> {
    let option = CLI_GIT_DIR.lock().ok().and_then(|dir| dir.clone());
    option.or_else(|| env::var_os("GIT_DIR").map(PathBuf::from))
}

/// `--work-tree` or `GIT_WORK_TREE` as it is given, which may be an empty path.
pub(crate) fn asked_work_tree() -> Option<PathBuf> {
    let option = CLI_WORK_TREE.lock().ok().and_then(|dir| dir.clone());
    option.or_else(|| env::var_os("GIT_WORK_TREE").map(PathBuf::from))
}

pub(crate) fn effective_git_dir() -> Option<PathBuf> {
    if let Ok(g) = CLI_GIT_DIR.lock()
        && let Some(p) = g.clone()
    {
        return Some(p);
    }
    env::var_os("GIT_DIR").map(PathBuf::from)
}

pub(crate) fn effective_work_tree() -> Option<PathBuf> {
    if let Ok(g) = CLI_WORK_TREE.lock()
        && let Some(p) = g.clone()
    {
        return Some(p);
    }
    env::var_os("GIT_WORK_TREE").map(PathBuf::from)
}

/// The directories that the command line and the environment name, and the one the command
/// was started in, as they are when it first opens a repository. A command can take away its
/// start directory later (`reset --hard` puts the file back that a directory has replaced);
/// a relative name leads nowhere then, or to another place.
struct Named {
    cwd: PathBuf,
    /// As it is written, and what it leads to.
    git_dir: Option<(PathBuf, PathBuf)>,
    work_tree: Option<PathBuf>,
}

static NAMED: OnceLock<Named> = OnceLock::new();

impl Named {
    fn from(cwd: &Path) -> Self {
        let resolved = |dir: &Path| arks_repo::resolved_path(&cwd.join(dir));
        Self {
            cwd: cwd.to_path_buf(),
            git_dir: effective_git_dir().map(|typed| {
                let real = resolved(&typed);
                (typed, real)
            }),
            work_tree: effective_work_tree().map(|dir| resolved(&dir)),
        }
    }

    fn git_dir(&self) -> Option<(&Path, &Path)> {
        let (typed, real) = self.git_dir.as_ref()?;
        Some((typed, real))
    }

    /// Where a repository is looked for when none is named. The start directory may be gone, as
    /// after `checkout` of a branch without it: then the nearest directory above it that is left,
    /// when that is in the same repository. The one around a nested repository is another.
    fn search_from(&self) -> CliResult<PathBuf> {
        cwd().or_else(|_| {
            let left = self.cwd.ancestors().find(|dir| dir.is_dir());
            left.filter(|dir| {
                arks_repo::discover(dir)
                    .is_ok_and(|found| crate::repository_in_use::is_git_dir(&found.git_dir))
            })
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                CliError::fatal(
                    "unable to get current working directory: No such file or directory",
                )
            })
        })
    }
}

/// The configuration files of the repository the command runs in, `None` without one.
pub(crate) fn config_place() -> Option<arks_config::ConfigPlace> {
    let here;
    let named = match NAMED.get() {
        Some(named) => named,
        None => {
            here = Named::from(&cwd().ok()?);
            &here
        }
    };
    let cwd = match named.git_dir {
        Some(_) => named.cwd.clone(),
        None => named.search_from().ok()?,
    };
    arks_repo::config_place(named.git_dir(), &cwd)
}

/// The settings that count for a command in `repo`: also those of the `config.worktree` of its
/// work tree, if `config` sets `extensions.worktreeConfig` (git-worktree(1), "CONFIGURATION
/// FILE"). A command ends before this when git refuses one of the files.
pub(crate) fn settings(repo: &Repository) -> arks_config::ConfigSet {
    let place = config_place()
        .filter(|place| place.git_dir() == repo.git_dir())
        .unwrap_or_else(|| arks_config::ConfigPlace::whole(repo.git_dir()));
    arks_config::ConfigSet::read(Some(&place))
        .unwrap_or_else(|_| arks_config::ConfigSet::load(Some(repo.git_dir())))
}

/// Open the repository the command runs in. The work tree is resolved once, here, as
/// git(1) and git-config(1) describe it (`--work-tree` / `GIT_WORK_TREE`, else
/// `core.worktree`, else the current directory for an explicit `--git-dir` / `GIT_DIR`,
/// unless `core.bare` is true); every caller reads it from [`Repository::work_tree`].
pub fn open_repo() -> CliResult<Repository> {
    let repo = open_repo_unchecked()?.ok_or_else(no_repository)?;
    // CFG-004 (M20 Cx-3): format v1 + unknown extensions.* MUST NOT proceed.
    // Cite: https://git-scm.com/docs/gitrepository-layout (Version 1)
    refuse_unknown_repo_extensions(&repo)?;
    Ok(repo)
}

/// The repository in the work tree `dir`, such as a submodule, whatever repository the
/// command line and the environment name. One in a parent directory is not meant.
pub(crate) fn open_repo_at(dir: &Path) -> CliResult<Repository> {
    let repo = find_repo_at(dir)?;
    let repo = repo.ok_or_else(|| CliError::fatal("not a git repository: '.git'"))?;
    refuse_unknown_repo_extensions(&repo)?;
    Ok(repo)
}

/// [`open_repo_at`] where `dir` may be without a repository. A `.git` file that leads to none
/// is an error, as in git.
pub(crate) fn find_repo_at(dir: &Path) -> CliResult<Option<Repository>> {
    if !dir.join(".git").exists() {
        return Ok(None);
    }
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let repo = Repository::discover(dir)?;
    let in_dir = |work_tree: &Path| real(work_tree) == real(dir);
    Ok(Some(repo).filter(|repo| repo.work_tree().is_some_and(in_dir)))
}

/// What git says where it finds no repository: it names an explicit git directory as it
/// was given, and else says that it looked in the parent directories too.
fn no_repository() -> CliError {
    CliError::fatal(match effective_git_dir() {
        Some(dir) => format!("not a git repository: '{}'", dir.display()),
        None => "not a git repository (or any of the parent directories): .git".into(),
    })
}

/// [`open_repo`], but with an error of the command's own where there is no repository.
pub fn open_repo_or(none: CliError) -> CliResult<Repository> {
    open_repo().map_err(|e| match e.to_string() == no_repository().to_string() {
        true => none,
        false => e,
    })
}

/// [`open_repo`] without the refusal of unknown `extensions.*`. `None` is no repository.
pub(crate) fn open_repo_unchecked() -> CliResult<Option<Repository>> {
    let named = match NAMED.get() {
        Some(named) => named,
        None => {
            let here = cwd()?;
            let named = NAMED.get_or_init(|| Named::from(&here));
            // The settings are read again later, as for the name in the reflog.
            if let Some((typed, real)) = named.git_dir() {
                arks_config::name_git_dir(if typed.is_absolute() { typed } else { real });
            }
            named
        }
    };
    let git_dir = named.git_dir();
    let cwd = match git_dir {
        Some(_) => named.cwd.clone(),
        None => named.search_from()?,
    };
    let bare_option = CLI_BARE.load(std::sync::atomic::Ordering::Relaxed);
    let request = arks_repo::WorkTreeRequest {
        work_tree: named.work_tree.clone(),
        implicit_work_tree: if bare_option {
            Ok(false)
        } else {
            implicit_work_tree_env()
        },
        bare_option,
        cwd,
    };
    let opened = match git_dir {
        Some((typed, git_dir)) => Repository::open_named(typed, git_dir, &request),
        None => Repository::open_for_command(None, &request),
    };
    let repo = match opened {
        Err(arks_repo::RepoError::NotFound(_)) => return Ok(None),
        opened => opened?,
    };
    if effective_work_tree().is_some_and(|dir| dir.as_os_str().is_empty()) {
        return Err(CliError::fatal("The empty string is not a valid path"));
    }
    if repo.bare_and_worktree_conflict() {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| eprintln!("warning: core.bare and core.worktree do not make sense"));
    }
    arks_repo::index_file_for_started_in(repo.git_dir());
    arks_config::common_dir_for_started_in(repo.git_dir());
    crate::repository_in_use::remember(&repo, effective_git_dir());
    Ok(Some(repo))
}

/// [`open_repo`] for a command that also runs outside a repository (`diff` falls back to
/// `--no-index`): `Ok(None)` when no repository is found. A fatal error while setting the
/// repository up (an invalid `core.bare`, a missing `core.worktree`, a bad `.git` file) is
/// returned, since stock git dies there (status 128) before choosing that fallback.
///
/// A repository with unknown `extensions.*` is not one here: stock git warns
/// (`warning: unknown repository extension found:`, plural for more than one, and one
/// tab-indented line per key)
/// and goes on as outside a repository (measured: 2.43.0, host, advisory, for `diff`). So is one whose
/// `core.repositoryformatversion` is above 1 (`warning: Expected git repo version <= 1,
/// found <n>`); a version git cannot parse as a number stays fatal.
///
/// A discovered repository (no `--git-dir`/`GIT_DIR`) ignored this way is also kept for
/// [`ignored_git_dir_warning`]: stock git reports it a second time when it goes on to
/// compare two paths.
pub fn open_repo_optional() -> CliResult<Option<Repository>> {
    match open_repo_unchecked() {
        Ok(Some(repo)) if repo.validate_extensions().is_err() => {
            let keys = repo.unknown_extensions();
            let mut report = format!(
                "unknown repository {} found:",
                if keys.len() == 1 {
                    "extension"
                } else {
                    "extensions"
                }
            );
            for key in keys {
                report.push_str("\n\t");
                report.push_str(key);
            }
            eprintln!("warning: {report}");
            remember_ignored_git_dir(&report);
            Ok(None)
        }
        Ok(repo) => Ok(repo),
        Err(CliError::Exit(128, m))
            if m.starts_with(&format!("fatal: {}", arks_repo::NEWER_FORMAT_VERSION)) =>
        {
            let report = &m["fatal: ".len()..];
            eprintln!("warning: {report}");
            remember_ignored_git_dir(report);
            Ok(None)
        }
        Err(CliError::Exit(128, m)) if m.starts_with("fatal: ") => Err(CliError::Exit(128, m)),
        Err(_) => Ok(None),
    }
}

static IGNORED_GIT_DIR: OnceLock<String> = OnceLock::new();

/// Keeps `warning: ignoring git dir '<dir>': <report>` for a discovered repository that
/// [`open_repo_optional`] set aside. `<dir>` is spelled as stock git spells it: `.` when
/// the current directory is the git directory, `.git` for a `.git` directory, and the
/// git directory's full path for a `.git` file (measured: stock git 2.43.0, host,
/// advisory). Nothing is kept with `--git-dir` or `GIT_DIR`; git prints no second
/// warning then.
fn remember_ignored_git_dir(report: &str) {
    if effective_git_dir().is_some() {
        return;
    }
    let Some(found) = cwd().ok().and_then(|c| arks_repo::discover(&c).ok()) else {
        return;
    };
    let shown = match found.kind {
        arks_repo::GitDirKind::Bare => ".".to_string(),
        arks_repo::GitDirKind::DotGitDir => ".git".to_string(),
        arks_repo::GitDirKind::DotGitFile => {
            let p = arks_repo::without_verbatim_prefix(found.git_dir)
                .to_string_lossy()
                .into_owned();
            if cfg!(windows) {
                p.replace('\\', "/")
            } else {
                p
            }
        }
    };
    let _ = IGNORED_GIT_DIR.set(format!("warning: ignoring git dir '{shown}': {report}"));
}

/// The second warning stock git prints for a repository [`open_repo_optional`] set
/// aside, when the command goes on (`diff` comparing two paths; git prints it while it
/// reads the early configuration for the pager).
pub fn ignored_git_dir_warning() -> Option<&'static str> {
    IGNORED_GIT_DIR.get().map(String::as_str)
}

/// `GIT_IMPLICIT_WORK_TREE`, which stock git exports as `0` to the commands it runs under
/// `--bare`; unset means true. A value that is not a boolean is stock git's fatal error,
/// reported only when the work tree would be the current directory.
fn implicit_work_tree_env() -> Result<bool, String> {
    match env::var("GIT_IMPLICIT_WORK_TREE") {
        Ok(v) => arks_repo::config_bool(Some(v.as_bytes())).ok_or_else(|| {
            format!("bad boolean environment value '{v}' for 'GIT_IMPLICIT_WORK_TREE'")
        }),
        Err(_) => Ok(true),
    }
}

/// Environment stock git exports to every program it starts: `GIT_IMPLICIT_WORK_TREE=0`
/// under `--bare`, and when the repository was found as a git
/// directory by discovery, a bare repository or the inside of a `.git` directory
/// (measured with stock git 2.43.0, host, advisory, for a
/// `!` alias and a hook). A hook or a `!` alias that runs git or arks with `GIT_DIR` then
/// does not take its current directory as the work tree.
pub fn apply_global_child_env(cmd: &mut std::process::Command) {
    if CLI_BARE.load(std::sync::atomic::Ordering::Relaxed) || discovered_as_git_dir() {
        cmd.env("GIT_IMPLICIT_WORK_TREE", "0");
    }
    if let Ok(told) = TOLD_TO_PROGRAMS.lock() {
        cmd.envs(told.iter().copied());
    }
}

static TOLD_TO_PROGRAMS: Mutex<Vec<(&str, &str)>> = Mutex::new(Vec::new());

/// A global option that git hands on as a variable to every program it starts.
pub(crate) fn tell_programs(name: &'static str, value: &'static str) {
    if let Ok(mut told) = TOLD_TO_PROGRAMS.lock() {
        told.push((name, value));
    }
}

/// Whether [`tell_programs`] has `name`: the option counts for this program too.
pub(crate) fn is_told(name: &str) -> bool {
    TOLD_TO_PROGRAMS
        .lock()
        .is_ok_and(|told| told.iter().any(|(told, _)| *told == name))
}

/// Whether the work tree does not follow from the place of the repository alone: an option, the
/// environment or the configuration of `repo` says something about it.
pub(crate) fn work_tree_is_configured(repo: &Repository) -> bool {
    let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
    effective_work_tree().is_some()
        || config.get("core.worktree").is_some()
        || config.get_bool("core.bare") == Some(true)
}

/// Name the repository of `--git-dir` and `--work-tree` to a program that arks starts, as git
/// does: `GIT_DIR` and `GIT_WORK_TREE`. What the environment names already goes there by itself,
/// but a relative name leads elsewhere once the command works from another directory.
pub(crate) fn export_named_repository(cmd: &mut std::process::Command) {
    let named = NAMED.get();
    let moved = named.is_some_and(|named| cwd().ok().as_ref() != Some(&named.cwd));
    let git_dir = named.and_then(|named| Some(named.git_dir()?.1));
    let work_tree = named.and_then(|named| named.work_tree.as_deref());
    for (name, option, typed, from_the_start) in [
        ("GIT_DIR", &CLI_GIT_DIR, effective_git_dir(), git_dir),
        (
            "GIT_WORK_TREE",
            &CLI_WORK_TREE,
            effective_work_tree(),
            work_tree,
        ),
    ] {
        let by_option = option.lock().is_ok_and(|option| option.is_some());
        let Some(typed) = typed.filter(|typed| by_option || (moved && typed.is_relative())) else {
            continue;
        };
        let dir = match from_the_start {
            Some(from_the_start) if typed.is_relative() => from_the_start.to_path_buf(),
            _ => env::current_dir().unwrap_or_default().join(typed),
        };
        cmd.env(name, crate::cmd::hooks::hook_env_path(&dir));
    }
}

/// No `--git-dir`/`GIT_DIR`, and discovery from the current directory found a git
/// directory as itself. A work tree given as well (`--work-tree`, `GIT_WORK_TREE`) does
/// not change that (measured: stock git 2.43.0, host, advisory).
fn discovered_as_git_dir() -> bool {
    effective_git_dir().is_none()
        && cwd()
            .ok()
            .and_then(|c| arks_repo::discover(&c).ok())
            .is_some_and(|d| d.kind == arks_repo::GitDirKind::Bare)
}

fn refuse_unknown_repo_extensions(repo: &Repository) -> CliResult<()> {
    repo.validate_extensions()
        .map_err(|e| CliError::Msg(e.to_string()))
}

/// The work tree [`open_repo`] resolved, or stock git's failure for a repository without one,
/// for the inside of a git directory, and for a work tree whose directory is missing (a
/// `core.worktree` naming one): `fatal: this operation must be run in a work tree`.
pub fn work_tree(repo: &Repository) -> CliResult<PathBuf> {
    if let Some(wt) = repo.work_tree() {
        if !wt.is_dir() {
            return Err(CliError::fatal("this operation must be run in a work tree"));
        }
        return Ok(wt.to_path_buf());
    }
    if repo.bare_and_worktree_conflict() {
        return Err(CliError::fatal(
            "unable to set up work tree using invalid config",
        ));
    }
    match repo.kind() {
        arks_repo::GitDirKind::DotGitFile if !repo.is_bare() => Err(CliError::Msg(
            "worktree path could not be resolved for .git file checkout (linked worktree or submodule)"
                .into(),
        )),
        _ => Err(CliError::fatal("this operation must be run in a work tree")),
    }
}

/// [`work_tree`], or the current directory where there is none, or where its directory is
/// missing, and the command can do without: git counts the paths from the top then.
pub fn work_tree_or_here(repo: &Repository, needs_one: bool) -> CliResult<PathBuf> {
    let is_there = repo.work_tree().is_some_and(Path::is_dir);
    if is_there || needs_one {
        return work_tree(repo);
    }
    cwd()
}

/// The index file for a command that goes through its names without [`read_index`]: the same
/// settings end it.
pub(crate) fn index_to_visit(repo: &Repository) -> CliResult<PathBuf> {
    repo.index_settings()?;
    Ok(repo.index_path())
}

/// Read `$GIT_DIR/index` directly, preserving `SDIR` sparse-directory entries.
///
/// Returns an empty v2 index when the index file does not yet exist.
pub fn read_index_raw(repo: &Repository) -> CliResult<Index> {
    // As in git, a value that is not accepted ends a command that only reads the index as well.
    repo.index_settings()?;
    let path = repo.index_path();
    if let Some(first) = Index::first_read(&path, repo.oid_kind()) {
        return Ok(first?);
    }
    if !path.is_file() {
        Index::seen_none(&path);
        return Ok(Index {
            version: 2,
            entries: Vec::new(),
            extensions: Vec::new(),
        });
    }
    let kind = repo.oid_kind();
    let mut attempt = 0u8;
    loop {
        match Index::read_path_seen(&path, kind) {
            Ok(idx) => return Ok(idx),
            Err(arks_index::IndexError::Io(_)) if attempt < 5 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn decode_tree_entries(
    repo: &Repository,
    oid_kind: arks_oid::OidKind,
    tree_oid: &arks_oid::Oid,
) -> Result<Vec<(u32, String, arks_oid::Oid)>, arks_index::IndexError> {
    let obj = repo
        .get_object(tree_oid)
        .map_err(|e| arks_index::IndexError::Io(e.to_string()))?;
    if obj.kind != arks_object::ObjectKind::Tree {
        return Err(arks_index::IndexError::Corrupt(format!(
            "sparse-directory object {} is not a tree",
            tree_oid.to_hex()
        )));
    }
    let tree = arks_object::Tree::decode(&obj.payload, oid_kind)
        .map_err(|e| arks_index::IndexError::Corrupt(e.to_string()))?;
    Ok(tree
        .entries
        .into_iter()
        .map(|entry| {
            let mode = match entry.mode {
                arks_object::TreeMode::File => 0o100644,
                arks_object::TreeMode::Executable => 0o100755,
                arks_object::TreeMode::Symlink => 0o120000,
                arks_object::TreeMode::Tree => arks_index::MODE_SPARSE_DIR,
                arks_object::TreeMode::Gitlink => 0o160000,
            };
            (mode, entry.name, entry.oid)
        })
        .collect())
}

/// Expand a sparse index (`SDIR` / `040000` sparse-directory entries) in-place into a
/// full index of stage-0 `CE_SKIP_WORKTREE` entries, clearing `SDIR` and stale `TREE`.
///
/// Returns `Ok(false)` without modifying `idx` when `!idx.is_sparse()`.
pub fn expand_index_if_sparse(repo: &Repository, idx: &mut Index) -> CliResult<bool> {
    if !idx.is_sparse() {
        return Ok(false);
    }
    let oid_kind = repo.oid_kind();
    Ok(idx.expand_sparse(|tree_oid| decode_tree_entries(repo, oid_kind, tree_oid))?)
}

/// Expand only the sparse-directory entries whose trailing-slash path matches
/// `should_expand`, leaving unrelated sparse directories and the `SDIR` marker intact.
///
/// Drops any stale `TREE` cache-tree extension and preserves canonical entry sort order.
pub fn expand_sparse_entries_matching<P>(
    repo: &Repository,
    idx: &mut Index,
    mut should_expand: P,
) -> CliResult<bool>
where
    P: FnMut(&str) -> bool,
{
    if !idx.has_sparse_dirs() {
        return Ok(false);
    }
    let oid_kind = repo.oid_kind();
    let mut out = Vec::with_capacity(idx.entries.len());
    let mut expanded_any = false;
    for entry in &idx.entries {
        if entry.is_sparse_dir() && should_expand(&entry.path) {
            let mut single = Index {
                version: idx.version.max(3),
                entries: vec![entry.clone()],
                extensions: Vec::new(),
            };
            single.set_sparse_marker(true);
            single.expand_sparse(|tree_oid| decode_tree_entries(repo, oid_kind, tree_oid))?;
            out.extend(single.entries);
            expanded_any = true;
        } else {
            out.push(entry.clone());
        }
    }
    if expanded_any {
        if !arks_index::entries_sorted(&out) {
            arks_index::sort_entries(&mut out);
        }
        idx.entries = out;
        idx.extensions
            .retain(|e| e.signature != arks_index::TREE_SIGNATURE);
    }
    Ok(expanded_any)
}

/// Read `$GIT_DIR/index`, automatically expanding `SDIR` sparse-directory entries into a
/// full in-memory index so non-sparse-aware commands never corrupt sparse indices.
pub fn read_index(repo: &Repository) -> CliResult<Index> {
    let mut idx = read_index_raw(repo)?;
    let _ = expand_index_if_sparse(repo, &mut idx)?;
    Ok(idx)
}

/// [`read_index`] for a command that takes the lock only afterwards: until it writes the index,
/// every [`read_index`] gives what was read here.
pub fn read_index_first(repo: &Repository) -> CliResult<Index> {
    Ok(Index::read_path_first(&repo.index_path(), repo.oid_kind())?)
}

/// [`read_index`] for a command that puts a whole tree in the place of the index. An index that
/// was cut inside its entries, or has a wrong number of them, counts as one without entries, as
/// it does for git. So does a kind of index that arks cannot read yet, but for the entries whose
/// files a sparse checkout leaves out. Every other one that cannot be read is an error.
pub fn read_index_to_replace(repo: &Repository) -> CliResult<Index> {
    match read_index(repo) {
        Err(_) if is_replaceable(repo) => {
            Index::count_as_empty(&repo.index_path());
            let mut index = read_index(repo)?;
            index.entries = crate::cmd::marked::left_out(repo)?;
            Ok(index)
        }
        index => index,
    }
}

/// Whether the index has cut entries, or is sound and of a kind that arks cannot read yet.
fn is_replaceable(repo: &Repository) -> bool {
    let bytes = std::fs::read(repo.index_path()).unwrap_or_default();
    match Index::read(&bytes, repo.oid_kind()) {
        Err(IndexError::RefusedExtension(_) | IndexError::NameNotUtf8) => true,
        Err(IndexError::UnknownEntryFormat(_)) => false,
        _ => arks_index::has_cut_entries(&bytes, repo.oid_kind()),
    }
}

pub fn write_index(repo: &Repository, index: &Index) -> CliResult<()> {
    write_index_checked(repo, index, index_form(repo)?, None)
}

pub fn write_index_with_cache_tree(
    repo: &Repository,
    index: &Index,
    cache_tree: &arks_index::CacheTree,
) -> CliResult<()> {
    write_index_checked(repo, index, index_form(repo)?, Some(cache_tree))
}

/// [`write_index`] where the command says the version.
pub fn write_index_in(repo: &Repository, index: &Index, form: IndexForm) -> CliResult<()> {
    write_index_checked(repo, index, form, None)
}

/// The form of an index that is changed: it keeps its version.
pub fn index_form(repo: &Repository) -> CliResult<IndexForm> {
    let settings = repo.index_settings()?;
    let checksum = Checksum::left_out_if(settings.leaves_out_checksum());
    let new_version = || settings.new_version();
    Ok(IndexForm::at(&repo.index_path(), checksum, new_version))
}

/// The form of an index that is made anew, whatever the present one is.
pub fn new_index_form(repo: &Repository) -> CliResult<IndexForm> {
    let version = repo.index_settings()?.new_version();
    index_form_of(repo, version)
}

pub fn index_form_of(repo: &Repository, version: u32) -> CliResult<IndexForm> {
    let checksum = Checksum::left_out_if(repo.index_settings()?.leaves_out_checksum());
    Ok(IndexForm { version, checksum })
}

/// Entries out of order, as a damaged index can have them, are written in order.
fn write_index_checked(
    repo: &Repository,
    index: &Index,
    form: IndexForm,
    cache_tree: Option<&arks_index::CacheTree>,
) -> CliResult<()> {
    if !arks_index::entries_sorted(&index.entries) {
        let mut index = index.clone();
        arks_index::sort_entries(&mut index.entries);
        return write_index_checked(repo, &index, form, None);
    }
    let unchanged = shows_its_edits(repo);
    let path = repo.index_path();
    index.write_path_checked(&path, form, repo.oid_kind(), cache_tree, &unchanged)?;
    Ok(())
}

/// Offer `index`, with newer stat data and otherwise as it was read from the file `read_from`.
/// The lock is tried once; it is no error when the index cannot be written.
pub(crate) fn write_index_back(
    repo: &Repository,
    index: &Index,
    read_from: &arks_index::IndexStamp,
) {
    let Ok(form) = index_form(repo) else {
        return;
    };
    let unchanged = shows_its_edits(repo);
    let path = repo.index_path();
    let _ = index.write_back(&path, form, repo.oid_kind(), read_from, &unchanged);
}

/// [`no_hidden_edit`] in the work tree of `repo`.
fn shows_its_edits(repo: &Repository) -> impl Fn(&arks_index::IndexEntry) -> bool + '_ {
    let work = work_tree(repo).ok();
    let eol_cfg = std::cell::OnceCell::new();
    move |e| {
        let eol_cfg = eol_cfg.get_or_init(|| crate::cmd::attr::EolConfig::load(repo.git_dir()));
        work.as_deref()
            .is_some_and(|work| no_hidden_edit(repo, work, eol_cfg, e))
    }
}

/// Whether the stat data of `e` hides no edit of its file: the file has the
/// content of `e`, or its size or time shows the edit anyway. No filter
/// command is started; a file under one counts as unchanged (#1263), because
/// a wrong mark would show it as modified for good.
fn no_hidden_edit(
    repo: &Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    e: &arks_index::IndexEntry,
) -> bool {
    let abs = work.join(&e.path);
    let Ok(meta) = std::fs::symlink_metadata(&abs) else {
        return true;
    };
    let (_, _, mtime_sec, _) = crate::cmd::shared::file_times(&meta);
    let size = meta.len().min(u64::from(u32::MAX)) as u32;
    if e.mtime_sec != mtime_sec || e.size != size {
        return true;
    }
    let oid = if meta.file_type().is_symlink() {
        crate::cmd::shared::read_link_git_bytes(&abs)
            .ok()
            .and_then(|b| {
                RawObject::new(ObjectKind::Blob, b)
                    .oid(repo.object_format())
                    .ok()
            })
    } else if meta.is_file() {
        std::fs::read(&abs).ok().and_then(|b| {
            eol_cfg
                .worktree_blob_oid(repo, work, &e.path, Some(&e.oid), &b)
                .ok()
        })
    } else {
        return true;
    };
    oid == Some(e.oid) || crate::cmd::attr::has_filter(repo, work, &e.path)
}

pub fn rel_path_from_worktree(work: &Path, path: &Path) -> CliResult<String> {
    // Fast path when cwd is the work tree and argv is a relative path without
    // `..` — skip canonicalize (M17 / G19 short-porcelain hot path).
    let cwd = cwd()?;
    if path.is_relative()
        && path
            .components()
            .all(|c| !matches!(c, std::path::Component::ParentDir))
        && (cwd == work || cwd.as_os_str() == work.as_os_str())
    {
        let s = path
            .to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
        if s.is_empty() || s == "." {
            return Err(CliError::Msg("refusing to add work tree root".into()));
        }
        return Ok(s);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let abs = abs
        .canonicalize()
        .map_err(|e| CliError::Msg(format!("{}: {e}", path.display())))?;
    let work = work
        .canonicalize()
        .map_err(|e| CliError::Msg(format!("work tree: {e}")))?;
    let rel = abs
        .strip_prefix(&work)
        .map_err(|_| CliError::Msg(format!("path outside work tree: {}", path.display())))?;
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() {
        return Err(CliError::Msg("refusing to add work tree root".into()));
    }
    Ok(s)
}

pub fn refuse_unknown_flags(args: &[String], allowed: &[&str]) -> CliResult<()> {
    for a in args {
        if !a.starts_with('-') {
            continue;
        }
        // Exact match, or `flag=value` form when `flag` is allowed (e.g. `--chmod=+x`).
        let ok = allowed
            .iter()
            .any(|x| *a == *x || a.starts_with(&format!("{x}=")));
        if !ok {
            return Err(CliError::NotImplemented(format!("unsupported option: {a}")));
        }
    }
    Ok(())
}

/// Split bundled single-dash short options per gitcli (`-sb` → `-s -b`,
/// `-am msg` → `-a -m msg`, `-mmsg` → `-m msg`). `flags` are boolean letters;
/// `valued` take a value (rest of the token, else the next argument). Tokens
/// with any unknown letter, numeric tokens (`-5`), and everything after `--`
/// are left unchanged. Cite: <https://git-scm.com/docs/gitcli>.
pub fn split_short_bundles(args: &[String], flags: &str, valued: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if a == "--" {
            out.extend(args[i - 1..].iter().cloned());
            break;
        }
        let is_bundle = a.len() > 2
            && a.starts_with('-')
            && !a.starts_with("--")
            && !a[1..].chars().all(|c| c.is_ascii_digit());
        if !is_bundle {
            // A lone valued short flag consumes the next argument verbatim.
            let single_valued = a.len() == 2 && a.starts_with('-') && valued.contains(&a[1..]);
            out.push(a.clone());
            if single_valued && i < args.len() {
                out.push(args[i].clone());
                i += 1;
            }
            continue;
        }
        let body: Vec<char> = a[1..].chars().collect();
        let mut expanded = Vec::new();
        let mut ok = true;
        let mut j = 0;
        let mut takes_next = false;
        while j < body.len() {
            let c = body[j];
            if valued.contains(c) {
                expanded.push(format!("-{c}"));
                let rest: String = body[j + 1..].iter().collect();
                if rest.is_empty() {
                    takes_next = true;
                } else {
                    expanded.push(rest);
                }
                break;
            } else if flags.contains(c) {
                expanded.push(format!("-{c}"));
            } else {
                ok = false;
                break;
            }
            j += 1;
        }
        if !ok {
            out.push(a.clone());
            continue;
        }
        out.extend(expanded);
        if takes_next && i < args.len() {
            out.push(args[i].clone());
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod bundle_tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn splits_flags_and_values() {
        assert_eq!(
            split_short_bundles(&v(&["-sb"]), "sb", ""),
            v(&["-s", "-b"])
        );
        assert_eq!(
            split_short_bundles(&v(&["-am", "-sb msg"]), "a", "m"),
            v(&["-a", "-m", "-sb msg"])
        );
        assert_eq!(
            split_short_bundles(&v(&["-mhello"]), "a", "m"),
            v(&["-m", "hello"])
        );
        assert_eq!(
            split_short_bundles(&v(&["-m", "-xy"]), "xy", "m"),
            v(&["-m", "-xy"])
        );
        assert_eq!(
            split_short_bundles(&v(&["-5", "-zq"]), "s", ""),
            v(&["-5", "-zq"])
        );
        assert_eq!(
            split_short_bundles(&v(&["--", "-sb"]), "sb", ""),
            v(&["--", "-sb"])
        );
    }
}
