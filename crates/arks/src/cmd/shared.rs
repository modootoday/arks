//! Shared CLI wiring helpers (composition root helpers — not domain owners).
//! Pure tree/ancestry/patch/bundle logic lives in library rings.

use crate::cmd::submodule_state::index_entry_is_gitlink;
use crate::error::{CliError, CliResult};
use arks_object::Signature;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn flatten_tree(
    repo: &Repository,
    tree_oid: &Oid,
    prefix: &str,
    out: &mut HashMap<String, Oid>,
) -> CliResult<()> {
    Ok(arks_repo::flatten_tree(repo, tree_oid, prefix, out)?)
}

pub(crate) fn head_blob_map(repo: &Repository) -> CliResult<HashMap<String, Oid>> {
    Ok(arks_repo::head_blob_map(repo)?)
}

pub(crate) fn tree_blob_map(repo: &Repository, rev_oid: &Oid) -> CliResult<HashMap<String, Oid>> {
    Ok(arks_repo::tree_blob_map(repo, rev_oid)?)
}

/// `ancestor` is reachable from `tip` through any parents (git-merge-base --is-ancestor).
pub(crate) fn is_ancestor(repo: &Repository, ancestor: &Oid, tip: &Oid) -> CliResult<bool> {
    Ok(ancestor == tip || arks_repo::ancestor_set(repo, *tip)?.contains(ancestor))
}

/// Every commit reachable from `tip` (including it).
pub(crate) fn is_ancestor_set(
    repo: &Repository,
    tip: Oid,
) -> CliResult<std::collections::HashSet<Oid>> {
    let mut set = arks_repo::ancestor_set(repo, tip)?;
    set.insert(tip);
    Ok(set)
}

