//! Pure Zero-FS / Zero-Net / Zero-Process WASM-compatible intent lease rules,
//! symbol-lease conflict checker, and deterministic merge-order planner.
//!
//! All wall-clock comparisons accept an explicit `now_ms: u64` parameter so this
//! module compiles cleanly on `wasm32-unknown-unknown` and `--no-default-features`.

use crate::error::LeaseError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Prefix for path-prefix scoped intent leases.
pub const PREFIX_INTENT_PATH: &str = "path:";

/// Prefix for `ChangeUid` scoped intent leases.
pub const PREFIX_INTENT_CHANGE: &str = "change:";

/// Prefix for symbol-level scoped intent leases (`symbol:<path>#<kind>:<name>`).
pub const PREFIX_INTENT_SYMBOL: &str = "symbol:";

/// Parsed canonical reference to a code symbol inside a repository-relative file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SymbolLeaseRef {
    pub path: String,
    pub kind: String,
    pub name: String,
}

impl SymbolLeaseRef {
    /// Canonical `symbol:<path>#<kind>:<name>` resource identifier.
    pub fn canonical_resource_id(&self) -> String {
        format!(
            "{PREFIX_INTENT_SYMBOL}{}#{}:{}",
            self.path, self.kind, self.name
        )
    }

    /// Canonical short `<path>#<kind>:<name>` representation without `symbol:` prefix.
    pub fn canonical_short(&self) -> String {
        format!("{}#{}:{}", self.path, self.kind, self.name)
    }
}

/// Scoped Intent Lease record bound to a `K-Journal` epoch token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentLeaseRecord {
    pub resource_id: String,
    pub holder: String,
    pub workspace_id: String,
    pub journal_epoch: u64,
    pub expires_at_ms: u64,
    #[serde(default)]
    pub intent_summary: String,
}

impl IntentLeaseRecord {
    pub fn is_expired_at(&self, now: u64) -> bool {
        now >= self.expires_at_ms
    }

    pub fn path_prefix(&self) -> Option<&str> {
        self.resource_id.strip_prefix(PREFIX_INTENT_PATH)
    }

    pub fn change_uid(&self) -> Option<&str> {
        self.resource_id.strip_prefix(PREFIX_INTENT_CHANGE)
    }

    pub fn symbol_ref(&self) -> Option<SymbolLeaseRef> {
        if !self.resource_id.starts_with(PREFIX_INTENT_SYMBOL) {
            return None;
        }
        parse_symbol_ref(&self.resource_id).ok()
    }
}

/// Structured conflict diagnostic emitted when a candidate path, symbol, or change
/// overlaps an active intent lease held by another actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentConflictDiagnostic {
    pub requested_resource: String,
    pub held_resource: String,
    pub holder: String,
    pub workspace_id: String,
    pub reason: String,
}

/// Candidate change submitted to the deterministic merge-order planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeCandidate {
    pub id: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub touched_paths: Vec<String>,
    #[serde(default)]
    pub touched_symbols: Vec<String>,
}

/// Deterministic wave-grouped merge plan with explicit serialization edges and cycle nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOrderPlan {
    pub batches: Vec<Vec<String>>,
    pub serial_edges: Vec<(String, String)>,
    pub cycle_nodes: Vec<String>,
}

/// Build a canonical `path:<prefix>` resource ID.
pub fn intent_path(prefix: impl AsRef<str>) -> String {
    let raw = prefix.as_ref().trim();
    let stripped = raw.strip_prefix(PREFIX_INTENT_PATH).unwrap_or(raw);
    let norm = normalize_rel_prefix(stripped);
    format!("{PREFIX_INTENT_PATH}{norm}")
}

/// Build a canonical `change:<uid>` resource ID.
pub fn intent_change(change_uid: impl AsRef<str>) -> String {
    let raw = change_uid.as_ref().trim();
    let stripped = raw.strip_prefix(PREFIX_INTENT_CHANGE).unwrap_or(raw);
    format!("{PREFIX_INTENT_CHANGE}{}", stripped.to_ascii_lowercase())
}

