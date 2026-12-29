//! Diff core for the history / inspection commands: file pairs between
//! trees, the index and the work tree; the transformations git applies to
//! the diff queue (relative paths, `-R`, rename / copy detection, pickaxe,
//! `--diff-filter`, ordering); and every output format (see `emit`).
//!
//! Primary: <https://git-scm.com/docs/diff-options>,
//! <https://git-scm.com/docs/diff-format>, <https://git-scm.com/docs/gitdiffcore>.

pub mod combined;
pub mod emit;
pub mod emit_rd;
pub mod exit_status;
mod ignored;
pub mod options;
mod quote;
pub mod rename;
mod shortest;
pub mod similarity;
pub mod sources;
pub mod xdiff;

use crate::cmd::bre::Bre;
use crate::error::{CliError, CliResult};
use arks_object::{RawObject, Tree, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use options::{DiffOptions, Pickaxe};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

pub const MODE_TREE: u32 = 0o040000;
pub const MODE_LINK: u32 = 0o120000;
pub const MODE_GITLINK: u32 = 0o160000;

pub fn tree_mode(m: TreeMode) -> u32 {
    match m {
        TreeMode::Tree => MODE_TREE,
        TreeMode::Executable => 0o100755,
        TreeMode::Symlink => MODE_LINK,
        TreeMode::Gitlink => MODE_GITLINK,
        TreeMode::File => 0o100644,
    }
}

/// One side of a file pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Side {
    pub path: String,
    pub mode: u32,
    /// `None`: work-tree content that was not hashed (shown as zeros).
    pub oid: Option<Oid>,
    /// Read the content from this work-tree file.
    pub work: Option<PathBuf>,
}

impl Side {
    pub fn blob(path: &str, mode: u32, oid: Oid) -> Self {
        Self {
            path: path.to_string(),
            mode,
            oid: Some(oid),
            work: None,
        }
    }

    pub fn is_tree(&self) -> bool {
        self.mode == MODE_TREE
    }
}

/// One entry of the diff queue.
#[derive(Clone, Debug)]
pub struct Pair {
    pub old: Option<Side>,
    pub new: Option<Side>,
    /// `R` / `C` after rename detection, else derived.
    pub status: Option<char>,
    /// Similarity (renames / copies) on the 0..=60000 scale.
    pub score: u32,
    /// Unmerged path (diff-files / diff against the index).
    pub unmerged: bool,
}

impl Pair {
    pub fn new(old: Option<Side>, new: Option<Side>) -> Self {
        Self {
            old,
            new,
            status: None,
            score: 0,
            unmerged: false,
        }
    }

    pub fn status(&self) -> char {
        if self.unmerged {
            return 'U';
        }
        if let Some(s) = self.status {
            return s;
        }
        match (&self.old, &self.new) {
            (None, _) => 'A',
            (_, None) => 'D',
            (Some(a), Some(b)) if a.mode & 0o170000 != b.mode & 0o170000 => 'T',
            _ => 'M',
        }
    }

    /// Path shown for single-name formats (the new side's, else the old).
    pub fn path(&self) -> &str {
        self.new
            .as_ref()
            .or(self.old.as_ref())
            .map(|s| s.path.as_str())
            .unwrap_or("")
    }

    pub fn old_path(&self) -> &str {
        self.old
            .as_ref()
            .or(self.new.as_ref())
            .map(|s| s.path.as_str())
            .unwrap_or("")
    }

    pub fn is_rename_or_copy(&self) -> bool {
        matches!(self.status, Some('R') | Some('C'))
    }
}

/// Cache key of one side's bytes: its object id or its worktree path.
type BlobKey = (Option<Oid>, Option<PathBuf>);

/// Zero-copy shared handle to a side's bytes, holding an ODB `Arc<RawObject>` directly
/// when backed by the object store or an `Rc<Vec<u8>>` for worktree / seeded content.
#[derive(Clone)]
pub enum SharedBytes {
    Empty,
    Object(Arc<RawObject>),
    Owned(Rc<Vec<u8>>),
}

impl Deref for SharedBytes {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            Self::Empty => &[],
            Self::Object(obj) => &obj.payload,
            Self::Owned(buf) => buf,
        }
    }
}

impl AsRef<[u8]> for SharedBytes {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self
    }
}

/// Normalize Windows `\\?\` / `\\?\UNC\` verbatim prefixes and ASCII drive-letter
/// casing in a string representation so prefix comparisons remain deterministic.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn strip_windows_verbatim_str(s: &str) -> String {
    let unc = |prefix: &str| prefix.eq_ignore_ascii_case(r"\\?\UNC\");
    let mut stripped = if s.get(..8).is_some_and(unc) {
        format!(r"\\{}", &s[8..])
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    };
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_lowercase() && bytes[1] == b':' {
        let drive = char::from(bytes[0].to_ascii_uppercase());
        stripped.replace_range(0..1, &drive.to_string());
    }
    stripped
}

/// Strip Windows `\\?\` / `\\?\UNC\` verbatim prefixes so canonicalized paths
/// compare cleanly with `std::env::current_dir()` or `GIT_WORK_TREE`.
pub(crate) fn strip_verbatim(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = p.to_str() {
            return PathBuf::from(strip_windows_verbatim_str(s));
        }
    }
    p
}