/// Resolve a revision per gitrevisions(7) (claimed subset): full or abbreviated
/// hex, `HEAD`/`@`, `FETCH_HEAD`, ref DWIM (`refs/`, heads, remotes, tags),
/// `<rev>@{u}` / `@{upstream}`, any chain of `~N`, `^N`, `^`, `^{<type>}`,
/// `^{}` suffixes, `<rev>:<path>` (tree entry) and `:<path>` / `:<n>:<path>`
/// (index entry). `~`/`^N` peel annotated tags to their commit first.
/// `:/<text>`, `<rev>^{/<text>}` and `<refname>@{<date>}` are resolved by
/// `cmd::rev_spellings`.
/// Cite: <https://git-scm.com/docs/gitrevisions#_specifying_revisions>.
pub(crate) fn resolve_rev(repo: &Repository, rev: &str) -> CliResult<Oid> {
    if let Some(text) = rev.strip_prefix(":/").filter(|t| !t.is_empty()) {
        return crate::cmd::rev_spellings::search_all_refs(repo, text)?
            .ok_or_else(|| CliError::Msg(format!("unknown revision: {rev}")));
    }
    if let Some(rest) = rev.strip_prefix(':') {
        return resolve_index_path(repo, rev, rest);
    }
    if let Some(colon) = rev_path_colon(rev) {
        let (r, path) = (&rev[..colon], &rev[colon + 1..]);
        let tree = peel_to_kind(repo, &resolve_rev(repo, r)?, ObjKind::Tree, rev)?;
        return tree_entry_at(repo, &tree, path)
            .ok_or_else(|| CliError::fatal(format!("path '{path}' does not exist in '{r}'")));
    }
    let cut = rev
        .char_indices()
        .find(|(i, c)| (*c == '~' || *c == '^') && *i > 0)
        .map(|(i, _)| i)
        .unwrap_or(rev.len());
    let (base, mut ops) = rev.split_at(cut);
    let mut oid = resolve_rev_base(repo, base)?;
    while !ops.is_empty() {
        let op = ops.as_bytes()[0];
        if op == b'^' && ops[1..].starts_with("{/") {
            let unknown = || CliError::Msg(format!("unknown revision: {rev}"));
            let close = crate::cmd::rev_spellings::search_close(ops).ok_or_else(unknown)?;
            let text = &ops[3..close];
            ops = &ops[close + 1..];
            oid = peel_to_kind(repo, &oid, ObjKind::Commit, rev)?;
            if !text.is_empty() {
                oid =
                    crate::cmd::rev_spellings::search_from(repo, oid, text).ok_or_else(unknown)?;
            }
            continue;
        }
        if op == b'^' && ops[1..].starts_with('{') {
            let close = ops
                .find('}')
                .ok_or_else(|| CliError::Msg(format!("unknown revision: {rev}")))?;
            let want = &ops[2..close];
            ops = &ops[close + 1..];
            oid = match want {
                "" => peel_tags(repo, &oid)?,
                "commit" => peel_to_kind(repo, &oid, ObjKind::Commit, rev)?,
                "tree" => peel_to_kind(repo, &oid, ObjKind::Tree, rev)?,
                "object" => oid,
                "blob" | "tag" => {
                    let k = repo.get_object(&oid)?.kind;
                    if k.as_str() != want {
                        return Err(CliError::Msg(format!("{rev}: not a {want}")));
                    }
                    oid
                }
                _ => return Err(CliError::Msg(format!("unknown revision: {rev}"))),
            };
            continue;
        }
        let digits: String = ops[1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        ops = &ops[1 + digits.len()..];
        let n: usize = if digits.is_empty() {
            1
        } else {
            digits
                .parse()
                .map_err(|_| CliError::Msg(format!("unknown revision: {rev}")))?
        };
        oid = peel_to_kind(repo, &oid, ObjKind::Commit, rev)?;
        if op == b'~' {
            let graph = if n >= 4 {
                crate::cmd::commit_graph::CommitGraphIndex::open(repo)
            } else {
                None
            };
            for _ in 0..n {
                if let Some(Some(p1)) = graph.as_ref().and_then(|g| g.first_parent(&oid)) {
                    oid = p1;
                    continue;
                }
                oid = commit_first_parent_fast(repo, &oid)?
                    .ok_or_else(|| CliError::Msg(format!("{rev}: no first parent")))?;
            }
        } else if n > 0 {
            oid = *commit_parents_fast(repo, &oid)?
                .get(n - 1)
                .ok_or_else(|| CliError::Msg(format!("{rev}: no parent {n}")))?;
        }
    }
    Ok(oid)
}

/// Fast zero-String-allocation extraction of a commit's first parent OID.
pub(crate) fn commit_first_parent_fast(repo: &Repository, oid: &Oid) -> CliResult<Option<Oid>> {
    if repo.is_shallow_commit(oid) {
        return Ok(None);
    }
    repo.store().visit_object(oid, |kind, payload| {
        if kind != arks_object::ObjectKind::Commit {
            return Err(CliError::Msg(format!("{}: not a commit", oid.to_hex())));
        }
        for line in payload.split(|&b| b == b'\n') {
            if line.is_empty() || line.starts_with(b"author ") {
                break;
            }
            if let Some(rest) = line.strip_prefix(b"parent ") {
                let s = std::str::from_utf8(rest)
                    .map_err(|_| CliError::Msg("invalid commit parent utf-8".into()))?;
                return Ok(Some(Oid::from_hex(s)?));
            }
        }
        Ok(None)
    })?
}

/// Fast zero-String-allocation extraction of a commit's parent OID list.
pub(crate) fn commit_parents_fast(repo: &Repository, oid: &Oid) -> CliResult<Vec<Oid>> {
    let mut parents = Vec::new();
    commit_parents_fast_into(repo, oid, &mut parents)?;
    Ok(parents)
}

/// Fast zero-String-allocation extraction of a commit's parent OID list into `out`.
pub(crate) fn commit_parents_fast_into(
    repo: &Repository,
    oid: &Oid,
    out: &mut Vec<Oid>,
) -> CliResult<()> {
    out.clear();
    if repo.is_shallow_commit(oid) {
        return Ok(());
    }
    repo.store().visit_object(oid, |kind, payload| {
        if kind != arks_object::ObjectKind::Commit {
            return Err(CliError::Msg(format!("{}: not a commit", oid.to_hex())));
        }
        for line in payload.split(|&b| b == b'\n') {
            if line.is_empty() || line.starts_with(b"author ") {
                break;
            }
            if let Some(rest) = line.strip_prefix(b"parent ") {
                let s = std::str::from_utf8(rest)
                    .map_err(|_| CliError::Msg("invalid commit parent utf-8".into()))?;
                out.push(Oid::from_hex(s)?);
            }
        }
        Ok(())
    })?
}

/// Fast zero-String-allocation extraction of a commit's root tree OID.
pub(crate) fn commit_tree_fast(repo: &Repository, oid: &Oid) -> CliResult<Oid> {
    repo.store().visit_object(oid, |kind, payload| {
        if kind != arks_object::ObjectKind::Commit {
            return Err(CliError::Msg(format!("{}: not a commit", oid.to_hex())));
        }
        for line in payload.split(|&b| b == b'\n') {
            if line.is_empty() {
                break;
            }
            if let Some(rest) = line.strip_prefix(b"tree ") {
                let s = std::str::from_utf8(rest)
                    .map_err(|_| CliError::Msg("invalid commit tree utf-8".into()))?;
                return Ok(Oid::from_hex(s)?);
            }
        }
        Err(CliError::Msg(format!(
            "{}: commit missing tree",
            oid.to_hex()
        )))
    })?
}

/// Lightweight commit header parsed without allocating author/committer/message strings.
#[derive(Clone, Debug)]
pub(crate) struct CommitLite {
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub committer_ts: i64,
}

fn parse_commit_lite(
    oid: &Oid,
    kind: arks_object::ObjectKind,
    payload: &[u8],
) -> CliResult<CommitLite> {
    if kind != arks_object::ObjectKind::Commit {
        return Err(CliError::Msg(format!("{}: not a commit", oid.to_hex())));
    }
    let mut tree: Option<Oid> = None;
    let mut parents = Vec::new();
    let mut committer_ts: i64 = 0;
    for line in payload.split(|&b| b == b'\n') {
        if line.is_empty() {
            break;
        }
        if let Some(rest) = line.strip_prefix(b"tree ") {
            let s = std::str::from_utf8(rest)
                .map_err(|_| CliError::Msg("invalid commit tree utf-8".into()))?;
            tree = Some(Oid::from_hex(s)?);
        } else if let Some(rest) = line.strip_prefix(b"parent ") {
            let s = std::str::from_utf8(rest)
                .map_err(|_| CliError::Msg("invalid commit parent utf-8".into()))?;
            parents.push(Oid::from_hex(s)?);
        } else if let Some(rest) = line.strip_prefix(b"committer ") {
            // Format: `Name <email> <unix_ts> <tz>`
            if let Some(gt) = rest.iter().rposition(|&b| b == b'>') {
                let tail = &rest[gt + 1..];
                if let Ok(s) = std::str::from_utf8(tail)
                    && let Some(ts_str) = s.split_whitespace().next()
                    && let Ok(ts) = ts_str.parse::<i64>()
                {
                    committer_ts = ts;
                }
            }
            break;
        }
    }
    let tree =
        tree.ok_or_else(|| CliError::Msg(format!("{}: commit missing tree", oid.to_hex())))?;
    Ok(CommitLite {
        tree,
        parents,
        committer_ts,
    })
}

/// Zero-payload-allocation commit header parse for pass-through walks (e.g. `blame`).
pub(crate) fn read_commit_lite_only(repo: &Repository, oid: &Oid) -> CliResult<CommitLite> {
    let mut lite = repo
        .store()
        .visit_object(oid, |kind, payload| parse_commit_lite(oid, kind, payload))??;
    if repo.is_shallow_commit(oid) {
        lite.parents.clear();
    }
    Ok(lite)
}

/// Read a commit object once and parse only `tree`, `parent`, and committer timestamp.
/// Returns the backing `Arc<RawObject>` so callers that keep the commit can decode the
/// full `Commit` without a second object-store lookup.
pub(crate) fn read_commit_lite(
    repo: &Repository,
    oid: &Oid,
) -> CliResult<(CommitLite, std::sync::Arc<arks_object::RawObject>)> {
    let obj = repo.store().get_shared(oid)?;
    let mut lite = parse_commit_lite(oid, obj.kind, &obj.payload)?;
    if repo.is_shallow_commit(oid) {
        lite.parents.clear();
    }
    Ok((lite, obj))
}

/// Peel target for `^{<type>}` and tree-ish contexts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjKind {
    Commit,
    Tree,
}

