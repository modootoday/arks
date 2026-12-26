//! Composed repository handle (store + refs).

use crate::RepoError;
use crate::config_place;
use crate::discover::{GitDirKind, discover, resolve_common_dir, resolved_path};
use crate::work_tree::{
    CoreLayout, GitDirReached, WorkTreeRequest, is_bare, read_core_layout, resolve_work_tree,
};
use arks_config::{ConfigError, ConfigFile, ConfigPlace};
use arks_object::RawObject;
use arks_oid::{Oid, OidKind};
use arks_refs::{FilesystemRefStore, RefTarget};
use arks_store::{FilesystemGitStore, ObjectFormat, ObjectStore};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Format-v1 repository extensions understood by arks (`CFG-004`).
/// Unknown keys under `[extensions]` when `core.repositoryformatversion = 1`
/// must be refused.
const KNOWN_EXTENSIONS: &[&str] = &[
    "worktreeconfig",
    "partialclone",
    "preciousobjects",
    "refstorage",
    "objectformat",
    "compatobjectformat",
    "relativeworktrees",
];

struct RepoConfigMeta {
    object_format: ObjectFormat,
    compat_object_format: Option<ObjectFormat>,
    format_version: u32,
    unknown_extensions: Vec<String>,
    config_text: Option<String>,
    /// `core.bare` / `core.worktree` from `$GIT_COMMON_DIR/config`.
    core: CoreLayout,
    /// `extensions.worktreeConfig` is set: `$GIT_DIR/config.worktree` is read too.
    worktree_config: bool,
    /// `core.repositoryformatversion` is set and not `-1`. Otherwise git decides the work
    /// tree without `core.bare` and `core.worktree` (measured: stock git 2.43.0, host, advisory).
    layout_in_format: bool,
}

/// Open repository: filesystem object store + ref store under `$GIT_DIR` /
/// `$GIT_COMMON_DIR` (linked worktrees).
#[derive(Debug)]
pub struct Repository {
    git_dir: PathBuf,
    common_dir: PathBuf,
    work_tree: Option<PathBuf>,
    kind: GitDirKind,
    /// `core.bare` of the repository's own files. The work tree follows from it, while
    /// `--is-bare-repository` takes the last value of the whole configuration.
    own_core_bare: Option<bool>,
    bare_and_worktree_conflict: bool,
    object_format: ObjectFormat,
    compat_object_format: Option<ObjectFormat>,
    repository_format_version: u32,
    unknown_extensions: Vec<String>,
    config_text: Option<String>,
    store: FilesystemGitStore,
    refs: FilesystemRefStore,
    shallow: OnceLock<HashSet<Oid>>,
}

impl Repository {
    /// Discover from `start` and open store + refs. The work tree is the directory that
    /// holds `.git`, unless `core.worktree` names another or `core.bare` is true; a git
    /// directory found as itself has none unless `core.worktree` names one.
    pub fn discover(start: impl AsRef<Path>) -> Result<Self, RepoError> {
        let start = start.as_ref();
        Self::discover_with(start, &WorkTreeRequest::discovery_only(start.to_path_buf()))
    }

    fn discover_with(start: &Path, request: &WorkTreeRequest) -> Result<Self, RepoError> {
        let d = discover(start)?;
        let place = config_place::of_found(&d, start);
        let reached = match (d.kind, d.work_tree) {
            (GitDirKind::Bare, _) | (_, None) => GitDirReached::DiscoveredGitDir,
            (_, Some(dir)) => GitDirReached::DiscoveredIn(dir),
        };
        Self::open_git_dir(d.git_dir, d.kind, true, place, Some((reached, request)))
    }

    /// Open a known `$GIT_DIR` by path (must look like a Git directory), for callers
    /// without a current directory or environment of their own (servers, libraries).
    /// The work tree is inferred from the layout: the parent of a directory named `.git`,
    /// the checkout a linked worktree's `gitdir` file names, else none. Commands that
    /// honour `GIT_DIR` use [`Self::open_for_command`].
    pub fn open(git_dir: impl AsRef<Path>) -> Result<Self, RepoError> {
        let git_dir = git_dir.as_ref().to_path_buf();
        let kind = kind_of_named_git_dir(&git_dir);
        Self::open_git_dir(git_dir, kind, false, None, None)
    }

    /// Open the repository a command runs in, resolving the work tree as git(1) does.
    ///
    /// `git_dir` is `--git-dir` or `GIT_DIR` (relative to `request.cwd`); without it the
    /// repository is discovered from `request.cwd`. See [`crate::resolve_work_tree`].
    pub fn open_for_command(
        git_dir: Option<&Path>,
        request: &WorkTreeRequest,
    ) -> Result<Self, RepoError> {
        match git_dir {
            Some(typed) => {
                Self::open_named(typed, &resolved_path(&request.cwd.join(typed)), request)
            }
            None => Self::discover_with(&request.cwd, request),
        }
    }

    /// [`Self::open_for_command`] for the git directory that was given as `typed`, which is how
    /// messages name it, and that is `git_dir` (see [`resolved_path`]).
    pub fn open_named(
        typed: &Path,
        git_dir: &Path,
        request: &WorkTreeRequest,
    ) -> Result<Self, RepoError> {
        // A `GIT_DIR` that names a `.git` file is followed, as in git(1).
        let followed = git_dir.is_file();
        let git_dir = match followed {
            true => crate::discover::read_git_file(git_dir)?,
            false => git_dir.to_path_buf(),
        };
        let kind = kind_of_named_git_dir(&git_dir);
        let place = config_place::of_named(typed, &git_dir, followed);
        Self::open_git_dir(
            git_dir,
            kind,
            false,
            place,
            Some((GitDirReached::Explicit, request)),
        )
    }

