//! Gate G58: `arks-revset` & `Fileset` differential fuzz oracle (5,000 random
//! `RevsetExpr` ASTs + 1,000 random `FilesetExpr` trees against independent
//! brute-force reference evaluators), `file <-> dir` changed-path exactness,
//! deep nesting fail-closed limits, 500 adversarial malformed inputs, unborn
//! repository safety, and ambiguous short-OID fail-closed handling.
//!
//! Spec: `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §5.

use arks_hash::{ObjectFormat, hash_object};
use arks_kinetic::{
    ActorKind, AttestationSpec, ChangeUid, ConflictExpr, ConflictManifest, KineticCommitSpec,
    KineticDag, KineticStore, PathConflict, ProvenanceHeader, RefState, RepoView, Visibility,
    WorkspaceView, record_attestation,
};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_revset::{
    FilesetExpr, RevsetContext, RevsetError, RevsetExpr, evaluate, evaluate_expr, matches_fileset,
    optimize, parse_fileset, parse_revset,
};
use arks_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

/// Deterministic xorshift64 PRNG for reproducible fuzzing.
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

fn sig(name: &str, ts: i64) -> Signature {
    Signature {
        name: name.into(),
        email: "test@example.invalid".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

/// Deterministic distinct `ChangeUid` generator whose canonical Base32 strings
/// never collide in short prefixes and never start with `z`.
fn det_uid(idx: u8) -> ChangeUid {
    let mut bytes = [0u8; 16];
    bytes[0] = 0x10u8.wrapping_add(idx);
    for (pos, slot) in bytes.iter_mut().enumerate().skip(1) {
        *slot = idx
            .wrapping_mul(37)
            .wrapping_add((pos as u8).wrapping_mul(17))
            ^ 0xa5;
    }
    ChangeUid::from_bytes(bytes)
}

fn init_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::create_dir_all(git_dir.join("refs/tags")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    Repository::open(&git_dir).unwrap()
}

fn put_blob(repo: &mut Repository, bytes: &[u8]) -> Oid {
    repo.store_mut()
        .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
        .unwrap()
}

fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
    let payload = Tree::new(entries).unwrap().encode().unwrap();
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, payload),
        )
        .unwrap()
}

enum TreeNode {
    Leaf(TreeMode, Oid),
    Dir(BTreeMap<String, TreeNode>),
}

fn insert_tree_node(
    dir: &mut BTreeMap<String, TreeNode>,
    parts: &[&str],
    mode: TreeMode,
    oid: Oid,
) {
    assert!(!parts.is_empty());
    if parts.len() == 1 {
        let prev = dir.insert(parts[0].to_string(), TreeNode::Leaf(mode, oid));
        assert!(prev.is_none(), "collision at {}", parts[0]);
        return;
    }
    let child = dir
        .entry(parts[0].to_string())
        .or_insert_with(|| TreeNode::Dir(BTreeMap::new()));
    match child {
        TreeNode::Dir(sub) => insert_tree_node(sub, &parts[1..], mode, oid),
        TreeNode::Leaf(_, _) => panic!("file/dir collision under {}", parts[0]),
    }
}

fn write_tree_node(repo: &mut Repository, dir: &BTreeMap<String, TreeNode>) -> Oid {
    let mut entries = Vec::with_capacity(dir.len());
    for (name, node) in dir {
        match node {
            TreeNode::Leaf(mode, oid) => entries.push(TreeEntry {
                mode: *mode,
                name: name.clone(),
                oid: *oid,
            }),
            TreeNode::Dir(sub) => {
                let sub_oid = write_tree_node(repo, sub);
                entries.push(TreeEntry {
                    mode: TreeMode::Tree,
                    name: name.clone(),
                    oid: sub_oid,
                });
            }
        }
    }
    put_tree(repo, entries)
}

fn build_nested_tree(repo: &mut Repository, files: &BTreeMap<String, (TreeMode, Vec<u8>)>) -> Oid {
    let mut root: BTreeMap<String, TreeNode> = BTreeMap::new();
    for (path, (mode, bytes)) in files {
        let blob_oid = put_blob(repo, bytes);
        let parts: Vec<&str> = path.split('/').collect();
        insert_tree_node(&mut root, &parts, *mode, blob_oid);
    }
    write_tree_node(repo, &root)
}

fn flatten_tree_ref(repo: &Repository, tree_oid: Option<Oid>) -> BTreeMap<String, (TreeMode, Oid)> {
    fn walk(
        repo: &Repository,
        prefix: &str,
        oid: Oid,
        out: &mut BTreeMap<String, (TreeMode, Oid)>,
    ) {
        let raw = repo.get_object(&oid).unwrap();
        let tree = Tree::decode(&raw.payload, OidKind::Sha1).unwrap();
        for e in tree.entries {
            let full = if prefix.is_empty() {
                e.name
            } else {
                format!("{prefix}/{}", e.name)
            };
            if e.mode.is_tree() {
                walk(repo, &full, e.oid, out);
            } else {
                out.insert(full, (e.mode, e.oid));
            }
        }
    }
    let mut out = BTreeMap::new();
    if let Some(oid) = tree_oid {
        walk(repo, "", oid, &mut out);
    }
    out
}

fn diff_flattened_trees(
    repo: &Repository,
    parent_tree: Option<Oid>,
    commit_tree: Oid,
) -> BTreeSet<String> {
    let ma = flatten_tree_ref(repo, parent_tree);
    let mb = flatten_tree_ref(repo, Some(commit_tree));
    let mut changed = BTreeSet::new();
    for (k, v) in &ma {
        if mb.get(k) != Some(v) {
            changed.insert(k.clone());
        }
    }
    for (k, v) in &mb {
        if ma.get(k) != Some(v) {
            changed.insert(k.clone());
        }
    }
    changed
}

/// Independent 2D-DP matcher for single-star (`*`, no `/`) and `?` (single non-`/` byte).
fn ref_glob_no_doublestar(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (m, n) = (p.len(), t.len());
    let mut dp = vec![vec![false; n + 1]; m + 1];
    dp[0][0] = true;
    for i in 1..=m {
        if p[i - 1] == b'*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=m {
        for j in 1..=n {
            dp[i][j] = match p[i - 1] {
                b'*' => dp[i - 1][j] || (t[j - 1] != b'/' && dp[i][j - 1]),
                b'?' => t[j - 1] != b'/' && dp[i - 1][j - 1],
                lit => lit == t[j - 1] && dp[i - 1][j - 1],
            };
        }
    }
    dp[m][n]
}

/// Independent reference fileset evaluator (never calls `arks-revset` or `arks_kinetic::glob_match`).
fn ref_matches_fileset(expr: &FilesetExpr, raw_path: &str) -> bool {
    let norm_owned = raw_path.replace('\\', "/");
    let norm = norm_owned.trim_start_matches("./");
    match expr {
        FilesetExpr::All => true,
        FilesetExpr::None => false,
        FilesetExpr::RootPrefix(prefix) => {
            let p = prefix.trim_matches('/');
            if p.is_empty() {
                true
            } else {
                norm == p || norm.starts_with(&format!("{p}/"))
            }
        }
        FilesetExpr::Glob(pat) => {
            let pat = pat.trim_start_matches("./");
            if !pat.contains('*') && !pat.contains('?') {
                let p = pat.trim_end_matches('/');
                return norm == p || norm.starts_with(&format!("{p}/"));
            }
            if pat.contains("**") {
                let p_segs: Vec<&str> = pat.split('/').collect();
                let t_segs: Vec<&str> = norm.split('/').collect();
                let (m, n) = (p_segs.len(), t_segs.len());
                let mut dp = vec![vec![false; n + 1]; m + 1];
                dp[0][0] = true;
                for i in 1..=m {
                    if p_segs[i - 1] == "**" {
                        dp[i][0] = dp[i - 1][0];
                    }
                }
                for i in 1..=m {
                    for j in 1..=n {
                        if p_segs[i - 1] == "**" {
                            dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
                        } else if ref_glob_no_doublestar(p_segs[i - 1], t_segs[j - 1]) {
                            dp[i][j] = dp[i - 1][j - 1];
                        }
                    }
                }
                dp[m][n]
            } else {
                ref_glob_no_doublestar(pat, norm)
            }
        }
        FilesetExpr::Union(a, b) => ref_matches_fileset(a, norm) || ref_matches_fileset(b, norm),
        FilesetExpr::Intersection(a, b) => {
            ref_matches_fileset(a, norm) && ref_matches_fileset(b, norm)
        }
        FilesetExpr::Not(a) => !ref_matches_fileset(a, norm),
        FilesetExpr::Difference(a, b) => {
            ref_matches_fileset(a, norm) && !ref_matches_fileset(b, norm)
        }
    }
}

fn ref_normalize_crockford_prefix(input: &str) -> String {
    let trimmed = input.trim();
    let stripped = trimmed
        .strip_prefix("k-")
        .or_else(|| trimmed.strip_prefix("K-"))
        .unwrap_or(trimmed);
    stripped
        .bytes()
        .filter_map(|b| {
            let c = match b.to_ascii_lowercase() {
                b'0' | b'o' => b'0',
                b'1' | b'i' | b'l' => b'1',
                b'2'..=b'9' => b,
                b'a'..=b'h' => b.to_ascii_lowercase(),
                b'j' | b'k' => b.to_ascii_lowercase(),
                b'm' | b'n' => b.to_ascii_lowercase(),
                b'p'..=b't' => b.to_ascii_lowercase(),
                b'v'..=b'z' => b.to_ascii_lowercase(),
                _ => return None,
            };
            Some(c as char)
        })
        .collect()
}