/// Byte offset of the `<rev>:<path>` separator (outside any `@{...}`).
fn rev_path_colon(rev: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in rev.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// Target of an annotated tag object (`object <hex>` header line).
pub(crate) fn tag_target(payload: &[u8]) -> Option<Oid> {
    let text = String::from_utf8_lossy(payload);
    text.lines()
        .take_while(|l| !l.is_empty())
        .find_map(|l| l.strip_prefix("object "))
        .and_then(|h| Oid::from_hex(h.trim()).ok())
}

/// Recursively dereference annotated tags (`<rev>^{}`).
pub(crate) fn peel_tags(repo: &Repository, oid: &Oid) -> CliResult<Oid> {
    let mut cur = *oid;
    loop {
        let obj = repo.store().get_shared(&cur)?;
        if obj.kind != arks_object::ObjectKind::Tag {
            return Ok(cur);
        }
        cur = tag_target(&obj.payload)
            .ok_or_else(|| CliError::Msg(format!("bad tag object {}", cur.to_hex())))?;
    }
}

/// Peel tags (and commit -> tree) until an object of `want` kind is reached.
pub(crate) fn peel_to_kind(
    repo: &Repository,
    oid: &Oid,
    want: ObjKind,
    rev: &str,
) -> CliResult<Oid> {
    let cur = peel_tags(repo, oid)?;
    let obj = repo.store().get_shared(&cur)?;
    match (obj.kind, want) {
        (arks_object::ObjectKind::Commit, ObjKind::Commit)
        | (arks_object::ObjectKind::Tree, ObjKind::Tree) => Ok(cur),
        (arks_object::ObjectKind::Commit, ObjKind::Tree) => commit_tree_fast(repo, &cur),
        _ => Err(CliError::Msg(format!(
            "{rev}: expected {}",
            if want == ObjKind::Commit {
                "commit"
            } else {
                "tree"
            }
        ))),
    }
}

/// Zero-allocation walk of `path` inside `tree`, returning `(TreeMode, Oid)`.
/// Empty path or `.` returns `(TreeMode::Tree, *tree)`.
pub(crate) fn tree_entry_mode_at(
    repo: &Repository,
    tree: &Oid,
    path: &str,
) -> Option<(arks_object::TreeMode, Oid)> {
    let mut cur = *tree;
    let mut cur_mode = arks_object::TreeMode::Tree;
    let oid_kind = repo.oid_kind();
    for comp in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
        if !cur_mode.is_tree() {
            return None;
        }
        let (mode, oid) = tree_single_entry(repo, &cur, oid_kind, comp)?;
        cur_mode = mode;
        cur = oid;
    }
    Some((cur_mode, cur))
}

#[inline]
fn tree_single_entry(
    repo: &Repository,
    tree: &Oid,
    oid_kind: arks_oid::OidKind,
    name: &str,
) -> Option<(arks_object::TreeMode, Oid)> {
    let obj = repo.store().get_shared(tree).ok()?;
    if obj.kind != arks_object::ObjectKind::Tree {
        return None;
    }
    arks_object::Tree::find_raw_entry(&obj.payload, oid_kind, name.as_bytes()).ok()?
}

/// Result of comparing a literal path across two trees with subtree OID short-circuiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TreePathCmp {
    /// Both trees map `path` identically (including both absent or identical ancestor subtree).
    Same,
    /// Trees differ at `path`; carries the resolved `(mode, oid)` in `tree_b`, if any.
    Differs(Option<(arks_object::TreeMode, Oid)>),
}

/// Compare `path` simultaneously in `tree_a` and `tree_b`, short-circuiting immediately
/// at the first ancestor directory whose subtree OID is equal in both trees.
pub(crate) fn compare_path_in_trees(
    repo: &Repository,
    tree_a: &Oid,
    tree_b: &Oid,
    path: &str,
    want_dir: bool,
) -> TreePathCmp {
    if tree_a == tree_b {
        return TreePathCmp::Same;
    }
    let oid_kind = repo.oid_kind();
    let mut parts = path
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .peekable();
    if parts.peek().is_none() {
        return TreePathCmp::Differs(Some((arks_object::TreeMode::Tree, *tree_b)));
    }
    let mut cur_a = *tree_a;
    let mut cur_b = *tree_b;
    while let Some(comp) = parts.next() {
        let is_last = parts.peek().is_none();
        let ea = tree_single_entry(repo, &cur_a, oid_kind, comp);
        let eb = tree_single_entry(repo, &cur_b, oid_kind, comp);
        if ea == eb {
            return TreePathCmp::Same;
        }
        if is_last {
            let fa = if want_dir {
                ea.filter(|(m, _)| m.is_tree())
            } else {
                ea
            };
            let fb = if want_dir {
                eb.filter(|(m, _)| m.is_tree())
            } else {
                eb
            };
            return if fa == fb {
                TreePathCmp::Same
            } else {
                TreePathCmp::Differs(fb)
            };
        }
        match (ea, eb) {
            (Some((ma, oa)), Some((mb, ob))) if ma.is_tree() && mb.is_tree() => {
                cur_a = oa;
                cur_b = ob;
            }
            (a_opt, b_opt) => {
                let mut cur_opt_a = a_opt.filter(|(m, _)| m.is_tree());
                let mut cur_opt_b = b_opt.filter(|(m, _)| m.is_tree());
                for rest in parts {
                    cur_opt_a = cur_opt_a.and_then(|(m, o)| {
                        if !m.is_tree() {
                            return None;
                        }
                        tree_single_entry(repo, &o, oid_kind, rest)
                    });
                    cur_opt_b = cur_opt_b.and_then(|(m, o)| {
                        if !m.is_tree() {
                            return None;
                        }
                        tree_single_entry(repo, &o, oid_kind, rest)
                    });
                    if cur_opt_a.is_none() && cur_opt_b.is_none() {
                        return TreePathCmp::Same;
                    }
                }
                let fa = cur_opt_a.filter(|(m, _)| !want_dir || m.is_tree());
                let fb = cur_opt_b.filter(|(m, _)| !want_dir || m.is_tree());
                return if fa == fb {
                    TreePathCmp::Same
                } else {
                    TreePathCmp::Differs(fb)
                };
            }
        }
    }
    TreePathCmp::Same
}

/// Object at `path` below `tree` (empty path = the tree itself).
pub(crate) fn tree_entry_at(repo: &Repository, tree: &Oid, path: &str) -> Option<Oid> {
    tree_entry_mode_at(repo, tree, path).map(|(_, oid)| oid)
}

/// `:<path>` / `:<n>:<path>` -- blob recorded in the index at stage `n` (default 0).
fn resolve_index_path(repo: &Repository, rev: &str, rest: &str) -> CliResult<Oid> {
    let (stage, path) = match rest.split_once(':') {
        Some((n, p)) if n.len() == 1 && n.as_bytes()[0].is_ascii_digit() => {
            (u16::from(n.as_bytes()[0] - b'0'), p)
        }
        _ => (0, rest),
    };
    let index = crate::util::read_index(repo)?;
    index
        .entries
        .iter()
        .find(|e| e.path == path && e.stage() == stage)
        .map(|e| e.oid)
        .ok_or_else(|| {
            CliError::fatal(format!(
                "path '{path}' does not exist (neither on disk nor in the index) ({rev})"
            ))
        })
}