/// Canonicalize `p` (falling back to `p` itself if it does not exist) and strip
/// any Windows verbatim `\\?\` prefix for reliable `strip_prefix` / equality checks.
pub(crate) fn normalize_for_prefix(p: &Path) -> PathBuf {
    strip_verbatim(std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

pub(crate) fn relative_work_path(p: &Path, work: &Path) -> Option<String> {
    if let Ok(r) = p.strip_prefix(work) {
        return Some(r.to_string_lossy().replace('\\', "/"));
    }
    let p_sv = strip_verbatim(p.to_path_buf());
    let w_sv = strip_verbatim(work.to_path_buf());
    if let Ok(r) = p_sv.strip_prefix(&w_sv) {
        return Some(r.to_string_lossy().replace('\\', "/"));
    }
    let p_can = normalize_for_prefix(p);
    let w_can = normalize_for_prefix(work);
    p_can
        .strip_prefix(&w_can)
        .ok()
        .map(|r| r.to_string_lossy().replace('\\', "/"))
}

/// Blob content and object-name cache for one diff run.
pub struct Content<'r> {
    pub repo: &'r Repository,
    data: RefCell<HashMap<BlobKey, Rc<Vec<u8>>>>,
    shared_objects: RefCell<HashMap<Oid, Arc<RawObject>>>,
    abbrevs: RefCell<HashMap<(Oid, usize), String>>,
    work_ctx: RefCell<Option<Option<(PathBuf, crate::cmd::attr::EolConfig)>>>,
    index_oids: RefCell<Option<HashMap<String, Oid>>>,
    diff_drivers: RefCell<HashMap<String, DiffDriver>>,
}

/// What the `diff` attribute of gitattributes(5) says about a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffDriver {
    /// Unspecified: binary content is detected from the bytes.
    Default,
    /// `-diff` (also the `binary` macro) or a driver with
    /// `diff.<name>.binary`: never shown as text.
    Binary,
    /// `diff`: always shown as text.
    Text,
    /// `diff=<name>` with `diff.<name>.textconv`: the command line.
    Textconv(String),
}

/// The content of the work-tree file at `file`. A file that is gone since has none. One that
/// cannot be read ends the command: an empty side would be a patch that deletes its lines.
fn read_side(file: &Path, name: &str) -> CliResult<Vec<u8>> {
    std::fs::read(file).or_else(|e| {
        if e.kind() == std::io::ErrorKind::NotFound || file.is_dir() {
            return Ok(Vec::new());
        }
        eprintln!(
            "error: open(\"{name}\"): {}",
            crate::cmd::mail::plain_io(&e)
        );
        Err(CliError::fatal(format!("cannot hash {name}")))
    })
}

impl<'r> Content<'r> {
    /// The diff driver gitattributes selects for `path` (cached).
    pub(crate) fn diff_driver(&self, path: &str) -> DiffDriver {
        if let Some(d) = self.diff_drivers.borrow().get(path) {
            return d.clone();
        }
        use crate::cmd::attr::AttrValue;
        // Without a work tree there are `info/attributes` and `core.attributesFile`.
        let (work, common) = (self.repo.work_tree(), self.repo.common_dir());
        let in_work = |name: &str| std::fs::read_to_string(work?.join(name)).ok();
        let top = work.unwrap_or(common);
        let attrs =
            crate::cmd::attr::Attributes::load_with(top, common, path, &in_work).for_path(path);
        let driver = match attrs.get("diff") {
            Some(AttrValue::Unset) => DiffDriver::Binary,
            Some(AttrValue::Set) => DiffDriver::Text,
            Some(AttrValue::Value(name)) => {
                let cfg = arks_config::ConfigSet::load(Some(common));
                match cfg
                    .get(&format!("diff.{name}.textconv"))
                    .filter(|c| !c.trim().is_empty())
                {
                    Some(cmd) => DiffDriver::Textconv(cmd),
                    None if cfg.get_bool(&format!("diff.{name}.binary")) == Some(true) => {
                        DiffDriver::Binary
                    }
                    None => DiffDriver::Default,
                }
            }
            _ => DiffDriver::Default,
        };
        self.diff_drivers
            .borrow_mut()
            .insert(path.to_string(), driver.clone());
        driver
    }

    /// Whether `path` is shown as binary: its attributes decide, else the content.
    pub(crate) fn is_binary(&self, path: &str, contents: &[&[u8]]) -> bool {
        match self.diff_driver(path) {
            DiffDriver::Binary => true,
            DiffDriver::Text => false,
            _ => contents.iter().any(|content| xdiff::is_binary(content)),
        }
    }

    /// `bytes` run through a textconv command: the content is written to a
    /// temporary file whose name is appended to the command line, and the
    /// command's standard output is the text to diff.
    pub(crate) fn textconv(&self, command: &str, bytes: &[u8]) -> CliResult<Vec<u8>> {
        let dir = self.repo.git_dir();
        let pid = std::process::id();
        let mut n = 0u32;
        let tmp = loop {
            let t = dir.join(format!("arks-textconv-{pid}-{n}"));
            if std::fs::symlink_metadata(&t).is_err() {
                break t;
            }
            n += 1;
        };
        std::fs::write(&tmp, bytes)?;
        let out = crate::cmd::hooks::shell_command()
            .arg("-c")
            .arg(format!("{command} \"$@\""))
            .arg(command)
            .arg(crate::cmd::hooks::shell_path_arg(&tmp))
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .output();
        let _ = std::fs::remove_file(&tmp);
        match out {
            Ok(o) if o.status.success() => Ok(o.stdout),
            _ => Err(CliError::fatal(format!(
                "unable to read files to diff: textconv '{command}' failed"
            ))),
        }
    }