/// Independent brute-force reference model for `RevsetExpr` evaluation.
/// Never calls `arks_revset::optimizer` or `KineticDag::is_ancestor`.
struct RefCommitMeta {
    author_name: String,
    author_email: String,
    message: String,
    change_uid: String,
    is_public: bool,
    has_conflict: bool,
    agent_session: Option<String>,
    agent_task: Option<String>,
    changed_paths: BTreeSet<String>,
}

struct RefRevsetModel {
    universe: BTreeSet<String>,
    parents: HashMap<String, Vec<String>>,
    children: HashMap<String, Vec<String>>,
    meta: HashMap<String, RefCommitMeta>,
    working_copy: Option<String>,
    head_oid: Option<String>,
    trunk_ref: String,
    refs: BTreeMap<String, Vec<String>>,
    me_author: Option<String>,
    verified_commits: BTreeSet<String>,
    verified_changes: BTreeSet<String>,
    active_leased_changes: BTreeSet<String>,
}

impl RefRevsetModel {
    fn bfs_ancestors(&self, seeds: &BTreeSet<String>) -> BTreeSet<String> {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut q: VecDeque<String> = VecDeque::new();
        for s in seeds {
            if self.universe.contains(s) && visited.insert(s.clone()) {
                q.push_back(s.clone());
            }
        }
        while let Some(u) = q.pop_front() {
            if let Some(ps) = self.parents.get(&u) {
                for p in ps {
                    if self.universe.contains(p) && visited.insert(p.clone()) {
                        q.push_back(p.clone());
                    }
                }
            }
        }
        visited
    }

    fn bfs_descendants(&self, seeds: &BTreeSet<String>) -> BTreeSet<String> {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut q: VecDeque<String> = VecDeque::new();
        for s in seeds {
            if self.universe.contains(s) && visited.insert(s.clone()) {
                q.push_back(s.clone());
            }
        }
        while let Some(u) = q.pop_front() {
            if let Some(cs) = self.children.get(&u) {
                for c in cs {
                    if self.universe.contains(c) && visited.insert(c.clone()) {
                        q.push_back(c.clone());
                    }
                }
            }
        }
        visited
    }

    fn filter_author(&self, pat: &str) -> BTreeSet<String> {
        let needle = pat.to_ascii_lowercase();
        let mut out = BTreeSet::new();
        for hex in &self.universe {
            let m = &self.meta[hex];
            let n = m.author_name.to_ascii_lowercase();
            let e = m.author_email.to_ascii_lowercase();
            if n.contains(&needle)
                || e.contains(&needle)
                || ref_glob_no_doublestar(&needle, &n)
                || ref_glob_no_doublestar(&needle, &e)
            {
                out.insert(hex.clone());
            }
        }
        out
    }

    fn resolve_symbol(&self, sym: &str) -> BTreeSet<String> {
        if sym == "HEAD" {
            let mut out = BTreeSet::new();
            if let Some(h) = &self.head_oid
                && self.universe.contains(h)
            {
                out.insert(h.clone());
            }
            return out;
        }
        for cand in [
            sym.to_string(),
            format!("refs/heads/{sym}"),
            format!("refs/tags/{sym}"),
            format!("refs/remotes/origin/{sym}"),
            format!("refs/remotes/{sym}"),
        ] {
            if let Some(targets) = self.refs.get(&cand) {
                let present: BTreeSet<String> = targets
                    .iter()
                    .filter(|t| self.universe.contains(*t))
                    .cloned()
                    .collect();
                if !present.is_empty() {
                    return present;
                }
            }
        }
        let low = sym.to_ascii_lowercase();
        if low.len() >= 4 && low.chars().all(|c| c.is_ascii_hexdigit()) {
            let matches: Vec<String> = self
                .universe
                .iter()
                .filter(|h| h.starts_with(&low))
                .cloned()
                .collect();
            if matches.len() == 1 {
                return matches.into_iter().collect();
            }
            panic!("ref oracle received ambiguous or invalid hex symbol `{sym}`");
        }
        let norm = ref_normalize_crockford_prefix(sym);
        let mut out = BTreeSet::new();
        if !norm.is_empty() {
            for hex in &self.universe {
                if self.meta[hex].change_uid.starts_with(&norm) {
                    out.insert(hex.clone());
                }
            }
        }
        assert!(
            !out.is_empty(),
            "ref oracle received unknown symbol `{sym}`"
        );
        out
    }
}

fn ref_eval(expr: &RevsetExpr, model: &RefRevsetModel) -> BTreeSet<String> {
    match expr {
        RevsetExpr::All => model.universe.clone(),
        RevsetExpr::None => BTreeSet::new(),
        RevsetExpr::WorkingCopy => {
            let mut out = BTreeSet::new();
            if let Some(wc) = model.working_copy.as_ref().or(model.head_oid.as_ref())
                && model.universe.contains(wc)
            {
                out.insert(wc.clone());
            }
            out
        }
        RevsetExpr::Trunk => {
            let mut out = BTreeSet::new();
            if let Some(targets) = model.refs.get(&model.trunk_ref) {
                for t in targets {
                    if model.universe.contains(t) {
                        out.insert(t.clone());
                    }
                }
            }
            out
        }
        RevsetExpr::Immutable => {
            let trunk = ref_eval(&RevsetExpr::Trunk, model);
            let mut imm = model.bfs_ancestors(&trunk);
            for hex in &model.universe {
                if model.meta[hex].is_public {
                    imm.insert(hex.clone());
                }
            }
            imm
        }
        RevsetExpr::Mutable => {
            let imm = ref_eval(&RevsetExpr::Immutable, model);
            model.universe.difference(&imm).cloned().collect()
        }
        RevsetExpr::Symbol(sym) => model.resolve_symbol(sym),
        RevsetExpr::Parents(inner) => {
            let s = ref_eval(inner, model);
            let mut out = BTreeSet::new();
            for u in s {
                if let Some(ps) = model.parents.get(&u) {
                    for p in ps {
                        if model.universe.contains(p) {
                            out.insert(p.clone());
                        }
                    }
                }
            }
            out
        }
        RevsetExpr::Children(inner) => {
            let s = ref_eval(inner, model);
            let mut out = BTreeSet::new();
            for u in s {
                if let Some(cs) = model.children.get(&u) {
                    for c in cs {
                        if model.universe.contains(c) {
                            out.insert(c.clone());
                        }
                    }
                }
            }
            out
        }
        RevsetExpr::Ancestors(inner) => {
            let s = ref_eval(inner, model);
            model.bfs_ancestors(&s)
        }
        RevsetExpr::Descendants(inner) => {
            let s = ref_eval(inner, model);
            model.bfs_descendants(&s)
        }
        RevsetExpr::Range(a, b) => {
            let anc_b = ref_eval(&RevsetExpr::Ancestors(b.clone()), model);
            let anc_a = ref_eval(&RevsetExpr::Ancestors(a.clone()), model);
            anc_b.difference(&anc_a).cloned().collect()
        }
        RevsetExpr::DagRange(a, b) => {
            let desc_a = ref_eval(&RevsetExpr::Descendants(a.clone()), model);
            let anc_b = ref_eval(&RevsetExpr::Ancestors(b.clone()), model);
            desc_a.intersection(&anc_b).cloned().collect()
        }
        RevsetExpr::Union(a, b) => {
            let sa = ref_eval(a, model);
            let sb = ref_eval(b, model);
            sa.union(&sb).cloned().collect()
        }
        RevsetExpr::Intersection(a, b) => {
            let sa = ref_eval(a, model);
            let sb = ref_eval(b, model);
            sa.intersection(&sb).cloned().collect()
        }
        RevsetExpr::Not(inner) => {
            let s = ref_eval(inner, model);
            model.universe.difference(&s).cloned().collect()
        }
        RevsetExpr::Difference(a, b) => {
            let sa = ref_eval(a, model);
            let sb = ref_eval(b, model);
            sa.difference(&sb).cloned().collect()
        }
        RevsetExpr::Heads(inner) => {
            let s = ref_eval(inner, model);
            let mut out = BTreeSet::new();
            for u in &s {
                let has_child = model
                    .children
                    .get(u)
                    .is_some_and(|cs| cs.iter().any(|c| s.contains(c)));
                if !has_child {
                    out.insert(u.clone());
                }
            }
            out
        }
        RevsetExpr::Roots(inner) => {
            let s = ref_eval(inner, model);
            let mut out = BTreeSet::new();
            for u in &s {
                let has_parent = model
                    .parents
                    .get(u)
                    .is_some_and(|ps| ps.iter().any(|p| s.contains(p)));
                if !has_parent {
                    out.insert(u.clone());
                }
            }
            out
        }
        RevsetExpr::Conflicts => model
            .universe
            .iter()
            .filter(|h| model.meta[*h].has_conflict)
            .cloned()
            .collect(),
        RevsetExpr::Divergent => {
            let mut by_uid: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for hex in &model.universe {
                by_uid
                    .entry(model.meta[hex].change_uid.as_str())
                    .or_default()
                    .push(hex.as_str());
            }
            let mut out = BTreeSet::new();
            for group in by_uid.into_values() {
                if group.len() > 1 {
                    for h in group {
                        out.insert(h.to_string());
                    }
                }
            }
            out
        }
        RevsetExpr::Mine => match model.me_author.as_deref() {
            Some(me) => model.filter_author(me),
            None => BTreeSet::new(),
        },
        RevsetExpr::Author(pat) => model.filter_author(pat),
        RevsetExpr::Description(pat) => {
            let needle = pat.to_ascii_lowercase();
            let mut out = BTreeSet::new();
            for hex in &model.universe {
                let msg_low = model.meta[hex].message.to_ascii_lowercase();
                if msg_low.contains(&needle) || ref_glob_no_doublestar(&needle, &msg_low) {
                    out.insert(hex.clone());
                }
            }
            out
        }
        RevsetExpr::Bookmark(pat_opt) => {
            let mut out = BTreeSet::new();
            for (refname, targets) in &model.refs {
                let Some(short) = refname.strip_prefix("refs/heads/") else {
                    continue;
                };
                let matched = match pat_opt {
                    None => true,
                    Some(pat) => short == pat || ref_glob_no_doublestar(pat, short),
                };
                if matched {
                    for t in targets {
                        if model.universe.contains(t) {
                            out.insert(t.clone());
                        }
                    }
                }
            }
            out
        }
        RevsetExpr::Lane(name_opt) => {
            // The generator never emits lane predicates; lanes are modeled by their pinning refs.
            let mut out = BTreeSet::new();
            for (refname, targets) in &model.refs {
                let Some(lane) = refname.strip_prefix("refs/arks/lanes/") else {
                    continue;
                };
                if name_opt.as_ref().is_none_or(|n| n == lane) {
                    out.extend(
                        targets
                            .iter()
                            .filter(|t| model.universe.contains(*t))
                            .cloned(),
                    );
                }
            }
            out
        }
        RevsetExpr::Change(prefix) => {
            let norm = ref_normalize_crockford_prefix(prefix);
            let mut out = BTreeSet::new();
            if !norm.is_empty() {
                for hex in &model.universe {
                    if model.meta[hex].change_uid.starts_with(&norm) {
                        out.insert(hex.clone());
                    }
                }
            }
            out
        }
        RevsetExpr::Agent(pat) => {
            let mut out = BTreeSet::new();
            for hex in &model.universe {
                let m = &model.meta[hex];
                if let Some(sid) = m.agent_session.as_deref() {
                    let task = m.agent_task.as_deref().unwrap_or("");
                    if pat == "*"
                        || ref_glob_no_doublestar(pat, sid)
                        || ref_glob_no_doublestar(pat, task)
                        || sid.contains(pat.as_str())
                    {
                        out.insert(hex.clone());
                    }
                }
            }
            out
        }
        RevsetExpr::Verified => {
            let mut out = BTreeSet::new();
            for hex in &model.universe {
                if model.verified_commits.contains(hex)
                    || model.verified_changes.contains(&model.meta[hex].change_uid)
                {
                    out.insert(hex.clone());
                }
            }
            out
        }
        RevsetExpr::Unverified => {
            let v = ref_eval(&RevsetExpr::Verified, model);
            model.universe.difference(&v).cloned().collect()
        }
        RevsetExpr::Leased => {
            let mut out = BTreeSet::new();
            for hex in &model.universe {
                let uid = &model.meta[hex].change_uid;
                if model.active_leased_changes.contains(uid)
                    || model.active_leased_changes.contains(&format!("k-{uid}"))
                {
                    out.insert(hex.clone());
                }
            }
            out
        }
        RevsetExpr::File(fs) => {
            let mut out = BTreeSet::new();
            for hex in &model.universe {
                if model.meta[hex]
                    .changed_paths
                    .iter()
                    .any(|p| ref_matches_fileset(fs, p))
                {
                    out.insert(hex.clone());
                }
            }
            out
        }
    }
}

