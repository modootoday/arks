//! Pure, side-effect-free Kinetic Revset evaluator over `KineticDag`, `KineticStore`,
//! `RepoView`, and `Repository`.

use crate::ast::{FilesetExpr, RevsetExpr};
use crate::error::RevsetError;
use crate::fileset::{MAX_FILESET_DEPTH, matches_fileset, validate_fileset_depth};
use crate::optimizer::optimize;
use crate::parser::parse_revset;
use arks_kinetic::{
    ActorKind, DagNode, KineticDag, KineticStore, RepoView, Visibility, glob_match,
    list_remote_head_refs, resolve_symbolic_ref_target, verified_commit_and_change_sets,
};
use arks_object::{Commit, ObjectKind, Tree};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum AST recursion depth permitted during Revset evaluation.
pub const MAX_EVAL_DEPTH: usize = 128;

/// Maximum directory nesting depth traversed while computing commit changed paths.
const MAX_TREE_DIFF_DEPTH: usize = 256;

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

/// Cycle-safe and bounds-checked graph view over `KineticDag::nodes`.
struct EvalGraph<'a> {
    dag: &'a KineticDag,
    oid_to_idx: HashMap<&'a str, usize>,
    children: Option<Vec<Vec<usize>>>,
}

impl<'a> EvalGraph<'a> {
    fn new(dag: &'a KineticDag) -> Self {
        let mut oid_to_idx = HashMap::with_capacity(dag.nodes.len());
        for (idx, node) in dag.nodes.iter().enumerate() {
            oid_to_idx.insert(node.oid.as_str(), idx);
        }
        Self {
            dag,
            oid_to_idx,
            children: None,
        }
    }

    fn ensure_children(&mut self) {
        if self.children.is_some() {
            return;
        }
        let n = self.dag.nodes.len();
        let mut map = vec![Vec::new(); n];
        for (idx, node) in self.dag.nodes.iter().enumerate() {
            for &p in &node.parents {
                let p_idx = p as usize;
                if p_idx < n {
                    map[p_idx].push(idx);
                }
            }
        }
        self.children = Some(map);
    }

    fn node(&self, oid_hex: &str) -> Option<&'a DagNode> {
        self.oid_to_idx
            .get(oid_hex)
            .and_then(|&idx| self.dag.nodes.get(idx))
    }

    fn generation_of(&self, oid_hex: &str) -> u32 {
        self.node(oid_hex).map(|n| n.generation).unwrap_or(0)
    }

    fn parents_of_set(
        &self,
        seeds: &BTreeSet<String>,
        universe: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let n = self.dag.nodes.len();
        let mut out = BTreeSet::new();
        for hex in seeds {
            let Some(&idx) = self.oid_to_idx.get(hex.as_str()) else {
                continue;
            };
            let Some(node) = self.dag.nodes.get(idx) else {
                continue;
            };
            for &p in &node.parents {
                let p_idx = p as usize;
                if p_idx < n {
                    let p_oid = &self.dag.nodes[p_idx].oid;
                    if universe.contains(p_oid) {
                        out.insert(p_oid.clone());
                    }
                }
            }
        }
        out
    }

    fn children_of_set(
        &mut self,
        seeds: &BTreeSet<String>,
        universe: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        self.ensure_children();
        let Some(children_map) = self.children.as_deref() else {
            return BTreeSet::new();
        };
        let n = self.dag.nodes.len();
        let mut out = BTreeSet::new();
        for hex in seeds {
            let Some(&idx) = self.oid_to_idx.get(hex.as_str()) else {
                continue;
            };
            let Some(kids) = children_map.get(idx) else {
                continue;
            };
            for &c_idx in kids {
                if c_idx < n {
                    let c_oid = &self.dag.nodes[c_idx].oid;
                    if universe.contains(c_oid) {
                        out.insert(c_oid.clone());
                    }
                }
            }
        }
        out
    }

    fn ancestors_of_set(
        &self,
        seeds: &BTreeSet<String>,
        universe: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let n = self.dag.nodes.len();
        let mut visited: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = Vec::new();
        for hex in seeds {
            if let Some(&idx) = self.oid_to_idx.get(hex.as_str())
                && idx < n
                && visited.insert(idx)
            {
                stack.push(idx);
            }
        }
        while let Some(u) = stack.pop() {
            if let Some(node) = self.dag.nodes.get(u) {
                for &p in &node.parents {
                    let p_idx = p as usize;
                    if p_idx < n && visited.insert(p_idx) {
                        stack.push(p_idx);
                    }
                }
            }
        }
        let mut out = BTreeSet::new();
        for idx in visited {
            if let Some(node) = self.dag.nodes.get(idx)
                && universe.contains(&node.oid)
            {
                out.insert(node.oid.clone());
            }
        }
        out
    }

    fn descendants_of_set(
        &mut self,
        seeds: &BTreeSet<String>,
        universe: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        self.ensure_children();
        let Some(children_map) = self.children.as_deref() else {
            return BTreeSet::new();
        };
        let n = self.dag.nodes.len();
        let mut visited: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = Vec::new();
        for hex in seeds {
            if let Some(&idx) = self.oid_to_idx.get(hex.as_str())
                && idx < n
                && visited.insert(idx)
            {
                stack.push(idx);
            }
        }
        while let Some(u) = stack.pop() {
            if let Some(kids) = children_map.get(u) {
                for &c_idx in kids {
                    if c_idx < n && visited.insert(c_idx) {
                        stack.push(c_idx);
                    }
                }
            }
        }
        let mut out = BTreeSet::new();
        for idx in visited {
            if let Some(node) = self.dag.nodes.get(idx)
                && universe.contains(&node.oid)
            {
                out.insert(node.oid.clone());
            }
        }
        out
    }

    fn heads_of_set(&mut self, set: &BTreeSet<String>) -> BTreeSet<String> {
        self.ensure_children();
        let Some(children_map) = self.children.as_deref() else {
            return BTreeSet::new();
        };
        let mut out = BTreeSet::new();
        for hex in set {
            let has_child_in_set = self
                .oid_to_idx
                .get(hex.as_str())
                .and_then(|&idx| children_map.get(idx))
                .map(|kids| {
                    kids.iter().any(|&c_idx| {
                        self.dag
                            .nodes
                            .get(c_idx)
                            .is_some_and(|n| set.contains(&n.oid))
                    })
                })
                .unwrap_or(false);
            if !has_child_in_set {
                out.insert(hex.clone());
            }
        }
        out
    }

    fn roots_of_set(&self, set: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for hex in set {
            let has_parent_in_set = self
                .oid_to_idx
                .get(hex.as_str())
                .and_then(|&idx| self.dag.nodes.get(idx))
                .map(|node| {
                    node.parents.iter().any(|&p| {
                        self.dag
                            .nodes
                            .get(p as usize)
                            .is_some_and(|pn| set.contains(&pn.oid))
                    })
                })
                .unwrap_or(false);
            if !has_parent_in_set {
                out.insert(hex.clone());
            }
        }
        out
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
    let mut graph = EvalGraph::new(ctx.dag);
    let matched = eval_set_depth(expr, ctx, &all_set, &mut graph, 0)?;

    // Sort newest generation first, then lexicographical hex for determinism.
    let mut ranked: Vec<(u32, String)> = matched
        .into_iter()
        .map(|hex| (graph.generation_of(&hex), hex))
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut out = Vec::with_capacity(ranked.len());
    for (_, hex) in ranked {
        out.push(Oid::from_hex(&hex)?);
    }
    Ok(out)
}