    pub fn new(repo: &'r Repository) -> Self {
        Self {
            repo,
            data: RefCell::new(HashMap::new()),
            shared_objects: RefCell::new(HashMap::new()),
            abbrevs: RefCell::new(HashMap::new()),
            work_ctx: RefCell::new(None),
            index_oids: RefCell::new(None),
            diff_drivers: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn work_ctx(&self) -> Option<(PathBuf, crate::cmd::attr::EolConfig)> {
        let mut slot = self.work_ctx.borrow_mut();
        if let Some(cached) = slot.as_ref() {
            return cached.clone();
        }
        let computed = crate::util::work_tree(self.repo).ok().map(|work| {
            (
                work,
                crate::cmd::attr::EolConfig::load(self.repo.common_dir()),
            )
        });
        *slot = Some(computed.clone());
        computed
    }

    fn index_oid_for(&self, rel: &str) -> Option<Oid> {
        let mut slot = self.index_oids.borrow_mut();
        let map = slot.get_or_insert_with(|| {
            crate::util::read_index(self.repo)
                .map(|idx| {
                    idx.entries
                        .into_iter()
                        .filter(|e| e.stage() == 0)
                        .map(|e| (e.path, e.oid))
                        .collect()
                })
                .unwrap_or_default()
        });
        map.get(rel).copied()
    }

    fn worktree_bytes(&self, p: &Path, mode: u32, fallback_path: &str) -> CliResult<Vec<u8>> {
        if mode == MODE_LINK {
            if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
                return Ok(crate::cmd::shared::read_link_git_bytes(p).unwrap_or_default());
            }
            return read_side(p, fallback_path);
        }
        if mode == MODE_GITLINK {
            return Ok(Vec::new());
        }
        let raw = read_side(p, fallback_path)?;
        // Nothing to convert: no CRLF and no expanded `ident` keyword.
        if !raw.windows(2).any(|w| w == b"\r\n") && !raw.windows(4).any(|w| w == b"$Id:") {
            return Ok(raw);
        }
        let Some((work, eol_cfg)) = self.work_ctx() else {
            return Ok(raw);
        };
        let rel_owned = relative_work_path(p, &work);
        let rel = rel_owned.as_deref().unwrap_or(fallback_path);
        let entry_oid = self.index_oid_for(rel);
        Ok(eol_cfg
            .normalize_checkin_for_entry(self.repo, &work, rel, entry_oid.as_ref(), &raw)
            .into_owned())
    }

    /// Zero-clone bytes of one side (symlinks: the link target). Holds `Arc<RawObject>`
    /// directly in the cache for object-store blobs without deep-cloning payloads.
    pub fn bytes_shared(&self, s: &Side) -> CliResult<SharedBytes> {
        let key = (s.oid, s.work.clone());
        if let Some(v) = self.data.borrow().get(&key) {
            return Ok(SharedBytes::Owned(Rc::clone(v)));
        }
        if s.mode == MODE_GITLINK {
            return Ok(SharedBytes::Owned(self.bytes(s)?));
        }
        match (&s.work, &s.oid) {
            (None, Some(o)) => {
                if let Some(obj) = self.shared_objects.borrow().get(o) {
                    return Ok(SharedBytes::Object(Arc::clone(obj)));
                }
                let obj = self.repo.store().get_shared(o)?;
                self.shared_objects
                    .borrow_mut()
                    .insert(*o, Arc::clone(&obj));
                Ok(SharedBytes::Object(obj))
            }
            (None, None) => Ok(SharedBytes::Empty),
            (Some(_), _) => Ok(SharedBytes::Owned(self.bytes(s)?)),
        }
    }

    /// Bytes of one side (symlinks: the link target).
    pub fn bytes(&self, s: &Side) -> CliResult<Rc<Vec<u8>>> {
        let key = (s.oid, s.work.clone());
        if let Some(v) = self.data.borrow().get(&key) {
            return Ok(Rc::clone(v));
        }
        let v = if s.mode == MODE_GITLINK {
            let oid_hex = s.oid.map(|o| o.to_hex()).unwrap_or_default();
            let dirty = if s.work.is_some() { "-dirty" } else { "" };
            format!("Subproject commit {oid_hex}{dirty}\n").into_bytes()
        } else {
            match (&s.work, &s.oid) {
                (Some(p), _) => self.worktree_bytes(p, s.mode, &s.path)?,
                (None, Some(o)) => {
                    if let Some(cached) = self.shared_objects.borrow().get(o) {
                        cached.payload.clone()
                    } else {
                        let obj = self.repo.store().get_shared(o)?;
                        match Arc::try_unwrap(obj) {
                            Ok(raw) => raw.payload,
                            Err(shared) => {
                                let bytes = shared.payload.clone();
                                self.shared_objects.borrow_mut().insert(*o, shared);
                                bytes
                            }
                        }
                    }
                }
                (None, None) => Vec::new(),
            }
        };
        let v = Rc::new(v);
        self.data.borrow_mut().insert(key, Rc::clone(&v));
        Ok(v)
    }

    /// Provide the bytes of an object that is not in the repository
    /// (`log --remerge-diff` merge results).
    pub fn seed(&self, oid: Oid, bytes: Vec<u8>) {
        self.data
            .borrow_mut()
            .insert((Some(oid), None), Rc::new(bytes));
    }

    /// Object id of a side, hashing work-tree content when needed.
    pub fn oid(&self, s: &Side) -> CliResult<Oid> {
        if let Some(o) = s.oid {
            return Ok(o);
        }
        let b = self.bytes_shared(s)?;
        let digest = arks_hash::hash_object(self.repo.object_format(), "blob", &b)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        Ok(Oid::from_bytes(self.repo.oid_kind(), digest.as_bytes())?)
    }

    pub fn abbrev(&self, oid: &Oid, min: usize) -> String {
        if min >= oid.to_hex().len() {
            return oid.to_hex();
        }
        if let Some(s) = self.abbrevs.borrow().get(&(*oid, min)) {
            return s.clone();
        }
        // An object not in the repository (work-tree content) cannot
        // collide with a longer prefix of an existing object's name.
        let s = if self.repo.store().exists(oid).unwrap_or(false) {
            crate::cmd::shared::abbrev_hex(self.repo, oid, min)
        } else {
            oid.to_hex()[..min.max(4)].to_string()
        };
        self.abbrevs.borrow_mut().insert((*oid, min), s.clone());
        s
    }

    pub fn zero_hex(&self) -> String {
        "0".repeat(self.repo.oid_kind().hex_len())
    }

    /// A side holding in-memory `bytes` under `path` (no object name; raw
    /// output shows zeros), such as `range-diff`'s patch texts.
    pub fn virtual_side(&self, path: &str, bytes: Vec<u8>) -> Side {
        let mut data = self.data.borrow_mut();
        // A key no work-tree path can take.
        let key = PathBuf::from(format!("\0virtual/{}/{path}", data.len()));
        data.insert((None, Some(key.clone())), Rc::new(bytes));
        Side {
            path: path.to_string(),
            mode: 0o100644,
            oid: None,
            work: Some(key),
        }
    }
}

/// Entries of one tree level: name -> (mode, oid).
pub fn tree_level(
    repo: &Repository,
    tree: Option<&Oid>,
) -> CliResult<BTreeMap<String, (u32, Oid)>> {
    let mut out = BTreeMap::new();
    if let Some(t) = tree {
        let obj = repo.store().get_shared(t)?;
        for e in Tree::decode(&obj.payload, repo.oid_kind())?.entries {
            out.insert(e.name.clone(), (tree_mode(e.mode), e.oid));
        }
    }
    Ok(out)
}

/// Every non-tree entry under `tree`: path -> (mode, oid).
pub fn flat_tree(repo: &Repository, tree: &Oid) -> CliResult<BTreeMap<String, (u32, Oid)>> {
    fn walk(
        repo: &Repository,
        tree: &Oid,
        prefix: &str,
        out: &mut BTreeMap<String, (u32, Oid)>,
    ) -> CliResult<()> {
        for (name, (mode, oid)) in tree_level(repo, Some(tree))? {
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if mode == MODE_TREE {
                walk(repo, &oid, &path, out)?;
            } else {
                out.insert(path, (mode, oid));
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(repo, tree, "", &mut out)?;
    Ok(out)
}

/// Pathspec filter as used by the diff machinery (prefix / glob match;
/// a directory spec also keeps the tree entry itself).
pub fn spec_match(path: &str, specs: &[String]) -> bool {
    crate::cmd::log_format::path_in_specs(path, specs)
}

/// Can a tree at `dir` contain a path the specs select?
fn spec_may_descend(dir: &str, specs: &[String]) -> bool {
    specs.is_empty()
        || specs.iter().any(|s| {
            s.is_empty()
                || spec_match(dir, std::slice::from_ref(s))
                || s.starts_with(&format!("{dir}/"))
                || s.contains(['*', '?', '['])
        })
}

/// Tree-to-tree pairs (git `diff_tree`): with `recursive`, changed
/// subtrees are entered (`show_trees` also lists the trees themselves).
pub fn tree_pairs(
    repo: &Repository,
    a: Option<&Oid>,
    b: Option<&Oid>,
    recursive: bool,
    show_trees: bool,
    specs: &[String],
) -> CliResult<Vec<Pair>> {
    let mut out = Vec::new();
    tree_pairs_into(repo, a, b, "", recursive, show_trees, specs, &mut out)?;
    Ok(out)
}

#[inline]
fn cmp_tree_key(a_name: &[u8], a_tree: bool, b_name: &[u8], b_tree: bool) -> std::cmp::Ordering {
    let common = a_name.len().min(b_name.len());
    match a_name[..common].cmp(&b_name[..common]) {
        std::cmp::Ordering::Equal => {
            let ca = a_name
                .get(common)
                .copied()
                .or_else(|| a_tree.then_some(b'/'));
            let cb = b_name
                .get(common)
                .copied()
                .or_else(|| b_tree.then_some(b'/'));
            ca.cmp(&cb)
        }
        other => other,
    }
}

#[derive(Clone, Copy)]
struct RawTreeEntry<'a> {
    mode: u32,
    name: &'a [u8],
    oid_bytes: &'a [u8],
}

/// Zero-allocation cursor scanning raw Git tree bytes (`<mode> SP <name> NUL <raw-oid>`).
struct RawTreeCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    oid_len: usize,
}

#[inline]
fn parse_raw_tree_mode(bytes: &[u8]) -> CliResult<u32> {
    match bytes {
        b"100644" | b"644" => Ok(0o100644),
        b"100755" | b"755" => Ok(0o100755),
        b"120000" => Ok(MODE_LINK),
        b"40000" | b"040000" => Ok(MODE_TREE),
        b"160000" => Ok(MODE_GITLINK),
        other => {
            let s = std::str::from_utf8(other)
                .map_err(|_| arks_object::ObjectError::BadTreeEntry("mode utf-8".into()))?;
            Ok(tree_mode(TreeMode::parse(s)?))
        }
    }
}

impl<'a> RawTreeCursor<'a> {
    #[inline]
    fn new(bytes: &'a [u8], oid_kind: arks_oid::OidKind) -> Self {
        Self {
            bytes,
            pos: 0,
            oid_len: oid_kind.digest_len(),
        }
    }

    #[inline]
    fn next_entry(&mut self) -> CliResult<Option<RawTreeEntry<'a>>> {
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let rest = &self.bytes[self.pos..];
        let sp = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or_else(|| arks_object::ObjectError::BadTreeEntry("truncated mode".into()))?;
        let mode = parse_raw_tree_mode(&rest[..sp])?;
        let after_sp = &rest[sp + 1..];
        let nul = after_sp
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| arks_object::ObjectError::BadTreeEntry("truncated name".into()))?;
        if nul == 0 {
            return Err(arks_object::ObjectError::BadTreeEntry("empty name".into()).into());
        }
        let name = &after_sp[..nul];
        let oid_start = self.pos + sp + 1 + nul + 1;
        let oid_end = oid_start + self.oid_len;
        if oid_end > self.bytes.len() {
            return Err(arks_object::ObjectError::BadTreeEntry("truncated oid".into()).into());
        }
        let oid_bytes = &self.bytes[oid_start..oid_end];
        self.pos = oid_end;
        Ok(Some(RawTreeEntry {
            mode,
            name,
            oid_bytes,
        }))
    }
}