fn resolve_rev_base(repo: &Repository, rev: &str) -> CliResult<Oid> {
    if let Ok(oid) = Oid::from_hex(rev) {
        return Ok(oid);
    }
    if rev == "HEAD" || rev == "@" {
        return Ok(repo.head_oid()?);
    }
    if let Some(o) = resolve_reflog_spec(repo, rev)? {
        return Ok(o);
    }
    for suffix in ["@{upstream}", "@{u}", "@{UPSTREAM}", "@{U}"] {
        if let Some(branch) = rev.strip_suffix(suffix) {
            return resolve_upstream(repo, branch);
        }
    }
    if rev == "FETCH_HEAD" {
        let text = fs::read_to_string(repo.git_dir().join("FETCH_HEAD"))
            .map_err(|_| CliError::Msg("unknown revision: FETCH_HEAD".into()))?;
        let hex = text.split_whitespace().next().unwrap_or("");
        return Oid::from_hex(hex).map_err(|_| CliError::Msg("bad FETCH_HEAD".into()));
    }
    // `<refname>`: the name itself, then the gitrevisions lookup order below
    // `refs/` (so `heads/side` and a remote's `HEAD` resolve).
    if let Ok(oid) = repo.refs().resolve(rev) {
        return Ok(oid);
    }
    if let Some((_, oid)) = crate::cmd::rev_spellings::lookup_ref(repo, rev) {
        return Ok(oid);
    }
    if let Some(oid) = resolve_abbrev(repo, rev)? {
        return Ok(oid);
    }
    Err(CliError::Msg(format!("unknown revision: {rev}")))
}

/// `<ref>@{<n>}` (n-th prior value from the ref's reflog; `@{n}` = current
/// branch) and `@{-<n>}` (n-th previously checked-out branch from the HEAD
/// reflog `checkout: moving from X to Y` entries).
/// Cite: <https://git-scm.com/docs/gitrevisions> (`@{<n>}`, `@{-<n>}`).
fn resolve_reflog_spec(repo: &Repository, rev: &str) -> CliResult<Option<Oid>> {
    let Some(open) = rev.find("@{") else {
        return Ok(None);
    };
    let Some(inner) = rev[open + 2..].strip_suffix('}') else {
        return Ok(None);
    };
    let base = &rev[..open];
    if let Some(n) = inner.strip_prefix('-') {
        let Ok(n) = n.parse::<usize>() else {
            return Ok(None);
        };
        if !base.is_empty() || n == 0 {
            return Ok(None);
        }
        let mut seen = 0;
        for (_, _, msg) in crate::reflog::read_entries(repo, "HEAD").iter().rev() {
            if let Some(rest) = msg.strip_prefix("checkout: moving from ")
                && let Some((from, _)) = rest.split_once(" to ")
            {
                seen += 1;
                if seen == n {
                    return resolve_rev(repo, from).map(Some);
                }
            }
        }
        return Err(CliError::fatal(format!(
            "{rev}: not enough branch switches"
        )));
    }
    let at_time = crate::cmd::rev_spellings::selector_time(inner);
    let nth = inner.parse::<usize>().ok();
    if at_time.is_none() && nth.is_none() {
        return Ok(None);
    }
    let refname = match base {
        "" => match repo.head_target()? {
            RefTarget::Symbolic(s) => s,
            RefTarget::Direct(_) => "HEAD".to_string(),
        },
        "HEAD" | "@" => "HEAD".to_string(),
        b if b.starts_with("refs/") => b.to_string(),
        b => reflog_base_refname(repo, b),
    };
    if let Some(time) = at_time {
        // `<refname>@{<date>}`; with no reflog the spelling names nothing.
        let shown = match base {
            "" => refname.strip_prefix("refs/heads/").unwrap_or("HEAD"),
            b => b,
        };
        return Ok(crate::cmd::rev_spellings::reflog_value_at(
            repo, &refname, shown, time,
        ));
    }
    let Some(n) = nth else {
        return Ok(None);
    };
    let entries = crate::reflog::read_entries(repo, &refname);
    if n < entries.len() {
        return Ok(Some(entries[entries.len() - 1 - n].1));
    }
    if n == entries.len()
        && let Some((Some(old), _, _)) = entries.first()
    {
        return Ok(Some(*old));
    }
    Err(CliError::fatal(format!(
        "log for '{}' only has {} entries",
        base.trim_start_matches("refs/heads/"),
        entries.len()
    )))
}

/// Full ref name for the short `<refname>` in `<refname>@{<n>}`: the first
/// existing ref in the gitrevisions lookup order (`refs/<name>`,
/// `refs/tags/<name>`, `refs/heads/<name>`, `refs/remotes/<name>`), so
/// `stash@{0}` reads the `refs/stash` log. An unknown name keeps the branch
/// spelling for the error message.
/// Cite: <https://git-scm.com/docs/gitrevisions> (`<refname>`).
fn reflog_base_refname(repo: &Repository, base: &str) -> String {
    crate::cmd::rev_spellings::lookup_ref(repo, base)
        .map_or_else(|| format!("refs/heads/{base}"), |(name, _)| name)
}

/// `<branch>@{upstream}` → `refs/remotes/<remote>/<merge-branch>` from
/// `branch.<name>.remote` / `branch.<name>.merge`.
fn resolve_upstream(repo: &Repository, branch: &str) -> CliResult<Oid> {
    let name = if branch.is_empty() || branch == "HEAD" {
        match repo.head_target()? {
            RefTarget::Symbolic(s) => s.trim_start_matches("refs/heads/").to_string(),
            RefTarget::Direct(_) => {
                return Err(CliError::Msg("HEAD does not point to a branch".into()));
            }
        }
    } else {
        branch.to_string()
    };
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let remote = cfg.get(&format!("branch.{name}.remote"));
    let merge = cfg.get(&format!("branch.{name}.merge"));
    let (Some(remote), Some(merge)) = (remote, merge) else {
        return Err(CliError::Msg(format!(
            "no upstream configured for branch '{name}'"
        )));
    };
    let short = merge.trim_start_matches("refs/heads/");
    let full = if remote == "." {
        format!("refs/heads/{short}")
    } else {
        format!("refs/remotes/{remote}/{short}")
    };
    Ok(repo.refs().resolve(&full)?)
}

