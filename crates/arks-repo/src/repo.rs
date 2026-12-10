//! Composed repository handle (store + refs).

use crate::RepoError;
use crate::discover::{GitDirKind, discover, resolve_common_dir};
use arks_object::RawObject;
use arks_oid::{Oid, OidKind};
use arks_refs::{FilesystemRefStore, RefTarget};
use arks_store::{FilesystemGitStore, ObjectFormat, ObjectStore};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Open repository: filesystem object store + ref store under `$GIT_DIR` /
/// `$GIT_COMMON_DIR` (linked worktrees).
#[derive(Debug)]
pub struct Repository {
    git_dir: PathBuf,
    common_dir: PathBuf,
    work_tree: Option<PathBuf>,
    kind: GitDirKind,
    object_format: ObjectFormat,
    store: FilesystemGitStore,
    refs: FilesystemRefStore,
    shallow: OnceLock<HashSet<Oid>>,
}

impl Repository {
    /// Discover from `start` and open store + refs.
    pub fn discover(start: impl AsRef<Path>) -> Result<Self, RepoError> {
        let d = discover(start)?;
        // Prefer discovery-walk worktree (covers absorbed submodule `.git` files
        // that lack a linked-worktree `gitdir` reverse pointer). Fall back to
        // inferring from `$GIT_DIR/gitdir` for open-by-git-dir callers.
        let work_tree = match d.work_tree {
            Some(wt) => Some(wt),
            None => infer_work_tree(&d.git_dir, d.kind)?,
        };
        Self::open_git_dir(d.git_dir, d.kind, work_tree)
    }

    /// Open a known `$GIT_DIR` (must look like a Git directory).
    pub fn open(git_dir: impl AsRef<Path>) -> Result<Self, RepoError> {
        let git_dir = git_dir.as_ref().to_path_buf();
        let kind = if git_dir
            .file_name()
            .is_some_and(|n| n == std::ffi::OsStr::new(".git"))
        {
            GitDirKind::DotGitDir
        } else if git_dir.join("commondir").is_file() {
            GitDirKind::DotGitFile
        } else {
            GitDirKind::Bare
        };
        let work_tree = infer_work_tree(&git_dir, kind)?;
        Self::open_git_dir(git_dir, kind, work_tree)
    }

    fn open_git_dir(
        git_dir: PathBuf,
        kind: GitDirKind,
        work_tree: Option<PathBuf>,
    ) -> Result<Self, RepoError> {
        if !git_dir.join("HEAD").is_file() {
            return Err(RepoError::NotFound(git_dir.display().to_string()));
        }
        let common_dir = resolve_common_dir(&git_dir)?;
        if !common_dir.join("objects").is_dir() {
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
        let object_format = read_object_format(&common_dir.join("config"));
        Ok(Self {
            git_dir,
            common_dir,
            work_tree,
            kind,
            object_format,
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

    pub fn kind(&self) -> GitDirKind {
        self.kind
    }

    /// Repository object hash format (`extensions.objectFormat`, default sha1).
    pub fn object_format(&self) -> ObjectFormat {
        self.object_format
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
    /// `GIT_INDEX_FILE` names an alternate index; `$GIT_DIR/index` is used when
    /// it is unset or empty. A relative value is resolved against the work
    /// tree root, where stock Git runs after its setup `chdir`.
    /// Cite: <https://git-scm.com/docs/git#Documentation/git.txt-GITINDEXFILE>.
    pub fn index_path(&self) -> PathBuf {
        let index = match std::env::var_os("GIT_INDEX_FILE") {
            Some(v) if !v.is_empty() => self.alternate_index_path(Path::new(&v)),
            _ => self.git_dir.join("index"),
        };
        crate::index_stand_in::instead_of(&index).unwrap_or(index)
    }

    fn alternate_index_path(&self, named: &Path) -> PathBuf {
        match self.work_tree() {
            Some(root) if named.is_relative() => root.join(named),
            _ => named.to_path_buf(),
        }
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

fn read_object_format(config_path: &Path) -> ObjectFormat {
    let Ok(text) = fs::read_to_string(config_path) else {
        return ObjectFormat::Sha1;
    };
    let mut in_extensions = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_extensions = line[1..line.len() - 1]
                .trim()
                .eq_ignore_ascii_case("extensions");
            continue;
        }
        if in_extensions
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("objectformat")
        {
            let val = v.trim().trim_matches('"').to_ascii_lowercase();
            if val == "sha256" {
                return ObjectFormat::Sha256;
            }
        }
    }
    ObjectFormat::Sha1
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
}