fn quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn render_fileset(expr: &FilesetExpr) -> String {
    match expr {
        FilesetExpr::All => "all()".into(),
        FilesetExpr::None => "none()".into(),
        FilesetExpr::RootPrefix(p) => format!("root({})", quote_str(p)),
        FilesetExpr::Glob(g) => format!("glob({})", quote_str(g)),
        FilesetExpr::Not(a) => format!("(~{})", render_fileset(a)),
        FilesetExpr::Union(a, b) => format!("({} | {})", render_fileset(a), render_fileset(b)),
        FilesetExpr::Intersection(a, b) => {
            format!("({} & {})", render_fileset(a), render_fileset(b))
        }
        FilesetExpr::Difference(a, b) => {
            format!("({} ~ {})", render_fileset(a), render_fileset(b))
        }
    }
}

fn render_revset(expr: &RevsetExpr) -> String {
    match expr {
        RevsetExpr::WorkingCopy => "@".into(),
        RevsetExpr::Symbol(s) => quote_str(s),
        RevsetExpr::All => "all()".into(),
        RevsetExpr::None => "none()".into(),
        RevsetExpr::Trunk => "trunk()".into(),
        RevsetExpr::Mutable => "mutable()".into(),
        RevsetExpr::Immutable => "immutable()".into(),
        RevsetExpr::Conflicts => "conflicts()".into(),
        RevsetExpr::Divergent => "divergent()".into(),
        RevsetExpr::Mine => "mine()".into(),
        RevsetExpr::Verified => "verified()".into(),
        RevsetExpr::Unverified => "unverified()".into(),
        RevsetExpr::Leased => "leased()".into(),
        RevsetExpr::Author(p) => format!("author({})", quote_str(p)),
        RevsetExpr::Description(p) => format!("description({})", quote_str(p)),
        RevsetExpr::Change(u) => format!("change({})", quote_str(u)),
        RevsetExpr::Agent(p) => format!("agent({})", quote_str(p)),
        RevsetExpr::Bookmark(None) => "bookmark()".into(),
        RevsetExpr::Bookmark(Some(p)) => format!("bookmark({})", quote_str(p)),
        RevsetExpr::Lane(None) => "lanes()".into(),
        RevsetExpr::Lane(Some(n)) => format!("lane({})", quote_str(n)),
        RevsetExpr::File(fs) => format!("file({})", quote_str(&render_fileset(fs))),
        RevsetExpr::Parents(x) => format!("parents({})", render_revset(x)),
        RevsetExpr::Children(x) => format!("children({})", render_revset(x)),
        RevsetExpr::Ancestors(x) => format!("ancestors({})", render_revset(x)),
        RevsetExpr::Descendants(x) => format!("descendants({})", render_revset(x)),
        RevsetExpr::Heads(x) => format!("heads({})", render_revset(x)),
        RevsetExpr::Roots(x) => format!("roots({})", render_revset(x)),
        RevsetExpr::Not(x) => format!("(~{})", render_revset(x)),
        RevsetExpr::Range(a, b) => format!("({}..{})", render_revset(a), render_revset(b)),
        RevsetExpr::DagRange(a, b) => format!("({}::{})", render_revset(a), render_revset(b)),
        RevsetExpr::Union(a, b) => format!("({} | {})", render_revset(a), render_revset(b)),
        RevsetExpr::Intersection(a, b) => {
            format!("({} & {})", render_revset(a), render_revset(b))
        }
        RevsetExpr::Difference(a, b) => format!("({} ~ {})", render_revset(a), render_revset(b)),
    }
}

/// Variant index (0..31) to assert full coverage of every `RevsetExpr` variant.
fn variant_index(expr: &RevsetExpr) -> usize {
    match expr {
        RevsetExpr::All => 0,
        RevsetExpr::None => 1,
        RevsetExpr::WorkingCopy => 2,
        RevsetExpr::Trunk => 3,
        RevsetExpr::Mutable => 4,
        RevsetExpr::Immutable => 5,
        RevsetExpr::Conflicts => 6,
        RevsetExpr::Divergent => 7,
        RevsetExpr::Verified => 8,
        RevsetExpr::Unverified => 9,
        RevsetExpr::Leased => 10,
        RevsetExpr::Symbol(_) => 11,
        RevsetExpr::Bookmark(_) => 12,
        RevsetExpr::Change(_) => 13,
        RevsetExpr::Parents(_) => 14,
        RevsetExpr::Children(_) => 15,
        RevsetExpr::Ancestors(_) => 16,
        RevsetExpr::Descendants(_) => 17,
        RevsetExpr::Range(_, _) => 18,
        RevsetExpr::DagRange(_, _) => 19,
        RevsetExpr::Heads(_) => 20,
        RevsetExpr::Roots(_) => 21,
        RevsetExpr::Not(_) => 22,
        RevsetExpr::Union(_, _) => 23,
        RevsetExpr::Intersection(_, _) => 24,
        RevsetExpr::Difference(_, _) => 25,
        RevsetExpr::File(_) => 26,
        RevsetExpr::Author(_) => 27,
        RevsetExpr::Description(_) => 28,
        RevsetExpr::Mine => 29,
        RevsetExpr::Agent(_) => 30,
        RevsetExpr::Lane(_) => 31,
    }
}

fn record_variant_coverage(expr: &RevsetExpr, counts: &mut [usize; 31]) {
    counts[variant_index(expr)] += 1;
    match expr {
        RevsetExpr::Parents(x)
        | RevsetExpr::Children(x)
        | RevsetExpr::Ancestors(x)
        | RevsetExpr::Descendants(x)
        | RevsetExpr::Heads(x)
        | RevsetExpr::Roots(x)
        | RevsetExpr::Not(x) => record_variant_coverage(x, counts),
        RevsetExpr::Range(a, b)
        | RevsetExpr::DagRange(a, b)
        | RevsetExpr::Union(a, b)
        | RevsetExpr::Intersection(a, b)
        | RevsetExpr::Difference(a, b) => {
            record_variant_coverage(a, counts);
            record_variant_coverage(b, counts);
        }
        _ => {}
    }
}