/// Approximate packed object count per Git `packfile.c:repo_approximate_object_count`:
/// sums `fanout[255]` (`num_objects`) across all pack `.idx` headers in O(num_packs).
pub(crate) fn approximate_packed_object_count(repo: &Repository) -> u64 {
    use std::io::Read as _;
    let pack_dir = repo.store().objects_dir().join("pack");
    let Ok(rd) = fs::read_dir(&pack_dir) else {
        return 0;
    };
    let mut total: u64 = 0;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        let Ok(mut f) = fs::File::open(&path) else {
            continue;
        };
        let mut hdr = [0u8; 1032];
        let mut read_n = 0usize;
        while read_n < hdr.len() {
            match f.read(&mut hdr[read_n..]) {
                Ok(0) => break,
                Ok(n) => read_n += n,
                Err(_) => break,
            }
        }
        let count = if read_n >= 1032 && hdr[0..4] == [0xff, b't', b'O', b'c'] {
            u32::from_be_bytes([hdr[1028], hdr[1029], hdr[1030], hdr[1031]]) as u64
        } else if read_n >= 1024 {
            u32::from_be_bytes([hdr[1020], hdr[1021], hdr[1022], hdr[1023]]) as u64
        } else {
            0
        };
        total = total.saturating_add(count);
    }
    total
}

/// Auto abbreviation length for an approximate object count per Git `object-name.c`
/// (`repo_find_unique_abbrev_r`, `FALLBACK_DEFAULT_ABBREV = 7`).
pub(crate) fn auto_abbrev_for_count(count: u64, hex_len: usize) -> usize {
    const FALLBACK_DEFAULT_ABBREV: usize = 7;
    let msb = if count == 0 {
        0usize
    } else {
        (u64::BITS - 1 - count.leading_zeros()) as usize
    };
    let bits = msb + 1;
    bits.div_ceil(2).clamp(FALLBACK_DEFAULT_ABBREV, hex_len)
}

/// Default object-ID abbreviation length honoring `core.abbrev` (`auto` | `no` | `<n>`)
/// and Git's `repo_approximate_object_count` auto-scaling (git-config `core.abbrev`).
pub(crate) fn default_abbrev_len(repo: &Repository) -> usize {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    default_abbrev_len_with_cfg(repo, &cfg)
}

/// Same as [`default_abbrev_len`], reusing an already-loaded [`arks_config::ConfigSet`].
pub(crate) fn default_abbrev_len_with_cfg(
    repo: &Repository,
    cfg: &arks_config::ConfigSet,
) -> usize {
    let hex_len = match repo.object_format() {
        arks_store::ObjectFormat::Sha256 => 64,
        _ => 40,
    };
    if let Some(raw) = cfg.get("core.abbrev") {
        let v = raw.trim().to_ascii_lowercase();
        if v == "no" || v == "false" {
            return hex_len;
        }
        if v != "auto"
            && let Ok(n) = v.parse::<usize>()
        {
            return if n == 0 { hex_len } else { n.clamp(4, hex_len) };
        }
    }
    let approx = repo
        .store()
        .loaded_packed_object_count()
        .unwrap_or_else(|| approximate_packed_object_count(repo));
    auto_abbrev_for_count(approx, hex_len)
}

/// Shortest unambiguous hex prefix of `oid`, at least `min` digits
/// (git `find_unique_abbrev`; default `core.abbrev` uses `default_abbrev_len`).
pub(crate) fn abbrev_hex(repo: &Repository, oid: &Oid, min: usize) -> String {
    let hex = oid.to_hex();
    let mut n = min.clamp(4, hex.len());
    while n < hex.len() {
        let hits = repo.store().find_oid_prefix(&hex[..n], 2);
        if hits.len() <= 1 {
            break;
        }
        n += 1;
    }
    hex[..n].to_string()
}

/// Normalize a Windows symlink target to POSIX forward slashes matching
/// Git for Windows `mingw_readlink` (`\\?\` prefix stripped, `\` -> `/`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_windows_symlink_target(s: &str) -> String {
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(s);
    stripped.replace('\\', "/")
}

/// Read a symlink target as Git `120000` blob bytes.
/// On Windows, `fs::read_link` returns backslash-separated paths (`..\..\skills`)
/// whereas Git stores POSIX forward slashes (`../../skills`).
pub(crate) fn read_link_git_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    let target = fs::read_link(path)?;
    #[cfg(windows)]
    {
        Ok(normalize_windows_symlink_target(&target.to_string_lossy()).into_bytes())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(target.as_os_str().as_bytes().to_vec())
    }
}

#[cfg(test)]
mod abbrev_tests {
    use super::auto_abbrev_for_count;

    #[test]
    fn auto_abbrev_matches_git_object_name_c_thresholds() {
        assert_eq!(auto_abbrev_for_count(0, 40), 7);
        assert_eq!(auto_abbrev_for_count(1, 40), 7);
        assert_eq!(auto_abbrev_for_count(16_383, 40), 7);
        assert_eq!(auto_abbrev_for_count(16_384, 40), 8);
        assert_eq!(auto_abbrev_for_count(17_884, 40), 8);
        assert_eq!(auto_abbrev_for_count(65_535, 40), 8);
        assert_eq!(auto_abbrev_for_count(65_536, 40), 9);
        assert_eq!(auto_abbrev_for_count(1_000_000, 40), 10);
    }
}

/// Unique object whose hex starts with `prefix` (4+ hex digits), loose or packed.
fn resolve_abbrev(repo: &Repository, prefix: &str) -> CliResult<Option<Oid>> {
    let p = prefix.to_ascii_lowercase();
    if p.len() < 4 || p.len() > 64 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let hits = repo.store().find_oid_prefix(&p, 2);
    match hits.len() {
        0 => Ok(None),
        1 => Ok(Some(hits[0])),
        _ => Err(CliError::Msg(format!(
            "short object ID {prefix} is ambiguous"
        ))),
    }
}

pub(crate) fn current_branch_name(repo: &Repository) -> CliResult<String> {
    match repo.head_target()? {
        RefTarget::Symbolic(s) => Ok(s
            .strip_prefix("refs/heads/")
            .unwrap_or(s.as_str())
            .to_owned()),
        RefTarget::Direct(oid) => Ok(format!("(detached at {})", &oid.to_hex()[..7])),
    }
}

/// Untracked files below `dir` (work-tree relative, sorted), skipping paths
/// excluded by gitignore(5) rules; excluded directories are not descended.
pub(crate) fn collect_untracked(
    work: &Path,
    dir: &Path,
    entries: &[arks_index::IndexEntry],
    out: &mut Vec<String>,
) -> CliResult<()> {
    let mut ignore = crate::cmd::ignore::Ignore::new(work);
    collect_untracked_with(work, dir, entries, out, Some(&mut ignore))
}