#[allow(clippy::too_many_arguments)]
fn tree_pairs_into(
    repo: &Repository,
    a: Option<&Oid>,
    b: Option<&Oid>,
    prefix: &str,
    recursive: bool,
    show_trees: bool,
    specs: &[String],
    out: &mut Vec<Pair>,
) -> CliResult<()> {
    if a == b {
        return Ok(());
    }
    let oid_kind = repo.oid_kind();
    let obj_a = match a {
        Some(t) => Some(repo.store().get_shared(t)?),
        None => None,
    };
    let obj_b = match b {
        Some(t) => Some(repo.store().get_shared(t)?),
        None => None,
    };
    let bytes_a: &[u8] = obj_a.as_deref().map_or(&[], |o| o.payload.as_slice());
    let bytes_b: &[u8] = obj_b.as_deref().map_or(&[], |o| o.payload.as_slice());
    let mut ca = RawTreeCursor::new(bytes_a, oid_kind);
    let mut cb = RawTreeCursor::new(bytes_b, oid_kind);
    let mut cur_a = ca.next_entry()?;
    let mut cur_b = cb.next_entry()?;

    while cur_a.is_some() || cur_b.is_some() {
        let (name_bytes, x, y) = match (cur_a, cur_b) {
            (Some(ea), Some(eb)) => {
                if ea.name == eb.name && (ea.mode == MODE_TREE) == (eb.mode == MODE_TREE) {
                    cur_a = ca.next_entry()?;
                    cur_b = cb.next_entry()?;
                    if ea.mode == eb.mode && ea.oid_bytes == eb.oid_bytes {
                        continue;
                    }
                    let oa = Oid::from_bytes(oid_kind, ea.oid_bytes)?;
                    let ob = Oid::from_bytes(oid_kind, eb.oid_bytes)?;
                    (ea.name, Some((ea.mode, oa)), Some((eb.mode, ob)))
                } else {
                    match cmp_tree_key(ea.name, ea.mode == MODE_TREE, eb.name, eb.mode == MODE_TREE)
                    {
                        std::cmp::Ordering::Less => {
                            cur_a = ca.next_entry()?;
                            let oa = Oid::from_bytes(oid_kind, ea.oid_bytes)?;
                            (ea.name, Some((ea.mode, oa)), None)
                        }
                        std::cmp::Ordering::Greater => {
                            cur_b = cb.next_entry()?;
                            let ob = Oid::from_bytes(oid_kind, eb.oid_bytes)?;
                            (eb.name, None, Some((eb.mode, ob)))
                        }
                        std::cmp::Ordering::Equal => {
                            cur_a = ca.next_entry()?;
                            cur_b = cb.next_entry()?;
                            let oa = Oid::from_bytes(oid_kind, ea.oid_bytes)?;
                            let ob = Oid::from_bytes(oid_kind, eb.oid_bytes)?;
                            (ea.name, Some((ea.mode, oa)), Some((eb.mode, ob)))
                        }
                    }
                }
            }
            (Some(ea), None) => {
                cur_a = ca.next_entry()?;
                let oa = Oid::from_bytes(oid_kind, ea.oid_bytes)?;
                (ea.name, Some((ea.mode, oa)), None)
            }
            (None, Some(eb)) => {
                cur_b = cb.next_entry()?;
                let ob = Oid::from_bytes(oid_kind, eb.oid_bytes)?;
                (eb.name, None, Some((eb.mode, ob)))
            }
            (None, None) => break,
        };

        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| crate::error::CliError::Msg("non-utf8 tree entry name".into()))?;
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let side = |e: Option<(u32, Oid)>| e.map(|(m, o)| Side::blob(&path, m, o));
        let is_tree = |e: Option<(u32, Oid)>| e.is_some_and(|e| e.0 == MODE_TREE);
        if recursive && (is_tree(x) || is_tree(y)) {
            if !spec_may_descend(&path, specs) {
                continue;
            }
            if show_trees && is_tree(x) && is_tree(y) && spec_match(&path, specs) {
                out.push(Pair::new(side(x), side(y)));
            }
            let sub = |e: Option<(u32, Oid)>| e.filter(|e| e.0 == MODE_TREE).map(|e| e.1);
            if !is_tree(x) && x.is_some() && spec_match(&path, specs) {
                out.push(Pair::new(side(x), None));
            }
            if show_trees && (is_tree(x) != is_tree(y)) && spec_match(&path, specs) {
                if is_tree(x) {
                    out.push(Pair::new(side(x), None));
                } else if is_tree(y) {
                    out.push(Pair::new(None, side(y)));
                }
            }
            tree_pairs_into(
                repo,
                sub(x).as_ref(),
                sub(y).as_ref(),
                &path,
                recursive,
                show_trees,
                specs,
                out,
            )?;
            if !is_tree(y) && y.is_some() && spec_match(&path, specs) {
                out.push(Pair::new(None, side(y)));
            }
            continue;
        }
        if !spec_match(&path, specs) && !(is_tree(x) || is_tree(y)) {
            continue;
        }
        if (is_tree(x) || is_tree(y)) && !spec_may_descend(&path, specs) {
            continue;
        }
        if x.is_some() && y.is_some() && is_tree(x) != is_tree(y) {
            out.push(Pair::new(side(x), None));
            out.push(Pair::new(None, side(y)));
        } else {
            out.push(Pair::new(side(x), side(y)));
        }
    }
    Ok(())
}

