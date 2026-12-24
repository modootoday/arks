//! Git content behind forge repositories (arks-owned; in-process, never spawns git).
//!
//! A forge repository `owner/name` maps to a Git directory under the forge git
//! root: `<root>/<owner>/<name>.git`, `<root>/<owner>/<name>` (bare or with a
//! `.git`), then `<root>/<name>.git` / `<root>/<name>`. The layout of each
//! directory is plain `gitrepository-layout(5)`; objects are read and written with
//! the arks object/ref crates (loose objects, `refs/heads/*`). Forge features that
//! need content (contents API, code and commit search, pull-request diff and merge,
//! fork, sync, repository bootstrap files) use this module; without a Git
//! directory they stay metadata-only and say so.
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout>,
//! <https://git-scm.com/docs/git-read-tree> (3-way merge, "trivial merge" cases).

use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_refs::{RefTarget, RefsError};
use arks_repo::{PathMergeStop, RepoError, Repository};
use arks_store::{ObjectStore, StoreError};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Path → (mode, blob oid) for every non-tree entry of a commit.
pub(crate) use arks_repo::PathEntries as Flat;

/// Locate the Git directory for `owner/name` under `root`.
pub(crate) fn repo_dir(root: &Path, owner: &str, name: &str) -> Option<PathBuf> {
    let cands = [
        root.join(owner).join(format!("{name}.git")),
        root.join(owner).join(name),
        root.join(format!("{name}.git")),
        root.join(name),
    ];
    cands.into_iter().find_map(|d| {
        if d.join("HEAD").is_file() && d.join("objects").is_dir() {
            Some(d)
        } else if d.join(".git").join("HEAD").is_file() {
            Some(d.join(".git"))
        } else {
            None
        }
    })
}

/// Create an empty bare repository `<root>/<owner>/<name>.git` (HEAD → `branch`).
pub(crate) fn init_bare(
    root: &Path,
    owner: &str,
    name: &str,
    branch: &str,
) -> Result<PathBuf, String> {
    let dir = root.join(owner).join(format!("{name}.git"));
    for sub in [
        "objects/info",
        "objects/pack",
        "refs/heads",
        "refs/tags",
        "info",
    ] {
        fs::create_dir_all(dir.join(sub)).map_err(|e| format!("init {}: {e}", dir.display()))?;
    }
    let w = |p: &str, s: String| fs::write(dir.join(p), s).map_err(|e| e.to_string());
    if !dir.join("HEAD").is_file() {
        w("HEAD", format!("ref: refs/heads/{branch}\n"))?;
    }
    if !dir.join("config").is_file() {
        w(
            "config",
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n".into(),
        )?;
    }
    if !dir.join("description").is_file() {
        w("description", format!("{owner}/{name} (arks forge)\n"))?;
    }
    Ok(dir)
}