/// [`collect_untracked`] with explicit exclude handling (`None` lists
/// ignored files too, e.g. `ls-files --others` without `--exclude-standard`).
pub(crate) fn collect_untracked_with(
    work: &Path,
    dir: &Path,
    entries: &[arks_index::IndexEntry],
    out: &mut Vec<String>,
    mut ignore: Option<&mut crate::cmd::ignore::Ignore>,
) -> CliResult<()> {
    // Pf4-1: recurse without per-directory sort; sort once at the top call.
    let before = out.len();
    let mut rel_buf = dir
        .strip_prefix(work)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if index_entry_is_gitlink(entries, &rel_buf) {
        return Ok(());
    }
    collect_untracked_rec(dir, &mut rel_buf, entries, out, &mut ignore)?;
    out[before..].sort();
    Ok(())
}

fn collect_untracked_rec(
    dir: &Path,
    rel_buf: &mut String,
    entries: &[arks_index::IndexEntry],
    out: &mut Vec<String>,
    ignore: &mut Option<&mut crate::cmd::ignore::Ignore>,
) -> CliResult<()> {
    let base_len = rel_buf.len();
    let rd = fs::read_dir(dir)?;
    for ent in rd {
        let ent = ent?;
        let name = ent.file_name();
        if name == ".git" {
            continue;
        }
        let name_str = name.to_string_lossy();
        if base_len > 0 {
            rel_buf.push('/');
        }
        rel_buf.push_str(&name_str);
        // Use dirent file_type() (d_type on Linux avoids an extra stat() per entry)
        // and never follow symlinks into directories (matches git-status).
        let is_dir = ent.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        if is_dir && index_entry_is_gitlink(entries, rel_buf) {
            rel_buf.truncate(base_len);
            continue;
        }
        let is_indexed = index_contains_path(entries, rel_buf);
        let mut ignored = false;
        if !is_indexed
            && let Some(ig) = ignore.as_deref_mut()
            && ig.is_ignored(rel_buf.as_str(), is_dir)
        {
            ignored = true;
        }
        if !ignored {
            if is_dir {
                let child_dir = dir.join(&name);
                collect_untracked_rec(&child_dir, rel_buf, entries, out, ignore)?;
            } else if !is_indexed {
                out.push(rel_buf.clone());
            }
        }
        rel_buf.truncate(base_len);
    }
    Ok(())
}

/// Binary-search whether sorted `entries` contains `path` (any stage).
#[inline]
pub(crate) fn index_contains_path(entries: &[arks_index::IndexEntry], path: &str) -> bool {
    entries
        .binary_search_by(|e| e.path.as_bytes().cmp(path.as_bytes()))
        .is_ok()
}

/// Binary-search whether sorted `entries` contains any entry strictly under directory `dir/`.
#[inline]
pub(crate) fn index_has_tracked_under_dir(entries: &[arks_index::IndexEntry], dir: &str) -> bool {
    let d = dir.as_bytes();
    let idx = entries.partition_point(|e| {
        let p = e.path.as_bytes();
        match p.get(..d.len()) {
            Some(head) if head == d => p.get(d.len()).is_none_or(|&b| b < b'/'),
            _ => p < d,
        }
    });
    entries.get(idx).is_some_and(|e| {
        e.path.as_bytes().starts_with(d) && e.path.as_bytes().get(d.len()) == Some(&b'/')
    })
}

/// Return the contiguous sub-slice of sorted `entries` strictly under `dir/`.
#[inline]
fn index_slice_under_dir<'a>(
    entries: &'a [arks_index::IndexEntry],
    dir: &str,
) -> &'a [arks_index::IndexEntry] {
    let d = dir.as_bytes();
    let start = entries.partition_point(|e| {
        let p = e.path.as_bytes();
        match p.get(..d.len()) {
            Some(head) if head == d => p.get(d.len()).is_none_or(|&b| b < b'/'),
            _ => p < d,
        }
    });
    let rest = &entries[start..];
    let len = rest.partition_point(|e| {
        let p = e.path.as_bytes();
        p.starts_with(d) && p.get(d.len()) == Some(&b'/')
    });
    &rest[..len]
}

/// Walk untracked files under `dir` directly against sorted `entries` without
/// cloning all indexed paths into a `HashSet<String>`.
pub(crate) fn collect_untracked_sorted(
    work: &Path,
    dir: &Path,
    entries: &[arks_index::IndexEntry],
    out: &mut Vec<String>,
    ignore_rules: bool,
) -> CliResult<()> {
    let mut ig = ignore_rules.then(|| crate::cmd::ignore::Ignore::new(work));
    let before = out.len();
    let mut rel_buf = dir
        .strip_prefix(work)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if !rel_buf.is_empty() && index_entry_is_gitlink(entries, &rel_buf) {
        return Ok(());
    }
    let slice = if rel_buf.is_empty() {
        entries
    } else {
        index_slice_under_dir(entries, &rel_buf)
    };
    collect_untracked_sorted_rec(dir, &mut rel_buf, slice, out, ig.as_mut())?;
    out[before..].sort();
    Ok(())
}

fn collect_untracked_sorted_rec(
    dir: &Path,
    rel_buf: &mut String,
    entries: &[arks_index::IndexEntry],
    out: &mut Vec<String>,
    ignore: Option<&mut crate::cmd::ignore::Ignore>,
) -> CliResult<()> {
    let mut ignore = ignore;
    let base_len = rel_buf.len();
    let rd = fs::read_dir(dir)?;
    for ent in rd {
        let ent = ent?;
        let name = ent.file_name();
        if name == ".git" {
            continue;
        }
        let name_str = name.to_string_lossy();
        if base_len > 0 {
            rel_buf.push('/');
        }
        rel_buf.push_str(&name_str);
        let is_dir = ent.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        if is_dir && index_entry_is_gitlink(entries, rel_buf.as_str()) {
            rel_buf.truncate(base_len);
            continue;
        }
        let is_indexed = index_contains_path(entries, rel_buf.as_str());
        let mut ignored = false;
        if !is_indexed
            && let Some(ig) = ignore.as_deref_mut()
            && ig.is_ignored(rel_buf.as_str(), is_dir)
        {
            ignored = true;
        }
        if !ignored {
            if is_dir {
                let child_entries = index_slice_under_dir(entries, rel_buf.as_str());
                let child_dir = dir.join(&name);
                collect_untracked_sorted_rec(
                    &child_dir,
                    rel_buf,
                    child_entries,
                    out,
                    ignore.as_deref_mut(),
                )?;
            } else if !is_indexed {
                out.push(rel_buf.clone());
            }
        }
        rel_buf.truncate(base_len);
    }
    Ok(())
}

