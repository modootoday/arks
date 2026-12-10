//! Pure Zero-FS / Zero-Net / Zero-Process WASM-compatible Revset evaluator over an
//! in-memory [`PureRevsetGraph`].
//!
//! Compiles cleanly with `--no-default-features` and on `wasm32-unknown-unknown`
//! without `arks-repo`, `arks-kinetic`, or filesystem access.

use crate::ast::RevsetExpr;
use crate::error::RevsetError;
use crate::fileset::{matches_fileset, validate_fileset_depth};
use crate::optimizer::optimize;
use crate::parser::parse_revset;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum AST recursion depth permitted during pure Revset evaluation.
pub const MAX_EVAL_DEPTH: usize = 128;

/// Single commit node inside an in-memory [`PureRevsetGraph`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PureRevsetNode {
    pub oid: String,
    pub parents: Vec<String>,
    pub change_uid: Option<String>,
    pub author: String,
    pub agent: Option<String>,
    pub description: String,
    pub changed_paths: Vec<String>,
    pub is_working_copy: bool,
    pub is_trunk: bool,
    pub is_conflicted: bool,
    pub is_verified: bool,
    pub is_leased: bool,
}

/// Self-contained in-memory DAG graph for pure Zero-FS Revset evaluation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PureRevsetGraph {
    pub nodes: Vec<PureRevsetNode>,
    pub bookmarks: BTreeMap<String, String>,
    pub me_author: Option<String>,
}

impl PureRevsetGraph {
    /// Construct an empty in-memory Revset graph.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a commit node to the graph, ignoring duplicate OIDs (first-seen wins).
    pub fn add_node(&mut self, node: PureRevsetNode) {
        if !self.nodes.iter().any(|existing| existing.oid == node.oid) {
            self.nodes.push(node);
        }
    }

    /// Bind a bookmark or ref name (`main`, `refs/heads/main`, `refs/tags/v1`, etc.) to a commit OID.
    pub fn add_bookmark(&mut self, name: impl Into<String>, oid: impl Into<String>) {
        self.bookmarks.insert(name.into(), oid.into());
    }

    /// Configure the local author filter used by `mine()`.
    pub fn set_me_author(&mut self, author: impl Into<String>) {
        self.me_author = Some(author.into());
    }
}

struct PureGraphIndex<'a> {
    graph: &'a PureRevsetGraph,
    nodes: Vec<&'a PureRevsetNode>,
    oid_to_idx: HashMap<&'a str, usize>,
    children: Vec<Vec<usize>>,
    generations: Vec<u32>,
}

impl<'a> PureGraphIndex<'a> {
    fn new(graph: &'a PureRevsetGraph) -> Self {
        let mut nodes: Vec<&'a PureRevsetNode> = Vec::with_capacity(graph.nodes.len());
        let mut oid_to_idx: HashMap<&'a str, usize> = HashMap::with_capacity(graph.nodes.len());
        for node in &graph.nodes {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                oid_to_idx.entry(node.oid.as_str())
            {
                let idx = nodes.len();
                slot.insert(idx);
                nodes.push(node);
            }
        }
        let n = nodes.len();
        let mut children = vec![Vec::new(); n];
        for (idx, node) in nodes.iter().enumerate() {
            let mut seen_parents: HashSet<&str> = HashSet::new();
            for parent_oid in &node.parents {
                if seen_parents.insert(parent_oid.as_str())
                    && let Some(&p_idx) = oid_to_idx.get(parent_oid.as_str())
                {
                    children[p_idx].push(idx);
                }
            }
        }
        let generations = compute_generations(&nodes, &oid_to_idx);
        Self {
            graph,
            nodes,
            oid_to_idx,
            children,
            generations,
        }
    }

    fn generation_of(&self, oid: &str) -> u32 {
        self.oid_to_idx
            .get(oid)
            .and_then(|&idx| self.generations.get(idx))
            .copied()
            .unwrap_or(0)
    }