/// Pairs between two flat path maps (index, tree or work tree sides).
pub fn flat_pairs(a: &BTreeMap<String, Side>, b: &BTreeMap<String, Side>) -> Vec<Pair> {
    let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut out = Vec::new();
    for k in keys {
        let (x, y) = (a.get(k), b.get(k));
        let same = match (x, y) {
            (Some(x), Some(y)) => {
                x.mode == y.mode
                    && x.oid.is_some()
                    && x.oid == y.oid
                    && !(x.mode == MODE_GITLINK && x.work.is_some() != y.work.is_some())
            }
            _ => false,
        };
        if !same {
            out.push(Pair::new(x.cloned(), y.cloned()));
        }
    }
    out
}

/// Rewrite pair paths for `--relative[=<prefix>]`: pairs outside the
/// prefix are dropped, the prefix is stripped from the rest.
pub fn apply_relative(pairs: &mut Vec<Pair>, prefix: &str) {
    if prefix.is_empty() {
        return;
    }
    let p = if prefix.ends_with('/') {
        prefix.to_string()
    } else {
        format!("{prefix}/")
    };
    pairs.retain(|x| {
        x.old.as_ref().is_none_or(|s| s.path.starts_with(&p))
            && x.new.as_ref().is_none_or(|s| s.path.starts_with(&p))
    });
    for x in pairs.iter_mut() {
        for s in [&mut x.old, &mut x.new].into_iter().flatten() {
            s.path = s.path[p.len()..].to_string();
        }
    }
}