/// Collapse untracked file paths into top-most untracked `dir/` entries directly
/// against sorted `entries` (zero `HashSet` allocations).
pub(crate) fn collapse_untracked_dirs_sorted(
    untracked: &[String],
    entries: &[arks_index::IndexEntry],
) -> Vec<String> {
    if untracked.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for p in untracked {
        let mut shown = p.clone();
        let mut search = 0;
        while let Some(off) = p[search..].find('/') {
            let dir = &p[..search + off];
            if !index_has_tracked_under_dir(entries, dir) {
                shown = format!("{dir}/");
                break;
            }
            search += off + 1;
        }
        if out.last() != Some(&shown) {
            out.push(shown);
        }
    }
    out
}

/// `(ctime_sec, ctime_nsec, mtime_sec, mtime_nsec)` for an index entry.
/// ctime is the inode change time (`st_ctime`) git records, not the birth
/// time. Cite: https://git-scm.com/docs/gitformat-index
pub(crate) fn file_times(meta: &fs::Metadata) -> (u32, u32, u32, u32) {
    let to_parts = |t: SystemTime| {
        let dur = t.duration_since(UNIX_EPOCH).unwrap_or_default();
        (dur.as_secs() as u32, dur.subsec_nanos())
    };
    let (mtime_sec, mtime_nsec) = meta.modified().ok().map(to_parts).unwrap_or((0, 0));
    #[cfg(unix)]
    let (ctime_sec, ctime_nsec) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ctime() as u32, meta.ctime_nsec() as u32)
    };
    #[cfg(not(unix))]
    let (ctime_sec, ctime_nsec) = meta
        .created()
        .ok()
        .map(to_parts)
        .unwrap_or((mtime_sec, mtime_nsec));
    (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec)
}

/// Pure mtime clean check shared across platforms:
/// - Rejects smudged `(0, 0)` index entries so they always re-hash.
/// - Rejects pre-epoch / negative timestamps.
/// - Rejects same-second and future timestamps (`file_sec >= now_sec`) to guard
///   against coarse kernel timer ticks (4ms Linux / 15.6ms Windows racy-git) and
///   clock skew.
pub(crate) fn stat_mtime_clean(
    entry_sec: u32,
    entry_nsec: u32,
    file_sec: i64,
    file_nsec: i64,
    now_sec: u64,
) -> bool {
    if entry_sec == 0 && entry_nsec == 0 {
        return false;
    }
    if file_sec < 0 || file_nsec < 0 {
        return false;
    }
    let f_sec = file_sec as u64;
    let f_nsec = file_nsec as u32;
    if f_sec >= now_sec {
        return false;
    }
    entry_sec == (f_sec as u32) && entry_nsec == f_nsec
}

/// Git-style index "up to date" short-circuit: matching size + mtime skips
/// re-hash (racy-git class; claimed subset for status/diff hot paths).
/// Cite: gitformat-index / `ce_match_stat` family in stock Git.
pub(crate) fn index_stat_matches(entry: &arks_index::IndexEntry, meta: &fs::Metadata) -> bool {
    let size = meta.len().min(u32::MAX as u64) as u32;
    if entry.size != size {
        return false;
    }
    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        stat_mtime_clean(
            entry.mtime_sec,
            entry.mtime_nsec,
            meta.mtime(),
            meta.mtime_nsec(),
            now_sec,
        )
    }
    #[cfg(not(unix))]
    {
        let Ok(modified) = meta.modified() else {
            return false;
        };
        let Ok(dur) = modified.duration_since(UNIX_EPOCH) else {
            return false;
        };
        stat_mtime_clean(
            entry.mtime_sec,
            entry.mtime_nsec,
            dur.as_secs() as i64,
            dur.subsec_nanos() as i64,
            now_sec,
        )
    }
}

/// Index file mtime `(sec, nsec)` used to detect racily-clean index entries
/// (primary: <https://git-scm.com/docs/racy-git>).
pub(crate) fn index_file_mtime(repo: &Repository) -> Option<(u32, u32)> {
    let meta = fs::metadata(repo.index_path()).ok()?;
    let (_, _, mtime_sec, mtime_nsec) = file_times(&meta);
    Some((mtime_sec, mtime_nsec))
}

/// Racy-git aware stat short-circuit: returns `true` only when size and mtime
/// match AND the entry's mtime is strictly older than `index_mtime`. When an
/// entry's mtime is `>= index_mtime`, it is racily clean and callers must
/// verify file content instead of trusting stat metadata.
/// Primary: <https://git-scm.com/docs/racy-git>.
pub(crate) fn index_stat_matches_clean(
    entry: &arks_index::IndexEntry,
    meta: &fs::Metadata,
    index_mtime: Option<(u32, u32)>,
) -> bool {
    if !index_stat_matches(entry, meta) {
        return false;
    }
    if let Some((idx_s, idx_ns)) = index_mtime
        && (entry.mtime_sec, entry.mtime_nsec) >= (idx_s, idx_ns)
    {
        return false;
    }
    true
}

pub(crate) fn file_mode(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 != 0 {
            0o100755
        } else {
            0o100644
        }
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0o100644
    }
}

/// Returns `true` when `core.filemode` is trusted on this platform.
/// Always `false` on non-Unix hosts (e.g. Windows NTFS) where the POSIX `+x` bit is unsupported.
pub(crate) fn trust_filemode(repo: &Repository) -> bool {
    if !cfg!(unix) {
        return false;
    }
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    cfg.get_bool("core.filemode").unwrap_or(true)
}

/// Computes the staged blob mode for a worktree entry, preserving an existing regular file mode
/// (such as `0o100755`) when `trust_filemode` is `false` unless an explicit `--chmod` is given.
pub(crate) fn effective_file_mode(
    meta: &fs::Metadata,
    existing_mode: Option<u32>,
    trust_filemode: bool,
    chmod_mode: Option<u32>,
) -> u32 {
    if let Some(m) = chmod_mode {
        return m;
    }
    if !trust_filemode
        && let Some(old) = existing_mode
        && (old & 0o170000) == 0o100000
    {
        return old;
    }
    file_mode(meta)
}

/// Author identity + date from env and merged config
/// ([[sot:root/cloud-agent-dropin]] §C). Missing identity is an error.
pub(crate) fn commit_signature() -> CliResult<Signature> {
    ident_signature(arks_config::IdentRole::Author)
}