    fn parents_of_set(
        &self,
        seeds: &BTreeSet<String>,
        universe: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for oid in seeds {
            let Some(&idx) = self.oid_to_idx.get(oid.as_str()) else {
                continue;
            };
            let Some(node) = self.nodes.get(idx) else {
                continue;
            };
            for parent_oid in &node.parents {
                if universe.contains(parent_oid) {
                    out.insert(parent_oid.clone());
                }
            }
        }
        out
    }

    fn children_of_set(
        &self,
        seeds: &BTreeSet<String>,
        universe: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for oid in seeds {
            let Some(&idx) = self.oid_to_idx.get(oid.as_str()) else {
                continue;
            };
            let Some(kids) = self.children.get(idx) else {
                continue;
            };
            for &c_idx in kids {
                if let Some(child) = self.nodes.get(c_idx)
                    && universe.contains(&child.oid)
                {
                    out.insert(child.oid.clone());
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
        let mut visited: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = Vec::new();
        for oid in seeds {
            if let Some(&idx) = self.oid_to_idx.get(oid.as_str())
                && visited.insert(idx)
            {
                stack.push(idx);
            }
        }
        while let Some(u) = stack.pop() {
            if let Some(node) = self.nodes.get(u) {
                for parent_oid in &node.parents {
                    if let Some(&p_idx) = self.oid_to_idx.get(parent_oid.as_str())
                        && visited.insert(p_idx)
                    {
                        stack.push(p_idx);
                    }
                }
            }
        }
        let mut out = BTreeSet::new();
        for idx in visited {
            if let Some(node) = self.nodes.get(idx)
                && universe.contains(&node.oid)
            {
                out.insert(node.oid.clone());
            }
        }
        out
    }

    fn descendants_of_set(
        &self,
        seeds: &BTreeSet<String>,
        universe: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut visited: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = Vec::new();
        for oid in seeds {
            if let Some(&idx) = self.oid_to_idx.get(oid.as_str())
                && visited.insert(idx)
            {
                stack.push(idx);
            }
        }
        while let Some(u) = stack.pop() {
            if let Some(kids) = self.children.get(u) {
                for &c_idx in kids {
                    if visited.insert(c_idx) {
                        stack.push(c_idx);
                    }
                }
            }
        }
        let mut out = BTreeSet::new();
        for idx in visited {
            if let Some(node) = self.nodes.get(idx)
                && universe.contains(&node.oid)
            {
                out.insert(node.oid.clone());
            }
        }
        out
    }

    fn heads_of_set(&self, set: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for oid in set {
            let has_child_in_set = self
                .oid_to_idx
                .get(oid.as_str())
                .and_then(|&idx| self.children.get(idx))
                .map(|kids| {
                    kids.iter()
                        .any(|&c_idx| self.nodes.get(c_idx).is_some_and(|n| set.contains(&n.oid)))
                })
                .unwrap_or(false);
            if !has_child_in_set {
                out.insert(oid.clone());
            }
        }
        out
    }

    fn roots_of_set(&self, set: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for oid in set {
            let has_parent_in_set = self
                .oid_to_idx
                .get(oid.as_str())
                .and_then(|&idx| self.nodes.get(idx))
                .map(|node| node.parents.iter().any(|p| set.contains(p)))
                .unwrap_or(false);
            if !has_parent_in_set {
                out.insert(oid.clone());
            }
        }
        out
    }
}

/// Iterative, cycle-safe topological generation calculation for deterministic output sorting.
fn compute_generations(nodes: &[&PureRevsetNode], oid_to_idx: &HashMap<&str, usize>) -> Vec<u32> {
    let n = nodes.len();
    let mut gens = vec![0u32; n];
    // 0 = unvisited, 1 = active on DFS stack, 2 = completed
    let mut state = vec![0u8; n];

    for start in 0..n {
        if state[start] == 2 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some((u_idx, cursor)) = stack.last_mut() {
            let u = *u_idx;
            if *cursor < nodes[u].parents.len() {
                let parent_oid = nodes[u].parents[*cursor].as_str();
                *cursor += 1;
                if let Some(&p_idx) = oid_to_idx.get(parent_oid)
                    && state[p_idx] == 0
                {
                    state[p_idx] = 1;
                    stack.push((p_idx, 0));
                }
            } else {
                let mut best_parent = 0u32;
                for parent_oid in &nodes[u].parents {
                    if let Some(&p_idx) = oid_to_idx.get(parent_oid.as_str())
                        && state[p_idx] == 2
                    {
                        best_parent = best_parent.max(gens[p_idx]);
                    }
                }
                gens[u] = best_parent.saturating_add(1);
                state[u] = 2;
                stack.pop();
            }
        }
    }
    gens
}

/// Parse, optimize, and evaluate a Revset string purely in memory over `graph`,
/// returning matching commit OIDs in deterministic reverse topological order
/// (newest generation first, tie-broken lexicographically by OID).
pub fn evaluate_pure_revset(
    graph: &PureRevsetGraph,
    expr_str: &str,
) -> Result<Vec<String>, RevsetError> {
    let parsed = parse_revset(expr_str)?;
    let optimized = optimize(parsed);
    evaluate_pure_expr(graph, &optimized)
}

/// Evaluate a pre-parsed [`RevsetExpr`] purely in memory over `graph`.
pub fn evaluate_pure_expr(
    graph: &PureRevsetGraph,
    expr: &RevsetExpr,
) -> Result<Vec<String>, RevsetError> {
    let idx = PureGraphIndex::new(graph);
    let all_set: BTreeSet<String> = idx.nodes.iter().map(|n| n.oid.clone()).collect();
    let matched = eval_pure_depth(expr, &idx, &all_set, 0)?;

    let mut ranked: Vec<(u32, String)> = matched
        .into_iter()
        .map(|oid| (idx.generation_of(&oid), oid))
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(ranked.into_iter().map(|(_, oid)| oid).collect())
}

fn eval_pure_depth(
    expr: &RevsetExpr,
    idx: &PureGraphIndex<'_>,
    universe: &BTreeSet<String>,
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
        RevsetExpr::WorkingCopy => Ok(idx
            .nodes
            .iter()
            .filter(|n| n.is_working_copy && universe.contains(&n.oid))
            .map(|n| n.oid.clone())
            .collect()),
        RevsetExpr::Trunk => Ok(eval_trunk(idx, universe)),
        RevsetExpr::Immutable => {
            let trunk = eval_trunk(idx, universe);
            Ok(idx.ancestors_of_set(&trunk, universe))
        }
        RevsetExpr::Mutable => {
            let trunk = eval_trunk(idx, universe);
            let imm = idx.ancestors_of_set(&trunk, universe);
            Ok(universe.difference(&imm).cloned().collect())
        }
        RevsetExpr::Symbol(sym) => resolve_pure_symbol(sym, idx, universe),
        RevsetExpr::Parents(inner) => {
            let s = eval_pure_depth(inner, idx, universe, next)?;
            Ok(idx.parents_of_set(&s, universe))
        }
        RevsetExpr::Children(inner) => {
            let s = eval_pure_depth(inner, idx, universe, next)?;
            Ok(idx.children_of_set(&s, universe))
        }
        RevsetExpr::Ancestors(inner) => {
            let s = eval_pure_depth(inner, idx, universe, next)?;
            Ok(idx.ancestors_of_set(&s, universe))
        }
        RevsetExpr::Descendants(inner) => {
            let s = eval_pure_depth(inner, idx, universe, next)?;
            Ok(idx.descendants_of_set(&s, universe))
        }
        RevsetExpr::Range(a, b) => {
            let sb = eval_pure_depth(b, idx, universe, next)?;
            let sa = eval_pure_depth(a, idx, universe, next)?;
            let anc_b = idx.ancestors_of_set(&sb, universe);
            let anc_a = idx.ancestors_of_set(&sa, universe);
            Ok(anc_b.difference(&anc_a).cloned().collect())
        }
        RevsetExpr::DagRange(a, b) => {
            let sa = eval_pure_depth(a, idx, universe, next)?;
            let sb = eval_pure_depth(b, idx, universe, next)?;
            let desc_a = idx.descendants_of_set(&sa, universe);
            let anc_b = idx.ancestors_of_set(&sb, universe);
            Ok(desc_a.intersection(&anc_b).cloned().collect())
        }
        RevsetExpr::Union(a, b) => {
            let sa = eval_pure_depth(a, idx, universe, next)?;
            let sb = eval_pure_depth(b, idx, universe, next)?;
            Ok(sa.union(&sb).cloned().collect())
        }
        RevsetExpr::Intersection(a, b) => {
            let sa = eval_pure_depth(a, idx, universe, next)?;
            if sa.is_empty() && crate::optimizer::is_infallible(b, next) {
                return Ok(BTreeSet::new());
            }
            let sb = eval_pure_depth(b, idx, universe, next)?;
            if sa.is_empty() {
                return Ok(BTreeSet::new());
            }
            Ok(sa.intersection(&sb).cloned().collect())
        }
        RevsetExpr::Not(inner) => {
            let s = eval_pure_depth(inner, idx, universe, next)?;
            Ok(universe.difference(&s).cloned().collect())
        }
        RevsetExpr::Difference(a, b) => {
            let sa = eval_pure_depth(a, idx, universe, next)?;
            if sa.is_empty() && crate::optimizer::is_infallible(b, next) {
                return Ok(BTreeSet::new());
            }
            let sb = eval_pure_depth(b, idx, universe, next)?;
            if sa.is_empty() {
                return Ok(BTreeSet::new());
            }
            Ok(sa.difference(&sb).cloned().collect())
        }
        RevsetExpr::Heads(inner) => {
            let s = eval_pure_depth(inner, idx, universe, next)?;
            Ok(idx.heads_of_set(&s))
        }
        RevsetExpr::Roots(inner) => {
            let s = eval_pure_depth(inner, idx, universe, next)?;
            Ok(idx.roots_of_set(&s))
        }
        RevsetExpr::Conflicts => Ok(idx
            .nodes
            .iter()
            .filter(|n| n.is_conflicted && universe.contains(&n.oid))
            .map(|n| n.oid.clone())
            .collect()),
        RevsetExpr::Divergent => {
            let groups = collect_change_groups(idx, universe);
            let mut out = BTreeSet::new();
            for oids in groups.into_values() {
                if oids.len() > 1 {
                    out.extend(oids);
                }
            }
            Ok(out)
        }
        RevsetExpr::Mine => {
            let Some(me) = idx.graph.me_author.as_deref() else {
                return Ok(BTreeSet::new());
            };
            Ok(filter_by_author(me, idx, universe))
        }
        RevsetExpr::Author(pat) => Ok(filter_by_author(pat, idx, universe)),
        RevsetExpr::Description(pat) => {
            let needle = pat.to_ascii_lowercase();
            let mut out = BTreeSet::new();
            for node in &idx.nodes {
                if !universe.contains(&node.oid) {
                    continue;
                }
                let msg = node.description.to_ascii_lowercase();
                if msg.contains(&needle) || pure_glob_match(&needle, &msg) {
                    out.insert(node.oid.clone());
                }
            }
            Ok(out)
        }
        RevsetExpr::File(fileset) => {
            validate_fileset_depth(fileset)?;
            let mut out = BTreeSet::new();
            for node in &idx.nodes {
                if !universe.contains(&node.oid) {
                    continue;
                }
                if node
                    .changed_paths
                    .iter()
                    .any(|p| matches_fileset(fileset, p))
                {
                    out.insert(node.oid.clone());
                }
            }
            Ok(out)
        }
        RevsetExpr::Lane(name_opt) => {
            // The pure index only knows lanes through their pinning refs.
            let mut out = BTreeSet::new();
            let mut found = false;
            for (name, target) in &idx.graph.bookmarks {
                let Some(lane) = name.strip_prefix("refs/arks/lanes/") else {
                    continue;
                };
                if name_opt.as_ref().is_some_and(|n| n != lane) {
                    continue;
                }
                found = true;
                if universe.contains(target) {
                    out.insert(target.clone());
                }
            }
            if let Some(name) = name_opt
                && !found
            {
                return Err(RevsetError::UnknownSymbol(format!("lane({name})")));
            }
            Ok(out)
        }
        RevsetExpr::Bookmark(pat_opt) => {
            let mut out = BTreeSet::new();
            for (name, target) in &idx.graph.bookmarks {
                if !universe.contains(target) {
                    continue;
                }
                let short = if let Some(rest) = name.strip_prefix("refs/heads/") {
                    rest
                } else if name.starts_with("refs/") {
                    continue;
                } else {
                    name.as_str()
                };
                let matched = match pat_opt {
                    None => true,
                    Some(pat) => short == pat || pure_glob_match(pat, short),
                };
                if matched {
                    out.insert(target.clone());
                }
            }
            Ok(out)
        }
        RevsetExpr::Change(prefix) => {
            let norm_prefix = normalize_change_prefix(prefix);
            if norm_prefix.is_empty() {
                return Ok(BTreeSet::new());
            }
            let groups = collect_change_groups(idx, universe);
            let mut out = BTreeSet::new();
            for (uid, oids) in groups {
                if uid.starts_with(&norm_prefix) {
                    out.extend(oids);
                }
            }
            Ok(out)
        }
        RevsetExpr::Agent(pat) => {
            let needle = pat.to_ascii_lowercase();
            let mut out = BTreeSet::new();
            for node in &idx.nodes {
                if !universe.contains(&node.oid) {
                    continue;
                }
                if let Some(agent_id) = node.agent.as_deref() {
                    let agent_low = agent_id.to_ascii_lowercase();
                    if pat == "*"
                        || agent_low.contains(&needle)
                        || pure_glob_match(&needle, &agent_low)
                    {
                        out.insert(node.oid.clone());
                    }
                }
            }
            Ok(out)
        }
        RevsetExpr::Verified => Ok(idx
            .nodes
            .iter()
            .filter(|n| n.is_verified && universe.contains(&n.oid))
            .map(|n| n.oid.clone())
            .collect()),
        RevsetExpr::Unverified => Ok(idx
            .nodes
            .iter()
            .filter(|n| !n.is_verified && universe.contains(&n.oid))
            .map(|n| n.oid.clone())
            .collect()),
        RevsetExpr::Leased => Ok(idx
            .nodes
            .iter()
            .filter(|n| n.is_leased && universe.contains(&n.oid))
            .map(|n| n.oid.clone())
            .collect()),
    }
}

fn eval_trunk(idx: &PureGraphIndex<'_>, universe: &BTreeSet<String>) -> BTreeSet<String> {
    idx.nodes
        .iter()
        .filter(|n| n.is_trunk && universe.contains(&n.oid))
        .map(|n| n.oid.clone())
        .collect()
}

fn filter_by_author(
    pat: &str,
    idx: &PureGraphIndex<'_>,
    universe: &BTreeSet<String>,
) -> BTreeSet<String> {
    let needle = pat.to_ascii_lowercase();
    let mut out = BTreeSet::new();
    for node in &idx.nodes {
        if !universe.contains(&node.oid) {
            continue;
        }
        let author = node.author.to_ascii_lowercase();
        if author.contains(&needle) || pure_glob_match(&needle, &author) {
            out.insert(node.oid.clone());
        }
    }
    out
}

fn normalize_strict_crockford(input: &str) -> Option<String> {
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

fn normalize_change_prefix(input: &str) -> String {
    if let Some(strict) = normalize_strict_crockford(input) {
        return strict;
    }
    let trimmed = input.trim();
    trimmed
        .strip_prefix("k-")
        .or_else(|| trimmed.strip_prefix("K-"))
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

fn collect_change_groups(
    idx: &PureGraphIndex<'_>,
    universe: &BTreeSet<String>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in &idx.nodes {
        if !universe.contains(&node.oid) {
            continue;
        }
        if let Some(uid) = node.change_uid.as_deref() {
            let key = normalize_change_prefix(uid);
            if !key.is_empty() {
                groups.entry(key).or_default().insert(node.oid.clone());
            }
        }
    }
    groups
}

fn resolve_pure_symbol(
    sym: &str,
    idx: &PureGraphIndex<'_>,
    universe: &BTreeSet<String>,
) -> Result<BTreeSet<String>, RevsetError> {
    if sym == "HEAD" {
        if let Some(target) = idx.graph.bookmarks.get("HEAD")
            && universe.contains(target)
        {
            let mut set = BTreeSet::new();
            set.insert(target.clone());
            return Ok(set);
        }
        let wc: BTreeSet<String> = idx
            .nodes
            .iter()
            .filter(|n| n.is_working_copy && universe.contains(&n.oid))
            .map(|n| n.oid.clone())
            .collect();
        if !wc.is_empty() {
            return Ok(wc);
        }
    }

    // 1. Exact bookmark / ref DWIM lookup.
    for candidate in [
        sym.to_string(),
        format!("refs/heads/{sym}"),
        format!("refs/tags/{sym}"),
        format!("refs/remotes/origin/{sym}"),
        format!("refs/remotes/{sym}"),
    ] {
        if let Some(target) = idx.graph.bookmarks.get(&candidate)
            && universe.contains(target)
        {
            let mut set = BTreeSet::new();
            set.insert(target.clone());
            return Ok(set);
        }
    }

    // 2. Exact OID match or abbreviated hex prefix (>= 4 hex chars).
    if universe.contains(sym) {
        let mut set = BTreeSet::new();
        set.insert(sym.to_string());
        return Ok(set);
    }
    let low = sym.to_ascii_lowercase();
    if universe.contains(&low) {
        let mut set = BTreeSet::new();
        set.insert(low);
        return Ok(set);
    }
    if low.len() >= 4 && low.chars().all(|c| c.is_ascii_hexdigit()) {
        let matches: Vec<String> = universe
            .iter()
            .filter(|h| h.to_ascii_lowercase().starts_with(&low))
            .cloned()
            .collect();
        if matches.len() == 1 {
            return Ok(matches.into_iter().collect());
        } else if matches.len() > 1 {
            return Err(RevsetError::AmbiguousPrefix(sym.to_string()));
        }
    }

    // 3. ChangeUid prefix match (`k-<prefix>` or bare >= 4-char prefix).
    let trimmed = sym.trim();
    let has_k_prefix = trimmed.starts_with("k-") || trimmed.starts_with("K-");
    let norm_prefix = normalize_change_prefix(trimmed);
    if !norm_prefix.is_empty() && (has_k_prefix || norm_prefix.len() >= 4) {
        let groups = collect_change_groups(idx, universe);
        let mut matched_groups: Vec<&BTreeSet<String>> = Vec::new();
        for (uid, oids) in &groups {
            if uid.starts_with(&norm_prefix) && !oids.is_empty() {
                matched_groups.push(oids);
            }
        }
        if matched_groups.len() == 1 {
            return Ok(matched_groups[0].clone());
        } else if matched_groups.len() > 1 {
            return Err(RevsetError::AmbiguousPrefix(sym.to_string()));
        }
    }

    Err(RevsetError::UnknownSymbol(sym.to_string()))
}

/// Linear-time wildcard matcher supporting `*` and `?` over UTF-8 chars.
fn pure_glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