    fn open_git_dir(
        git_dir: PathBuf,
        kind: GitDirKind,
        already_discovered: bool,
        place: Option<ConfigPlace>,
        resolve: Option<(GitDirReached, &WorkTreeRequest)>,
    ) -> Result<Self, RepoError> {
        if !already_discovered && !git_dir.join("HEAD").is_file() {
            return Err(RepoError::NotFound(git_dir.display().to_string()));
        }
        let common_dir = resolve_common_dir(&git_dir)?;
        if (!already_discovered || common_dir != git_dir) && !common_dir.join("objects").is_dir() {
            return Err(RepoError::NotFound(format!(
                "objects missing under common dir {}",
                common_dir.display()
            )));
        }
        let store = FilesystemGitStore::open(common_dir.join("objects"));
        let refs = if common_dir == git_dir {
            FilesystemRefStore::open(&git_dir)?
        } else {
            FilesystemRefStore::open_with_common(&git_dir, Some(&common_dir))?
        };
        let place = place.unwrap_or_else(|| ConfigPlace::whole(&git_dir));
        let meta = read_repo_config_meta(&place.first(place.config()))?;
        let core = core_layout(&place, &git_dir, &common_dir, &meta, resolve.is_some())?;
        let (work_tree, own_core_bare, bare_and_worktree_conflict) = match resolve {
            // Without a repository format version neither `core.bare` nor `core.worktree`
            // decides the work tree. Measured: `rev-parse --is-bare-repository` still answers
            // the value of `core.bare`, but false where there is a work tree.
            Some((reached, request)) if !meta.layout_in_format => {
                let r = resolve_work_tree(&git_dir, &reached, &CoreLayout::default(), request)
                    .map_err(RepoError::Fatal)?;
                (r.work_tree, core.bare.or(r.core_bare), false)
            }
            Some((reached, request)) => {
                let r = resolve_work_tree(&git_dir, &reached, &core, request)
                    .map_err(RepoError::Fatal)?;
                (r.work_tree, r.core_bare, r.bare_and_worktree_conflict)
            }
            None => (infer_work_tree(&git_dir, kind)?, core.bare, false),
        };
        Ok(Self {
            git_dir,
            common_dir,
            work_tree,
            kind,
            own_core_bare,
            bare_and_worktree_conflict,
            object_format: meta.object_format,
            compat_object_format: meta.compat_object_format,
            repository_format_version: meta.format_version,
            unknown_extensions: meta.unknown_extensions,
            config_text: meta.config_text,
            store,
            refs,
            shallow: OnceLock::new(),
        })
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// `$GIT_COMMON_DIR` (equals `git_dir` for the main worktree).
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// Working tree path when known (None for bare).
    pub fn work_tree(&self) -> Option<&Path> {
        self.work_tree.as_deref()
    }

    /// git(1) bareness: `core.bare` is not `false` and there is no work tree.
    pub fn is_bare(&self) -> bool {
        self.is_bare_with(None)
    }

    /// [`Self::is_bare`] where `last_core_bare` is the last `core.bare` of the whole
    /// configuration, if any (the command line, included and global files count too).
    pub fn is_bare_with(&self, last_core_bare: Option<bool>) -> bool {
        is_bare(
            last_core_bare.or(self.own_core_bare),
            self.work_tree.as_deref(),
        )
    }

    /// The configuration sets both `core.bare = true` and `core.worktree`; stock git
    /// warns "core.bare and core.worktree do not make sense" and treats it as bare.
    pub fn bare_and_worktree_conflict(&self) -> bool {
        self.bare_and_worktree_conflict
    }

    pub fn kind(&self) -> GitDirKind {
        self.kind
    }

    /// Repository object hash format (`extensions.objectFormat`, default sha1).
    pub fn object_format(&self) -> ObjectFormat {
        self.object_format
    }

    /// Optional compatibility object hash format (`extensions.compatObjectFormat`),
    /// honored only when `core.repositoryformatversion >= 1`.
    ///
    /// Primary: <https://git-scm.com/docs/gitrepository-layout>
    pub fn compat_object_format(&self) -> Option<ObjectFormat> {
        self.compat_object_format
    }

    /// Open (or create an empty in-memory handle for) the repository's
    /// `$GIT_COMMON_DIR/objects/info/compat-object-map.tsv` SHA-1 <-> SHA-256
    /// loose-object mapping table.
    pub fn compat_object_map(&self) -> Result<arks_store::CompatObjectMap, RepoError> {
        Ok(arks_store::CompatObjectMap::open_or_empty(
            self.store.objects_dir(),
        )?)
    }

    /// Parsed `core.repositoryformatversion` from `$GIT_COMMON_DIR/config` (default 0).
    pub fn repository_format_version(&self) -> u32 {
        self.repository_format_version
    }

    /// Unknown `[extensions]` keys observed in `$GIT_COMMON_DIR/config` (lowercase).
    pub fn unknown_extensions(&self) -> &[String] {
        &self.unknown_extensions
    }

    /// Validate format-v1 repository extensions (`CFG-004`) using the config metadata
    /// parsed once during [`Self::open`] / [`Self::discover`], without re-opening
    /// `$GIT_COMMON_DIR/config`.
    pub fn validate_extensions(&self) -> Result<(), RepoError> {
        if self.repository_format_version == 1 && !self.unknown_extensions.is_empty() {
            return Err(RepoError::Io(format!(
                "unknown repository extension(s): {} (CFG-004 — format v1 unknown extensions.* hard refuse; MUST NOT proceed)",
                self.unknown_extensions.join(", ")
            )));
        }
        Ok(())
    }

    /// Cached raw contents of `$GIT_COMMON_DIR/config` read when opening the repository.
    pub fn repo_config_text(&self) -> Option<&str> {
        self.config_text.as_deref()
    }

    /// OID width matching [`Self::object_format`].
    pub fn oid_kind(&self) -> OidKind {
        match self.object_format {
            ObjectFormat::Sha1 => OidKind::Sha1,
            ObjectFormat::Sha256 => OidKind::Sha256,
        }
    }

    /// Path to the index file (callers use `arks-index`; this crate does not decode).
    ///
    /// `GIT_INDEX_FILE` names another file for the repository that a command works on, see
    /// [`crate::index_file_for_started_in`]; else it is `$GIT_DIR/index`.
    pub fn index_path(&self) -> PathBuf {
        let index = crate::named_index::of(&self.git_dir, self.work_tree())
            .unwrap_or_else(|| self.git_dir.join("index"));
        crate::index_stand_in::instead_of(&index).unwrap_or(index)
    }

    pub fn store(&self) -> &FilesystemGitStore {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut FilesystemGitStore {
        &mut self.store
    }

    pub fn refs(&self) -> &FilesystemRefStore {
        &self.refs
    }

    pub fn refs_mut(&mut self) -> &mut FilesystemRefStore {
        &mut self.refs
    }

    /// Resolve `HEAD` to a direct OID (follows symrefs).
    pub fn head_oid(&self) -> Result<Oid, RepoError> {
        Ok(self.refs.resolve("HEAD")?)
    }

    /// One-hop read of `HEAD`.
    pub fn head_target(&self) -> Result<RefTarget, RepoError> {
        Ok(self.refs.read("HEAD")?)
    }

    /// Load an object through the store facade.
    pub fn get_object(&self, oid: &Oid) -> Result<RawObject, RepoError> {
        Ok(self.store.get(oid)?)
    }

    /// Shallow boundary commit OIDs listed in `$GIT_COMMON_DIR/shallow`
    /// (<https://git-scm.com/docs/gitrepository-layout>).
    ///
    /// Commits in this set are treated as having zero parents during history traversal.
    pub fn shallow_commits(&self) -> &HashSet<Oid> {
        self.shallow
            .get_or_init(|| read_shallow_commits(&self.common_dir.join("shallow")))
    }

    /// True when `oid` is a shallow boundary commit whose parents are grafted away.
    pub fn is_shallow_commit(&self, oid: &Oid) -> bool {
        self.shallow_commits().contains(oid)
    }
}

fn read_shallow_commits(path: &Path) -> HashSet<Oid> {
    let Ok(text) = fs::read_to_string(path) else {
        return HashSet::new();
    };
    let mut set = HashSet::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Ok(oid) = Oid::from_hex(line) {
            set.insert(oid);
        }
    }
    set
}

/// Start of stock git's message for a `core.repositoryformatversion` above 1:
/// fatal for a command that needs a repository, a warning for one that also runs outside it.
pub const NEWER_FORMAT_VERSION: &str = "Expected git repo version <= 1, found ";

fn read_repo_config_meta(config: &ConfigFile) -> Result<RepoConfigMeta, RepoError> {
    // Bytes, as git reads them: a value that is not UTF-8 must not hide `core.bare` or
    // the `extensions.*` refusal.
    let Ok(text) = fs::read(&config.path) else {
        return Ok(RepoConfigMeta {
            object_format: ObjectFormat::Sha1,
            compat_object_format: None,
            format_version: 0,
            unknown_extensions: Vec::new(),
            config_text: None,
            core: CoreLayout::default(),
            worktree_config: false,
            layout_in_format: false,
        });
    };
    let mut object_format = ObjectFormat::Sha1;
    let mut raw_compat_object_format: Option<String> = None;
    let mut format_version = 0;
    let mut version_seen = false;
    let mut unknown_extensions = Vec::new();
    let mut worktree_config = false;
    let entries = arks_config::entries(&text).map_err(|n| {
        // A value that is refused counts first when it stands before the line.
        let line = format!("bad config line {n} in file {}", config.shown);
        let first = read_core_layout(&text, Path::new(&config.shown), &mut CoreLayout::default());
        RepoError::Fatal(first.err().unwrap_or(line))
    })?;
    report_keys_without_section(&config.path, &entries);
    for e in entries.iter().filter(|e| e.subsection.is_none()) {
        let val = e.value.as_deref();
        match (e.section.as_str(), e.key.as_str()) {
            ("core", "repositoryformatversion") => {
                // git takes a number of 32 bits here.
                format_version = arks_config::config_number(val.unwrap_or_default())
                    .and_then(|n| i32::try_from(n).map_err(|_| "out of range"))
                    .map_err(|why| {
                        RepoError::Fatal(format!(
                            "bad numeric config value '{}' for 'core.repositoryformatversion' in file {}: {why}",
                            String::from_utf8_lossy(val.unwrap_or_default()),
                            config.shown
                        ))
                    })?;
                version_seen = true;
            }
            ("extensions", "objectformat") => match val {
                Some(v) if v.eq_ignore_ascii_case(b"sha256") => {
                    object_format = ObjectFormat::Sha256
                }
                Some(v) if v.eq_ignore_ascii_case(b"sha1") => object_format = ObjectFormat::Sha1,
                _ => {}
            },
            // A bare key without a hash-algorithm value is invalid under v1+.
            ("extensions", "compatobjectformat") => {
                let value = String::from_utf8_lossy(val.unwrap_or_default());
                raw_compat_object_format = Some(value.into_owned());
            }
            ("extensions", "worktreeconfig") => {
                worktree_config = arks_config::config_bool(val).ok_or_else(|| {
                    RepoError::Fatal(format!(
                        "bad boolean config value '{}' for 'extensions.worktreeconfig'",
                        String::from_utf8_lossy(val.unwrap_or_default())
                    ))
                })?;
            }
            ("extensions", key)
                if !KNOWN_EXTENSIONS
                    .iter()
                    .any(|known| key.eq_ignore_ascii_case(known)) =>
            {
                unknown_extensions.push(key.to_string());
            }
            _ => {}
        }
    }
    // A negative version reads as version 0.
    if format_version > 1 {
        return Err(RepoError::Fatal(format!(
            "{NEWER_FORMAT_VERSION}{format_version}"
        )));
    }
    let layout_in_format = version_seen && format_version != -1;
    let format_version = u32::try_from(format_version).unwrap_or(0);
    let compat_object_format = if format_version >= 1 {
        arks_store::validate_compat_object_format(
            object_format,
            raw_compat_object_format.as_deref(),
        )?
    } else {
        None
    };
    let mut core = CoreLayout::default();
    read_core_layout(&text, Path::new(&config.shown), &mut core).map_err(RepoError::Fatal)?;
    Ok(RepoConfigMeta {
        object_format,
        compat_object_format,
        format_version,
        unknown_extensions,
        config_text: Some(String::from_utf8_lossy(&text).into_owned()),
        core,
        worktree_config,
        layout_in_format,
    })
}

/// A key before any section header: stock git reports
/// `error: key does not contain a section: <key>` and goes on (measured: 2.43.0, host,
/// advisory, once per read of the file). Reported once per file and process here, since
/// one command may open the repository more than once.
fn report_keys_without_section(config_path: &Path, entries: &[arks_config::Entry]) {
    static REPORTED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    if !entries.iter().any(|e| e.section.is_empty()) {
        return;
    }
    let Ok(mut reported) = REPORTED.lock() else {
        return;
    };
    if reported.iter().any(|p| p == config_path) {
        return;
    }
    reported.push(config_path.to_path_buf());
    for e in entries.iter().filter(|e| e.section.is_empty()) {
        eprintln!("error: key does not contain a section: {}", e.key);
    }
}

/// `core.bare` and `core.worktree` for `git_dir`, as git takes them. Without `extensions.worktreeConfig` the
/// repository config's values are ignored when the git directory shares a common
/// directory (a `commondir` file, or `GIT_COMMON_DIR`; git-config(1) `core.worktree`).
/// With it they apply to every git directory and `$GIT_DIR/config.worktree` overrides
/// them (measured: stock git 2.43.0, host, advisory, in the main and a linked worktree).
///
/// `for_command` is the command path ([`Repository::open_for_command`], discovery). The
/// plain [`Repository::open`] that servers, the daemon, LFS and backups use reads only
/// the repository config: neither the `GIT_COMMON_DIR` variable nor `config.worktree`
/// changes its `core.bare` there.
fn core_layout(
    place: &ConfigPlace,
    git_dir: &Path,
    common_dir: &Path,
    meta: &RepoConfigMeta,
    for_command: bool,
) -> Result<CoreLayout, RepoError> {
    let has_common =
        git_dir != common_dir || (for_command && std::env::var_os("GIT_COMMON_DIR").is_some());
    let mut core = if has_common && !meta.worktree_config {
        CoreLayout::default()
    } else {
        meta.core.clone()
    };
    if for_command
        && meta.worktree_config
        && let Ok(text) = fs::read(&place.worktree().path)
    {
        read_core_layout(
            &text,
            Path::new(&place.first(place.worktree()).shown),
            &mut core,
        )
        .map_err(RepoError::Fatal)?;
    }
    Ok(core)
}

/// The repository's own files alone, without those that they include. git reads them first,
/// and refuses here a line that it cannot read, `core.bare` that is no boolean and
/// `core.worktree` without a value.
pub fn check_own_config(place: &ConfigPlace) -> Result<(), ConfigError> {
    let read = || {
        let common_dir = resolve_common_dir(place.git_dir())?;
        let meta = read_repo_config_meta(&place.first(place.config()))?;
        core_layout(place, place.git_dir(), &common_dir, &meta, true)
    };
    match read() {
        Err(RepoError::Fatal(why)) if !why.starts_with(NEWER_FORMAT_VERSION) => {
            Err(ConfigError::refused(why))
        }
        // Every other error is the command's own.
        _ => Ok(()),
    }
}

/// Kind of a git directory named by path: `.git` (a work tree's), one with a
/// `commondir` file (a linked worktree's), else bare-shaped.
fn kind_of_named_git_dir(git_dir: &Path) -> GitDirKind {
    if git_dir
        .file_name()
        .is_some_and(|n| n == std::ffi::OsStr::new(".git"))
    {
        GitDirKind::DotGitDir
    } else if git_dir.join("commondir").is_file() {
        GitDirKind::DotGitFile
    } else {
        GitDirKind::Bare
    }
}

fn infer_work_tree(git_dir: &Path, kind: GitDirKind) -> Result<Option<PathBuf>, RepoError> {
    match kind {
        GitDirKind::DotGitDir => Ok(git_dir.parent().map(|p| p.to_path_buf())),
        GitDirKind::Bare => Ok(None),
        GitDirKind::DotGitFile => {
            // Linked worktree: `$GIT_DIR/gitdir` points at the worktree `.git` file.
            let gitdir_file = git_dir.join("gitdir");
            if gitdir_file.is_file() {
                let text =
                    fs::read_to_string(&gitdir_file).map_err(|e| RepoError::Io(e.to_string()))?;
                let line = text
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .ok_or_else(|| RepoError::InvalidGitFile("empty gitdir pointer".into()))?;
                let path = PathBuf::from(line);
                let abs = if path.is_absolute() {
                    path
                } else {
                    git_dir.join(path)
                };
                let abs = fs::canonicalize(&abs).unwrap_or(abs);
                return Ok(abs.parent().map(|p| p.to_path_buf()));
            }
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::ObjectKind;
    use arks_refs::RefTarget;
    use arks_store::ObjectFormat;
    use tempfile::TempDir;

    fn oid(n: u8) -> Oid {
        Oid::from_hex(&format!("{n:040x}")).unwrap()
    }

    /// The path without links, in the form that a repository gives its work tree.
    fn resolved(path: &Path) -> PathBuf {
        crate::without_verbatim_prefix(fs::canonicalize(path).unwrap())
    }

    fn seed_worktree(root: &Path) -> PathBuf {
        let git_dir = root.join(".git");
        std::fs::create_dir_all(git_dir.join("objects")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        git_dir
    }

    #[test]
    fn compose_head_resolve_and_object() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());
        let mut repo = Repository::discover(tmp.path()).unwrap();
        assert_eq!(repo.kind(), GitDirKind::DotGitDir);
        assert_eq!(repo.common_dir(), repo.git_dir());
        assert_eq!(
            fs::canonicalize(repo.work_tree().unwrap()).unwrap(),
            fs::canonicalize(tmp.path()).unwrap()
        );
        assert!(
            repo.index_path()
                .ends_with(std::path::Path::new(".git").join("index"))
        );
        let _ = git_dir;

        let tip = oid(7);
        repo.refs_mut()
            .update("refs/heads/main", &tip, None)
            .unwrap();
        assert_eq!(
            repo.head_target().unwrap(),
            RefTarget::Symbolic("refs/heads/main".into())
        );
        assert_eq!(repo.head_oid().unwrap(), tip);

        let obj = RawObject::new(ObjectKind::Blob, b"repo-compose");
        let stored = repo.store_mut().put(ObjectFormat::Sha1, &obj).unwrap();
        let got = repo.get_object(&stored).unwrap();
        assert_eq!(got.payload, b"repo-compose");
    }

    #[test]
    fn open_known_git_dir() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());
        let repo = Repository::open(&git_dir).unwrap();
        assert_eq!(repo.git_dir(), git_dir);
    }