/// Committer identity + date (`GIT_COMMITTER_*` / `committer.*` / `user.*`).
pub(crate) fn committer_signature() -> CliResult<Signature> {
    ident_signature(arks_config::IdentRole::Committer)
}

fn ident_signature(role: arks_config::IdentRole) -> CliResult<Signature> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let cfg = arks_config::ConfigSet::load_discovered(&cwd);
    let ident = arks_config::resolve_ident(&cfg, role).map_err(|e| CliError::Msg(e.to_string()))?;
    let date_var = match role {
        arks_config::IdentRole::Author => "GIT_AUTHOR_DATE",
        arks_config::IdentRole::Committer => "GIT_COMMITTER_DATE",
    };
    let (timestamp, timezone) = match std::env::var(date_var) {
        Ok(v) if !v.trim().is_empty() => {
            parse_git_date(&v).ok_or_else(|| CliError::Msg(format!("invalid date format: {v}")))?
        }
        _ => (
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            "+0000".to_string(),
        ),
    };
    Ok(Signature {
        name: ident.name,
        email: ident.email,
        timestamp,
        timezone,
    })
}

/// git date forms (git-commit §DATE FORMATS, claimed subset): Git internal
/// `<unix> <+hhmm>`, `@<unix> [<+hhmm>]`, bare `<unix>`, and ISO 8601
/// `YYYY-MM-DD[T ]HH:MM[:SS][Z|<+hh:mm>|<+hhmm>]`.
pub(crate) fn parse_git_date(v: &str) -> Option<(i64, String)> {
    let v = v.trim();
    let norm_tz = |tz: &str| -> Option<String> {
        let tz = tz.replace(':', "");
        if tz == "Z" {
            return Some("+0000".into());
        }
        let ok = tz.len() == 5
            && (tz.starts_with('+') || tz.starts_with('-'))
            && tz[1..].bytes().all(|b| b.is_ascii_digit());
        ok.then_some(tz)
    };
    let raw = v.strip_prefix('@').unwrap_or(v);
    let mut parts = raw.split_whitespace();
    if let Some(first) = parts.next()
        && let Ok(secs) = first.parse::<i64>()
    {
        let tz = match parts.next() {
            Some(t) => norm_tz(t)?,
            None => "+0000".into(),
        };
        return Some((secs, tz));
    }
    // ISO 8601.
    let (date, rest) = v.split_at(v.find(['T', ' '])?);
    let rest = &rest[1..];
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, mo, dd) = (d.next()??, d.next()??, d.next()??);
    let tz_at = rest.find(['Z', '+', '-', ' ']).unwrap_or(rest.len());
    let (time, tz) = rest.split_at(tz_at);
    let tz = tz.trim();
    let mut t = time.split(':').map(|x| x.parse::<i64>().ok());
    let (h, mi) = (t.next()??, t.next()??);
    let sec = t.next().flatten().unwrap_or(0);
    let tz = if tz.is_empty() {
        "+0000".to_string()
    } else {
        norm_tz(tz)?
    };
    let off = {
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        sign * (tz[1..3].parse::<i64>().ok()? * 3600 + tz[3..5].parse::<i64>().ok()? * 60)
    };
    // days_from_civil (Howard Hinnant).
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + h * 3600 + mi * 60 + sec - off, tz))
}

#[cfg(test)]
mod date_tests {
    use super::parse_git_date;

    #[test]
    fn git_date_forms() {
        assert_eq!(
            parse_git_date("1700000000 +0000"),
            Some((1_700_000_000, "+0000".into()))
        );
        assert_eq!(
            parse_git_date("@1112911993 -0700"),
            Some((1_112_911_993, "-0700".into()))
        );
        assert_eq!(
            parse_git_date("1112911993"),
            Some((1_112_911_993, "+0000".into()))
        );
        assert_eq!(
            parse_git_date("2005-04-07T15:13:13-07:00"),
            Some((1_112_911_993, "-0700".into()))
        );
        assert_eq!(
            parse_git_date("2005-04-07 22:13:13Z"),
            Some((1_112_911_993, "+0000".into()))
        );
        assert_eq!(parse_git_date("garbage"), None);
    }
}

#[cfg(test)]
mod symlink_norm_tests {
    use super::normalize_windows_symlink_target;

    #[test]
    fn normalizes_windows_backslashes_and_verbatim_prefix() {
        assert_eq!(
            normalize_windows_symlink_target(r"..\..\skills"),
            "../../skills"
        );
        assert_eq!(
            normalize_windows_symlink_target(r"\\?\C:\workspace\skills"),
            "C:/workspace/skills"
        );
        assert_eq!(
            normalize_windows_symlink_target("../../skills"),
            "../../skills"
        );
    }
}

#[cfg(test)]
mod stat_mtime_clean_tests {
    use super::stat_mtime_clean;

    #[test]
    fn rejects_smudged_zero_pre_epoch_future_skew_and_coarse_racy_git() {
        let now = 1_750_000_000u64;
        // Normal past nanosecond timestamp matches cleanly.
        assert!(stat_mtime_clean(
            1_749_999_990,
            123_456_789,
            1_749_999_990,
            123_456_789,
            now
        ));
        // Different nsec must re-hash.
        assert!(!stat_mtime_clean(
            1_749_999_990,
            123_456_789,
            1_749_999_990,
            123_456_790,
            now
        ));
        // Smudged `(0, 0)` index entry must NEVER match clean (even if file mtime fell back to 0).
        assert!(!stat_mtime_clean(0, 0, 0, 0, now));
        // Pre-epoch / negative file mtime must force hash.
        assert!(!stat_mtime_clean(0, 0, -1, 0, now));
        assert!(!stat_mtime_clean(u32::MAX, 0, -1, 0, now));
        // Future clock skew (> now + 1s) must force hash.
        assert!(!stat_mtime_clean(
            (now + 10) as u32,
            500,
            (now + 10) as i64,
            500,
            now
        ));
        // Same-second timestamps (even with subsec nsec) are racy-git prone under coarse kernel timers.
        assert!(!stat_mtime_clean(
            now as u32,
            123_456_789,
            now as i64,
            123_456_789,
            now
        ));
        assert!(!stat_mtime_clean(now as u32, 0, now as i64, 0, now));
        // Coarse-second strictly in the past matches cleanly.
        assert!(stat_mtime_clean(
            (now - 5) as u32,
            0,
            (now - 5) as i64,
            0,
            now
        ));
    }
}