fn eval_set_depth(
    expr: &RevsetExpr,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
    graph: &mut EvalGraph<'_>,
    depth: usize,
) -> Result<BTreeSet<String>, RevsetError> {
    if depth > MAX_EVAL_DEPTH {
        return Err(RevsetError::Syntax {
            pos: 0,
            message: format!("expression evaluation depth exceeds limit ({MAX_EVAL_DEPTH})"),
        });
    }
    let next = depth + 1;
    match expr {
        RevsetExpr::All => Ok(universe.clone()),
        RevsetExpr::None => Ok(BTreeSet::new()),
        RevsetExpr::WorkingCopy => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let mut set = BTreeSet::new();
            if let Some(hex) = ctx
                .view
                .workspaces
                .get(&ctx.workspace_id)
                .map(|w| w.commit_oid.as_str())
                .or(ctx.view.head_oid.as_deref())
                && universe.contains(hex)
            {
                set.insert(hex.to_string());
            }
            Ok(set)
        }
        RevsetExpr::Trunk => Ok(eval_trunk(ctx, universe)),
        RevsetExpr::Immutable => Ok(eval_immutable(ctx, universe, graph)),
        RevsetExpr::Mutable => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let imm = eval_immutable(ctx, universe, graph);
            Ok(universe.difference(&imm).cloned().collect())
        }
        RevsetExpr::Symbol(sym) => resolve_symbol(sym, ctx, universe),
        RevsetExpr::Parents(inner) => {
            let s = eval_set_depth(inner, ctx, universe, graph, next)?;
            Ok(graph.parents_of_set(&s, universe))
        }
        RevsetExpr::Children(inner) => {
            let s = eval_set_depth(inner, ctx, universe, graph, next)?;
            Ok(graph.children_of_set(&s, universe))
        }
        RevsetExpr::Ancestors(inner) => {
            let s = eval_set_depth(inner, ctx, universe, graph, next)?;
            Ok(graph.ancestors_of_set(&s, universe))
        }
        RevsetExpr::Descendants(inner) => {
            let s = eval_set_depth(inner, ctx, universe, graph, next)?;
            Ok(graph.descendants_of_set(&s, universe))
        }
        RevsetExpr::Range(a, b) => {
            let sb = eval_set_depth(b, ctx, universe, graph, next)?;
            let sa = eval_set_depth(a, ctx, universe, graph, next)?;
            let anc_b = graph.ancestors_of_set(&sb, universe);
            let anc_a = graph.ancestors_of_set(&sa, universe);
            Ok(anc_b.difference(&anc_a).cloned().collect())
        }
        RevsetExpr::DagRange(a, b) => {
            let sa = eval_set_depth(a, ctx, universe, graph, next)?;
            let sb = eval_set_depth(b, ctx, universe, graph, next)?;
            let desc_a = graph.descendants_of_set(&sa, universe);
            let anc_b = graph.ancestors_of_set(&sb, universe);
            Ok(desc_a.intersection(&anc_b).cloned().collect())
        }
        RevsetExpr::Union(a, b) => {
            let sa = eval_set_depth(a, ctx, universe, graph, next)?;
            let sb = eval_set_depth(b, ctx, universe, graph, next)?;
            Ok(sa.union(&sb).cloned().collect())
        }
        RevsetExpr::Intersection(a, b) => {
            // Evaluate cheaper left operand first; only short-circuit empty LHS when `b`
            // is guaranteed infallible so fallible symbols/attestations still fail closed.
            let sa = eval_set_depth(a, ctx, universe, graph, next)?;
            if sa.is_empty() && crate::optimizer::is_infallible(b, next) {
                return Ok(BTreeSet::new());
            }
            let sb = eval_set_depth(b, ctx, universe, graph, next)?;
            if sa.is_empty() {
                return Ok(BTreeSet::new());
            }
            Ok(sa.intersection(&sb).cloned().collect())
        }
        RevsetExpr::Not(inner) => {
            let s = eval_set_depth(inner, ctx, universe, graph, next)?;
            Ok(universe.difference(&s).cloned().collect())
        }
        RevsetExpr::Difference(a, b) => {
            let sa = eval_set_depth(a, ctx, universe, graph, next)?;
            if sa.is_empty() && crate::optimizer::is_infallible(b, next) {
                return Ok(BTreeSet::new());
            }
            let sb = eval_set_depth(b, ctx, universe, graph, next)?;
            if sa.is_empty() {
                return Ok(BTreeSet::new());
            }
            Ok(sa.difference(&sb).cloned().collect())
        }
        RevsetExpr::Heads(inner) => {
            let s = eval_set_depth(inner, ctx, universe, graph, next)?;
            Ok(graph.heads_of_set(&s))
        }
        RevsetExpr::Roots(inner) => {
            let s = eval_set_depth(inner, ctx, universe, graph, next)?;
            Ok(graph.roots_of_set(&s))
        }
        RevsetExpr::Conflicts => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex)
                    && let Ok(Some(env)) = ctx.kstore.get_envelope(&oid)
                    && env.has_conflicts()
                {
                    out.insert(hex.clone());
                }
            }
            Ok(out)
        }
        RevsetExpr::Divergent => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let groups = collect_change_uid_groups(ctx, universe);
            let mut out = BTreeSet::new();
            for oids in groups.into_values() {
                if oids.len() > 1 {
                    out.extend(oids);
                }
            }
            Ok(out)
        }
        RevsetExpr::Mine => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let Some(me) = ctx.me_author.as_deref() else {
                return Ok(BTreeSet::new());
            };
            filter_by_author(me, ctx, universe)
        }
        RevsetExpr::Author(pat) => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            filter_by_author(pat, ctx, universe)
        }
        RevsetExpr::Description(pat) => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let needle = pat.to_ascii_lowercase();
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex)
                    && let Ok(raw) = ctx.repo.get_object(&oid)
                    && raw.kind == ObjectKind::Commit
                    && let Ok(c) = Commit::decode(&raw.payload)
                {
                    let msg_low = c.message.to_ascii_lowercase();
                    if msg_low.contains(&needle) || glob_match(&needle, &msg_low) {
                        out.insert(hex.clone());
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Bookmark(pat_opt) => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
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
        RevsetExpr::Lane(name_opt) => lane_heads(name_opt.as_deref(), ctx, universe),
        RevsetExpr::Change(prefix) => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let Some(norm_prefix) = normalize_strict_change_uid_prefix(prefix) else {
                return Ok(BTreeSet::new());
            };
            let groups = collect_change_uid_groups(ctx, universe);
            let mut out = BTreeSet::new();
            for (uid, oids) in groups {
                if uid.starts_with(&norm_prefix) {
                    out.extend(oids);
                }
            }
            Ok(out)
        }
        RevsetExpr::Agent(pat) => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let mut out = BTreeSet::new();
            for hex in universe {
                if let Ok(oid) = Oid::from_hex(hex)
                    && let Ok(Some(env)) = ctx.kstore.get_envelope(&oid)
                    && let Some(prov) = env.provenance
                    && prov.actor_kind == ActorKind::Agent
                {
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
            Ok(out)
        }
        RevsetExpr::Verified => eval_verified(ctx, universe),
        RevsetExpr::Unverified => {
            if universe.is_empty() {
                return Ok(BTreeSet::new());
            }
            let v = eval_verified(ctx, universe)?;
            Ok(universe.difference(&v).cloned().collect())
        }
        RevsetExpr::Leased => {
            if universe.is_empty() || ctx.active_leased_changes.is_empty() {
                return Ok(BTreeSet::new());
            }
            let norm_leased: BTreeSet<String> = ctx
                .active_leased_changes
                .iter()
                .map(|s| {
                    normalize_strict_change_uid_prefix(s)
                        .unwrap_or_else(|| s.trim().to_ascii_lowercase())
                })
                .collect();
            let groups = collect_change_uid_groups(ctx, universe);
            let mut out = BTreeSet::new();
            for (uid, oids) in groups {
                if norm_leased.contains(&uid)
                    || ctx.active_leased_changes.contains(&uid)
                    || ctx.active_leased_changes.contains(&format!("k-{uid}"))
                {
                    out.extend(oids);
                }
            }
            Ok(out)
        }
        RevsetExpr::File(fileset) => filter_by_fileset(fileset, ctx, universe, graph),
    }
}