    #[test]
    fn linked_worktree_uses_commondir_objects() {
        let tmp = TempDir::new().unwrap();
        let main = tmp.path().join("main");
        fs::create_dir_all(&main).unwrap();
        let common = seed_worktree(&main);
        let tip = oid(3);
        {
            let mut repo = Repository::open(&common).unwrap();
            repo.refs_mut()
                .update("refs/heads/main", &tip, None)
                .unwrap();
        }

        let linked = tmp.path().join("linked");
        fs::create_dir_all(&linked).unwrap();
        let admin = common.join("worktrees/linked");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), b"../..\n").unwrap();
        let gitfile = linked.join(".git");
        let admin_abs = fs::canonicalize(&admin).unwrap_or(admin.clone());
        fs::write(&gitfile, format!("gitdir: {}\n", admin_abs.display())).unwrap();
        fs::write(
            admin.join("gitdir"),
            format!(
                "{}\n",
                fs::canonicalize(&gitfile).unwrap_or(gitfile).display()
            ),
        )
        .unwrap();
        fs::write(admin.join("HEAD"), b"ref: refs/heads/feature\n").unwrap();
        {
            let mut main_repo = Repository::open(&common).unwrap();
            main_repo
                .refs_mut()
                .update("refs/heads/feature", &tip, None)
                .unwrap();
        }

        let repo = Repository::discover(&linked).unwrap();
        assert_eq!(repo.kind(), GitDirKind::DotGitFile);
        assert_eq!(
            fs::canonicalize(repo.common_dir()).unwrap(),
            fs::canonicalize(&common).unwrap()
        );
        assert_eq!(repo.head_oid().unwrap(), tip);
        assert_eq!(
            fs::canonicalize(repo.work_tree().unwrap()).unwrap(),
            fs::canonicalize(&linked).unwrap()
        );
    }

    #[test]
    fn config_meta_detects_sha256_and_known_v1_extensions() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());
        let cfg = "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tobjectFormat = sha256\n\tworktreeConfig = true\n";
        fs::write(git_dir.join("config"), cfg).unwrap();

        let repo = Repository::open(&git_dir).unwrap();
        assert_eq!(repo.object_format(), ObjectFormat::Sha256);
        assert_eq!(repo.oid_kind(), OidKind::Sha256);
        assert_eq!(repo.repository_format_version(), 1);
        assert!(repo.unknown_extensions().is_empty());
        assert!(repo.validate_extensions().is_ok());
        assert_eq!(repo.repo_config_text(), Some(cfg));
    }

    #[test]
    fn config_meta_refuses_unknown_v1_extension_cfg004() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tarksUnknownCx3 = true\n",
        )
        .unwrap();

        let repo = Repository::open(&git_dir).unwrap();
        assert_eq!(repo.repository_format_version(), 1);
        assert_eq!(repo.unknown_extensions(), &["arksunknowncx3".to_string()]);
        let err = repo.validate_extensions().unwrap_err().to_string();
        assert!(err.contains("CFG-004"), "unexpected error: {err}");
        assert!(err.contains("arksunknowncx3"), "unexpected error: {err}");
    }

    #[test]
    fn config_meta_allows_extensions_under_format_v0_and_missing_config() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());
        let repo_missing = Repository::open(&git_dir).unwrap();
        assert_eq!(repo_missing.object_format(), ObjectFormat::Sha1);
        assert_eq!(repo_missing.repository_format_version(), 0);
        assert!(repo_missing.repo_config_text().is_none());
        assert!(repo_missing.validate_extensions().is_ok());

        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 0\n[extensions]\n\tignoredUnderV0 = true\n",
        )
        .unwrap();
        let repo_v0 = Repository::discover(tmp.path()).unwrap();
        assert_eq!(repo_v0.repository_format_version(), 0);
        assert!(repo_v0.validate_extensions().is_ok());
    }

    #[test]
    fn config_meta_recognizes_compat_object_format_in_both_directions() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());

        // SHA-1 primary + compatObjectFormat = sha256 (even if [extensions] precedes [core]).
        fs::write(
            git_dir.join("config"),
            "[extensions]\n\tcompatObjectFormat = sha256\n[core]\n\trepositoryformatversion = 1\n",
        )
        .unwrap();
        let repo_sha1 = Repository::open(&git_dir).unwrap();
        assert_eq!(repo_sha1.object_format(), ObjectFormat::Sha1);
        assert_eq!(repo_sha1.compat_object_format(), Some(ObjectFormat::Sha256));
        assert!(repo_sha1.unknown_extensions().is_empty());
        assert!(repo_sha1.validate_extensions().is_ok());

        // SHA-256 primary + compatObjectFormat = sha1.
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tobjectFormat = sha256\n\tcompatObjectFormat = sha1\n",
        )
        .unwrap();
        let repo_sha256 = Repository::open(&git_dir).unwrap();
        assert_eq!(repo_sha256.object_format(), ObjectFormat::Sha256);
        assert_eq!(repo_sha256.compat_object_format(), Some(ObjectFormat::Sha1));
        assert!(repo_sha256.unknown_extensions().is_empty());
        assert!(repo_sha256.validate_extensions().is_ok());
    }

    #[test]
    fn config_meta_refuses_invalid_or_duplicate_compat_object_format_fail_closed() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());

        let bad_configs = [
            // Identical to default sha1 primary.
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat = sha1\n",
            // Identical to explicit sha256 primary.
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tobjectFormat = sha256\n\tcompatObjectFormat = sha256\n",
            // Unknown hash algorithm.
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat = sha512\n",
            // Empty value.
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat = \n",
            // Bare key without value.
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat\n",
        ];

        for cfg in bad_configs {
            fs::write(git_dir.join("config"), cfg).unwrap();
            let err = Repository::open(&git_dir)
                .expect_err(&format!("expected open to fail closed for:\n{cfg}"));
            assert!(
                matches!(
                    err,
                    RepoError::Store(arks_store::StoreError::CompatFormat(_))
                ),
                "unexpected error for {cfg:?}: {err:?}"
            );
        }
    }

    #[test]
    fn config_meta_ignores_compat_object_format_under_format_v0() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 0\n[extensions]\n\tcompatObjectFormat = sha256\n",
        )
        .unwrap();
        let repo = Repository::open(&git_dir).unwrap();
        assert_eq!(repo.repository_format_version(), 0);
        assert_eq!(repo.compat_object_format(), None);
        assert!(repo.validate_extensions().is_ok());
    }

    #[test]
    fn repository_compat_object_map_persists_under_common_objects_dir() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat = sha256\n",
        )
        .unwrap();
        let repo = Repository::open(&git_dir).unwrap();
        let mut map = repo.compat_object_map().unwrap();
        assert!(map.is_empty());
        let (s1, s2) = map.index_blob_compat_pair(b"compat-repo-blob").unwrap();
        map.save_atomic().unwrap();

        assert!(
            git_dir
                .join("objects")
                .join(arks_store::COMPAT_OBJECT_MAP_REL_PATH)
                .is_file()
        );
        let reloaded = repo.compat_object_map().unwrap();
        assert_eq!(reloaded.lookup_sha256(&s1), Some(s2));
        assert_eq!(reloaded.lookup_sha1(&s2), Some(s1));
    }

    #[test]
    fn config_meta_strips_inline_comments_on_compat_object_format() {
        let tmp = TempDir::new().unwrap();
        let git_dir = seed_worktree(tmp.path());

        // Unquoted value with `#` inline comment and section inline `;` comment.
        fs::write(
            git_dir.join("config"),
            "[core] ; format v1\n\trepositoryformatversion = 1 # enable extensions\n\
             [extensions] # hash transition\n\tobjectFormat = sha256 ; primary\n\
             \tcompatObjectFormat = sha1 # secondary compat\n",
        )
        .unwrap();
        let repo = Repository::open(&git_dir).unwrap();
        assert_eq!(repo.repository_format_version(), 1);
        assert_eq!(repo.object_format(), ObjectFormat::Sha256);
        assert_eq!(repo.compat_object_format(), Some(ObjectFormat::Sha1));
        assert!(repo.validate_extensions().is_ok());

        // Quoted value with trailing `;` comment.
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 1\n\
             [extensions]\n\tcompatObjectFormat = \"sha256\" ; quoted compat\n",
        )
        .unwrap();
        let repo_quoted = Repository::open(&git_dir).unwrap();
        assert_eq!(repo_quoted.object_format(), ObjectFormat::Sha1);
        assert_eq!(
            repo_quoted.compat_object_format(),
            Some(ObjectFormat::Sha256)
        );

        // A key followed by a comment and no `=` is not a config line git accepts
        // (stock git 2.43.0: `fatal: bad config line 4 in file <config>`).
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat ; bare\n",
        )
        .unwrap();
        assert_eq!(
            Repository::open(&git_dir).unwrap_err(),
            RepoError::Fatal(format!(
                "bad config line 4 in file {}",
                shown(&git_dir.join("config"))
            ))
        );

        // Empty value with inline comment and quoted `#` fail closed.
        for bad in [
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat = # empty\n",
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tcompatObjectFormat = \"sha256#bad\"\n",
        ] {
            fs::write(git_dir.join("config"), bad).unwrap();
            assert!(
                matches!(
                    Repository::open(&git_dir),
                    Err(RepoError::Store(arks_store::StoreError::CompatFormat(_)))
                ),
                "must fail closed for {bad:?}"
            );
        }
    }

    /// A path written as a config value, as `git config` writes it: `\` escaped.
    fn config_value(p: &Path) -> String {
        p.display().to_string().replace('\\', "\\\\")
    }

    /// `<root>/v.git` (not named `.git`, no `commondir`) with the given `[core]` lines.
    fn seed_standalone(root: &Path, core: &str) -> PathBuf {
        let gd = root.join("v.git");
        fs::create_dir_all(gd.join("objects")).unwrap();
        fs::create_dir_all(gd.join("refs/heads")).unwrap();
        fs::write(gd.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            gd.join("config"),
            format!("[core]\n\trepositoryformatversion = 0\n{core}"),
        )
        .unwrap();
        gd
    }

    fn request(cwd: &Path, work_tree: Option<&Path>) -> WorkTreeRequest {
        WorkTreeRequest {
            work_tree: work_tree.map(Path::to_path_buf),
            implicit_work_tree: Ok(true),
            bare_option: false,
            cwd: cwd.to_path_buf(),
        }
    }

    #[test]
    fn explicit_git_dir_takes_env_then_core_worktree_then_cwd() {
        let tmp = TempDir::new().unwrap();
        // Canonical: an absolute work tree is resolved physically on Unix, and a macOS
        // temporary directory under `/var` resolves to `/private/var`.
        let root = &resolved(tmp.path());
        let cwd = root.join("cwd");
        fs::create_dir_all(&cwd).unwrap();
        let gd = seed_standalone(root, "\tbare = false\n");
        // `Repository::open` by path keeps its layout inference: bare-shaped, no work tree.
        let by_path = Repository::open(&gd).unwrap();
        assert_eq!(by_path.kind(), GitDirKind::Bare);
        assert_eq!(by_path.work_tree(), None);
        assert!(!by_path.is_bare(), "core.bare = false");

        let r = Repository::open_for_command(Some(&gd), &request(&cwd, None)).unwrap();
        assert_eq!(r.work_tree(), Some(cwd.as_path()));
        assert!(!r.is_bare());
        // A relative GIT_DIR is relative to the current directory.
        let r = Repository::open_for_command(Some(Path::new("../v.git")), &request(&cwd, None))
            .unwrap();
        assert_eq!(r.work_tree(), Some(cwd.as_path()));

        let gd = seed_standalone(&root.join("w"), "\tbare = false\n\tworktree = ../tree\n");
        // A relative core.worktree is resolved physically and must exist.
        let err = Repository::open_for_command(Some(&gd), &request(&cwd, None)).unwrap_err();
        assert!(
            matches!(&err, RepoError::Fatal(m) if m == "cannot chdir to '../tree': No such file or directory"),
            "{err}"
        );
        fs::create_dir_all(root.join("w/tree")).unwrap();
        let r = Repository::open_for_command(Some(&gd), &request(&cwd, None)).unwrap();
        let tree = resolved(&root.join("w/tree"));
        assert_eq!(r.work_tree(), Some(tree.as_path()));
        let env_wt = root.join("env");
        let r = Repository::open_for_command(Some(&gd), &request(&cwd, Some(&env_wt))).unwrap();
        assert_eq!(r.work_tree(), Some(env_wt.as_path()));
    }

    #[test]
    fn core_bare_true_is_bare_through_git_dir_and_discovery() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let gd = seed_standalone(root, "\tbare = true\n");
        let r = Repository::open_for_command(Some(&gd), &request(root, None)).unwrap();
        assert_eq!(r.work_tree(), None);
        assert!(r.is_bare());
        assert!(!r.bare_and_worktree_conflict());

        let gd = seed_standalone(&root.join("c"), "\tbare = true\n\tworktree = /elsewhere\n");
        let r = Repository::open_for_command(Some(&gd), &request(root, None)).unwrap();
        assert_eq!(r.work_tree(), None);
        assert!(r.bare_and_worktree_conflict());

        // A `.git` directory whose config says bare = true has no work tree.
        let checkout = root.join("checkout");
        let dot_git = seed_worktree(&checkout);
        fs::write(
            dot_git.join("config"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
        )
        .unwrap();
        let r = Repository::discover(&checkout).unwrap();
        assert_eq!(r.work_tree(), None);
        assert!(r.is_bare());
    }

    /// Without `core.repositoryformatversion`, or with `-1`, stock git decides the work tree
    /// without `core.bare` and `core.worktree`; a repository without a work tree still answers
    /// the value of `core.bare` (measured: 2.43.0, host, advisory).
    #[test]
    fn layout_keys_need_a_repository_format_version() {
        let tmp = TempDir::new().unwrap();
        let root = resolved(tmp.path());
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        for version in ["", "\trepositoryformatversion = -1\n"] {
            let checkout = root.join("checkout");
            let dot_git = seed_worktree(&checkout);
            fs::write(
                dot_git.join("config"),
                format!("[core]\n{version}\tbare = true\n"),
            )
            .unwrap();
            let r = Repository::discover(&checkout).unwrap();
            assert_eq!(r.work_tree(), Some(checkout.as_path()), "{version:?}");
            assert!(!r.is_bare());
            fs::write(
                dot_git.join("config"),
                format!(
                    "[core]\n{version}\tworktree = {}\n",
                    config_value(&elsewhere)
                ),
            )
            .unwrap();
            let r = Repository::discover(&checkout).unwrap();
            assert_eq!(r.work_tree(), Some(checkout.as_path()), "{version:?}");

            let gd = seed_standalone(&root.join(format!("s{}", version.len())), "");
            let cwd = root.join("cwd");
            fs::create_dir_all(&cwd).unwrap();
            fs::write(
                gd.join("config"),
                format!("[core]\n{version}\tbare = true\n"),
            )
            .unwrap();
            let r = Repository::open_for_command(Some(&gd), &request(&cwd, None)).unwrap();
            assert_eq!(r.work_tree(), Some(cwd.as_path()), "{version:?}");
            assert!(!r.is_bare());
            fs::write(
                gd.join("config"),
                format!("[core]\n{version}\tbare = false\n"),
            )
            .unwrap();
            let r = Repository::discover(&gd).unwrap();
            assert_eq!(r.work_tree(), None, "{version:?}");
            assert!(!r.is_bare(), "core.bare = false is the answer");
            fs::remove_dir_all(&checkout).unwrap();
        }
    }

    #[test]
    fn discovery_honours_core_worktree() {
        let tmp = TempDir::new().unwrap();
        let root = resolved(tmp.path());
        let checkout = root.join("checkout");
        let dot_git = seed_worktree(&checkout);
        let elsewhere = root.join("elsewhere");
        fs::write(
            dot_git.join("config"),
            format!(
                "[core]\n\trepositoryformatversion = 0\n\tworktree = {}\n",
                config_value(&elsewhere)
            ),
        )
        .unwrap();
        let r = Repository::discover(&checkout).unwrap();
        assert_eq!(r.work_tree(), Some(elsewhere.as_path()));
        // Found as a git directory itself: no work tree unless configured.
        fs::write(dot_git.join("config"), "[core]\n\tbare = false\n").unwrap();
        let r = Repository::discover(&dot_git).unwrap();
        assert_eq!(r.work_tree(), None);
        assert!(!r.is_bare(), "core.bare = false");
    }

    /// The plain `open` (servers, daemon, LFS, backups) takes `core.bare` from the
    /// repository config only; `config.worktree` applies on the command path. An invalid
    /// `core.bare` fails both, as it fails stock `git upload-pack`, `receive-pack` and
    /// `http-backend` (measured: 2.43.0, host, advisory).
    #[test]
    fn plain_open_reads_core_bare_from_the_repository_config_only() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let gd = seed_standalone(
            root,
            "\tbare = true\n[extensions]\n\tworktreeConfig = true\n",
        );
        fs::write(gd.join("config.worktree"), "[core]\n\tbare = false\n").unwrap();
        assert!(Repository::open(&gd).unwrap().is_bare());
        let r = Repository::open_for_command(Some(&gd), &request(root, None)).unwrap();
        assert!(!r.is_bare());
        fs::write(gd.join("config"), "[core]\n\tbare = maybe\n").unwrap();
        assert_eq!(
            Repository::open(&gd).unwrap_err(),
            RepoError::Fatal("bad boolean config value 'maybe' for 'core.bare'".into())
        );
    }

    #[test]
    fn linked_worktree_ignores_common_core_worktree_but_reads_config_worktree() {
        let tmp = TempDir::new().unwrap();
        let root = resolved(tmp.path());
        let main = root.join("main");
        let common = seed_worktree(&main);
        let admin = common.join("worktrees/lw");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), b"../..\n").unwrap();
        fs::write(admin.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let lw = root.join("lw");
        fs::create_dir_all(&lw).unwrap();
        fs::write(lw.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(
            admin.join("gitdir"),
            format!("{}\n", lw.join(".git").display()),
        )
        .unwrap();
        let out = root.join("out");
        fs::write(
            common.join("config"),
            format!(
                "[core]\n\trepositoryformatversion = 0\n\tbare = true\n\tworktree = {}\n",
                config_value(&out)
            ),
        )
        .unwrap();
        let r = Repository::discover(&lw).unwrap();
        assert_eq!(r.work_tree(), Some(lw.as_path()));
        assert!(!r.is_bare());
        // Through GIT_DIR: the current directory, not the gitdir pointer.
        let r = Repository::open_for_command(Some(&admin), &request(&main, None)).unwrap();
        assert_eq!(r.work_tree(), Some(main.as_path()));

        // Under extensions.worktreeConfig the shared core.bare and core.worktree apply to
        // the linked worktree too, and its own config.worktree overrides them
        // (measured: stock git 2.43.0).
        let shared_wt = root.join("shared-wt");
        let own_wt = root.join("own-wt");
        fs::write(
            common.join("config"),
            format!(
                "[core]\n\trepositoryformatversion = 1\n\tworktree = {}\n[extensions]\n\tworktreeConfig = true\n",
                config_value(&shared_wt)
            ),
        )
        .unwrap();
        let r = Repository::discover(&lw).unwrap();
        assert_eq!(r.work_tree(), Some(shared_wt.as_path()));
        fs::write(
            admin.join("config.worktree"),
            format!("[core]\n\tworktree = {}\n", config_value(&own_wt)),
        )
        .unwrap();
        let r = Repository::discover(&lw).unwrap();
        assert_eq!(r.work_tree(), Some(own_wt.as_path()));
        fs::write(
            common.join("config"),
            "[core]\n\trepositoryformatversion = 1\n\tbare = true\n[extensions]\n\tworktreeConfig = true\n",
        )
        .unwrap();
        fs::write(admin.join("config.worktree"), "[core]\n\tbare = false\n").unwrap();
        let r = Repository::discover(&lw).unwrap();
        assert_eq!(
            r.work_tree(),
            Some(lw.as_path()),
            "config.worktree bare = false"
        );
        fs::remove_file(admin.join("config.worktree")).unwrap();
        let r = Repository::discover(&lw).unwrap();
        assert_eq!(r.work_tree(), None, "shared bare = true");
        assert!(r.is_bare());
        // The main worktree reads its own config.worktree the same way.
        let main_wt = root.join("main-wt");
        fs::write(
            common.join("config"),
            format!(
                "[core]\n\trepositoryformatversion = 1\n\tworktree = {}\n[extensions]\n\tworktreeConfig = true\n",
                config_value(&shared_wt)
            ),
        )
        .unwrap();
        fs::write(
            common.join("config.worktree"),
            format!("[core]\n\tworktree = {}\n", config_value(&main_wt)),
        )
        .unwrap();
        let r = Repository::discover(&main).unwrap();
        assert_eq!(r.work_tree(), Some(main_wt.as_path()));
        // Without the extension `config.worktree` is not read.
        fs::write(
            common.join("config"),
            format!(
                "[core]\n\trepositoryformatversion = 0\n\tworktree = {}\n",
                config_value(&out)
            ),
        )
        .unwrap();
        let r = Repository::discover(&main).unwrap();
        assert_eq!(r.work_tree(), Some(out.as_path()));
        // Nor in the linked worktree, which then ignores the shared core.worktree.
        let r = Repository::discover(&lw).unwrap();
        assert_eq!(r.work_tree(), Some(lw.as_path()));
    }

    /// The name of `file` in a message about a configuration: with `/` on Windows too.
    fn shown(file: &Path) -> String {
        file.display()
            .to_string()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }

    /// Stock git 2.43.0 (measured, host, advisory): a UTF-8 BOM is skipped; a value that
    /// is not UTF-8 hides neither `core.bare` nor the unknown-extension refusal.
    #[test]
    fn config_bytes_open_as_git_reads_them() {
        let tmp = TempDir::new().unwrap();
        let root = resolved(tmp.path());
        let gd = seed_standalone(&root, "\tbare = false\n");
        let cfg = gd.join("config");
        fs::write(
            &cfg,
            b"\xef\xbb\xbf[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let r = Repository::open_for_command(Some(&gd), &request(&root, None)).unwrap();
        assert_eq!(r.work_tree(), Some(root.as_path()));
        fs::write(&cfg, b"\xef\xbb[core]\n\tbare = false\n").unwrap();
        assert_eq!(
            Repository::open(&gd).unwrap_err(),
            RepoError::Fatal(format!("bad config line 1 in file {}", shown(&cfg)))
        );
        fs::write(
            &cfg,
            b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n[user]\n\tname = \xff\n",
        )
        .unwrap();
        let r = Repository::open_for_command(Some(&gd), &request(&root, None)).unwrap();
        assert!(r.is_bare());
        assert_eq!(r.work_tree(), None);
        fs::write(
            &cfg,
            b"[core]\n\trepositoryformatversion = 1\n[extensions]\n\tunknownext = x\n[user]\n\tname = \xff\n",
        )
        .unwrap();
        let r = Repository::open(&gd).unwrap();
        assert_eq!(r.unknown_extensions(), ["unknownext"]);
        assert!(r.validate_extensions().is_err());
    }

    /// Stock git 2.43.0 (measured, host, advisory) on `core.repositoryformatversion`.
    #[test]
    fn repository_format_version_is_read_as_git_reads_it() {
        let tmp = TempDir::new().unwrap();
        let gd = seed_standalone(tmp.path(), "");
        let cfg = gd.join("config");
        let open = |v: &str| {
            fs::write(
                &cfg,
                format!("[core]\n\trepositoryformatversion {v}\n[extensions]\n\tunknownext = x\n"),
            )
            .unwrap();
            Repository::open(&gd).map(|r| r.validate_extensions().is_ok())
        };
        let bad = |v: &str, why: &str| {
            RepoError::Fatal(format!(
                "bad numeric config value '{v}' for 'core.repositoryformatversion' in file {}: {why}",
                shown(&cfg)
            ))
        };
        let newer = |n: u32| RepoError::Fatal(format!("Expected git repo version <= 1, found {n}"));
        assert_eq!(open("= 0x1"), Ok(false));
        assert_eq!(open("= \" 1\""), Ok(false));
        assert_eq!(open("= 1 "), Ok(false));
        assert_eq!(open("= -1"), Ok(true));
        assert_eq!(open("= 0"), Ok(true));
        assert_eq!(open("= 2"), Err(newer(2)));
        assert_eq!(open("= 010"), Err(newer(8)));
        assert_eq!(open("= 1k"), Err(newer(1024)));
        assert_eq!(open("= one"), Err(bad("one", "invalid unit")));
        assert_eq!(open("= "), Err(bad("", "invalid unit")));
        assert_eq!(open(""), Err(bad("", "invalid unit")));
        assert_eq!(open("= 2147483648"), Err(bad("2147483648", "out of range")));
    }

    #[test]
    fn invalid_core_bare_and_git_dir_naming_a_git_file() {
        let tmp = TempDir::new().unwrap();
        let root = resolved(tmp.path());
        let gd = seed_standalone(&root, "\tbare = maybe\n");
        let err = Repository::open_for_command(Some(&gd), &request(&root, None)).unwrap_err();
        assert_eq!(
            err,
            RepoError::Fatal("bad boolean config value 'maybe' for 'core.bare'".into())
        );
        let gd = seed_standalone(&root.join("g"), "\tbare = false\n");
        let file = root.join("dotgit");
        fs::write(&file, "gitdir: g/v.git\n").unwrap();
        let r = Repository::open_for_command(Some(&file), &request(&root, None)).unwrap();
        assert_eq!(
            fs::canonicalize(r.git_dir()).unwrap(),
            fs::canonicalize(&gd).unwrap()
        );
        assert_eq!(r.work_tree(), Some(root.as_path()));
        fs::write(&file, "nonsense\n").unwrap();
        let err = Repository::open_for_command(Some(&file), &request(&root, None)).unwrap_err();
        assert_eq!(
            err,
            RepoError::Fatal(format!("invalid gitfile format: {}", file.display()))
        );
        // Stock git 2.43.0 (measured, host, advisory): `gitdir:` with no space is not the
        // format; `gitdir: ` with nothing after it has no path; the rest of the line,
        // spaces included, is the path.
        for (text, want) in [
            (
                "gitdir:",
                format!("invalid gitfile format: {}", file.display()),
            ),
            (
                "gitdir:g/v.git\n",
                format!("invalid gitfile format: {}", file.display()),
            ),
            (
                "\ngitdir: g/v.git\n",
                format!("invalid gitfile format: {}", file.display()),
            ),
            (
                "gitdir: \r\n",
                format!("no path in gitfile: {}", file.display()),
            ),
            (
                "gitdir:  g/v.git\n",
                format!("not a git repository: {}", root.join(" g/v.git").display()),
            ),
            (
                "gitdir: g/v.git \n",
                format!("not a git repository: {}", root.join("g/v.git ").display()),
            ),
        ] {
            fs::write(&file, text).unwrap();
            let err = Repository::open_for_command(Some(&file), &request(&root, None)).unwrap_err();
            assert_eq!(err, RepoError::Fatal(want), "{text:?}");
        }
        fs::write(&file, "gitdir: g/v.git\r\n").unwrap();
        assert!(Repository::open_for_command(Some(&file), &request(&root, None)).is_ok());
    }
}