struct AstGenPools {
    in_mem_symbols: Vec<String>,
    change_uid_symbols: Vec<String>,
    change_prefixes: Vec<String>,
    bookmark_patterns: Vec<Option<String>>,
    author_patterns: Vec<String>,
    description_patterns: Vec<String>,
    agent_patterns: Vec<String>,
    filesets: Vec<FilesetExpr>,
}

fn gen_random_revset(
    rng: &mut XorShift64,
    depth: usize,
    budget: &mut usize,
    pools: &AstGenPools,
) -> RevsetExpr {
    if depth <= 1 || *budget <= 1 {
        *budget = budget.saturating_sub(1);
        return gen_random_leaf(rng, pools);
    }
    *budget -= 1;

    // 13 combinator variants; weight unary vs binary to stay compact while reaching depth 6.
    match rng.next_usize(15) {
        0 => RevsetExpr::Parents(Box::new(gen_random_revset(rng, depth - 1, budget, pools))),
        1 => RevsetExpr::Children(Box::new(gen_random_revset(rng, depth - 1, budget, pools))),
        2 => RevsetExpr::Ancestors(Box::new(gen_random_revset(rng, depth - 1, budget, pools))),
        3 => RevsetExpr::Descendants(Box::new(gen_random_revset(rng, depth - 1, budget, pools))),
        4 => RevsetExpr::Heads(Box::new(gen_random_revset(rng, depth - 1, budget, pools))),
        5 => RevsetExpr::Roots(Box::new(gen_random_revset(rng, depth - 1, budget, pools))),
        6 | 7 => RevsetExpr::Not(Box::new(gen_random_revset(rng, depth - 1, budget, pools))),
        8 => {
            let a = gen_random_revset(rng, depth - 1, budget, pools);
            let b = gen_random_revset(rng, depth - 1, budget, pools);
            RevsetExpr::Range(Box::new(a), Box::new(b))
        }
        9 => {
            let a = gen_random_revset(rng, depth - 1, budget, pools);
            let b = gen_random_revset(rng, depth - 1, budget, pools);
            RevsetExpr::DagRange(Box::new(a), Box::new(b))
        }
        10 | 11 => {
            let a = gen_random_revset(rng, depth - 1, budget, pools);
            let b = gen_random_revset(rng, depth - 1, budget, pools);
            RevsetExpr::Union(Box::new(a), Box::new(b))
        }
        12 | 13 => {
            let a = gen_random_revset(rng, depth - 1, budget, pools);
            let b = gen_random_revset(rng, depth - 1, budget, pools);
            RevsetExpr::Intersection(Box::new(a), Box::new(b))
        }
        _ => {
            let a = gen_random_revset(rng, depth - 1, budget, pools);
            let b = gen_random_revset(rng, depth - 1, budget, pools);
            RevsetExpr::Difference(Box::new(a), Box::new(b))
        }
    }
}

fn gen_random_leaf(rng: &mut XorShift64, pools: &AstGenPools) -> RevsetExpr {
    // Balance fast in-memory leaves (~82%) and disk-backed predicate leaves (~18%) so
    // all 5,000 ASTs stay fast across Linux/macOS/Windows while exercising every variant 80+ times.
    let roll = rng.next_usize(100);
    match roll {
        0..=13 => RevsetExpr::All,
        14..=27 => RevsetExpr::None,
        28..=41 => RevsetExpr::WorkingCopy,
        42..=55 => RevsetExpr::Trunk,
        56..=69 => {
            let s = &pools.in_mem_symbols[rng.next_usize(pools.in_mem_symbols.len())];
            RevsetExpr::Symbol(s.clone())
        }
        70..=81 => {
            let b = &pools.bookmark_patterns[rng.next_usize(pools.bookmark_patterns.len())];
            RevsetExpr::Bookmark(b.clone())
        }
        _ => match rng.next_usize(14) {
            0 => RevsetExpr::Mutable,
            1 => RevsetExpr::Immutable,
            2 => RevsetExpr::Conflicts,
            3 => RevsetExpr::Divergent,
            4 => RevsetExpr::Verified,
            5 => RevsetExpr::Unverified,
            6 => RevsetExpr::Leased,
            7 => RevsetExpr::Mine,
            8 => {
                let p = &pools.author_patterns[rng.next_usize(pools.author_patterns.len())];
                RevsetExpr::Author(p.clone())
            }
            9 => {
                let p =
                    &pools.description_patterns[rng.next_usize(pools.description_patterns.len())];
                RevsetExpr::Description(p.clone())
            }
            10 => {
                let p = &pools.agent_patterns[rng.next_usize(pools.agent_patterns.len())];
                RevsetExpr::Agent(p.clone())
            }
            11 => {
                let u = &pools.change_prefixes[rng.next_usize(pools.change_prefixes.len())];
                RevsetExpr::Change(u.clone())
            }
            12 => {
                let s = &pools.change_uid_symbols[rng.next_usize(pools.change_uid_symbols.len())];
                RevsetExpr::Symbol(s.clone())
            }
            _ => {
                let fs = &pools.filesets[rng.next_usize(pools.filesets.len())];
                RevsetExpr::File(fs.clone())
            }
        },
    }
}