fn has_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Validate and normalize a repository-relative path prefix for intent leases.
///
/// Rejects NUL/control bytes, leading `/` or `\` separators, Windows drive prefixes on
/// any segment (including after `./` normalization), `..` traversal components (including
/// trailing dots/spaces), and `.git` components (including trailing dots/spaces).
/// Accepts an optional leading `path:` resource prefix.
pub fn validate_rel_prefix(path: &str) -> Result<String, LeaseError> {
    if path.contains('\0') {
        return Err(LeaseError::InvalidPath(
            "path prefix must not contain NUL bytes".into(),
        ));
    }
    if path.chars().any(|c| matches!(c, '\r' | '\n')) {
        return Err(LeaseError::InvalidPath(
            "path prefix must not contain line breaks".into(),
        ));
    }
    let trimmed = path.trim();
    let stripped = trimmed
        .strip_prefix(PREFIX_INTENT_PATH)
        .unwrap_or(trimmed)
        .trim();
    if stripped.starts_with('/') || stripped.starts_with('\\') || has_drive_prefix(stripped) {
        return Err(LeaseError::InvalidPath(format!(
            "path prefix must be repository-relative (leading separator or drive prefix rejected): {path:?}"
        )));
    }
    let normalized = stripped.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        if has_drive_prefix(s) {
            return Err(LeaseError::InvalidPath(format!(
                "drive prefix segment is not allowed in intent lease prefix: {path:?}"
            )));
        }
        let stripped_trail = s.trim_end_matches(['.', ' ']);
        if s == ".." || stripped_trail.is_empty() || stripped_trail.eq_ignore_ascii_case(".git") {
            return Err(LeaseError::InvalidPath(format!(
                "disallowed path component `{seg}` in intent lease prefix: {path:?}"
            )));
        }
        parts.push(s);
    }
    Ok(parts.join("/"))
}

/// Normalize a repository-relative path prefix for hierarchical overlap detection.
pub fn normalize_rel_prefix(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        parts.push(s);
    }
    parts.join("/")
}

/// True iff two normalized path prefixes overlap hierarchically
/// (e.g., `src/auth` overlaps `src/auth/jwt.rs` and `""` overlaps everything).
pub fn path_prefixes_overlap(a: &str, b: &str) -> bool {
    let na = normalize_rel_prefix(a);
    let nb = normalize_rel_prefix(b);
    if na.is_empty() || nb.is_empty() || na == nb {
        return true;
    }
    na.starts_with(&format!("{nb}/")) || nb.starts_with(&format!("{na}/"))
}

fn is_safe_symbol_kind_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn is_safe_symbol_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '_' | '.'
                | ':'
                | '<'
                | '>'
                | '-'
                | '/'
                | ','
                | '{'
                | '}'
                | '('
                | ')'
                | '['
                | ']'
                | '&'
                | '@'
                | '*'
                | '='
                | '+'
                | '~'
        )
}

fn is_scoped_member(container_name: &str, member_name: &str) -> bool {
    match member_name.strip_prefix(container_name) {
        Some(rest) => rest.starts_with("::") || rest.starts_with('.'),
        None => false,
    }
}

/// True iff two symbol references in the same normalized file represent the same symbol
/// or stand in a container/member hierarchy relationship (e.g., `impl:Engine` vs
/// `fn:Engine::alpha`, `class:Worker` vs `def:Worker.run`, `trait:Runner` vs
/// `fn:Runner::start`, `mod:helpers` vs `fn:helpers::ping`).
pub fn symbols_overlap(a: &SymbolLeaseRef, b: &SymbolLeaseRef) -> bool {
    if normalize_rel_prefix(&a.path) != normalize_rel_prefix(&b.path) {
        return false;
    }
    if a.kind == b.kind && a.name == b.name {
        return true;
    }
    is_scoped_member(&a.name, &b.name) || is_scoped_member(&b.name, &a.name)
}