/// Recursive directory copy (forks copy the source Git directory as-is).
pub(crate) fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for e in fs::read_dir(src).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let to = dst.join(e.file_name());
        if e.file_type().map_err(|e| e.to_string())?.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else if !to.exists() {
            fs::copy(e.path(), &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Union the object directories of two repositories (content-addressed files, so
/// copying absent loose objects and packs is always safe).
pub(crate) fn union_objects(src: &Path, dst: &Path) -> Result<(), String> {
    copy_dir(&src.join("objects"), &dst.join("objects"))
}

pub(crate) struct GitRepo {
    repo: Repository,
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn full_name(branch: &str) -> String {
    if branch.starts_with("refs/") {
        branch.to_string()
    } else {
        format!("refs/heads/{branch}")
    }
}

impl GitRepo {
    pub fn open(dir: &Path) -> Result<Self, String> {
        Ok(Self {
            repo: Repository::open(dir).map_err(err)?,
        })
    }

    /// Branch HEAD points at (`main` when unreadable).
    pub fn default_branch(&self) -> String {
        match self.repo.head_target() {
            Ok(RefTarget::Symbolic(t)) => t.trim_start_matches("refs/heads/").to_string(),
            _ => "main".into(),
        }
    }

    pub fn branches(&self) -> Result<Vec<(String, Oid)>, String> {
        let refs = self.repo.refs().list_refs("refs/heads/").map_err(err)?;
        let short = |name: String| name.trim_start_matches("refs/heads/").to_string();
        Ok(refs.into_iter().map(|(n, o)| (short(n), o)).collect())
    }

    /// Resolve a branch, tag, `refs/…` name, `HEAD`, or a full object id to a commit.
    /// `None` when there is no such name or id, or when it leads to no commit. An error when
    /// it cannot be read or names an object that is not there: nobody may write by that.
    pub fn find(&self, rev: &str) -> Result<Option<Oid>, String> {
        let rev = rev.trim();
        let short = [format!("refs/heads/{rev}"), format!("refs/tags/{rev}")];
        let names = match rev {
            "" | "HEAD" => vec!["HEAD".to_string()],
            _ if rev.starts_with("refs/") => vec![rev.to_string()],
            // `ORIG_HEAD` and others lie beside `HEAD`; a branch can end like them.
            _ if rev.ends_with("_HEAD") => [&[rev.to_string()][..], &short].concat(),
            _ => short.to_vec(),
        };
        for name in names {
            match self.repo.refs().resolve(&name) {
                Ok(oid) => return self.peel_commit(oid),
                Err(RefsError::NotFound(_) | RefsError::InvalidRefname(_)) => {}
                Err(e) => return Err(err(e)),
            }
        }
        let Ok(oid) = Oid::from_hex(rev) else {
            return Ok(None);
        };
        match self.repo.get_object(&oid) {
            Err(RepoError::Store(StoreError::NotFound(_))) => Ok(None),
            _ => self.peel_commit(oid),
        }
    }

    /// The commit of a branch, or `None` when there is no such branch. A branch or a commit
    /// that cannot be read is an error, so that nobody takes it for a missing one.
    pub fn branch_tip(&self, branch: &str) -> Result<Option<Oid>, String> {
        match self.repo.refs().resolve(&full_name(branch)) {
            Ok(oid) => self.commit(&oid).map(|_| Some(oid)),
            Err(RefsError::NotFound(_) | RefsError::InvalidRefname(_)) => Ok(None),
            Err(e) => Err(err(e)),
        }
    }

    fn peel_commit(&self, mut oid: Oid) -> Result<Option<Oid>, String> {
        for _ in 0..8 {
            let obj = self.repo.get_object(&oid).map_err(err)?;
            match obj.kind {
                ObjectKind::Commit => return Ok(Some(oid)),
                ObjectKind::Tag => {
                    let text = String::from_utf8_lossy(&obj.payload).into_owned();
                    let named = text.lines().find_map(|l| l.strip_prefix("object "));
                    let Some(next) = named.and_then(|h| Oid::from_hex(h.trim()).ok()) else {
                        return Ok(None);
                    };
                    oid = next;
                }
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    pub fn commit(&self, oid: &Oid) -> Result<Commit, String> {
        let obj = self.repo.get_object(oid).map_err(err)?;
        Commit::decode(&obj.payload).map_err(err)
    }

    pub fn tree(&self, oid: &Oid) -> Result<Tree, String> {
        let obj = self.repo.get_object(oid).map_err(err)?;
        Tree::decode(&obj.payload, self.repo.oid_kind()).map_err(err)
    }

    pub fn blob(&self, oid: &Oid) -> Result<Vec<u8>, String> {
        Ok(self.repo.get_object(oid).map_err(err)?.payload)
    }

    /// Entry at `path` in the commit's tree; `""` is the root tree.
    pub fn lookup(&self, commit: &Oid, path: &str) -> Result<Option<(TreeMode, Oid)>, String> {
        let mut cur = (TreeMode::Tree, self.commit(commit)?.tree);
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if cur.0 != TreeMode::Tree {
                return Ok(None);
            }
            let t = self.tree(&cur.1)?;
            match t.entries.into_iter().find(|e| e.name == part) {
                Some(e) => cur = (e.mode, e.oid),
                None => return Ok(None),
            }
        }
        Ok(Some(cur))
    }

    pub fn flatten(&self, commit: &Oid) -> Result<Flat, String> {
        let mut out = Flat::new();
        let root = self.commit(commit)?.tree;
        self.flatten_tree(&root, "", &mut out)?;
        Ok(out)
    }

    fn flatten_tree(&self, tree: &Oid, prefix: &str, out: &mut Flat) -> Result<(), String> {
        for e in self.tree(tree)?.entries {
            let path = if prefix.is_empty() {
                e.name.clone()
            } else {
                format!("{prefix}/{}", e.name)
            };
            if e.mode == TreeMode::Tree {
                self.flatten_tree(&e.oid, &path, out)?;
            } else {
                out.insert(path, (e.mode, e.oid));
            }
        }
        Ok(())
    }

    /// Commits reachable from `tips`, newest committer time first. What cannot be read is
    /// left out; [`Self::whole_range`] is for those that write by the answer.
    pub fn log(&self, tips: &[Oid], limit: usize) -> Vec<(Oid, Commit)> {
        self.log_or_part(tips, limit).0
    }

    /// [`Self::log`], and whether something was left out.
    pub fn log_or_part(&self, tips: &[Oid], limit: usize) -> (Vec<(Oid, Commit)>, bool) {
        let part = Cell::new(false);
        let read = |oid: &Oid| {
            let commit = self.commit(oid).ok();
            part.set(part.get() || commit.is_none());
            Ok(commit)
        };
        let found = self.walk(tips, limit, &HashSet::new(), &read);
        (found.unwrap_or_default(), part.get())
    }

    fn walk(
        &self,
        tips: &[Oid],
        limit: usize,
        exclude: &HashSet<Oid>,
        read: &dyn Fn(&Oid) -> Result<Option<Commit>, String>,
    ) -> Result<Vec<(Oid, Commit)>, String> {
        let mut seen = exclude.clone();
        let mut frontier: Vec<(i64, Oid, Commit)> = Vec::new();
        let mut next = tips.to_vec();
        let mut out = Vec::new();
        loop {
            for oid in next {
                if seen.insert(oid)
                    && let Some(c) = read(&oid)?
                {
                    frontier.push((c.committer.timestamp, oid, c));
                }
            }
            let newest = (0..frontier.len()).max_by_key(|i| frontier[*i].0);
            let Some(i) = newest.filter(|_| out.len() < limit) else {
                return Ok(out);
            };
            let (_, oid, c) = frontier.swap_remove(i);
            let ends = self.repo.is_shallow_commit(&oid);
            next = if ends { Vec::new() } else { c.parents.clone() };
            out.push((oid, c));
        }
    }

    /// Whether the commit `b` has `a` in its history.
    pub fn is_ancestor(&self, a: &Oid, b: &Oid) -> Result<bool, String> {
        let history = arks_repo::ancestor_set(&self.repo, *b).map_err(err)?;
        Ok(history.contains(a))
    }

    pub fn merge_base(&self, a: &Oid, b: &Oid) -> Result<Option<Oid>, String> {
        arks_repo::merge_base_oid(&self.repo, a, b).map_err(err)
    }

    /// The merge of two commits from all of their merge bases.
    pub fn merge_commits(&self, a: &Oid, b: &Oid) -> Result<Result<Flat, PathMergeStop>, String> {
        arks_repo::merge_commit_paths(&self.repo, a, b).map_err(err)
    }

    /// Commits on `head` that are not on `base` (oldest first), to show them: the newest
    /// 10,000.
    pub fn range(&self, base: &Oid, head: &Oid) -> Result<Vec<(Oid, Commit)>, String> {
        self.newest_of_range(base, head, 10_000)
    }

    /// [`Self::range`] without an end, for those that write by the answer.
    pub fn whole_range(&self, base: &Oid, head: &Oid) -> Result<Vec<(Oid, Commit)>, String> {
        self.newest_of_range(base, head, usize::MAX)
    }

    fn newest_of_range(
        &self,
        base: &Oid,
        head: &Oid,
        limit: usize,
    ) -> Result<Vec<(Oid, Commit)>, String> {
        let exclude = arks_repo::ancestor_set(&self.repo, *base).map_err(err)?;
        let read = |oid: &Oid| self.commit(oid).map(Some);
        let mut out = self.walk(&[*head], limit, &exclude, &read)?;
        out.reverse();
        Ok(out)
    }

    fn put(&mut self, kind: ObjectKind, payload: Vec<u8>) -> Result<Oid, String> {
        let fmt = self.repo.object_format();
        self.repo
            .store_mut()
            .put(fmt, &RawObject::new(kind, payload))
            .map_err(|e| format!("{e:?}"))
    }

    pub fn write_blob(&mut self, bytes: &[u8]) -> Result<Oid, String> {
        self.put(ObjectKind::Blob, bytes.to_vec())
    }

    /// Write nested trees for a flat path map; returns the root tree id.
    pub fn write_flat(&mut self, flat: &Flat) -> Result<Oid, String> {
        #[derive(Default)]
        struct Dir {
            files: Vec<(String, TreeMode, Oid)>,
            dirs: BTreeMap<String, Dir>,
        }
        let mut root = Dir::default();
        for (path, (mode, oid)) in flat {
            let mut d = &mut root;
            let parts: Vec<&str> = path.split('/').collect();
            for p in &parts[..parts.len() - 1] {
                d = d.dirs.entry((*p).to_string()).or_default();
            }
            d.files
                .push((parts[parts.len() - 1].to_string(), *mode, *oid));
        }
        fn write(g: &mut GitRepo, d: &Dir) -> Result<Oid, String> {
            let mut entries = Vec::new();
            for (name, sub) in &d.dirs {
                entries.push(TreeEntry {
                    mode: TreeMode::Tree,
                    name: name.clone(),
                    oid: write(g, sub)?,
                });
            }
            for (name, mode, oid) in &d.files {
                entries.push(TreeEntry {
                    mode: *mode,
                    name: name.clone(),
                    oid: *oid,
                });
            }
            let t = Tree::new(entries).map_err(err)?;
            g.put(ObjectKind::Tree, t.encode().map_err(err)?)
        }
        write(self, &root)
    }

    pub fn write_commit(
        &mut self,
        tree: Oid,
        parents: Vec<Oid>,
        message: &str,
        who: &str,
        when: i64,
    ) -> Result<Oid, String> {
        let sig = Signature {
            name: who.to_string(),
            email: format!("{who}@example.invalid"),
            timestamp: when,
            timezone: "+0000".into(),
        };
        let msg = if message.ends_with('\n') {
            message.to_string()
        } else {
            format!("{message}\n")
        };
        let c = Commit {
            tree,
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: msg,
        };
        self.put(ObjectKind::Commit, c.encode().map_err(err)?)
    }

    /// Point `refs/heads/<branch>` (or a full `refs/…` name) at `oid`, whatever it held.
    pub fn set_branch(&mut self, branch: &str, oid: &Oid) -> Result<(), String> {
        let name = full_name(branch);
        self.repo.refs_mut().update(&name, oid, None).map_err(err)
    }

    /// Point a branch (or a full `refs/…` name) at `new` when it still holds `old`; `None`
    /// is for one that must not be there yet. `false`: it holds something else, and stays.
    /// A symbolic ref stays, and the ref that it names is moved.
    pub fn move_branch(
        &mut self,
        branch: &str,
        new: &Oid,
        old: Option<&Oid>,
    ) -> Result<bool, String> {
        let mut name = full_name(branch);
        if old.is_some() {
            for _ in 0..5 {
                match self.repo.refs().read(&name) {
                    Ok(RefTarget::Symbolic(next)) => name = next,
                    Ok(RefTarget::Direct(_)) | Err(RefsError::NotFound(_)) => break,
                    Err(e) => return Err(err(e)),
                }
            }
        }
        let done = match old {
            Some(old) => self.repo.refs_mut().update(&name, new, Some(old)),
            None => self.repo.refs_mut().update_if_absent(&name, new),
        };
        match done {
            Ok(()) => Ok(true),
            Err(RefsError::UpdateRejected { .. }) => Ok(false),
            Err(e) => Err(err(e)),
        }
    }

    /// Delete a branch when it still holds `old`.
    pub fn delete_branch_at(&mut self, branch: &str, old: &Oid) -> Result<(), String> {
        let name = full_name(branch);
        self.repo.refs_mut().delete(&name, Some(old)).map_err(err)
    }

    /// Delete a ref by its full name. `false`: there is none.
    pub fn delete_ref(&mut self, name: &str) -> Result<bool, String> {
        match self.repo.refs_mut().delete(name, None) {
            Ok(()) => Ok(true),
            Err(RefsError::NotFound(_) | RefsError::InvalidRefname(_)) => Ok(false),
            Err(e) => Err(err(e)),
        }
    }

    /// Add files on top of `branch` (creating it when absent) as one commit.
    pub fn commit_files(
        &mut self,
        branch: &str,
        files: &[(String, Vec<u8>)],
        message: &str,
        who: &str,
        when: i64,
    ) -> Result<Oid, String> {
        let parent = self.branch_tip(branch)?;
        let mut flat = match parent {
            Some(p) => self.flatten(&p)?,
            None => Flat::new(),
        };
        for (path, bytes) in files {
            let oid = self.write_blob(bytes)?;
            flat.insert(path.clone(), (TreeMode::File, oid));
        }
        let tree = self.write_flat(&flat)?;
        let parents = parent.into_iter().collect();
        let c = self.write_commit(tree, parents, message, who, when)?;
        if !self.move_branch(branch, &c, parent.as_ref())? {
            return Err(format!("branch {branch:?} was modified"));
        }
        Ok(c)
    }
}

/// The merge of one change: a path changed on one side only takes that side, a path
/// changed differently on both sides is a conflict.
pub(crate) fn merge_flat(base: &Flat, ours: &Flat, theirs: &Flat) -> Result<Flat, Vec<String>> {
    arks_repo::merge_paths(std::slice::from_ref(base), ours, theirs)
}

/// One changed path between two flat trees.
pub(crate) struct Change {
    pub path: String,
    pub old: Option<(TreeMode, Oid)>,
    pub new: Option<(TreeMode, Oid)>,
}

pub(crate) fn changes(old: &Flat, new: &Flat) -> Vec<Change> {
    let paths: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    paths
        .into_iter()
        .filter(|p| old.get(*p) != new.get(*p))
        .map(|p| Change {
            path: p.clone(),
            old: old.get(p).copied(),
            new: new.get(p).copied(),
        })
        .collect()
}

fn mode_str(m: TreeMode) -> &'static str {
    m.as_str()
}

/// `diff --git` text for the changes (unified, 3 lines of context).
pub(crate) fn unified(g: &GitRepo, changes: &[Change]) -> Result<String, String> {
    let mut out = String::new();
    for c in changes {
        let p = &c.path;
        out.push_str(&format!("diff --git a/{p} b/{p}\n"));
        let short = |o: &Oid| o.to_hex()[..7].to_string();
        let zero = "0000000";
        match (c.old, c.new) {
            (None, Some((m, n))) => {
                out.push_str(&format!(
                    "new file mode {}\nindex {zero}..{}\n",
                    mode_str(m),
                    short(&n)
                ));
            }
            (Some((m, o)), None) => {
                out.push_str(&format!(
                    "deleted file mode {}\nindex {}..{zero}\n",
                    mode_str(m),
                    short(&o)
                ));
            }
            (Some((om, o)), Some((nm, n))) => {
                if om != nm {
                    out.push_str(&format!(
                        "old mode {}\nnew mode {}\n",
                        mode_str(om),
                        mode_str(nm)
                    ));
                }
                if o == n {
                    continue;
                }
                out.push_str(&format!("index {}..{}", short(&o), short(&n)));
                if om == nm {
                    out.push_str(&format!(" {}", mode_str(om)));
                }
                out.push('\n');
            }
            (None, None) => continue,
        }
        let read = |x: Option<(TreeMode, Oid)>| -> Result<Vec<u8>, String> {
            match x {
                Some((TreeMode::Gitlink, _)) | None => Ok(Vec::new()),
                Some((_, o)) => g.blob(&o),
            }
        };
        let (a, b) = (read(c.old)?, read(c.new)?);
        if a.contains(&0) || b.contains(&0) {
            out.push_str(&format!("Binary files a/{p} and b/{p} differ\n"));
            continue;
        }
        let from = if c.old.is_some() {
            format!("a/{p}")
        } else {
            "/dev/null".into()
        };
        let to = if c.new.is_some() {
            format!("b/{p}")
        } else {
            "/dev/null".into()
        };
        out.push_str(&format!("--- {from}\n+++ {to}\n"));
        out.push_str(&hunks(
            &String::from_utf8_lossy(&a),
            &String::from_utf8_lossy(&b),
        ));
    }
    Ok(out)
}

/// Unified hunks between two texts (LCS line diff, 3 lines of context).
pub(crate) fn hunks(a: &str, b: &str) -> String {
    let x: Vec<&str> = a.lines().collect();
    let y: Vec<&str> = b.lines().collect();
    // ops: (tag, line) where tag is ' ', '-', '+'
    let ops: Vec<(char, &str)> = if x.len() * y.len() > 4_000_000 {
        x.iter()
            .map(|l| ('-', *l))
            .chain(y.iter().map(|l| ('+', *l)))
            .collect()
    } else {
        let (n, m) = (x.len(), y.len());
        let mut lcs = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i][j] = if x[i] == y[j] {
                    lcs[i + 1][j + 1] + 1
                } else {
                    lcs[i + 1][j].max(lcs[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        let mut ops = Vec::new();
        while i < n || j < m {
            if i < n && j < m && x[i] == y[j] {
                ops.push((' ', x[i]));
                i += 1;
                j += 1;
            } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
                ops.push(('-', x[i]));
                i += 1;
            } else {
                ops.push(('+', y[j]));
                j += 1;
            }
        }
        ops
    };
    const CTX: usize = 3;
    let changed: Vec<usize> = (0..ops.len()).filter(|k| ops[*k].0 != ' ').collect();
    let mut out = String::new();
    let mut k = 0;
    while k < changed.len() {
        let start = changed[k].saturating_sub(CTX);
        let mut end = (changed[k] + CTX + 1).min(ops.len());
        while k + 1 < changed.len() && changed[k + 1] <= end + CTX {
            k += 1;
            end = (changed[k] + CTX + 1).min(ops.len());
        }
        k += 1;
        let (mut a0, mut b0) = (1, 1);
        for op in &ops[..start] {
            match op.0 {
                ' ' => {
                    a0 += 1;
                    b0 += 1;
                }
                '-' => a0 += 1,
                _ => b0 += 1,
            }
        }
        let a_len = ops[start..end].iter().filter(|o| o.0 != '+').count();
        let b_len = ops[start..end].iter().filter(|o| o.0 != '-').count();
        let range = |s: usize, l: usize| {
            let s = if l == 0 { s - 1 } else { s };
            if l == 1 {
                format!("{s}")
            } else {
                format!("{s},{l}")
            }
        };
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            range(a0, a_len),
            range(b0, b_len)
        ));
        for (tag, line) in &ops[start..end] {
            out.push(*tag);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
impl GitRepo {
    /// [`Self::find`] in a repository that can be read.
    pub fn resolve(&self, rev: &str) -> Option<Oid> {
        self.find(rev).unwrap()
    }
}

/// Breadth-first reachable object closure check helper for tests.
#[cfg(test)]
pub(crate) fn reachable_count(g: &GitRepo, tip: &Oid) -> usize {
    let mut q = std::collections::VecDeque::from([*tip]);
    let mut seen = HashSet::new();
    while let Some(o) = q.pop_front() {
        if !seen.insert(o) {
            continue;
        }
        if let Ok(c) = g.commit(&o) {
            q.extend(c.parents);
        }
    }
    seen.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_have_git_shape() {
        let h = hunks("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!(h, "@@ -1,3 +1,4 @@\n a\n-b\n+B\n c\n+d\n");
        assert_eq!(hunks("", "x\n"), "@@ -0,0 +1 @@\n+x\n");
    }

    fn scratch(name: &str) -> PathBuf {
        let name = format!("arks-forge-git-{name}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn bare_repo_roundtrip_and_merge() {
        let root = scratch("roundtrip");
        let dir = init_bare(&root, "o", "r", "main").unwrap();
        assert_eq!(repo_dir(&root, "o", "r"), Some(dir.clone()));
        let mut g = GitRepo::open(&dir).unwrap();
        let c1 = g
            .commit_files(
                "main",
                &[("README.md".into(), b"hi\n".to_vec())],
                "init",
                "u",
                1,
            )
            .unwrap();
        let c2 = g.commit_files("topic", &[], "noop", "u", 2).unwrap();
        assert_eq!(g.resolve("main"), Some(c1));
        assert!(g.is_ancestor(&c2, &c2).unwrap() && g.resolve("topic") == Some(c2));
        g.set_branch("topic", &c1).unwrap();
        let c3 = g
            .commit_files(
                "topic",
                &[("src/a.rs".into(), b"fn a() {}\n".to_vec())],
                "a",
                "u",
                3,
            )
            .unwrap();
        assert!(g.is_ancestor(&c1, &c3).unwrap());
        assert_eq!(reachable_count(&g, &c3), 2);
        let f = g.flatten(&c3).unwrap();
        assert!(f.contains_key("src/a.rs"));
        let (mode, _) = g.lookup(&c3, "src").unwrap().unwrap();
        assert_eq!(mode, TreeMode::Tree);
        let base = g.flatten(&c1).unwrap();
        let merged = merge_flat(&base, &base, &f).unwrap();
        assert_eq!(merged, f);
        assert_eq!(g.merge_commits(&c1, &c3).unwrap().unwrap(), f);
        let file = ("other.txt".into(), b"o\n".to_vec());
        let c4 = g.commit_files("other", &[file], "o", "u", 4).unwrap();
        let stop = g.merge_commits(&c3, &c4).unwrap();
        assert_eq!(stop, Err(PathMergeStop::Unrelated));
        let diff = unified(&g, &changes(&base, &f)).unwrap();
        assert!(
            diff.contains("+++ b/src/a.rs\n@@ -0,0 +1 @@\n+fn a() {}\n"),
            "{diff}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_keeps_modes_links_and_submodules() {
        let root = scratch("modes");
        let dir = init_bare(&root, "o", "r", "main").unwrap();
        let mut g = GitRepo::open(&dir).unwrap();
        let blob = g.write_blob(b"run").unwrap();
        let sub = Oid::from_hex(&"1".repeat(40)).unwrap();
        let mut all = Flat::from([
            ("l".to_string(), (TreeMode::Symlink, blob)),
            ("run".to_string(), (TreeMode::Executable, blob)),
            ("sub".to_string(), (TreeMode::Gitlink, sub)),
        ]);
        let tree = g.write_flat(&all).unwrap();
        let start = g.write_commit(tree, vec![], "start", "u", 1).unwrap();
        let mut tips = Vec::new();
        for branch in ["main", "topic"] {
            g.set_branch(branch, &start).unwrap();
            let file = (branch.to_string(), b"run".to_vec());
            tips.push(g.commit_files(branch, &[file], branch, "u", 2).unwrap());
            all.insert(branch.to_string(), (TreeMode::File, blob));
        }
        assert_eq!(g.merge_commits(&tips[0], &tips[1]).unwrap(), Ok(all));
        let _ = fs::remove_dir_all(&root);
    }
}