/// `-R`: swap both sides of every pair.
pub fn apply_reverse(pairs: &mut [Pair]) {
    for x in pairs.iter_mut() {
        std::mem::swap(&mut x.old, &mut x.new);
    }
}

fn count_matches(hay: &[u8], needle: &[u8], re: Option<&Bre>) -> usize {
    match re {
        Some(r) => {
            let mut n = 0;
            let mut from = 0;
            while from <= hay.len() {
                match r.find_from(hay, from) {
                    Some((s, e)) => {
                        n += 1;
                        from = if e > s { e } else { e + 1 };
                    }
                    None => break,
                }
            }
            n
        }
        None => {
            if needle.is_empty() {
                return 0;
            }
            let mut n = 0;
            let mut i = 0;
            while i + needle.len() <= hay.len() {
                if &hay[i..i + needle.len()] == needle {
                    n += 1;
                    i += needle.len();
                } else {
                    i += 1;
                }
            }
            n
        }
    }
}

/// Does this pair satisfy the pickaxe (`-S` / `-G`) or `--find-object`?
pub fn pickaxe_hit(c: &Content<'_>, o: &DiffOptions, p: &Pair) -> CliResult<bool> {
    if let Some(obj) = &o.find_object {
        let want = crate::cmd::shared::resolve_rev(c.repo, obj)
            .map_err(|_| CliError::fatal(format!("unable to resolve '{obj}'")))?;
        let has = |s: &Option<Side>| s.as_ref().and_then(|s| s.oid) == Some(want);
        if has(&p.old) == has(&p.new) {
            return Ok(false);
        }
        if o.pickaxe.is_none() {
            return Ok(true);
        }
    }
    let Some(px) = &o.pickaxe else {
        return Ok(true);
    };
    let blob = |s: &Option<Side>| -> CliResult<SharedBytes> {
        Ok(match s {
            Some(s) if !s.is_tree() => c.bytes_shared(s)?,
            _ => SharedBytes::Empty,
        })
    };
    let (a, b) = (blob(&p.old)?, blob(&p.new)?);
    if !o.text && matches!(px, Pickaxe::Grep(_)) && c.is_binary(p.path(), &[&a, &b]) {
        return Ok(false);
    }
    match px {
        Pickaxe::Count(s) => {
            let re = o.pickaxe_regex.then(|| Bre::with_mode(s, false, true));
            Ok(count_matches(&a, s.as_bytes(), re.as_ref())
                != count_matches(&b, s.as_bytes(), re.as_ref()))
        }
        Pickaxe::Grep(r) => {
            let re = Bre::with_mode(r, false, true);
            let al = xdiff::split_lines(&a);
            let bl = xdiff::split_lines(&b);
            let ops = xdiff::diff_lines(&al, &bl, &Default::default());
            let (mut ai, mut bi) = (0, 0);
            for op in ops {
                let line: Option<&[u8]> = match op {
                    xdiff::Op::Eq => {
                        ai += 1;
                        bi += 1;
                        None
                    }
                    xdiff::Op::Del => {
                        ai += 1;
                        Some(al[ai - 1])
                    }
                    xdiff::Op::Ins => {
                        bi += 1;
                        Some(bl[bi - 1])
                    }
                };
                if let Some(l) = line
                    && re.is_match(l.strip_suffix(b"\n").unwrap_or(l))
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

/// git `--diff-filter`: upper case selects, lower case excludes; `*`
/// selects all when any pair matched.
pub fn filter_passes(st: char, filter: &str) -> bool {
    let includes: Vec<char> = filter.chars().filter(|c| c.is_ascii_uppercase()).collect();
    let excluded = filter.contains(st.to_ascii_lowercase());
    (includes.is_empty() || includes.contains(&st)) && !excluded
}

/// Order the queue by an orderfile (`-O`): patterns in file order, each
/// path placed at its first matching pattern; unmatched paths last.
fn apply_orderfile(pairs: &mut [Pair], file: &str) -> CliResult<()> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| CliError::fatal(format!("failed to read orderfile '{file}': {e}")))?;
    let pats: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let rank = |path: &str| -> usize {
        for (i, p) in pats.iter().enumerate() {
            let pb = p.as_bytes();
            let mut cur = path;
            loop {
                if crate::cmd::branch_cmd::fnmatch(pb, cur.as_bytes()) {
                    return i;
                }
                match cur.rfind('/') {
                    Some(k) => cur = &cur[..k],
                    None => break,
                }
            }
        }
        pats.len()
    };
    pairs.sort_by_key(|p| rank(p.path()));
    Ok(())
}

/// Run the diffcore transformations on a queue (git `diffcore_std`).
pub fn transform(c: &Content<'_>, o: &DiffOptions, pairs: &mut Vec<Pair>) -> CliResult<()> {
    transform_with_sources(c, o, pairs, &[])
}

/// [`transform`] with the unmodified files for `--find-copies-harder`.
pub fn transform_with_sources(
    c: &Content<'_>,
    o: &DiffOptions,
    pairs: &mut Vec<Pair>,
    unchanged: &[Side],
) -> CliResult<()> {
    if let Some(r) = &o.relative {
        apply_relative(pairs, r);
    }
    if o.reverse {
        apply_reverse(pairs);
    }
    if o.detect != options::Detect::Off || o.break_rewrites.is_some() {
        rename::detect(c, o, pairs, unchanged, None)?;
    }
    if o.pickaxe.is_some() || o.find_object.is_some() {
        let mut keep = Vec::with_capacity(pairs.len());
        for p in pairs.iter() {
            keep.push(pickaxe_hit(c, o, p)?);
        }
        if o.pickaxe_all {
            if !keep.iter().any(|k| *k) {
                pairs.clear();
            }
        } else {
            let mut it = keep.into_iter();
            pairs.retain(|_| it.next().unwrap_or(false));
        }
    }
    if let Some(f) = &o.diff_filter {
        if f.contains('*') {
            let any = pairs
                .iter()
                .any(|p| filter_passes(p.status(), &f.replace('*', "")));
            if !any {
                pairs.clear();
            }
        } else {
            pairs.retain(|p| filter_passes(p.status(), f));
        }
    }
    if let Some(f) = &o.orderfile {
        apply_orderfile(pairs, f)?;
    }
    if let Some(r) = &o.rotate_to {
        if let Some(i) = pairs.iter().position(|p| p.path() >= r.as_str()) {
            pairs.rotate_left(i);
        } else if !pairs.is_empty() {
            return Err(CliError::fatal(format!("No such path '{r}' in the diff")));
        }
    }
    if let Some(r) = &o.skip_to {
        if let Some(i) = pairs.iter().position(|p| p.path() >= r.as_str()) {
            pairs.drain(..i);
        } else if !pairs.is_empty() {
            return Err(CliError::fatal(format!("No such path '{r}' in the diff")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{ObjectKind, TreeEntry};
    use arks_store::ObjectFormat;
    use tempfile::TempDir;

    fn seed_repo(format: ObjectFormat) -> (TempDir, Repository) {
        let tmp = TempDir::new().unwrap();
        let git_dir = tmp.path().join(".git");
        std::fs::create_dir_all(git_dir.join("objects")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let cfg = match format {
            ObjectFormat::Sha1 => "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
            ObjectFormat::Sha256 => {
                "[core]\n\trepositoryformatversion = 1\n\tbare = false\n[extensions]\n\tobjectFormat = sha256\n"
            }
        };
        std::fs::write(git_dir.join("config"), cfg).unwrap();
        let repo = Repository::open(&git_dir).unwrap();
        (tmp, repo)
    }

    fn put_blob(repo: &mut Repository, data: &[u8]) -> Oid {
        let fmt = repo.object_format();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, data))
            .unwrap()
    }

    fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
        let fmt = repo.object_format();
        let bytes = Tree::new(entries).unwrap().encode().unwrap();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Tree, bytes))
            .unwrap()
    }

    /// Reference tree diff implemented via full `Tree::decode` to verify `RawTreeCursor`.
    #[allow(clippy::too_many_arguments)]
    fn ref_tree_pairs_decoded(
        repo: &Repository,
        a: Option<&Oid>,
        b: Option<&Oid>,
        prefix: &str,
        recursive: bool,
        show_trees: bool,
        specs: &[String],
        out: &mut Vec<Pair>,
    ) {
        if a == b {
            return;
        }
        let decode_entries = |t: Option<&Oid>| -> Vec<(u32, String, Oid)> {
            let Some(t) = t else {
                return Vec::new();
            };
            let obj = repo.get_object(t).unwrap();
            Tree::decode(&obj.payload, repo.oid_kind())
                .unwrap()
                .entries
                .into_iter()
                .map(|e| (tree_mode(e.mode), e.name, e.oid))
                .collect()
        };
        let va = decode_entries(a);
        let vb = decode_entries(b);
        let (mut ia, mut ib) = (0usize, 0usize);
        while ia < va.len() || ib < vb.len() {
            let (name, x, y) = match (va.get(ia), vb.get(ib)) {
                (Some((ma, na, oa)), Some((mb, nb, ob))) => {
                    match cmp_tree_key(
                        na.as_bytes(),
                        *ma == MODE_TREE,
                        nb.as_bytes(),
                        *mb == MODE_TREE,
                    ) {
                        std::cmp::Ordering::Less => {
                            ia += 1;
                            (na.as_str(), Some((*ma, *oa)), None)
                        }
                        std::cmp::Ordering::Greater => {
                            ib += 1;
                            (nb.as_str(), None, Some((*mb, *ob)))
                        }
                        std::cmp::Ordering::Equal => {
                            ia += 1;
                            ib += 1;
                            if ma == mb && oa == ob {
                                continue;
                            }
                            (na.as_str(), Some((*ma, *oa)), Some((*mb, *ob)))
                        }
                    }
                }
                (Some((ma, na, oa)), None) => {
                    ia += 1;
                    (na.as_str(), Some((*ma, *oa)), None)
                }
                (None, Some((mb, nb, ob))) => {
                    ib += 1;
                    (nb.as_str(), None, Some((*mb, *ob)))
                }
                (None, None) => break,
            };
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let side = |e: Option<(u32, Oid)>| e.map(|(m, o)| Side::blob(&path, m, o));
            let is_tree = |e: Option<(u32, Oid)>| e.is_some_and(|e| e.0 == MODE_TREE);
            if recursive && (is_tree(x) || is_tree(y)) {
                if !spec_may_descend(&path, specs) {
                    continue;
                }
                if show_trees && is_tree(x) && is_tree(y) && spec_match(&path, specs) {
                    out.push(Pair::new(side(x), side(y)));
                }
                let sub = |e: Option<(u32, Oid)>| e.filter(|e| e.0 == MODE_TREE).map(|e| e.1);
                if !is_tree(x) && x.is_some() && spec_match(&path, specs) {
                    out.push(Pair::new(side(x), None));
                }
                if show_trees && (is_tree(x) != is_tree(y)) && spec_match(&path, specs) {
                    if is_tree(x) {
                        out.push(Pair::new(side(x), None));
                    } else if is_tree(y) {
                        out.push(Pair::new(None, side(y)));
                    }
                }
                ref_tree_pairs_decoded(
                    repo,
                    sub(x).as_ref(),
                    sub(y).as_ref(),
                    &path,
                    recursive,
                    show_trees,
                    specs,
                    out,
                );
                if !is_tree(y) && y.is_some() && spec_match(&path, specs) {
                    out.push(Pair::new(None, side(y)));
                }
                continue;
            }
            if !spec_match(&path, specs) && !(is_tree(x) || is_tree(y)) {
                continue;
            }
            if (is_tree(x) || is_tree(y)) && !spec_may_descend(&path, specs) {
                continue;
            }
            if x.is_some() && y.is_some() && is_tree(x) != is_tree(y) {
                out.push(Pair::new(side(x), None));
                out.push(Pair::new(None, side(y)));
            } else {
                out.push(Pair::new(side(x), side(y)));
            }
        }
    }

    fn pair_summary(pairs: &[Pair]) -> Vec<(Option<Side>, Option<Side>)> {
        pairs
            .iter()
            .map(|p| (p.old.clone(), p.new.clone()))
            .collect()
    }

    #[test]
    fn raw_tree_cursor_matches_tree_decode_including_dir_slash_sort_order() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let (_tmp, mut repo) = seed_repo(format);
            let b1 = put_blob(&mut repo, b"hello\n");
            let b2 = put_blob(&mut repo, b"world\n");
            let b3 = put_blob(&mut repo, b"nested\n");
            let b4 = put_blob(&mut repo, b"nested-updated\n");

            // Unchanged subtree (must short-circuit cleanly)
            let same_sub = put_tree(
                &mut repo,
                vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "keep.txt".into(),
                    oid: b1,
                }],
            );
            // Subtree for `foo/` (sorts AFTER `foo-bar` because '-' (0x2d) < '/' (0x2f) < '0' (0x30))
            let foo_dir_b = put_tree(
                &mut repo,
                vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "inside.txt".into(),
                    oid: b3,
                }],
            );
            let sub_a = put_tree(
                &mut repo,
                vec![
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "a.txt".into(),
                        oid: b3,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "del.txt".into(),
                        oid: b1,
                    },
                ],
            );
            let sub_b = put_tree(
                &mut repo,
                vec![
                    TreeEntry {
                        mode: TreeMode::Executable,
                        name: "a.txt".into(),
                        oid: b4,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "add.txt".into(),
                        oid: b2,
                    },
                ],
            );

            // Tree A has file `foo`, file `foo-bar`, file `foo0`, unchanged `same/`, changed `sub/`.
            let tree_a = put_tree(
                &mut repo,
                vec![
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "foo".into(),
                        oid: b1,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "foo-bar".into(),
                        oid: b2,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "foo0".into(),
                        oid: b1,
                    },
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "same".into(),
                        oid: same_sub,
                    },
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "sub".into(),
                        oid: sub_a,
                    },
                ],
            );
            // Tree B replaces file `foo` with directory `foo/`, keeps `foo-bar`, changes mode of `foo0`,
            // keeps `same/`, updates `sub/`.
            let tree_b = put_tree(
                &mut repo,
                vec![
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "foo".into(),
                        oid: foo_dir_b,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "foo-bar".into(),
                        oid: b2,
                    },
                    TreeEntry {
                        mode: TreeMode::Executable,
                        name: "foo0".into(),
                        oid: b1,
                    },
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "same".into(),
                        oid: same_sub,
                    },
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "sub".into(),
                        oid: sub_b,
                    },
                ],
            );

            for (recursive, show_trees) in
                [(true, false), (true, true), (false, false), (false, true)]
            {
                let got = tree_pairs(
                    &repo,
                    Some(&tree_a),
                    Some(&tree_b),
                    recursive,
                    show_trees,
                    &[],
                )
                .unwrap();
                let mut expected = Vec::new();
                ref_tree_pairs_decoded(
                    &repo,
                    Some(&tree_a),
                    Some(&tree_b),
                    "",
                    recursive,
                    show_trees,
                    &[],
                    &mut expected,
                );
                assert_eq!(
                    pair_summary(&got),
                    pair_summary(&expected),
                    "format={format:?} recursive={recursive} show_trees={show_trees}"
                );
            }

            // Also verify Content::bytes and Content::bytes_shared return identical payloads.
            let content = Content::new(&repo);
            let side = Side::blob("foo", 0o100644, b1);
            let shared = content.bytes_shared(&side).unwrap();
            assert_eq!(&*shared, b"hello\n");
            let rc = content.bytes(&side).unwrap();
            assert_eq!(rc.as_slice(), b"hello\n");
        }
    }

    /// The eighth byte of each path is inside a letter.
    #[test]
    fn a_letter_of_several_bytes_at_the_eighth_byte() {
        for (path, expected) in [
            ("\\\\?\\C:\\\u{e9}", "C:\\\u{e9}"),
            ("\\\\?\\C:\\\u{d55c}\u{ae00}\\r", "C:\\\u{d55c}\u{ae00}\\r"),
            ("C:\\\u{d55c}\u{ae00}\\r", "C:\\\u{d55c}\u{ae00}\\r"),
            ("\\\\?\\UNC\\\u{e9}\\r", "\\\\\u{e9}\\r"),
        ] {
            assert_eq!(strip_windows_verbatim_str(path), expected);
        }
    }

    #[test]
    fn strip_windows_verbatim_normalizes_prefixes_and_drive_case() {
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\C:\repo\sub"),
            r"C:\repo\sub"
        );
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\c:\repo\sub"),
            r"C:\repo\sub"
        );
        assert_eq!(strip_windows_verbatim_str(r"c:\repo\sub"), r"C:\repo\sub");
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\UNC\server\share\repo"),
            r"\\server\share\repo"
        );
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\unc\server\share\repo"),
            r"\\server\share\repo"
        );
        assert_eq!(
            strip_windows_verbatim_str("/tmp/posix/repo"),
            "/tmp/posix/repo"
        );
    }
}
