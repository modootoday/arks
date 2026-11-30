//! Pure, side-effect-free Kinetic Revset evaluator over `KineticDag`, `KineticStore`,
//! `RepoView`, and `Repository`.

use crate::ast::{FilesetExpr, RevsetExpr};
use crate::error::RevsetError;
use crate::fileset::matches_fileset;
use crate::optimizer::optimize;
use crate::parser::parse_revset;
use arks_kinetic::{
    ActorKind, KineticDag, KineticStore, RepoView, Visibility, glob_match, list_remote_head_refs,
    resolve_symbolic_ref_target, verified_commit_and_change_sets,
};
use arks_object::{Commit, ObjectKind, Tree};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};

/// Read-only evaluation context for Kinetic Revsets (supports historical `--at-op` views!).
pub struct RevsetContext<'a> {
    pub repo: &'a Repository,
    pub kstore: &'a KineticStore,
    pub dag: &'a KineticDag,
    pub view: &'a RepoView,
    pub workspace_id: String,
    pub trunk_ref: String,
    pub me_author: Option<String>,
    /// Active leased `ChangeUid`s (lowercased) from `arks-lease v2`.
    pub active_leased_changes: BTreeSet<String>,
}

impl<'a> RevsetContext<'a> {
    pub fn new(
        repo: &'a Repository,
        kstore: &'a KineticStore,
        dag: &'a KineticDag,
        view: &'a RepoView,
    ) -> Self {
        Self {
            repo,
            kstore,
            dag,
            view,
            workspace_id: "default".into(),
            trunk_ref: detect_trunk_ref(repo, view),
            me_author: None,
            active_leased_changes: BTreeSet::new(),
        }
    }
}

/// Parse, optimize, and evaluate a Revset string, returning matching commit OIDs in
/// reverse topological order (newest generation first, tie-broken deterministically by OID).
pub fn evaluate(expr_str: &str, ctx: &RevsetContext<'_>) -> Result<Vec<Oid>, RevsetError> {
    let parsed = parse_revset(expr_str)?;
    let optimized = optimize(parsed);
    evaluate_expr(&optimized, ctx)
}