#[test]
fn g58_revset_5000_random_ast_differential_oracle() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    // Build an 18-commit rich Git + Kinetic DAG:
    // - Multi-root (root 1: c0..c14; root 2: r0 -> r1)
    // - Criss-cross diamond (c3, c4 -> c5, c6 -> c7)
    // - 3-parent octopus merge (c11 = merge(c3, c4, c10))
    // - Divergent ChangeUid (c13a, c13b) + conflicted bookmark `refs/heads/release/v1`
    // - Algebraic conflict manifest (c9) + agent provenance (c9, c10)
    // - Passing attestations (c3, c10, u_div) & failing attestation (c7)
    // - Active leases (u3 raw, u12 with `k-` prefix)
    // - Nested paths, executable mode flips, renames, deletions, empty commit (c14),
    //   `file -> dir` transition (c4 & c5), and `dir -> file` transition (c8).
    let mut commit_order: Vec<Oid> = Vec::new();
    let mut commit_parents: HashMap<String, Vec<String>> = HashMap::new();
    let mut commit_meta: HashMap<String, RefCommitMeta> = HashMap::new();

    #[allow(clippy::too_many_arguments)]
    let mut mk = |repo: &mut Repository,
                  files: &BTreeMap<String, (TreeMode, Vec<u8>)>,
                  parents: Vec<Oid>,
                  author_name: &str,
                  msg: &str,
                  ts: i64,
                  change_uid: ChangeUid,
                  visibility: Visibility,
                  conflict_manifest: Option<ConflictManifest>,
                  provenance: Option<ProvenanceHeader>|
     -> (Oid, Oid) {
        let tree_oid = build_nested_tree(repo, files);
        let first_parent_tree = parents.first().and_then(|p| {
            repo.get_object(p)
                .ok()
                .and_then(|r| Commit::decode(&r.payload).ok())
                .map(|pc| pc.tree)
        });
        let changed_paths = diff_flattened_trees(repo, first_parent_tree, tree_oid);
        let has_conflict = conflict_manifest
            .as_ref()
            .is_some_and(|m| !m.paths.is_empty());
        let (agent_session, agent_task) = match &provenance {
            Some(p) if p.actor_kind == ActorKind::Agent => (
                Some(p.session_id.clone().unwrap_or_default()),
                p.task_ref.clone(),
            ),
            _ => (None, None),
        };
        let s = sig(author_name, ts);
        let (oid, _) = kstore
            .create_kinetic_commit(
                repo,
                KineticCommitSpec {
                    tree_oid,
                    parents: parents.clone(),
                    author: s.clone(),
                    committer: s,
                    message: format!("{msg}\n"),
                    change_uid,
                    predecessors: vec![],
                    conflict_manifest,
                    provenance,
                    visibility,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        let raw = repo.get_object(&oid).unwrap();
        let decoded = Commit::decode(&raw.payload).unwrap();
        let hex = oid.to_hex();
        commit_order.push(oid);
        commit_parents.insert(hex.clone(), parents.iter().map(Oid::to_hex).collect());
        commit_meta.insert(
            hex,
            RefCommitMeta {
                author_name: decoded.author.name,
                author_email: decoded.author.email,
                message: decoded.message,
                change_uid: change_uid.to_base32(),
                is_public: visibility == Visibility::Public,
                has_conflict,
                agent_session,
                agent_task,
                changed_paths,
            },
        );
        (oid, tree_oid)
    };

    // c0: root 1
    let mut f0: BTreeMap<String, (TreeMode, Vec<u8>)> = BTreeMap::new();
    f0.insert(
        "README.md".into(),
        (TreeMode::File, b"arks readme\n".to_vec()),
    );
    f0.insert(
        "src/lib.rs".into(),
        (TreeMode::File, b"pub fn lib() {}\n".to_vec()),
    );
    f0.insert(
        "morph".into(),
        (TreeMode::File, b"morph initial file\n".to_vec()),
    );
    let u0 = det_uid(0);
    let (c0, t0) = mk(
        &mut repo,
        &f0,
        vec![],
        "Alice",
        "init: bootstrap repository",
        1_000,
        u0,
        Visibility::Public,
        None,
        None,
    );

    // c1: core dag
    let mut f1 = f0.clone();
    f1.insert(
        "src/core/dag.rs".into(),
        (TreeMode::File, b"pub struct Dag;\n".to_vec()),
    );
    f1.insert(
        "docs/guide.md".into(),
        (TreeMode::File, b"# Guide\n".to_vec()),
    );
    let u1 = det_uid(1);
    let (c1, _) = mk(
        &mut repo,
        &f1,
        vec![c0],
        "Alice",
        "feat(core): add dag engine",
        1_001,
        u1,
        Visibility::Public,
        None,
        None,
    );

    // c2: trunk tip
    let mut f2 = f1.clone();
    f2.insert(
        "src/auth/jwt.rs".into(),
        (TreeMode::File, b"pub fn verify_jwt() {}\n".to_vec()),
    );
    f2.insert(
        "scripts/run.sh".into(),
        (TreeMode::Executable, b"#!/bin/sh\necho ok\n".to_vec()),
    );
    let u2 = det_uid(2);
    let (c2, _) = mk(
        &mut repo,
        &f2,
        vec![c1],
        "Bob",
        "feat(auth): add jwt verifier",
        1_002,
        u2,
        Visibility::Public,
        None,
        None,
    );

    // c3: auth sessions (verified + leased)
    let mut f3 = f2.clone();
    f3.insert(
        "src/auth/jwt.rs".into(),
        (TreeMode::File, b"pub fn verify_jwt_v2() {}\n".to_vec()),
    );
    f3.insert(
        "src/auth/session.rs".into(),
        (TreeMode::File, b"pub struct Session;\n".to_vec()),
    );
    let u3 = det_uid(3);
    let (c3, t3) = mk(
        &mut repo,
        &f3,
        vec![c2],
        "Alice",
        "feat(auth): add session store",
        1_003,
        u3,
        Visibility::Draft,
        None,
        None,
    );

    // c4: file -> dir transition on `morph`
    let mut f4 = f2.clone();
    f4.remove("morph").unwrap();
    f4.insert(
        "morph/a.rs".into(),
        (TreeMode::File, b"pub fn morph_a() {}\n".to_vec()),
    );
    f4.insert(
        "morph/nested/b.rs".into(),
        (TreeMode::File, b"pub fn morph_b() {}\n".to_vec()),
    );
    let u4 = det_uid(4);
    let (c4, _) = mk(
        &mut repo,
        &f4,
        vec![c2],
        "Carol",
        "refactor: convert morph file to dir",
        1_004,
        u4,
        Visibility::Draft,
        None,
        None,
    );

    // c5: criss-cross merge side A (parents [c3, c4])
    let mut f5 = f3.clone();
    f5.remove("morph").unwrap();
    f5.insert(
        "morph/a.rs".into(),
        (TreeMode::File, b"pub fn morph_a() {}\n".to_vec()),
    );
    f5.insert(
        "morph/nested/b.rs".into(),
        (TreeMode::File, b"pub fn morph_b() {}\n".to_vec()),
    );
    f5.insert(
        "crates/app/side_a.rs".into(),
        (TreeMode::File, b"pub const SIDE: &str = \"a\";\n".to_vec()),
    );
    let u5 = det_uid(5);
    let (c5, _) = mk(
        &mut repo,
        &f5,
        vec![c3, c4],
        "Alice",
        "merge: criss-cross side A",
        1_005,
        u5,
        Visibility::Draft,
        None,
        None,
    );

    // c6: criss-cross merge side B (parents [c4, c3])
    let mut f6 = f4.clone();
    f6.insert(
        "src/auth/jwt.rs".into(),
        (TreeMode::File, b"pub fn verify_jwt_v2() {}\n".to_vec()),
    );
    f6.insert(
        "src/auth/session.rs".into(),
        (TreeMode::File, b"pub struct Session;\n".to_vec()),
    );
    f6.insert(
        "crates/app/side_b.rs".into(),
        (TreeMode::File, b"pub const SIDE: &str = \"b\";\n".to_vec()),
    );
    let u6 = det_uid(6);
    let (c6, _) = mk(
        &mut repo,
        &f6,
        vec![c4, c3],
        "Bob",
        "merge: criss-cross side B",
        1_006,
        u6,
        Visibility::Draft,
        None,
        None,
    );

    // c7: converge criss-cross (parents [c5, c6]) + mode flip on scripts/run.sh + failing attestation
    let mut f7 = f5.clone();
    f7.insert(
        "crates/app/side_b.rs".into(),
        (TreeMode::File, b"pub const SIDE: &str = \"b\";\n".to_vec()),
    );
    f7.insert(
        "docs/api/v2.md".into(),
        (TreeMode::File, b"# API v2\n".to_vec()),
    );
    f7.insert(
        "scripts/run.sh".into(),
        (TreeMode::File, b"#!/bin/sh\necho ok\n".to_vec()),
    );
    let u7 = det_uid(7);
    let (c7, t7) = mk(
        &mut repo,
        &f7,
        vec![c5, c6],
        "Alice",
        "merge: converge criss-cross branches",
        1_007,
        u7,
        Visibility::Draft,
        None,
        None,
    );

    // c8: dir -> file transition on `morph` (working copy `@` and `feat-alpha`)
    let mut f8 = f7.clone();
    f8.remove("morph/a.rs").unwrap();
    f8.remove("morph/nested/b.rs").unwrap();
    f8.insert(
        "morph".into(),
        (TreeMode::File, b"morph collapsed back to file\n".to_vec()),
    );
    let u8 = det_uid(8);
    let (c8, _) = mk(
        &mut repo,
        &f8,
        vec![c7],
        "Carol",
        "refactor: collapse morph dir to file",
        1_008,
        u8,
        Visibility::Draft,
        None,
        None,
    );

    // c9: agent draft with conflict manifest + deletion of README.md
    let mut f9 = f2.clone();
    f9.remove("README.md").unwrap();
    f9.insert(
        "docs/guide.md".into(),
        (TreeMode::File, b"# Guide (agent draft)\n".to_vec()),
    );
    f9.insert(
        "docs/agent.md".into(),
        (TreeMode::File, b"agent notes\n".to_vec()),
    );
    let u9 = det_uid(9);
    let conflict_manifest = ConflictManifest {
        root_tree_expr: ConflictExpr::three_way(
            Some(t0.to_hex()),
            Some(t3.to_hex()),
            Some(t7.to_hex()),
        ),
        paths: vec![PathConflict {
            path: "docs/guide.md".into(),
            expr: ConflictExpr::resolved(None),
            kind: "content".into(),
        }],
    };
    let (c9, _) = mk(
        &mut repo,
        &f9,
        vec![c2],
        "AgentBot",
        "agent: draft docs update",
        1_009,
        u9,
        Visibility::Draft,
        Some(conflict_manifest),
        Some(ProvenanceHeader {
            actor_kind: ActorKind::Agent,
            actor_id: "agent-alpha-1".into(),
            session_id: Some("agent-alpha-1".into()),
            task_ref: Some("TASK-101".into()),
            intent_summary: Some("refresh guide".into()),
            attestation_oids: vec![],
        }),
    );

    // c10: second agent commit (verified, no conflict)
    let mut f10 = f2.clone();
    f10.insert(
        "tools/lint.rs".into(),
        (TreeMode::File, b"pub fn lint() {}\n".to_vec()),
    );
    let u10 = det_uid(10);
    let (c10, t10) = mk(
        &mut repo,
        &f10,
        vec![c2],
        "AgentBot",
        "agent: add static lint helper",
        1_010,
        u10,
        Visibility::Draft,
        None,
        Some(ProvenanceHeader {
            actor_kind: ActorKind::Agent,
            actor_id: "agent-beta-2".into(),
            session_id: Some("agent-beta-2".into()),
            task_ref: Some("TASK-202".into()),
            intent_summary: Some("add lint".into()),
            attestation_oids: vec![],
        }),
    );

    // c11: 3-parent octopus merge [c3, c4, c10]
    let mut f11 = f5.clone();
    f11.insert(
        "tools/lint.rs".into(),
        (TreeMode::File, b"pub fn lint() {}\n".to_vec()),
    );
    f11.insert(
        "octopus/joined.rs".into(),
        (TreeMode::File, b"pub fn oct() {}\n".to_vec()),
    );
    let u11 = det_uid(11);
    let (c11, _) = mk(
        &mut repo,
        &f11,
        vec![c3, c4, c10],
        "Bob",
        "merge: 3-parent octopus integration",
        1_011,
        u11,
        Visibility::Draft,
        None,
        None,
    );

    // c12: rename tools/lint.rs -> tools/checker.rs (leased)
    let mut f12 = f11.clone();
    let (_, lint_bytes) = f12.remove("tools/lint.rs").unwrap();
    f12.insert("tools/checker.rs".into(), (TreeMode::File, lint_bytes));
    let u12 = det_uid(12);
    let (c12, _) = mk(
        &mut repo,
        &f12,
        vec![c11],
        "Alice",
        "chore: rename lint to checker",
        1_012,
        u12,
        Visibility::Draft,
        None,
        None,
    );

    // c13a & c13b: divergent revisions sharing u_div + change-level attestation
    let u_div = det_uid(13);
    let mut f13a = f2.clone();
    f13a.insert("div/a.txt".into(), (TreeMode::File, b"div A\n".to_vec()));
    let (c13a, t13a) = mk(
        &mut repo,
        &f13a,
        vec![c2],
        "Bob",
        "div: variant alpha",
        1_013,
        u_div,
        Visibility::Draft,
        None,
        None,
    );

    let mut f13b = f2.clone();
    f13b.insert("div/b.txt".into(), (TreeMode::File, b"div B\n".to_vec()));
    let (c13b, _) = mk(
        &mut repo,
        &f13b,
        vec![c2],
        "Carol",
        "div: variant beta",
        1_014,
        u_div,
        Visibility::Draft,
        None,
        None,
    );

    // c14: empty commit child of `@` (c8) so `@+` is non-empty and `file(all())` excludes c14.
    let u14 = det_uid(14);
    let (c14, _) = mk(
        &mut repo,
        &f8,
        vec![c8],
        "Alice",
        "chore: empty checkpoint after working copy",
        1_015,
        u14,
        Visibility::Draft,
        None,
        None,
    );

    // r0 & r1: independent second root (multi-root history!)
    let mut fr0: BTreeMap<String, (TreeMode, Vec<u8>)> = BTreeMap::new();
    fr0.insert(
        "vendor/spec.txt".into(),
        (TreeMode::File, b"vendor root\n".to_vec()),
    );
    let ur0 = det_uid(15);
    let (r0, _) = mk(
        &mut repo,
        &fr0,
        vec![],
        "ReleaseBot",
        "orphan: standalone vendor root",
        1_016,
        ur0,
        Visibility::Public,
        None,
        None,
    );

    let mut fr1 = fr0.clone();
    fr1.insert(
        "vendor/extra.txt".into(),
        (TreeMode::File, b"vendor child\n".to_vec()),
    );
    let ur1 = det_uid(16);
    let (r1, _) = mk(
        &mut repo,
        &fr1,
        vec![r0],
        "ReleaseBot",
        "orphan: add extra vendor file",
        1_017,
        ur1,
        Visibility::Draft,
        None,
        None,
    );

    assert_eq!(commit_order.len(), 18);

    // Record passing & failing attestations.
    let mut verified_commits = BTreeSet::new();
    let mut verified_changes = BTreeSet::new();
    record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: u3.to_base32(),
            commit_oid: c3.to_hex(),
            tree_oid: t3.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: "pass-c3".into(),
            policy_id: "unit".into(),
            actor: "ci".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();
    verified_commits.insert(c3.to_hex());
    verified_changes.insert(u3.to_base32());

    record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: u10.to_base32(),
            commit_oid: c10.to_hex(),
            tree_oid: t10.to_hex(),
            command: vec!["cargo".into(), "clippy".into()],
            exit_code: 0,
            stdout_digest: "pass-c10".into(),
            policy_id: "lint".into(),
            actor: "ci".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();
    verified_commits.insert(c10.to_hex());
    verified_changes.insert(u10.to_base32());

    // Passing attestation bound to `u_div` verifies both divergent copies c13a & c13b.
    record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: u_div.to_base32(),
            commit_oid: c13a.to_hex(),
            tree_oid: t13a.to_hex(),
            command: vec!["cargo".into(), "check".into()],
            exit_code: 0,
            stdout_digest: "pass-div".into(),
            policy_id: "check".into(),
            actor: "ci".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();
    verified_commits.insert(c13a.to_hex());
    verified_changes.insert(u_div.to_base32());

    // Failing attestation on c7 MUST NOT mark c7 as verified!
    record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: u7.to_base32(),
            commit_oid: c7.to_hex(),
            tree_oid: t7.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 1,
            stdout_digest: "fail-c7".into(),
            policy_id: "unit".into(),
            actor: "ci".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();

    // Wire Git ref + RepoView state.
    repo.refs_mut()
        .update("refs/heads/main", &c2, None)
        .unwrap();
    let mut view = RepoView {
        head_ref: Some("refs/heads/feat-alpha".into()),
        head_oid: Some(c8.to_hex()),
        ..RepoView::default()
    };
    view.refs
        .insert("refs/heads/main".into(), RefState::resolved(c2.to_hex()));
    view.refs.insert(
        "refs/heads/feat-alpha".into(),
        RefState::resolved(c8.to_hex()),
    );
    view.refs.insert(
        "refs/heads/feat-beta".into(),
        RefState::resolved(c11.to_hex()),
    );
    view.refs.insert(
        "refs/heads/release/v1".into(),
        RefState::Conflicted(vec![c13a.to_hex(), c13b.to_hex()]),
    );
    view.refs.insert(
        "refs/heads/orphan-tip".into(),
        RefState::resolved(r1.to_hex()),
    );
    view.refs
        .insert("refs/tags/v0.1".into(), RefState::resolved(r1.to_hex()));
    view.workspaces.insert(
        "default".into(),
        WorkspaceView {
            workspace_id: "default".into(),
            commit_oid: c8.to_hex(),
            change_uid: Some(u8.to_base32()),
        },
    );
    view.record_change_commit(&u_div.to_base32(), &c13a.to_hex(), None);
    view.record_change_commit(&u_div.to_base32(), &c13b.to_hex(), None);

    let all_heads = vec![c14, c9, c12, c13a, c13b, r1];
    let dag = KineticDag::build_from_repo(&repo, &all_heads).unwrap();
    assert_eq!(dag.len(), 18);

    let mut ctx = RevsetContext::new(&repo, &kstore, &dag, &view);
    ctx.me_author = Some("Alice".into());
    let mut leased = BTreeSet::new();
    leased.insert(u3.to_base32());
    leased.insert(format!("k-{}", u12.to_base32()));
    ctx.active_leased_changes = leased.clone();

    // Build independent brute-force reference model.
    let universe: BTreeSet<String> = commit_order.iter().map(Oid::to_hex).collect();
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for h in &universe {
        children.entry(h.clone()).or_default();
    }
    for (child, ps) in &commit_parents {
        for p in ps {
            children.entry(p.clone()).or_default().push(child.clone());
        }
    }
    let mut ref_refs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (k, st) in &view.refs {
        ref_refs.insert(
            k.clone(),
            st.targets().into_iter().map(str::to_string).collect(),
        );
    }

    let ref_model = RefRevsetModel {
        universe,
        parents: commit_parents,
        children,
        meta: commit_meta,
        working_copy: Some(c8.to_hex()),
        head_oid: Some(c8.to_hex()),
        trunk_ref: ctx.trunk_ref.clone(),
        refs: ref_refs,
        me_author: Some("Alice".into()),
        verified_commits,
        verified_changes,
        active_leased_changes: leased,
    };

    // Explicit `file <-> dir` exact changed-path verification before random fuzzing!
    let eval_hex_set = |expr_str: &str| -> BTreeSet<String> {
        evaluate(expr_str, &ctx)
            .unwrap()
            .into_iter()
            .map(|o| o.to_hex())
            .collect()
    };
    let expected_morph_nested: BTreeSet<String> =
        [c4, c5, c8, c11].into_iter().map(|o| o.to_hex()).collect();
    assert_eq!(
        eval_hex_set("file(\"morph/nested/b.rs\")"),
        expected_morph_nested,
        "file <-> dir transition must match nested child path on c4, c5, c8, and octopus c11"
    );
    assert_eq!(
        eval_hex_set("file(\"root:morph/nested\")"),
        expected_morph_nested,
        "root:morph/nested prefix must match file <-> dir commits c4, c5, c8, and octopus c11"
    );
    let expected_morph_top: BTreeSet<String> = [c0, c4, c5, c8, c11]
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    assert_eq!(
        eval_hex_set("file(\"morph\")"),
        expected_morph_top,
        "file(\"morph\") must match initial file (c0) and file <-> dir transitions (c4, c5, c8, c11)"
    );

    // Prepare random AST generation pools (100% valid unambiguous symbols & patterns).
    let pools = AstGenPools {
        in_mem_symbols: vec![
            "HEAD".into(),
            "main".into(),
            "feat-alpha".into(),
            "feat-beta".into(),
            "release/v1".into(),
            "orphan-tip".into(),
            "v0.1".into(),
            c5.to_hex()[..12].to_string(),
            c11.to_hex()[..12].to_string(),
            r0.to_hex()[..12].to_string(),
        ],
        change_uid_symbols: vec![
            format!("k-{}", &u_div.to_base32()[..10]),
            format!("k-{}", &u3.to_base32()[..10]),
            format!("k-{}", &u9.to_base32()[..10]),
        ],
        change_prefixes: vec![
            u3.to_base32()[..8].to_string(),
            format!("k-{}", &u_div.to_base32()[..8]),
            u12.to_base32()[..10].to_string(),
            "zzzzzzzz".into(),
        ],
        bookmark_patterns: vec![
            None,
            Some("main".into()),
            Some("feat-*".into()),
            Some("release/*".into()),
            Some("orphan*".into()),
            Some("nonexistent-*".into()),
        ],
        author_patterns: vec![
            "alice".into(),
            "bob".into(),
            "carol".into(),
            "*bot".into(),
            "test@example.invalid".into(),
            "nobody".into(),
        ],
        description_patterns: vec![
            "merge".into(),
            "criss-cross".into(),
            "octopus".into(),
            "morph".into(),
            "*verifier*".into(),
            "orphan".into(),
            "no-such-message".into(),
        ],
        agent_patterns: vec![
            "*".into(),
            "agent-alpha*".into(),
            "agent-beta*".into(),
            "TASK-101".into(),
            "TASK-202".into(),
            "unknown-agent".into(),
        ],
        filesets: vec![
            FilesetExpr::All,
            FilesetExpr::None,
            FilesetExpr::RootPrefix("src/auth".into()),
            FilesetExpr::RootPrefix("morph".into()),
            FilesetExpr::RootPrefix("morph/nested".into()),
            FilesetExpr::Glob("morph/nested/b.rs".into()),
            FilesetExpr::Glob("morph".into()),
            FilesetExpr::Glob("src/**/*.rs".into()),
            FilesetExpr::Glob("docs/*.md".into()),
            FilesetExpr::Glob("scripts/run.sh".into()),
            FilesetExpr::Glob("tools/*.rs".into()),
            FilesetExpr::Difference(
                Box::new(FilesetExpr::Glob("src/**".into())),
                Box::new(FilesetExpr::RootPrefix("src/core".into())),
            ),
            FilesetExpr::Union(
                Box::new(FilesetExpr::RootPrefix("vendor".into())),
                Box::new(FilesetExpr::RootPrefix("octopus".into())),
            ),
        ],
    };

    let mut rng = XorShift64::new(0x5000_a570_cafe_5858);
    let mut variant_counts = [0usize; 31];
    let mut optimizer_rewrites = 0usize;
    let mut roundtrip_parsed = 0usize;

    for i in 0..5_000usize {
        let depth = 1 + (i % 6); // Uniform coverage across depths 1..=6.
        let mut budget = 14usize;
        let ast = gen_random_revset(&mut rng, depth, &mut budget, &pools);
        record_variant_coverage(&ast, &mut variant_counts);

        let optimized = optimize(ast.clone());
        if optimized != ast {
            optimizer_rewrites += 1;
        }

        let res_raw = evaluate_expr(&ast, &ctx)
            .unwrap_or_else(|e| panic!("AST #{i} failed raw evaluate_expr ({ast:?}): {e}"));
        let res_opt = evaluate_expr(&optimized, &ctx).unwrap_or_else(|e| {
            panic!("AST #{i} failed optimized evaluate_expr ({optimized:?}): {e}")
        });

        assert_eq!(
            res_opt, res_raw,
            "AST #{i}: evaluate_expr(optimize(ast)) != evaluate_expr(ast)\n  ast={ast:?}\n  opt={optimized:?}"
        );

        let set_raw: BTreeSet<String> = res_raw.iter().map(Oid::to_hex).collect();
        assert_eq!(
            set_raw.len(),
            res_raw.len(),
            "AST #{i}: duplicate OIDs returned"
        );
        let set_ref = ref_eval(&ast, &ref_model);
        assert_eq!(
            set_raw, set_ref,
            "AST #{i}: evaluator != brute-force reference oracle\n  ast={ast:?}"
        );

        // Exercise full parser -> optimizer -> evaluator round-trip on 400 ASTs.
        if i % 12 == 0 && depth <= 4 {
            let rendered = render_revset(&ast);
            let parsed_res = evaluate(&rendered, &ctx).unwrap_or_else(|e| {
                panic!("AST #{i}: round-trip evaluate(`{rendered}`) failed: {e}")
            });
            assert_eq!(
                parsed_res, res_raw,
                "AST #{i}: rendered revset `{rendered}` diverged from direct AST eval"
            );
            roundtrip_parsed += 1;
        }
    }

    assert!(
        optimizer_rewrites >= 500,
        "expected >=500 optimizer rewrites across 5,000 ASTs, got {optimizer_rewrites}"
    );
    assert!(
        roundtrip_parsed >= 250,
        "expected >=250 parser round-trips, got {roundtrip_parsed}"
    );
    for (idx, &cnt) in variant_counts.iter().enumerate() {
        assert!(
            cnt >= 25,
            "RevsetExpr variant index {idx} under-covered: count={cnt}"
        );
    }
}

fn gen_random_fileset(rng: &mut XorShift64, depth: usize, leaves: &[FilesetExpr]) -> FilesetExpr {
    if depth <= 1 {
        return leaves[rng.next_usize(leaves.len())].clone();
    }
    match rng.next_usize(6) {
        0 => leaves[rng.next_usize(leaves.len())].clone(),
        1 => FilesetExpr::Not(Box::new(gen_random_fileset(rng, depth - 1, leaves))),
        2 | 3 => FilesetExpr::Union(
            Box::new(gen_random_fileset(rng, depth - 1, leaves)),
            Box::new(gen_random_fileset(rng, depth - 1, leaves)),
        ),
        4 => FilesetExpr::Intersection(
            Box::new(gen_random_fileset(rng, depth - 1, leaves)),
            Box::new(gen_random_fileset(rng, depth - 1, leaves)),
        ),
        _ => FilesetExpr::Difference(
            Box::new(gen_random_fileset(rng, depth - 1, leaves)),
            Box::new(gen_random_fileset(rng, depth - 1, leaves)),
        ),
    }
}

#[test]
fn g58_fileset_1000_random_expr_differential_oracle() {
    // 21 diverse repo-relative paths covering spaces, UTF-8 Unicode (non-Hangul),
    // leading/multi dots, deep nested directories, brackets, and file-vs-dir prefixes.
    let paths: &[&str] = &[
        "README.md",
        "src/lib.rs",
        "src/auth/jwt.rs",
        "src/auth/session.generated.rs",
        "src/v1/mod.rs",
        "src/v2/mod.rs",
        "src/array[0]/item.rs",
        "docs/[draft]/plan.md",
        "docs/my guide/intro.md",
        "assets/brand logo v2.png",
        "docs/caf\u{00e9}/notes.md",
        "i18n/na\u{00ef}ve/strings.json",
        "pkg/\u{03b1}\u{03b2}/core.rs",
        ".github/workflows/ci.yml",
        ".arks/resolvers.toml",
        "crates/app/src/a/b/c/deep.rs",
        "crates/app/Cargo.toml",
        "Makefile",
        "a.b.c/file.tar.gz",
        "morph",
        "morph/nested/leaf.txt",
    ];

    let leaves: Vec<FilesetExpr> = vec![
        FilesetExpr::All,
        FilesetExpr::None,
        // Exact file matches (RootPrefix and plain Glob)
        FilesetExpr::RootPrefix("README.md".into()),
        FilesetExpr::RootPrefix("src/auth/jwt.rs".into()),
        FilesetExpr::RootPrefix("docs/my guide/intro.md".into()),
        FilesetExpr::RootPrefix("src/array[0]/item.rs".into()),
        FilesetExpr::RootPrefix("docs/caf\u{00e9}/notes.md".into()),
        FilesetExpr::RootPrefix(".arks/resolvers.toml".into()),
        FilesetExpr::RootPrefix("morph".into()),
        FilesetExpr::RootPrefix("morph/nested/leaf.txt".into()),
        FilesetExpr::Glob("Makefile".into()),
        FilesetExpr::Glob("docs/[draft]/plan.md".into()),
        // Directory prefixes
        FilesetExpr::RootPrefix("src".into()),
        FilesetExpr::RootPrefix("src/auth".into()),
        FilesetExpr::RootPrefix("docs/[draft]".into()),
        FilesetExpr::RootPrefix("docs/my guide".into()),
        FilesetExpr::RootPrefix("docs/caf\u{00e9}".into()),
        FilesetExpr::RootPrefix("crates/app/src/a/b".into()),
        FilesetExpr::RootPrefix(".github".into()),
        FilesetExpr::RootPrefix("a.b.c".into()),
        FilesetExpr::RootPrefix("".into()),
        FilesetExpr::Glob("src/auth/".into()),
        // Single-star and `?` globs
        FilesetExpr::Glob("*.md".into()),
        FilesetExpr::Glob("src/*.rs".into()),
        FilesetExpr::Glob("src/v?/mod.rs".into()),
        FilesetExpr::Glob("src/*/*.rs".into()),
        FilesetExpr::Glob("docs/*/*.md".into()),
        FilesetExpr::Glob("a.b.c/*.tar.gz".into()),
        FilesetExpr::Glob("assets/*logo*.png".into()),
        FilesetExpr::Glob("src/array[0]/*.rs".into()),
        FilesetExpr::Glob("docs/[draft]/*.md".into()),
        // Multi-segment `**` globs
        FilesetExpr::Glob("src/**".into()),
        FilesetExpr::Glob("**/*.rs".into()),
        FilesetExpr::Glob("**/*.generated.rs".into()),
        FilesetExpr::Glob("crates/**/deep.rs".into()),
        FilesetExpr::Glob("**/notes.md".into()),
        FilesetExpr::Glob("**/*".into()),
        FilesetExpr::Glob("**".into()),
        FilesetExpr::Glob("docs/**".into()),
        FilesetExpr::Glob("i18n/**/*.json".into()),
        FilesetExpr::Glob("pkg/**/*.rs".into()),
    ];

    let mut rng = XorShift64::new(0x1000_f11e_5e75_5858);

    for i in 0..1_000usize {
        let depth = 1 + (i % 5);
        let expr = gen_random_fileset(&mut rng, depth, &leaves);
        let rendered = render_fileset(&expr);
        let parsed = parse_fileset(&rendered).unwrap_or_else(|e| {
            panic!("fileset #{i}: round-trip parse_fileset(`{rendered}`) failed: {e}")
        });
        assert_eq!(
            parsed, expr,
            "fileset #{i}: parsed AST != original AST for `{rendered}`"
        );

        for &path in paths {
            let expected = ref_matches_fileset(&expr, path);
            let actual = matches_fileset(&expr, path);
            let actual_parsed = matches_fileset(&parsed, path);
            assert_eq!(
                actual, expected,
                "fileset #{i}: matches_fileset mismatch on path `{path}` for expr `{rendered}`"
            );
            assert_eq!(
                actual_parsed, expected,
                "fileset #{i}: parsed matches_fileset mismatch on path `{path}` for `{rendered}`"
            );

            // Verify cross-OS path normalization (`\` separators and leading `./`) on a deterministic slice.
            if i % 20 == 0 {
                let win_path = path.replace('/', "\\");
                let dot_path = format!("./{path}");
                assert_eq!(matches_fileset(&expr, &win_path), expected);
                assert_eq!(matches_fileset(&expr, &dot_path), expected);
            }
        }
    }

    // Bare (unquoted) fileset parser syntax sanity checks.
    for (raw, must_match, must_not_match) in [
        ("root:src/auth", "src/auth/jwt.rs", "src/lib.rs"),
        (
            "glob:src/**/*.rs & ~**/*.generated.rs",
            "src/auth/jwt.rs",
            "src/auth/session.generated.rs",
        ),
        (
            "docs/*.md | .arks/resolvers.toml",
            ".arks/resolvers.toml",
            "src/lib.rs",
        ),
        ("all() ~ root:crates", "README.md", "crates/app/Cargo.toml"),
    ] {
        let fs = parse_fileset(raw).unwrap();
        assert!(
            matches_fileset(&fs, must_match),
            "`{raw}` should match `{must_match}`"
        );
        assert!(
            !matches_fileset(&fs, must_not_match),
            "`{raw}` should not match `{must_not_match}`"
        );
    }
}

#[test]
fn g58_adversarial_malformed_deep_nesting_and_unborn_zero_panics() {
    // 1. Deep nesting limits MUST fail closed (is_err()) without stack overflow.
    let deep_parens = format!("{}@{}", "(".repeat(200), ")".repeat(200));
    let deep_not = format!("{}@", "~".repeat(200));
    let deep_ancestors = format!("{}@", "::".repeat(200));
    let deep_heads = format!("{}@{}", "heads(".repeat(200), ")".repeat(200));
    let deep_fs_not = format!("{}a", "~".repeat(200));
    let deep_fs_parens = format!("{}a{}", "(".repeat(200), ")".repeat(200));
    let deep_file_pred = format!("file({deep_fs_not})");

    assert!(
        parse_revset(&deep_parens).is_err(),
        "200 nested parens must fail closed"
    );
    assert!(
        parse_revset(&deep_not).is_err(),
        "200 nested `~` prefixes must fail closed"
    );
    assert!(
        parse_revset(&deep_ancestors).is_err(),
        "200 nested `::` prefixes must fail closed"
    );
    assert!(
        parse_revset(&deep_heads).is_err(),
        "200 nested `heads(...)` calls must fail closed"
    );
    assert!(
        parse_fileset(&deep_fs_not).is_err(),
        "200 nested fileset `~` prefixes must fail closed"
    );
    assert!(
        parse_fileset(&deep_fs_parens).is_err(),
        "200 nested fileset parens must fail closed"
    );
    assert!(
        parse_revset(&deep_file_pred).is_err(),
        "deeply nested fileset inside file(...) must fail closed"
    );

    // Moderate nesting well below depth 64 must still succeed.
    let ok_parens = format!("{}@{}", "(".repeat(12), ")".repeat(12));
    assert!(parse_revset(&ok_parens).is_ok());
    let ok_fs_not = format!("{}a", "~".repeat(12));
    assert!(parse_fileset(&ok_fs_not).is_ok());

    // 2. Unborn empty Git repository safety: all built-in functions return Ok(vec![]).
    let unborn_dir = TempDir::new().unwrap();
    let unborn_repo = init_repo(unborn_dir.path());
    let unborn_kstore = KineticStore::open(unborn_repo.common_dir()).unwrap();
    let unborn_dag = KineticDag::build_from_repo(&unborn_repo, &[]).unwrap();
    assert!(unborn_dag.nodes.is_empty());
    let unborn_view = RepoView::default();
    let unborn_ctx = RevsetContext::new(&unborn_repo, &unborn_kstore, &unborn_dag, &unborn_view);

    for expr_str in [
        "@",
        "HEAD",
        "trunk()",
        "all()",
        "none()",
        "mutable()",
        "immutable()",
        "heads(all())",
        "roots(all())",
        "conflicts()",
        "divergent()",
        "verified()",
        "unverified()",
        "leased()",
        "file(\"a\")",
        "author(\"x\")",
        "description(\"y\")",
        "mine()",
        "bookmark()",
        "agent(\"*\")",
        "@-",
        "@+",
        "::@",
        "@::",
        "trunk()..@",
        "all() & ~none()",
    ] {
        let got = evaluate(expr_str, &unborn_ctx).unwrap_or_else(|e| {
            panic!("unborn repo revset `{expr_str}` returned unexpected error: {e}")
        });
        assert!(
            got.is_empty(),
            "unborn repo revset `{expr_str}` must return empty vec, got {got:?}"
        );
    }

    // 3. 500 seeded random malformed / garbage / UTF-8 / unbalanced-quote strings -> zero panics!
    let mut rng = XorShift64::new(0xbad0_f00d_5858_0500);
    let alphabet: &[&str] = &[
        "(",
        ")",
        "~",
        "|",
        "&",
        "::",
        "..",
        "+",
        "-",
        "@",
        ",",
        "\"",
        "'",
        "\\",
        ":",
        "*",
        "?",
        "/",
        " ",
        "\t",
        "\n",
        "\0",
        "all",
        "none",
        "file",
        "heads",
        "author",
        "root:",
        "glob:",
        "caf\u{00e9}",
        "\u{03b1}\u{03b2}",
        "\u{2603}",
        "[0]",
        "foo",
        "!",
        "$",
        "###",
    ];

    let fixed_malformed: &[&str] = &[
        "",
        "   \t\n  ",
        "(",
        ")",
        "((@",
        "@))",
        "\"",
        "'",
        "\"unterminated\\",
        "author(\"unterminated",
        "file(",
        "file()",
        "file(\")",
        "file(caf\u{00e9}",
        "all(@)",
        "none(trunk())",
        "unknown_fn(@)",
        "@ |",
        "& @",
        "~",
        "::",
        ".. ..",
        ":: ::",
        "heads(",
        "roots(@, @)",
        "bookmark(1, 2)",
        "change()",
        "description()",
    ];

    for &s in fixed_malformed {
        assert!(
            parse_revset(s).is_err(),
            "known malformed revset `{s:?}` should fail closed"
        );
        let _ = parse_fileset(s);
    }

    for _ in 0..500usize {
        let len = 1 + rng.next_usize(24);
        let mut s = String::new();
        for _ in 0..len {
            s.push_str(alphabet[rng.next_usize(alphabet.len())]);
        }
        if let Ok(ast) = parse_revset(&s) {
            let opt = optimize(ast.clone());
            let _ = evaluate_expr(&ast, &unborn_ctx);
            let _ = evaluate_expr(&opt, &unborn_ctx);
        }
        if let Ok(fs) = parse_fileset(&s) {
            let _ = matches_fileset(&fs, "src/lib.rs");
            let _ = matches_fileset(&fs, "docs/caf\u{00e9}/notes.md");
        }
    }

    // 4. Ambiguous short OID prefix MUST fail closed (Err / AmbiguousPrefix).
    let amb_dir = TempDir::new().unwrap();
    let mut amb_repo = init_repo(amb_dir.path());
    let amb_kstore = KineticStore::open(amb_repo.common_dir()).unwrap();
    let b = put_blob(&mut amb_repo, b"ambiguous payload\n");
    let t = put_tree(
        &mut amb_repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "a.txt".into(),
            oid: b,
        }],
    );

    // Deterministically find two real SHA-1 commits sharing an identical 4-hex-char prefix
    // purely in memory (birthday bound ~320 hashes -> <1ms), then write only those two commits!
    let mut seen: HashMap<String, Vec<u8>> = HashMap::new();
    let (payload_a, payload_b, shared_prefix) = (0u64..)
        .find_map(|nonce| {
            let s = sig("Ambiguous", 1_700_000_000 + nonce as i64);
            let commit = Commit {
                tree: t,
                parents: vec![],
                author: s.clone(),
                committer: s,
                gpgsig: None,
                message: format!("ambiguous probe {nonce}\n"),
            };
            let payload = commit.encode().unwrap();
            let digest = hash_object(ObjectFormat::Sha1, "commit", &payload).unwrap();
            let oid = Oid::from_bytes(OidKind::Sha1, digest.as_bytes()).unwrap();
            let pfx = oid.to_hex()[..4].to_string();
            seen.insert(pfx.clone(), payload.clone())
                .map(|prev| (prev, payload, pfx))
        })
        .expect("birthday collision on 16-bit prefix must terminate");

    let oid_a = amb_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload_a),
        )
        .unwrap();
    let oid_b = amb_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload_b),
        )
        .unwrap();
    assert_ne!(oid_a, oid_b);
    assert_eq!(&oid_a.to_hex()[..4], shared_prefix);
    assert_eq!(&oid_b.to_hex()[..4], shared_prefix);

    let amb_dag = KineticDag::build_from_repo(&amb_repo, &[oid_a, oid_b]).unwrap();
    let amb_view = RepoView::default();
    let amb_ctx = RevsetContext::new(&amb_repo, &amb_kstore, &amb_dag, &amb_view);

    let amb_res = evaluate(&shared_prefix, &amb_ctx);
    assert!(
        matches!(amb_res, Err(RevsetError::AmbiguousPrefix(_))),
        "ambiguous 4-char OID prefix `{shared_prefix}` must fail closed with AmbiguousPrefix, got {amb_res:?}"
    );
    let compound_res = evaluate(&format!("{shared_prefix} | all()"), &amb_ctx);
    assert!(
        compound_res.is_err(),
        "ambiguous prefix inside compound revset must fail closed, got {compound_res:?}"
    );

    // Unambiguous full OIDs still resolve cleanly to exact singleton commits.
    assert_eq!(evaluate(&oid_a.to_hex(), &amb_ctx).unwrap(), vec![oid_a]);
    assert_eq!(evaluate(&oid_b.to_hex(), &amb_ctx).unwrap(), vec![oid_b]);
}