fn eval_trunk(ctx: &RevsetContext<'_>, universe: &BTreeSet<String>) -> BTreeSet<String> {
    if universe.is_empty() {
        return BTreeSet::new();
    }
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
    set
}

fn eval_immutable(
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
    graph: &EvalGraph<'_>,
) -> BTreeSet<String> {
    if universe.is_empty() {
        return BTreeSet::new();
    }
    let trunk_tips = eval_trunk(ctx, universe);
    let mut imm = graph.ancestors_of_set(&trunk_tips, universe);
    for hex in universe {
        if let Ok(oid) = Oid::from_hex(hex)
            && let Ok(Some(env)) = ctx.kstore.get_envelope(&oid)
            && env.visibility == Visibility::Public
        {
            imm.insert(hex.clone());
        }
    }
    imm
}

fn eval_verified(
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    if universe.is_empty() {
        return Ok(BTreeSet::new());
    }
    let (v_commits, v_changes) = verified_commit_and_change_sets(ctx.kstore.common_dir())?;
    let mut out = BTreeSet::new();
    for hex in universe {
        if v_commits.contains(hex) {
            out.insert(hex.clone());
            continue;
        }
        if let Ok(oid) = Oid::from_hex(hex)
            && let Ok(env) = ctx.kstore.get_or_synth_envelope(ctx.repo, &oid)
            && v_changes.contains(&env.change_uid.to_base32())
        {
            out.insert(hex.clone());
        }
    }
    for (uid, oids) in &ctx.view.change_index {
        let norm = normalize_strict_change_uid_prefix(uid)
            .unwrap_or_else(|| uid.trim().to_ascii_lowercase());
        if v_changes.contains(uid) || v_changes.contains(&norm) {
            for hex in oids {
                if universe.contains(hex) {
                    out.insert(hex.clone());
                }
            }
        }
    }
    Ok(out)
}