/// Parse and validate a symbol lease reference of the form `<rel_path>#<kind>:<name>`
/// (optionally prefixed with `symbol:`).
///
/// Validates `<rel_path>` with [`validate_rel_prefix`], requires a non-empty file path,
/// and requires non-empty `kind` and `name` with safe symbol characters and no NUL,
/// ASCII control characters, whitespace, `#`, or `..`.
pub fn parse_symbol_ref(raw: &str) -> Result<SymbolLeaseRef, LeaseError> {
    if raw.contains('\0') || raw.chars().any(|c| c.is_ascii_control()) {
        return Err(LeaseError::InvalidPath(
            "symbol reference must not contain NUL or ASCII control bytes".into(),
        ));
    }
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix(PREFIX_INTENT_SYMBOL)
        .unwrap_or(trimmed);
    if stripped.is_empty() {
        return Err(LeaseError::InvalidPath(
            "symbol reference must not be empty".into(),
        ));
    }
    if stripped.chars().next().is_some_and(char::is_whitespace) {
        return Err(LeaseError::InvalidPath(format!(
            "symbol reference must not contain leading whitespace after prefix: {raw:?}"
        )));
    }
    let Some((raw_path, sym_part)) = stripped.split_once('#') else {
        return Err(LeaseError::InvalidPath(format!(
            "symbol reference must have `<rel_path>#<kind>:<name>` format: {raw:?}"
        )));
    };
    if raw_path.trim().starts_with(PREFIX_INTENT_PATH) {
        return Err(LeaseError::InvalidPath(format!(
            "symbol path must not include `path:` prefix: {raw:?}"
        )));
    }
    if raw_path.chars().any(|c| matches!(c, '\r' | '\n')) {
        return Err(LeaseError::InvalidPath(format!(
            "symbol path must not contain line breaks: {raw:?}"
        )));
    }
    let norm_path = validate_rel_prefix(raw_path)?;
    if norm_path.is_empty() {
        return Err(LeaseError::InvalidPath(format!(
            "symbol reference must specify a non-empty relative file path: {raw:?}"
        )));
    }
    if sym_part.contains('#') || sym_part.contains("..") {
        return Err(LeaseError::InvalidPath(format!(
            "symbol identifier must not contain `#` or `..`: {raw:?}"
        )));
    }
    let Some((kind, name)) = sym_part.split_once(':') else {
        return Err(LeaseError::InvalidPath(format!(
            "symbol reference must specify `<kind>:<name>` after `#`: {raw:?}"
        )));
    };
    if kind.is_empty() || name.is_empty() {
        return Err(LeaseError::InvalidPath(format!(
            "symbol kind and name must both be non-empty: {raw:?}"
        )));
    }
    if !kind.chars().all(is_safe_symbol_kind_char) {
        return Err(LeaseError::InvalidPath(format!(
            "symbol kind contains disallowed characters: {kind:?}"
        )));
    }
    if !name.chars().all(is_safe_symbol_char) {
        return Err(LeaseError::InvalidPath(format!(
            "symbol name contains disallowed characters: {name:?}"
        )));
    }
    Ok(SymbolLeaseRef {
        path: norm_path,
        kind: kind.to_string(),
        name: name.to_string(),
    })
}

/// Build a canonical `symbol:<norm_path>#<kind>:<name>` resource ID.
pub fn intent_symbol(raw: &str) -> Result<String, LeaseError> {
    parse_symbol_ref(raw).map(|s| s.canonical_resource_id())
}