/// Evaluate a pre-parsed `RevsetExpr`.
pub fn evaluate_expr(expr: &RevsetExpr, ctx: &RevsetContext<'_>) -> Result<Vec<Oid>, RevsetError> {
    let all_set: BTreeSet<String> = ctx.dag.all_oids().into_iter().collect();
    let matched = eval_set(expr, ctx, &all_set)?;

    // Sort newest generation first, then lexicographical hex for determinism.
    let mut ranked: Vec<(u32, String)> = matched
        .into_iter()
        .map(|hex| {
            let generation = ctx.dag.node(&hex).map(|n| n.generation).unwrap_or(0);
            (generation, hex)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut out = Vec::with_capacity(ranked.len());
    for (_, hex) in ranked {
        out.push(Oid::from_hex(&hex)?);
    }
    Ok(out)
}

fn eval_set(
    expr: &RevsetExpr,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    match expr {
        RevsetExpr::All => Ok(universe.clone()),
        RevsetExpr::None => Ok(BTreeSet::new()),
        RevsetExpr::WorkingCopy => {
            let mut set = BTreeSet::new();
            if let Some(hex) = ctx
                .view
                .workspaces
                .get(&ctx.workspace_id)
                .map(|w| w.commit_oid.as_str())
                .or(ctx.view.head_oid.as_deref())
            {
                if universe.contains(hex) {
                    set.insert(hex.to_string());
                }
            }
            Ok(set)
        }
        RevsetExpr::Trunk => {
            let mut set = BTreeSet::new();
            if let Some(state) = ctx.view.refs.get(&ctx.trunk_ref) {
                for t in state.targets() {
                    if universe.contains(t) {
                        set.insert(t.to_string());
                    }
                }
            } else if let Ok(oid) = ctx.repo.refs().resolve(&ctx.trunk_ref) {
                let hex = oid.to_hex();
                if universe.contains(&hex) {
                    set.insert(hex);
                }
            }
            Ok(set)
        }
        RevsetExpr::Immutable => {
            let trunk_tips = eval_set(&RevsetExpr::Trunk, ctx, universe)?;
            let trunk_vec: Vec<String> = trunk_tips.into_iter().collect();
            let mut imm = ctx.dag.ancestors_of(&trunk_vec);
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(Some(env)) = ctx.kstore.get_envelope(&oid) {
                        if env.visibility == Visibility::Public {
                            imm.insert(hex.clone());
                        }
                    }
                }
            }
            Ok(imm)
        }
        RevsetExpr::Mutable => {
            let imm = eval_set(&RevsetExpr::Immutable, ctx, universe)?;
            Ok(universe.difference(&imm).cloned().collect())
        }
        RevsetExpr::Symbol(sym) => resolve_symbol(sym, ctx, universe),
        RevsetExpr::Parents(inner) => {
            let s = eval_set(inner, ctx, universe)?;
            let mut out = BTreeSet::new();
            for hex in s {
                for p in ctx.dag.parents_of(&hex) {
                    if universe.contains(&p) {
                        out.insert(p);
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Children(inner) => {
            let s = eval_set(inner, ctx, universe)?;
            let mut out = BTreeSet::new();
            for hex in s {
                for c in ctx.dag.children_of(&hex) {
                    if universe.contains(&c) {
                        out.insert(c);
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Ancestors(inner) => {
            let s: Vec<String> = eval_set(inner, ctx, universe)?.into_iter().collect();
            Ok(ctx.dag.ancestors_of(&s))
        }
        RevsetExpr::Descendants(inner) => {
            let s: Vec<String> = eval_set(inner, ctx, universe)?.into_iter().collect();
            Ok(ctx.dag.descendants_of(&s))
        }
        RevsetExpr::Range(a, b) => {
            let anc_b = eval_set(&RevsetExpr::Ancestors(b.clone()), ctx, universe)?;
            let anc_a = eval_set(&RevsetExpr::Ancestors(a.clone()), ctx, universe)?;
            Ok(anc_b.difference(&anc_a).cloned().collect())
        }
        RevsetExpr::DagRange(a, b) => {
            let desc_a = eval_set(&RevsetExpr::Descendants(a.clone()), ctx, universe)?;
            let anc_b = eval_set(&RevsetExpr::Ancestors(b.clone()), ctx, universe)?;
            Ok(desc_a.intersection(&anc_b).cloned().collect())
        }
        RevsetExpr::Union(a, b) => {
            let sa = eval_set(a, ctx, universe)?;
            let sb = eval_set(b, ctx, universe)?;
            Ok(sa.union(&sb).cloned().collect())
        }
        RevsetExpr::Intersection(a, b) => {
            // Evaluate cheaper left operand first, then intersect.
            let sa = eval_set(a, ctx, universe)?;
            if sa.is_empty() {
                return Ok(BTreeSet::new());
            }
            let sb = eval_set(b, ctx, universe)?;
            Ok(sa.intersection(&sb).cloned().collect())
        }
        RevsetExpr::Not(inner) => {
            let s = eval_set(inner, ctx, universe)?;
            Ok(universe.difference(&s).cloned().collect())
        }
        RevsetExpr::Difference(a, b) => {
            let sa = eval_set(a, ctx, universe)?;
            if sa.is_empty() {
                return Ok(BTreeSet::new());
            }
            let sb = eval_set(b, ctx, universe)?;
            Ok(sa.difference(&sb).cloned().collect())
        }
        RevsetExpr::Heads(inner) => {
            let s = eval_set(inner, ctx, universe)?;
            Ok(ctx.dag.heads_of(&s).into_iter().collect())
        }
        RevsetExpr::Roots(inner) => {
            let s = eval_set(inner, ctx, universe)?;
            Ok(ctx.dag.roots_of(&s).into_iter().collect())
        }
        RevsetExpr::Conflicts => {
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(Some(env)) = ctx.kstore.get_envelope(&oid) {
                        if env.has_conflicts() {
                            out.insert(hex.clone());
                        }
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Divergent => {
            let mut by_uid: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (uid, oids) in &ctx.view.change_index {
                let visible: Vec<String> = oids
                    .iter()
                    .filter(|o| universe.contains(*o))
                    .cloned()
                    .collect();
                if visible.len() > 1 {
                    by_uid.insert(uid.clone(), visible);
                }
            }
            // Also scan envelopes directly in case view map hasn't indexed a manual commit.
            let mut env_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(env) = ctx.kstore.get_or_synth_envelope(ctx.repo, &oid) {
                        env_groups
                            .entry(env.change_uid.to_base32())
                            .or_default()
                            .push(hex.clone());
                    }
                }
            }
            let mut out = BTreeSet::new();
            for oids in by_uid.into_values() {
                out.extend(oids);
            }
            for oids in env_groups.into_values() {
                if oids.len() > 1 {
                    out.extend(oids);
                }
            }
            Ok(out)
        }
        RevsetExpr::Mine => {
            let Some(me) = ctx.me_author.as_deref() else {
                return Ok(BTreeSet::new());
            };
            filter_by_author(me, ctx, universe)
        }
        RevsetExpr::Author(pat) => filter_by_author(pat, ctx, universe),
        RevsetExpr::Description(pat) => {
            let needle = pat.to_ascii_lowercase();
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(raw) = ctx.repo.get_object(&oid) {
                        if raw.kind == ObjectKind::Commit {
                            if let Ok(c) = Commit::decode(&raw.payload) {
                                let msg_low = c.message.to_ascii_lowercase();
                                if msg_low.contains(&needle) || glob_match(&needle, &msg_low) {
                                    out.insert(hex.clone());
                                }
                            }
                        }
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Bookmark(pat_opt) => {
            let mut out = BTreeSet::new();
            for (refname, state) in &ctx.view.refs {
                let Some(short) = refname.strip_prefix("refs/heads/") else {
                    continue;
                };
                let matched = match pat_opt {
                    None => true,
                    Some(pat) => short == pat || glob_match(pat, short),
                };
                if matched {
                    for t in state.targets() {
                        if universe.contains(t) {
                            out.insert(t.to_string());
                        }
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Change(prefix) => {
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(env) = ctx.kstore.get_or_synth_envelope(ctx.repo, &oid) {
                        if env.change_uid.matches_prefix(prefix) {
                            out.insert(hex.clone());
                        }
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Agent(pat) => {
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(Some(env)) = ctx.kstore.get_envelope(&oid) {
                        if let Some(prov) = env.provenance {
                            if prov.actor_kind == ActorKind::Agent {
                                let sid = prov.session_id.as_deref().unwrap_or("");
                                let task = prov.task_ref.as_deref().unwrap_or("");
                                if pat == "*"
                                    || glob_match(pat, sid)
                                    || glob_match(pat, task)
                                    || sid.contains(pat)
                                {
                                    out.insert(hex.clone());
                                }
                            }
                        }
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Verified => {
            let (v_commits, v_changes) = verified_commit_and_change_sets(ctx.kstore.common_dir())?;
            let mut out = BTreeSet::new();
            for hex in universe {
                if v_commits.contains(hex) {
                    out.insert(hex.clone());
                    continue;
                }
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(env) = ctx.kstore.get_or_synth_envelope(ctx.repo, &oid) {
                        if v_changes.contains(&env.change_uid.to_base32()) {
                            out.insert(hex.clone());
                        }
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Unverified => {
            let v = eval_set(&RevsetExpr::Verified, ctx, universe)?;
            Ok(universe.difference(&v).cloned().collect())
        }
        RevsetExpr::Leased => {
            if ctx.active_leased_changes.is_empty() {
                return Ok(BTreeSet::new());
            }
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if let Ok(env) = ctx.kstore.get_or_synth_envelope(ctx.repo, &oid) {
                        let uid = env.change_uid.to_base32();
                        if ctx.active_leased_changes.contains(&uid)
                            || ctx.active_leased_changes.contains(&format!("k-{uid}"))
                        {
                            out.insert(hex.clone());
                        }
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::File(fileset) => filter_by_fileset(fileset, ctx, universe),
    }
}

fn filter_by_author(
    pat: &str,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    let needle = pat.to_ascii_lowercase();
    let mut out = BTreeSet::new();
    for hex in universe {
        if let Ok(oid) = Oid::from_hex(hex) {
            if let Ok(raw) = ctx.repo.get_object(&oid) {
                if raw.kind == ObjectKind::Commit {
                    if let Ok(c) = Commit::decode(&raw.payload) {
                        let n = c.author.name.to_ascii_lowercase();
                        let e = c.author.email.to_ascii_lowercase();
                        if n.contains(&needle)
                            || e.contains(&needle)
                            || glob_match(&needle, &n)
                            || glob_match(&needle, &e)
                        {
                            out.insert(hex.clone());
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

fn filter_by_fileset(
    fileset: &FilesetExpr,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    let oid_kind = match ctx.repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let bloom_hint = extract_bloom_hint(fileset);
    let mut out = BTreeSet::new();

    for hex in universe {
        // Fast path: prune with K-DAG Changed-Path Bloom filter when exact root/path hint exists!
        if let Some(hint) = bloom_hint.as_deref() {
            if let Some(node) = ctx.dag.node(hex) {
                if !node.changed_paths.may_contain(hint) {
                    continue;
                }
            }
        }
        let Ok(oid) = Oid::from_hex(hex) else {
            continue;
        };
        let Ok(raw) = ctx.repo.get_object(&oid) else {
            continue;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        let parent_tree = commit.parents.first().and_then(|p| {
            ctx.repo
                .get_object(p)
                .ok()
                .and_then(|r| Commit::decode(&r.payload).ok())
                .map(|pc| pc.tree)
        });
        let changed = diff_changed_paths(ctx.repo, oid_kind, parent_tree, commit.tree);
        if changed.iter().any(|p| matches_fileset(fileset, p)) {
            out.insert(hex.clone());
        }
    }
    Ok(out)
}

fn extract_bloom_hint(fs: &FilesetExpr) -> Option<String> {
    match fs {
        FilesetExpr::RootPrefix(p) => {
            let trimmed = p.trim_matches('/');
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        FilesetExpr::Glob(g) if !g.contains('*') && !g.contains('?') => {
            Some(g.trim_matches('/').to_string())
        }
        FilesetExpr::Intersection(a, b) => extract_bloom_hint(a).or_else(|| extract_bloom_hint(b)),
        FilesetExpr::Difference(a, _) => extract_bloom_hint(a),
        _ => None,
    }
}

fn diff_changed_paths(repo: &Repository, oid_kind: OidKind, a: Option<Oid>, b: Oid) -> Vec<String> {
    let mut out = Vec::new();
    diff_paths_rec(repo, oid_kind, "", a, Some(b), &mut out);
    out
}

fn load_tree_map(
    repo: &Repository,
    oid_kind: OidKind,
    oid_opt: Option<Oid>,
) -> BTreeMap<String, (arks_object::TreeMode, Oid)> {
    let Some(oid) = oid_opt else {
        return BTreeMap::new();
    };
    let Ok(raw) = repo.get_object(&oid) else {
        return BTreeMap::new();
    };
    let Ok(tree) = Tree::decode(&raw.payload, oid_kind) else {
        return BTreeMap::new();
    };
    tree.entries
        .into_iter()
        .map(|e| (e.name, (e.mode, e.oid)))
        .collect()
}

fn diff_paths_rec(
    repo: &Repository,
    oid_kind: OidKind,
    prefix: &str,
    a: Option<Oid>,
    b: Option<Oid>,
    out: &mut Vec<String>,
) {
    if a == b {
        return;
    }
    let ma = load_tree_map(repo, oid_kind, a);
    let mb = load_tree_map(repo, oid_kind, b);
    let mut names: BTreeSet<String> = ma.keys().cloned().collect();
    names.extend(mb.keys().cloned());
    for name in names {
        let va = ma.get(&name).copied();
        let vb = mb.get(&name).copied();
        if va == vb {
            continue;
        }
        let full = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        match (va, vb) {
            (Some((ma_m, oa)), Some((mb_m, ob))) if ma_m.is_tree() && mb_m.is_tree() => {
                diff_paths_rec(repo, oid_kind, &full, Some(oa), Some(ob), out);
            }
            (None, Some((mb_m, ob))) if mb_m.is_tree() => {
                diff_paths_rec(repo, oid_kind, &full, None, Some(ob), out);
            }
            (Some((ma_m, oa)), None) if ma_m.is_tree() => {
                diff_paths_rec(repo, oid_kind, &full, Some(oa), None, out);
            }
            _ => out.push(full),
        }
    }
}

fn resolve_symbol(
    sym: &str,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    if sym == "HEAD" {
        let mut set = BTreeSet::new();
        if let Some(h) = &ctx.view.head_oid {
            if universe.contains(h) {
                set.insert(h.clone());
            }
        }
        return Ok(set);
    }
    // 1. Exact ref or branch/tag/remote DWIM in RepoView.
    for candidate in [
        sym.to_string(),
        format!("refs/heads/{sym}"),
        format!("refs/tags/{sym}"),
        format!("refs/remotes/origin/{sym}"),
        format!("refs/remotes/{sym}"),
    ] {
        if let Some(state) = ctx.view.refs.get(&candidate) {
            let targets: BTreeSet<String> = state
                .targets()
                .into_iter()
                .filter(|t| universe.contains(*t))
                .map(str::to_string)
                .collect();
            if !targets.is_empty() {
                return Ok(targets);
            }
        }
    }

    // 2. Commit OID prefix match.
    let low = sym.to_ascii_lowercase();
    if low.len() >= 4 && low.chars().all(|c| c.is_ascii_hexdigit()) {
        let matches: Vec<String> = universe
            .iter()
            .filter(|h| h.starts_with(&low))
            .cloned()
            .collect();
        if matches.len() == 1 {
            return Ok(matches.into_iter().collect());
        } else if matches.len() > 1 {
            return Err(RevsetError::AmbiguousPrefix(sym.to_string()));
        }
    }

    // 3. ChangeUid prefix match (`k-abc` or `abc`).
    let mut uid_matches = BTreeSet::new();
    for hex in universe {
        if let Ok(oid) = Oid::from_hex(hex) {
            if let Ok(env) = ctx.kstore.get_or_synth_envelope(ctx.repo, &oid) {
                if env.change_uid.matches_prefix(sym) {
                    uid_matches.insert(hex.clone());
                }
            }
        }
    }
    if !uid_matches.is_empty() {
        return Ok(uid_matches);
    }

    Err(RevsetError::UnknownSymbol(sym.to_string()))
}

fn detect_trunk_ref(repo: &Repository, view: &RepoView) -> String {
    // 1. Resolve `refs/remotes/origin/HEAD` first, then any other `refs/remotes/<r>/HEAD`
    //    symbolic target before falling back to hardcoded branch names.
    let mut remote_heads = list_remote_head_refs(repo);
    for name in view.refs.keys() {
        if let Some(rest) = name.strip_prefix("refs/remotes/") {
            if let Some(remote) = rest.strip_suffix("/HEAD") {
                if !remote.is_empty() && !remote.contains('/') && !remote_heads.contains(name) {
                    if name == "refs/remotes/origin/HEAD" {
                        remote_heads.insert(0, name.clone());
                    } else {
                        remote_heads.push(name.clone());
                    }
                }
            }
        }
    }

    for remote_head in &remote_heads {
        if let Some(sym_target) = resolve_symbolic_ref_target(repo, remote_head) {
            if view.refs.contains_key(&sym_target) {
                return sym_target;
            }
            if view.refs.contains_key(remote_head) {
                return remote_head.clone();
            }
            if repo.refs().resolve(&sym_target).is_ok() {
                return sym_target;
            }
        } else if view.refs.contains_key(remote_head) {
            return remote_head.clone();
        }
    }

    // 2. Standard fallback precedence when no remote HEAD symbolic target is present.
    for candidate in [
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        if view.refs.contains_key(candidate) {
            return candidate.to_string();
        }
    }
    "refs/heads/main".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_hash::ObjectFormat;
    use arks_kinetic::{ChangeUid, KineticCommitSpec, RefState};
    use arks_object::{RawObject, Signature, TreeEntry, TreeMode};
    use arks_store::ObjectStore;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn init_repo(dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .unwrap();
        Repository::open(&git_dir).unwrap()
    }

    fn mk_commit(
        repo: &mut Repository,
        kstore: &KineticStore,
        parents: Vec<Oid>,
        msg: &str,
        ts: i64,
    ) -> Oid {
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, msg.as_bytes()),
            )
            .unwrap();
        let tree_payload = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "f.txt".into(),
            oid: blob,
        }])
        .unwrap()
        .encode()
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree_payload),
            )
            .unwrap();
        let sig = Signature {
            name: "Dev".into(),
            email: "dev@example.com".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        };
        kstore
            .create_kinetic_commit(
                repo,
                KineticCommitSpec {
                    tree_oid,
                    parents,
                    author: sig.clone(),
                    committer: sig,
                    message: msg.into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap()
            .0
    }

    #[test]
    fn trunk_resolves_origin_head_symbolic_target_before_fallbacks() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let c_main = mk_commit(&mut repo, &kstore, vec![], "main\n", 10);
        let c_dev = mk_commit(&mut repo, &kstore, vec![c_main], "develop\n", 20);

        repo.refs_mut()
            .update("refs/heads/main", &c_main, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/remotes/origin/main", &c_main, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/remotes/origin/develop", &c_dev, None)
            .unwrap();
        repo.refs_mut()
            .set_symbolic("refs/remotes/origin/HEAD", "refs/remotes/origin/develop")
            .unwrap();

        kstore.reconcile_external_git(&repo, "default").unwrap();
        let (_, view) = kstore.journal().current_view().unwrap();
        let dag = KineticDag::build_from_repo(&repo, &[c_main, c_dev]).unwrap();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        assert_eq!(ctx.trunk_ref, "refs/remotes/origin/develop");
        assert_eq!(evaluate("trunk()", &ctx).unwrap(), vec![c_dev]);
    }

    #[test]
    fn trunk_resolves_non_origin_remote_head_symbolic_target() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let c_local = mk_commit(&mut repo, &kstore, vec![], "local main\n", 10);
        let c_upstream = mk_commit(&mut repo, &kstore, vec![c_local], "upstream trunk\n", 20);

        repo.refs_mut()
            .update("refs/heads/main", &c_local, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/remotes/upstream/trunk", &c_upstream, None)
            .unwrap();
        repo.refs_mut()
            .set_symbolic("refs/remotes/upstream/HEAD", "refs/remotes/upstream/trunk")
            .unwrap();

        kstore.reconcile_external_git(&repo, "default").unwrap();
        let (_, view) = kstore.journal().current_view().unwrap();
        let dag = KineticDag::build_from_repo(&repo, &[c_local, c_upstream]).unwrap();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        assert_eq!(ctx.trunk_ref, "refs/remotes/upstream/trunk");
        assert_eq!(evaluate("trunk()", &ctx).unwrap(), vec![c_upstream]);
    }

    #[test]
    fn trunk_falls_back_when_no_remote_head_exists() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let c_master = mk_commit(&mut repo, &kstore, vec![], "master\n", 10);
        let mut view = RepoView::default();
        view.refs.insert(
            "refs/heads/master".into(),
            RefState::resolved(c_master.to_hex()),
        );
        let dag = KineticDag::build_from_repo(&repo, &[c_master]).unwrap();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        assert_eq!(ctx.trunk_ref, "refs/heads/master");
        assert_eq!(evaluate("trunk()", &ctx).unwrap(), vec![c_master]);
    }
}