fn normalize_strict_change_uid_prefix(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let stripped = trimmed
        .strip_prefix("k-")
        .or_else(|| trimmed.strip_prefix("K-"))
        .unwrap_or(trimmed);
    if stripped.is_empty() || stripped.len() > 26 {
        return None;
    }
    let mut out = String::with_capacity(stripped.len());
    for b in stripped.bytes() {
        let norm = match b.to_ascii_lowercase() {
            b'0' | b'o' => '0',
            b'1' | b'i' | b'l' => '1',
            b'2'..=b'9' => b as char,
            b'a'..=b'h' | b'j'..=b'k' | b'm'..=b'n' | b'p'..=b't' | b'v'..=b'z' => {
                b.to_ascii_lowercase() as char
            }
            _ => return None,
        };
        out.push(norm);
    }
    Some(out)
}

/// Merge visible `ChangeUid -> {commit_oid}` mappings from both `view.change_index`
/// and `kstore` envelopes into a single deduplicated table.
fn collect_change_uid_groups(
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (uid, oids) in &ctx.view.change_index {
        let key = normalize_strict_change_uid_prefix(uid)
            .unwrap_or_else(|| uid.trim().to_ascii_lowercase());
        if key.is_empty() {
            continue;
        }
        for oid in oids {
            if universe.contains(oid) {
                groups.entry(key.clone()).or_default().insert(oid.clone());
            }
        }
    }
    for hex in universe {
        if let Ok(oid) = Oid::from_hex(hex)
            && let Ok(env) = ctx.kstore.get_or_synth_envelope(ctx.repo, &oid)
        {
            groups
                .entry(env.change_uid.to_base32())
                .or_default()
                .insert(hex.clone());
        }
    }
    groups
}