fn normalize_change_key(change_uid: &str) -> String {
    let trimmed = change_uid.trim();
    trimmed
        .strip_prefix(PREFIX_INTENT_CHANGE)
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

/// Pure, Zero-FS conflict evaluator for path, symbol, and change intent leases.
///
/// Conflict rules:
/// - Disjoint symbols in the same file (`symbol:src/lib.rs#fn:alpha` vs
///   `symbol:src/lib.rs#fn:beta`) do **not** conflict.
/// - Identical symbols or container/member pairs (e.g., `impl:Engine` vs
///   `fn:Engine::alpha`) held by different actors conflict.
/// - A symbol claim conflicts with any active whole-file or ancestor path lease held by
///   another actor (and symmetrically, a path claim conflicts with any active symbol
///   lease under that path).
/// - Active leases owned by `holder` itself or expired at `now_ms` never conflict.
pub fn check_intent_conflicts_pure(
    records: &[IntentLeaseRecord],
    holder: &str,
    paths: &[String],
    symbols: &[String],
    change_uid: Option<&str>,
    now_ms: u64,
) -> Result<(), IntentConflictDiagnostic> {
    let mut norm_paths = Vec::with_capacity(paths.len());
    for raw_path in paths {
        match validate_rel_prefix(raw_path) {
            Ok(norm) => norm_paths.push(norm),
            Err(err) => {
                return Err(IntentConflictDiagnostic {
                    requested_resource: raw_path.clone(),
                    held_resource: String::new(),
                    holder: String::new(),
                    workspace_id: String::new(),
                    reason: err.to_string(),
                });
            }
        }
    }

    let mut parsed_symbols = Vec::with_capacity(symbols.len());
    for raw_sym in symbols {
        match parse_symbol_ref(raw_sym) {
            Ok(sym) => parsed_symbols.push(sym),
            Err(err) => {
                return Err(IntentConflictDiagnostic {
                    requested_resource: raw_sym.clone(),
                    held_resource: String::new(),
                    holder: String::new(),
                    workspace_id: String::new(),
                    reason: err.to_string(),
                });
            }
        }
    }

    let norm_change = change_uid
        .map(normalize_change_key)
        .filter(|c| !c.is_empty());

    for rec in records {
        if rec.is_expired_at(now_ms) || rec.holder == holder {
            continue;
        }

        if let Some(c_req) = norm_change.as_deref() {
            if let Some(c_held) = rec.change_uid() {
                if c_req == normalize_change_key(c_held) {
                    return Err(IntentConflictDiagnostic {
                        requested_resource: format!("{PREFIX_INTENT_CHANGE}{c_req}"),
                        held_resource: rec.resource_id.clone(),
                        holder: rec.holder.clone(),
                        workspace_id: rec.workspace_id.clone(),
                        reason: format!(
                            "change lease `{}` is already held by `{}`",
                            rec.resource_id, rec.holder
                        ),
                    });
                }
            }
        }

        if let Some(held_prefix) = rec.path_prefix() {
            for p in &norm_paths {
                if path_prefixes_overlap(p, held_prefix) {
                    return Err(IntentConflictDiagnostic {
                        requested_resource: format!("{PREFIX_INTENT_PATH}{p}"),
                        held_resource: rec.resource_id.clone(),
                        holder: rec.holder.clone(),
                        workspace_id: rec.workspace_id.clone(),
                        reason: format!(
                            "path `{p}` overlaps active path lease `{}` held by `{}`",
                            rec.resource_id, rec.holder
                        ),
                    });
                }
            }
            for sym in &parsed_symbols {
                if path_prefixes_overlap(&sym.path, held_prefix) {
                    return Err(IntentConflictDiagnostic {
                        requested_resource: sym.canonical_resource_id(),
                        held_resource: rec.resource_id.clone(),
                        holder: rec.holder.clone(),
                        workspace_id: rec.workspace_id.clone(),
                        reason: format!(
                            "symbol `{}` overlaps active path lease `{}` held by `{}`",
                            sym.canonical_resource_id(),
                            rec.resource_id,
                            rec.holder
                        ),
                    });
                }
            }
        }

        if rec.resource_id.starts_with(PREFIX_INTENT_SYMBOL) {
            match parse_symbol_ref(&rec.resource_id) {
                Ok(held_sym) => {
                    for p in &norm_paths {
                        if path_prefixes_overlap(p, &held_sym.path) {
                            return Err(IntentConflictDiagnostic {
                                requested_resource: format!("{PREFIX_INTENT_PATH}{p}"),
                                held_resource: rec.resource_id.clone(),
                                holder: rec.holder.clone(),
                                workspace_id: rec.workspace_id.clone(),
                                reason: format!(
                                    "path `{p}` overlaps active symbol lease `{}` held by `{}`",
                                    rec.resource_id, rec.holder
                                ),
                            });
                        }
                    }
                    for sym in &parsed_symbols {
                        if symbols_overlap(sym, &held_sym) {
                            let reason = if sym == &held_sym {
                                format!(
                                    "symbol `{}` is already leased by `{}`",
                                    rec.resource_id, rec.holder
                                )
                            } else {
                                format!(
                                    "symbol `{}` overlaps active symbol lease `{}` held by `{}`",
                                    sym.canonical_resource_id(),
                                    rec.resource_id,
                                    rec.holder
                                )
                            };
                            return Err(IntentConflictDiagnostic {
                                requested_resource: sym.canonical_resource_id(),
                                held_resource: rec.resource_id.clone(),
                                holder: rec.holder.clone(),
                                workspace_id: rec.workspace_id.clone(),
                                reason,
                            });
                        }
                    }
                }
                Err(parse_err) => {
                    let req = parsed_symbols
                        .first()
                        .map(SymbolLeaseRef::canonical_resource_id)
                        .or_else(|| {
                            norm_paths
                                .first()
                                .map(|p| format!("{PREFIX_INTENT_PATH}{p}"))
                        })
                        .or_else(|| {
                            norm_change
                                .as_deref()
                                .map(|c| format!("{PREFIX_INTENT_CHANGE}{c}"))
                        })
                        .unwrap_or_default();
                    return Err(IntentConflictDiagnostic {
                        requested_resource: req,
                        held_resource: rec.resource_id.clone(),
                        holder: rec.holder.clone(),
                        workspace_id: rec.workspace_id.clone(),
                        reason: format!(
                            "persisted active symbol lease `{}` held by `{}` failed validation (fail-closed): {parse_err}",
                            rec.resource_id, rec.holder
                        ),
                    });
                }
            }
        }
    }

    Ok(())
}

struct MergedCandidate {
    depends_on: BTreeSet<String>,
    touched_paths: BTreeSet<String>,
    touched_symbols: BTreeSet<String>,
}

struct CandidateFootprint {
    paths: Vec<String>,
    symbols: Vec<SymbolLeaseRef>,
    has_malformed: bool,
}

impl CandidateFootprint {
    fn from_merged(cand: &MergedCandidate) -> Self {
        let mut paths = Vec::with_capacity(cand.touched_paths.len());
        let mut symbols = Vec::with_capacity(cand.touched_symbols.len());
        let mut has_malformed = false;

        for p in &cand.touched_paths {
            match validate_rel_prefix(p) {
                Ok(norm) => paths.push(norm),
                Err(_) => has_malformed = true,
            }
        }
        for s in &cand.touched_symbols {
            match parse_symbol_ref(s) {
                Ok(sym) => symbols.push(sym),
                Err(_) => has_malformed = true,
            }
        }

        Self {
            paths,
            symbols,
            has_malformed,
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        if self.has_malformed || other.has_malformed {
            return true;
        }
        for pa in &self.paths {
            for pb in &other.paths {
                if path_prefixes_overlap(pa, pb) {
                    return true;
                }
            }
            for sb in &other.symbols {
                if path_prefixes_overlap(pa, &sb.path) {
                    return true;
                }
            }
        }
        for sa in &self.symbols {
            for pb in &other.paths {
                if path_prefixes_overlap(&sa.path, pb) {
                    return true;
                }
            }
            for sb in &other.symbols {
                if symbols_overlap(sa, sb) {
                    return true;
                }
            }
        }
        false
    }
}

/// Compute a deterministic topological wave merge plan (Kahn's algorithm with
/// lexicographic tie-breaking).
///
/// Independent candidates with non-overlapping paths and disjoint symbols are grouped
/// into the same parallel batch. Overlapping candidates are serialized deterministically
/// with edges recorded in `serial_edges`. Dependency cycles (and any nodes blocked by
/// a cycle) are surfaced fail-closed in `cycle_nodes`. Duplicate candidate IDs are
/// merged deterministically by unioning their dependencies, paths, and symbols.
pub fn compute_merge_order(candidates: &[MergeCandidate]) -> MergeOrderPlan {
    let mut by_id: BTreeMap<String, MergedCandidate> = BTreeMap::new();
    for cand in candidates {
        let entry = by_id
            .entry(cand.id.clone())
            .or_insert_with(|| MergedCandidate {
                depends_on: BTreeSet::new(),
                touched_paths: BTreeSet::new(),
                touched_symbols: BTreeSet::new(),
            });
        entry.depends_on.extend(cand.depends_on.iter().cloned());
        entry
            .touched_paths
            .extend(cand.touched_paths.iter().cloned());
        entry
            .touched_symbols
            .extend(cand.touched_symbols.iter().cloned());
    }

    let mut footprints: BTreeMap<String, CandidateFootprint> = BTreeMap::new();
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut serial_edges: BTreeSet<(String, String)> = BTreeSet::new();

    for (id, cand) in &by_id {
        footprints.insert(id.clone(), CandidateFootprint::from_merged(cand));
        indegree.insert(id.clone(), 0);
        dependents.insert(id.clone(), BTreeSet::new());
    }

    for (id, cand) in &by_id {
        for dep in &cand.depends_on {
            if by_id.contains_key(dep) {
                if let Some(children) = dependents.get_mut(dep) {
                    children.insert(id.clone());
                }
                if let Some(deg) = indegree.get_mut(id) {
                    *deg = deg.saturating_add(1);
                }
                serial_edges.insert((dep.clone(), id.clone()));
            }
        }
    }

    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter_map(|(id, &deg)| if deg == 0 { Some(id.clone()) } else { None })
        .collect();

    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut scheduled: BTreeSet<String> = BTreeSet::new();

    while !ready.is_empty() {
        let mut batch: Vec<String> = Vec::new();
        let mut deferred: BTreeSet<String> = BTreeSet::new();

        for id in ready {
            let Some(cand_fp) = footprints.get(&id) else {
                continue;
            };
            let blocked = batch.iter().any(|admitted| {
                footprints
                    .get(admitted)
                    .is_some_and(|fp| fp.overlaps(cand_fp))
            });
            if blocked {
                deferred.insert(id);
            } else {
                batch.push(id);
            }
        }

        // Record conflict-induced serialization edges between admitted wave members and deferred nodes.
        for def_id in &deferred {
            if let Some(def_fp) = footprints.get(def_id) {
                for admitted in &batch {
                    if footprints
                        .get(admitted)
                        .is_some_and(|fp| fp.overlaps(def_fp))
                    {
                        serial_edges.insert((admitted.clone(), def_id.clone()));
                    }
                }
            }
        }

        let mut next_ready = deferred;
        for emitted in &batch {
            scheduled.insert(emitted.clone());
            if let Some(children) = dependents.get(emitted) {
                for child in children {
                    if let Some(deg) = indegree.get_mut(child) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            next_ready.insert(child.clone());
                        }
                    }
                }
            }
        }

        if !batch.is_empty() {
            batches.push(batch);
        }
        ready = next_ready;
    }

    let cycle_nodes: Vec<String> = by_id
        .keys()
        .filter(|id| !scheduled.contains(*id))
        .cloned()
        .collect();

    MergeOrderPlan {
        batches,
        serial_edges: serial_edges.into_iter().collect(),
        cycle_nodes,
    }
}