fn filter_by_author(
    pat: &str,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    let needle = pat.to_ascii_lowercase();
    let mut out = BTreeSet::new();
    for hex in universe {
        if let Ok(oid) = Oid::from_hex(hex)
            && let Ok(raw) = ctx.repo.get_object(&oid)
            && raw.kind == ObjectKind::Commit
            && let Ok(c) = Commit::decode(&raw.payload)
        {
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
    Ok(out)
}

fn filter_by_fileset(
    fileset: &FilesetExpr,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
    graph: &EvalGraph<'_>,
) -> Result<BTreeSet<String>, RevsetError> {
    validate_fileset_depth(fileset)?;
    if universe.is_empty() {
        return Ok(BTreeSet::new());
    }
    let oid_kind = match ctx.repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let bloom_hint = extract_bloom_hint(fileset);
    let mut out = BTreeSet::new();

    for hex in universe {
        // Fast path: prune with K-DAG Changed-Path Bloom filter when populated and an exact hint exists.
        if let Some(hint) = bloom_hint.as_deref()
            && let Some(node) = graph.node(hex)
            && (node.changed_paths.lo != 0 || node.changed_paths.hi != 0)
            && !node.changed_paths.may_contain(hint)
        {
            continue;
        }
        let Ok(oid) = Oid::from_hex(hex) else {
            continue;
        };
        let Ok(raw) = ctx.repo.get_object(&oid) else {
            continue;
        };
        if raw.kind != ObjectKind::Commit {
            continue;
        }
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        let parent_tree = commit.parents.first().and_then(|p| {
            ctx.repo
                .get_object(p)
                .ok()
                .filter(|r| r.kind == ObjectKind::Commit)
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
    extract_bloom_hint_depth(fs, 0)
}

fn extract_bloom_hint_depth(fs: &FilesetExpr, depth: usize) -> Option<String> {
    if depth > MAX_FILESET_DEPTH {
        return None;
    }
    match fs {
        FilesetExpr::RootPrefix(p) => {
            let trimmed = p.trim_matches('/');
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        FilesetExpr::Glob(g) if !g.contains('*') && !g.contains('?') && !g.contains('\\') => {
            let trimmed = g.trim_start_matches("./").trim_end_matches('/');
            if trimmed.is_empty() || trimmed.starts_with('/') {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        FilesetExpr::Intersection(a, b) => extract_bloom_hint_depth(a, depth + 1)
            .or_else(|| extract_bloom_hint_depth(b, depth + 1)),
        FilesetExpr::Difference(a, _) => extract_bloom_hint_depth(a, depth + 1),
        _ => None,
    }
}

fn diff_changed_paths(repo: &Repository, oid_kind: OidKind, a: Option<Oid>, b: Oid) -> Vec<String> {
    let mut out = Vec::new();
    diff_paths_rec(repo, oid_kind, "", a, Some(b), &mut out, 0);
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
    if raw.kind != ObjectKind::Tree {
        return BTreeMap::new();
    }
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
    depth: usize,
) {
    if a == b {
        return;
    }
    if depth >= MAX_TREE_DIFF_DEPTH {
        if !prefix.is_empty() {
            out.push(prefix.to_string());
        }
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
                diff_paths_rec(repo, oid_kind, &full, Some(oa), Some(ob), out, depth + 1);
            }
            (Some((ma_m, oa)), Some((mb_m, _))) if ma_m.is_tree() && !mb_m.is_tree() => {
                // Directory replaced by file/symlink: record file path and all removed descendants.
                out.push(full.clone());
                diff_paths_rec(repo, oid_kind, &full, Some(oa), None, out, depth + 1);
            }
            (Some((ma_m, _)), Some((mb_m, ob))) if !ma_m.is_tree() && mb_m.is_tree() => {
                // File/symlink replaced by directory: record replaced file path and all added descendants.
                out.push(full.clone());
                diff_paths_rec(repo, oid_kind, &full, None, Some(ob), out, depth + 1);
            }
            (None, Some((mb_m, ob))) if mb_m.is_tree() => {
                diff_paths_rec(repo, oid_kind, &full, None, Some(ob), out, depth + 1);
            }
            (Some((ma_m, oa)), None) if ma_m.is_tree() => {
                diff_paths_rec(repo, oid_kind, &full, Some(oa), None, out, depth + 1);
            }
            _ => out.push(full),
        }
    }
}

/// Head commits of the named lane, or of every lane when `name` is `None`.
///
/// Kept out of line so the recursive evaluator's stack frame stays small.
#[inline(never)]
fn lane_heads(
    name: Option<&str>,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    let lanes = arks_kinetic::list_lanes(ctx.repo.common_dir()).unwrap_or_default();
    if let Some(name) = name
        && !lanes.iter().any(|l| l.name == name)
    {
        return Err(RevsetError::UnknownSymbol(format!("lane({name})")));
    }
    Ok(lanes
        .into_iter()
        .filter(|l| name.is_none_or(|n| l.name == n))
        .map(|l| l.head_commit_oid)
        .filter(|head| universe.contains(head))
        .collect())
}

fn resolve_symbol(
    sym: &str,
    ctx: &RevsetContext<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    if sym == "HEAD" {
        let mut set = BTreeSet::new();
        if let Some(h) = &ctx.view.head_oid
            && universe.contains(h)
        {
            set.insert(h.clone());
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

    // 2. Exact commit OID or abbreviated hex prefix match (>= 4 hex chars).
    let low = sym.to_ascii_lowercase();
    if universe.contains(&low) {
        let mut set = BTreeSet::new();
        set.insert(low);
        return Ok(set);
    }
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

    // 3. ChangeUid prefix match (`k-<prefix>` or bare >= 4-char Crockford Base32 prefix).
    let trimmed = sym.trim();
    let has_k_prefix = trimmed.starts_with("k-") || trimmed.starts_with("K-");
    if let Some(norm_prefix) = normalize_strict_change_uid_prefix(trimmed)
        && (has_k_prefix || norm_prefix.len() >= 4)
    {
        let groups = collect_change_uid_groups(ctx, universe);
        let mut matched_uids: Vec<&BTreeSet<String>> = Vec::new();
        for (uid, oids) in &groups {
            if uid.starts_with(&norm_prefix) && !oids.is_empty() {
                matched_uids.push(oids);
            }
        }
        if matched_uids.len() == 1 {
            return Ok(matched_uids[0].clone());
        } else if matched_uids.len() > 1 {
            return Err(RevsetError::AmbiguousPrefix(sym.to_string()));
        }
    }

    Err(RevsetError::UnknownSymbol(sym.to_string()))
}

fn detect_trunk_ref(repo: &Repository, view: &RepoView) -> String {
    // 1. Resolve `refs/remotes/origin/HEAD` first, then any other `refs/remotes/<r>/HEAD`
    //    symbolic target before falling back to hardcoded branch names.
    let mut remote_heads = list_remote_head_refs(repo);
    for name in view.refs.keys() {
        if let Some(rest) = name.strip_prefix("refs/remotes/")
            && let Some(remote) = rest.strip_suffix("/HEAD")
            && !remote.is_empty()
            && !remote.contains('/')
            && !remote_heads.contains(name)
        {
            if name == "refs/remotes/origin/HEAD" {
                remote_heads.insert(0, name.clone());
            } else {
                remote_heads.push(name.clone());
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

    fn put_blob_bytes(repo: &mut Repository, bytes: &[u8]) -> Oid {
        repo.store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
            .unwrap()
    }

    fn put_tree_entries(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
        let payload = Tree::new(entries).unwrap().encode().unwrap();
        repo.store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, payload),
            )
            .unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn mk_commit_custom(
        repo: &mut Repository,
        kstore: &KineticStore,
        tree_oid: Oid,
        parents: Vec<Oid>,
        change_uid: ChangeUid,
        msg: &str,
        ts: i64,
        visibility: Visibility,
    ) -> Oid {
        let sig = Signature {
            name: "Tester".into(),
            email: "test@example.invalid".into(),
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
                    change_uid,
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap()
            .0
    }

    #[test]
    fn unborn_empty_repo_all_predicates_return_empty() {
        let dir = TempDir::new().unwrap();
        let repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let dag = KineticDag::default();
        let view = RepoView::default();

        let mut ctx = RevsetContext::new(&repo, &kstore, &dag, &view);
        ctx.me_author = Some("test@example.invalid".into());
        ctx.active_leased_changes
            .insert("0123456789abcdefghjkmnpqrs".into());

        for expr in [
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
            "file(src/**)",
            "author(\"test\")",
            "description(\"init\")",
            "mine()",
            "bookmark()",
            "change(\"abcd\")",
            "agent(\"*\")",
            "trunk()..@",
            "trunk()::@",
            "@-",
            "@+",
        ] {
            let res = evaluate(expr, &ctx).unwrap_or_else(|e| {
                panic!("expression `{expr}` should not fail on unborn repo: {e}")
            });
            assert!(res.is_empty(), "expected empty result for `{expr}`");
        }
    }

    #[test]
    fn ambiguous_short_oid_prefix_fails_closed() {
        let dir = TempDir::new().unwrap();
        let repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let hex1 = "deadbeef00000000000000000000000000000001".to_string();
        let hex2 = "deadbeef00000000000000000000000000000002".to_string();
        let oid1 = Oid::from_hex(&hex1).unwrap();
        let dag = KineticDag::from_edges(&[(hex1.clone(), vec![]), (hex2.clone(), vec![])]);
        let mut view = RepoView::default();

        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);
        assert!(matches!(
            evaluate("dead", &ctx),
            Err(RevsetError::AmbiguousPrefix(_))
        ));
        assert!(matches!(
            evaluate("deadbeef", &ctx),
            Err(RevsetError::AmbiguousPrefix(_))
        ));
        assert_eq!(evaluate(&hex1, &ctx).unwrap(), vec![oid1]);

        // An exact bookmark name matching the ambiguous hex prefix still resolves unambiguously.
        view.refs
            .insert("refs/heads/deadbeef".into(), RefState::resolved(hex1));
        let ctx_with_ref = RevsetContext::new(&repo, &kstore, &dag, &view);
        assert_eq!(evaluate("deadbeef", &ctx_with_ref).unwrap(), vec![oid1]);
        assert!(matches!(
            evaluate("dead", &ctx_with_ref),
            Err(RevsetError::AmbiguousPrefix(_))
        ));
    }

    #[test]
    fn divergent_change_uid_via_view_and_kstore() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let b1 = put_blob_bytes(&mut repo, b"a\n");
        let b2 = put_blob_bytes(&mut repo, b"b\n");
        let t1 = put_tree_entries(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "a.txt".into(),
                oid: b1,
            }],
        );
        let t2 = put_tree_entries(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "a.txt".into(),
                oid: b2,
            }],
        );

        let u_root = ChangeUid::from_bytes([0x01; 16]);
        let u_div = ChangeUid::from_bytes([0x22; 16]);
        let u_solo = ChangeUid::from_bytes([0x33; 16]);
        let u_amb_a =
            ChangeUid::from_bytes([0x12, 0x34, 0x56, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        let u_amb_b =
            ChangeUid::from_bytes([0x12, 0x34, 0x56, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);

        let c0 = mk_commit_custom(
            &mut repo,
            &kstore,
            t1,
            vec![],
            u_root,
            "root\n",
            10,
            Visibility::Public,
        );
        let c1a = mk_commit_custom(
            &mut repo,
            &kstore,
            t1,
            vec![c0],
            u_div,
            "div a\n",
            20,
            Visibility::Draft,
        );
        let c1b = mk_commit_custom(
            &mut repo,
            &kstore,
            t2,
            vec![c0],
            u_div,
            "div b\n",
            21,
            Visibility::Draft,
        );
        let c_solo = mk_commit_custom(
            &mut repo,
            &kstore,
            t1,
            vec![c0],
            u_solo,
            "solo\n",
            22,
            Visibility::Draft,
        );
        let c_hidden = mk_commit_custom(
            &mut repo,
            &kstore,
            t2,
            vec![c0],
            u_solo,
            "hidden\n",
            23,
            Visibility::Draft,
        );
        let c_amb_a = mk_commit_custom(
            &mut repo,
            &kstore,
            t1,
            vec![c0],
            u_amb_a,
            "amb a\n",
            24,
            Visibility::Draft,
        );
        let c_amb_b = mk_commit_custom(
            &mut repo,
            &kstore,
            t2,
            vec![c0],
            u_amb_b,
            "amb b\n",
            25,
            Visibility::Draft,
        );

        let mut view = RepoView::default();
        // Duplicate live entry + hidden non-universe commit must NOT mark `c_solo` divergent.
        view.change_index.insert(
            u_solo.to_base32(),
            vec![c_solo.to_hex(), c_solo.to_hex(), c_hidden.to_hex()],
        );
        // `c1a`/`c1b` are discovered via kstore envelopes even when absent from `view.change_index`.
        let dag =
            KineticDag::build_from_repo(&repo, &[c1a, c1b, c_solo, c_amb_a, c_amb_b]).unwrap();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        let div_hits: HashSet<Oid> = evaluate("divergent()", &ctx).unwrap().into_iter().collect();
        assert_eq!(div_hits, HashSet::from([c1a, c1b]));

        let change_hits: HashSet<Oid> = evaluate(&format!("change({})", u_div.to_base32()), &ctx)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(change_hits, HashSet::from([c1a, c1b]));

        let sym_hits: HashSet<Oid> = evaluate(&format!("k-{}", &u_div.to_base32()[..8]), &ctx)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(sym_hits, HashSet::from([c1a, c1b]));

        // Two distinct ChangeUids sharing a 4-char prefix fail closed as AmbiguousPrefix.
        let shared_prefix = &u_amb_a.to_base32()[..4];
        assert!(matches!(
            evaluate(&format!("k-{shared_prefix}"), &ctx),
            Err(RevsetError::AmbiguousPrefix(_))
        ));

        // Non-Crockford garbage never silently strips characters to match a ChangeUid.
        assert!(matches!(
            evaluate("foo/bar", &ctx),
            Err(RevsetError::UnknownSymbol(_))
        ));

        // View-only `change_index` entries (synthetic commits) also work for `change()` and `divergent()`.
        let s1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        let s2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string();
        let u_view_only = ChangeUid::from_bytes([0x44; 16]);
        let syn_dag = KineticDag::from_edges(&[(s1.clone(), vec![]), (s2.clone(), vec![])]);
        let mut syn_view = RepoView::default();
        syn_view
            .change_index
            .insert(u_view_only.to_base32(), vec![s1.clone(), s2.clone()]);
        let syn_ctx = RevsetContext::new(&repo, &kstore, &syn_dag, &syn_view);
        let expected_syn =
            HashSet::from([Oid::from_hex(&s1).unwrap(), Oid::from_hex(&s2).unwrap()]);
        let syn_change: HashSet<Oid> =
            evaluate(&format!("change({})", u_view_only.to_base32()), &syn_ctx)
                .unwrap()
                .into_iter()
                .collect();
        let syn_div: HashSet<Oid> = evaluate("divergent()", &syn_ctx)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(syn_change, expected_syn);
        assert_eq!(syn_div, expected_syn);
    }

    #[test]
    fn file_dir_transition_matches_both_sides_in_file_revset() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let b_file = put_blob_bytes(&mut repo, b"plain file\n");
        let b_nested = put_blob_bytes(&mut repo, b"pub fn nested() {}\n");

        // t1: `item` is a regular file.
        let t1 = put_tree_entries(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "item".into(),
                oid: b_file,
            }],
        );
        // t2: `item` becomes a directory containing `nested.rs`.
        let t_sub = put_tree_entries(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "nested.rs".into(),
                oid: b_nested,
            }],
        );
        let t2 = put_tree_entries(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::Tree,
                name: "item".into(),
                oid: t_sub,
            }],
        );
        // t3: `item` becomes a regular file again.
        let t3 = t1;

        let c1 = mk_commit_custom(
            &mut repo,
            &kstore,
            t1,
            vec![],
            ChangeUid::generate(),
            "add item file\n",
            10,
            Visibility::Public,
        );
        let c2 = mk_commit_custom(
            &mut repo,
            &kstore,
            t2,
            vec![c1],
            ChangeUid::generate(),
            "replace file with dir\n",
            20,
            Visibility::Draft,
        );
        let c3 = mk_commit_custom(
            &mut repo,
            &kstore,
            t3,
            vec![c2],
            ChangeUid::generate(),
            "replace dir with file\n",
            30,
            Visibility::Draft,
        );

        let d12: BTreeSet<String> = diff_changed_paths(&repo, OidKind::Sha1, Some(t1), t2)
            .into_iter()
            .collect();
        assert!(d12.contains("item"));
        assert!(d12.contains("item/nested.rs"));

        let d23: BTreeSet<String> = diff_changed_paths(&repo, OidKind::Sha1, Some(t2), t3)
            .into_iter()
            .collect();
        assert!(d23.contains("item"));
        assert!(d23.contains("item/nested.rs"));

        let view = RepoView::default();
        // Verify zero false negatives even when Bloom filters are unpopulated.
        let dag_no_bloom = KineticDag::build_from_repo_with_bloom(&repo, &[c3], false).unwrap();
        let ctx_no_bloom = RevsetContext::new(&repo, &kstore, &dag_no_bloom, &view);
        let nested_hits: HashSet<Oid> = evaluate("file(item/nested.rs)", &ctx_no_bloom)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(nested_hits, HashSet::from([c2, c3]));

        let dag_with_bloom = KineticDag::build_from_repo(&repo, &[c3]).unwrap();
        let ctx_with_bloom = RevsetContext::new(&repo, &kstore, &dag_with_bloom, &view);
        let glob_hits: HashSet<Oid> = evaluate("file(**/*.rs)", &ctx_with_bloom)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(glob_hits, HashSet::from([c2, c3]));
        let item_hits: HashSet<Oid> = evaluate("file(item)", &ctx_with_bloom)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(item_hits, HashSet::from([c1, c2, c3]));
    }

    #[test]
    fn cyclic_and_malformed_dag_never_loops_or_panics() {
        let dir = TempDir::new().unwrap();
        let repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let h0 = "1111111111111111111111111111111111111111".to_string();
        let h1 = "2222222222222222222222222222222222222222".to_string();
        let mut dag = KineticDag::from_edges(&[(h0.clone(), vec![]), (h1.clone(), vec![h0])]);
        // Inject a 2-cycle, a self-loop, and an out-of-bounds parent index.
        dag.nodes[0].parents.push(1);
        dag.nodes[0].parents.push(0);
        dag.nodes[1].parents.push(99_999);

        let view = RepoView::default();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        for expr in [
            "::11111111",
            "11111111::",
            "11111111..22222222",
            "11111111::22222222",
            "11111111-",
            "11111111+",
            "heads(all())",
            "roots(all())",
        ] {
            assert!(
                evaluate(expr, &ctx).is_ok(),
                "cyclic/malformed DAG must evaluate `{expr}` safely"
            );
        }
    }

    #[test]
    fn deep_ast_eval_exceeds_max_eval_depth_fails_closed() {
        let dir = TempDir::new().unwrap();
        let repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let dag = KineticDag::default();
        let view = RepoView::default();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        let mut at_limit = RevsetExpr::WorkingCopy;
        for _ in 0..MAX_EVAL_DEPTH {
            at_limit = RevsetExpr::Parents(Box::new(at_limit));
        }
        assert!(evaluate_expr(&at_limit, &ctx).is_ok());

        let over_limit = RevsetExpr::Parents(Box::new(at_limit));
        assert!(matches!(
            evaluate_expr(&over_limit, &ctx),
            Err(RevsetError::Syntax { .. })
        ));

        let mut deep_fs = FilesetExpr::Glob("src/**".into());
        for _ in 0..(MAX_FILESET_DEPTH + 1) {
            deep_fs = FilesetExpr::Not(Box::new(deep_fs));
        }
        assert!(matches!(
            evaluate_expr(&RevsetExpr::File(deep_fs), &ctx),
            Err(RevsetError::Syntax { .. })
        ));
    }

    #[test]
    fn optimizer_and_evaluator_exact_equivalence_on_compound_exprs() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let b0 = put_blob_bytes(&mut repo, b"root\n");
        let b1 = put_blob_bytes(&mut repo, b"feat\n");
        let t0 = put_tree_entries(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "f.txt".into(),
                oid: b0,
            }],
        );
        let t1 = put_tree_entries(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "f.txt".into(),
                oid: b1,
            }],
        );

        let c0 = mk_commit_custom(
            &mut repo,
            &kstore,
            t0,
            vec![],
            ChangeUid::generate(),
            "root\n",
            10,
            Visibility::Public,
        );
        let c1 = mk_commit_custom(
            &mut repo,
            &kstore,
            t1,
            vec![c0],
            ChangeUid::generate(),
            "child\n",
            20,
            Visibility::Draft,
        );

        let mut view = RepoView::default();
        view.refs
            .insert("refs/heads/main".into(), RefState::resolved(c0.to_hex()));
        view.head_oid = Some(c1.to_hex());
        let dag = KineticDag::build_from_repo(&repo, &[c1]).unwrap();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        for expr in [
            "all() & ~~mutable()",
            "draft() & ~conflicts()",
            "none() & file(f.txt)",
            "file(f.txt) & trunk()",
            "(trunk() | @) ~ trunk()",
            "trunk()..@ | @::",
            "trunk()::@ & ~none()",
            "heads(all()) & roots(all())",
            "~~@",
            "mutable() | immutable()",
            "mutable() & immutable()",
            "verified() | unverified()",
            "(all() ~ @) | @",
        ] {
            let ast = parse_revset(expr).unwrap();
            let raw = evaluate_expr(&ast, &ctx).unwrap();
            let opt = evaluate_expr(&optimize(ast), &ctx).unwrap();
            assert_eq!(opt, raw, "optimizer changed evaluation result for `{expr}`");
        }

        // Fallible expressions must fail closed identically before and after `optimize`
        // (never swallowed by empty-LHS short-circuiting or cost reordering).
        for expr in [
            "parents(missing_sym) & none()",
            "none() & missing_sym",
            "none() ~ missing_sym",
            "author(\"nobody\") & missing_sym",
            "missing_sym | all()",
            "missing_sym ~ all()",
            "missing_sym ~ missing_sym",
            "parents(missing_a) & missing_b",
        ] {
            let ast = parse_revset(expr).unwrap();
            let raw = evaluate_expr(&ast, &ctx);
            let opt = evaluate_expr(&optimize(ast), &ctx);
            assert!(
                raw.is_err() && opt.is_err(),
                "expected fail-closed Err both raw and optimized for `{expr}`, got raw={raw:?}, opt={opt:?}"
            );
            assert_eq!(
                raw.unwrap_err().to_string(),
                opt.unwrap_err().to_string(),
                "optimizer changed error identity for `{expr}`"
            );
        }
    }

    #[test]
    fn draft_evaluates_identically_to_mutable() {
        let tmp = tempfile::tempdir().unwrap();
        let mut repo = init_repo(tmp.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let t0 = put_tree_entries(&mut repo, vec![]);
        let t1 = put_tree_entries(&mut repo, vec![]);
        let c0 = mk_commit_custom(
            &mut repo,
            &kstore,
            t0,
            vec![],
            ChangeUid::generate(),
            "root\n",
            10,
            Visibility::Public,
        );
        let c1 = mk_commit_custom(
            &mut repo,
            &kstore,
            t1,
            vec![c0],
            ChangeUid::generate(),
            "child\n",
            20,
            Visibility::Draft,
        );
        let mut view = RepoView::default();
        view.refs
            .insert("refs/heads/main".into(), RefState::resolved(c0.to_hex()));
        view.head_oid = Some(c1.to_hex());
        let dag = KineticDag::build_from_repo(&repo, &[c1]).unwrap();
        let ctx = RevsetContext::new(&repo, &kstore, &dag, &view);

        assert_eq!(
            evaluate("draft()", &ctx).unwrap(),
            evaluate("mutable()", &ctx).unwrap()
        );
        assert_eq!(evaluate("draft() & ~conflicts()", &ctx).unwrap(), vec![c1]);
    }
}
