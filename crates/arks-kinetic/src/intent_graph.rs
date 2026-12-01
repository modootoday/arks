//! Semantic Intent Graph & symbol-level lease coordination (`G66`).
//!
//! Bridges `tree-sitter` symbol extraction (`ast_merge::extract_symbols`),
//! durable symbol leases in `$GIT_COMMON_DIR/arks/leases/intent.json`
//! (`arks_lease::IntentLeaseStore`), and semantic AST `K-Merge`.
//!
//! Two concurrent agents holding disjoint symbol leases inside the SAME file
//! (e.g., `src/lib.rs#fn:alpha` vs `src/lib.rs#fn:beta`) merge automatically via
//! semantic AST `K-Merge`, while overlapping symbol claims or edits to another
//! agent's leased symbol fail closed with structured diagnostics.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use arks_lease::{
    IntentConflictDiagnostic, IntentLeaseRecord, IntentLeaseStore, normalize_rel_prefix, now_ms,
    parse_symbol_ref, rules::symbols_overlap, validate_rel_prefix,
};
use serde::{Deserialize, Serialize};

use crate::ast_merge::{SymbolSpan, extract_symbols, merge_ast_semantic};
use crate::error::KineticError;

fn normalize_graph_path(path: &str) -> Result<String, KineticError> {
    let replaced = path.trim().replace('\\', "/");
    let stripped = replaced.trim_start_matches('/');
    let norm = validate_rel_prefix(stripped).map_err(|e| KineticError::InvalidOp(e.to_string()))?;
    if norm.is_empty() {
        return Err(KineticError::InvalidOp(format!(
            "intent graph path must be non-empty: {path:?}"
        )));
    }
    Ok(norm)
}

/// Indexed repository symbol graph extracted via `tree-sitter`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SemanticIntentGraph {
    pub symbols_by_file: BTreeMap<String, Vec<SymbolSpan>>,
}

/// Outcome of a symbol-lease-checked semantic merge between two concurrent agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolGuidedMergeOutcome {
    /// Both agents touched disjoint symbols with valid leases; AST `K-Merge` succeeded.
    Merged {
        bytes: Vec<u8>,
        agent_a_symbols: Vec<String>,
        agent_b_symbols: Vec<String>,
    },
    /// Rejected fail-closed due to overlapping symbol leases or edits.
    Rejected {
        diagnostics: Vec<IntentConflictDiagnostic>,
    },
    /// Disjoint symbol leases passed, but AST `K-Merge` declined (e.g., syntax error or
    /// structural ambiguity); caller must fall back to the `G57` algebraic conflict lattice.
    FallbackToAlgebraic,
}

impl SemanticIntentGraph {
    /// Create an empty semantic intent graph.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse `source` with `tree-sitter` and index all symbol spans for `path`.
    pub fn index_file(&mut self, path: &str, source: &[u8]) -> Result<&[SymbolSpan], KineticError> {
        let norm_path = normalize_graph_path(path)?;
        let spans = extract_symbols(&norm_path, source)?;
        self.symbols_by_file.insert(norm_path.clone(), spans);
        Ok(self
            .symbols_by_file
            .get(&norm_path)
            .map(Vec::as_slice)
            .unwrap_or(&[]))
    }

    /// Return indexed symbols for repository-relative `path`.
    pub fn symbols_for(&self, path: &str) -> &[SymbolSpan] {
        let norm = normalize_rel_prefix(path);
        self.symbols_by_file
            .get(&norm)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Look up a symbol span by its canonical `<path>#<kind>:<name>` identifier.
    pub fn find_symbol(&self, canonical_id: &str) -> Option<&SymbolSpan> {
        let stripped = canonical_id
            .trim()
            .strip_prefix("symbol:")
            .unwrap_or(canonical_id.trim());
        let normalized = parse_symbol_ref(stripped).ok().map(|r| r.canonical_short());
        let target = normalized.as_deref().unwrap_or(stripped);
        self.symbols_by_file
            .values()
            .flatten()
            .find(|s| s.canonical_id == target)
    }

    /// Acquire a durable symbol lease in `$GIT_COMMON_DIR/arks/leases/intent.json`.
    ///
    /// Fails closed if `canonical_id` is malformed, absent from the indexed file (when
    /// that file is indexed in this graph), or conflicts with an active lease held by
    /// another agent.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_symbol_lease(
        &self,
        common_dir: &Path,
        canonical_id: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
    ) -> Result<IntentLeaseRecord, KineticError> {
        let parsed = parse_symbol_ref(canonical_id)
            .map_err(|e| KineticError::InvalidOp(format!("invalid symbol lease: {e}")))?;
        let canonical = format!("{}#{}:{}", parsed.path, parsed.kind, parsed.name);
        if let Some(indexed) = self.symbols_by_file.get(&parsed.path) {
            if !indexed.iter().any(|s| s.canonical_id == canonical) {
                return Err(KineticError::NotFound(format!(
                    "symbol `{canonical}` not found in indexed file `{}`",
                    parsed.path
                )));
            }
        }
        let mut store = IntentLeaseStore::open(common_dir)
            .map_err(|e| KineticError::InvalidOp(format!("intent lease store: {e}")))?;
        let rec = store
            .acquire_symbol(
                &canonical,
                holder,
                workspace_id,
                journal_epoch,
                ttl,
                intent_summary,
            )
            .map_err(|e| KineticError::InvalidOp(e.to_string()))?;
        store
            .save()
            .map_err(|e| KineticError::Io(format!("save intent leases: {e}")))?;
        Ok(rec)
    }

    /// Check candidate symbols and paths against active leases in `$GIT_COMMON_DIR/arks/leases/intent.json`.
    pub fn check_leases(
        common_dir: &Path,
        holder: &str,
        paths: &[String],
        symbols: &[String],
    ) -> Result<(), IntentConflictDiagnostic> {
        let store = match IntentLeaseStore::open(common_dir) {
            Ok(s) => s,
            Err(e) => {
                return Err(IntentConflictDiagnostic {
                    requested_resource: symbols
                        .first()
                        .or_else(|| paths.first())
                        .cloned()
                        .unwrap_or_default(),
                    held_resource: String::new(),
                    holder: String::new(),
                    workspace_id: String::new(),
                    reason: format!("unable to open intent lease store: {e}"),
                });
            }
        };
        match store.diagnose_conflicts_at(holder, paths, symbols, None, now_ms()) {
            Ok(None) => Ok(()),
            Ok(Some(diag)) => Err(diag),
            Err(e) => Err(IntentConflictDiagnostic {
                requested_resource: symbols
                    .first()
                    .or_else(|| paths.first())
                    .cloned()
                    .unwrap_or_default(),
                held_resource: String::new(),
                holder: String::new(),
                workspace_id: String::new(),
                reason: e.to_string(),
            }),
        }
    }
}

/// Extract normalized non-whitespace bytes outside all extracted symbol spans.
///
/// Blank-line whitespace between adjacent top-level symbols is ignored so adding a
/// new disjoint symbol does not register as a spurious non-symbol mutation, while any
/// unkeyed code, inner attributes, headers, comments, or top-level statements outside
/// symbol spans are captured deterministically.
pub fn non_symbol_bytes(source: &[u8], spans: &[SymbolSpan]) -> Vec<u8> {
    let mut intervals: Vec<(usize, usize)> = spans
        .iter()
        .map(|s| {
            let start = s.start_byte.min(source.len());
            let end = s.end_byte.min(source.len()).max(start);
            (start, end)
        })
        .collect();
    intervals.sort_unstable();

    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(intervals.len());
    for (s, e) in intervals {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let is_json_object_spans = !spans.is_empty() && spans.iter().all(|s| s.kind == "key");
    let mut out = Vec::new();
    let mut pos = 0usize;
    for (s, e) in merged {
        if pos < s {
            append_non_symbol_gap(&mut out, &source[pos..s], is_json_object_spans);
        }
        pos = e;
    }
    if pos < source.len() {
        append_non_symbol_gap(&mut out, &source[pos..], is_json_object_spans);
    }
    out
}

fn append_non_symbol_gap(out: &mut Vec<u8>, slice: &[u8], is_json_object_spans: bool) {
    if is_json_object_spans
        && slice
            .iter()
            .all(|b| b.is_ascii_whitespace() || matches!(b, b'{' | b'}' | b','))
    {
        return;
    }
    let Some(start) = slice.iter().position(|b| !b.is_ascii_whitespace()) else {
        return;
    };
    let end = slice
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    if !out.is_empty() {
        out.push(b'\n');
    }
    out.extend_from_slice(&slice[start..end]);
}

fn diff_symbol_spans(
    base: &[u8],
    base_syms: &[SymbolSpan],
    side: &[u8],
    side_syms: &[SymbolSpan],
) -> (BTreeSet<String>, Vec<u8>, Vec<u8>) {
    let mut base_map: BTreeMap<String, Vec<&[u8]>> = BTreeMap::new();
    for s in base_syms {
        if let Some(slice) = base.get(s.start_byte..s.end_byte) {
            base_map
                .entry(s.canonical_id.clone())
                .or_default()
                .push(slice);
        }
    }
    let mut side_map: BTreeMap<String, Vec<&[u8]>> = BTreeMap::new();
    for s in side_syms {
        if let Some(slice) = side.get(s.start_byte..s.end_byte) {
            side_map
                .entry(s.canonical_id.clone())
                .or_default()
                .push(slice);
        }
    }

    let mut changed = BTreeSet::new();
    for (id, b_slices) in &base_map {
        match side_map.get(id) {
            None => {
                changed.insert(id.clone());
            }
            Some(s_slices) if s_slices != b_slices => {
                changed.insert(id.clone());
            }
            _ => {}
        }
    }
    for id in side_map.keys() {
        if !base_map.contains_key(id) {
            changed.insert(id.clone());
        }
    }

    let base_non_sym = non_symbol_bytes(base, base_syms);
    let side_non_sym = non_symbol_bytes(side, side_syms);
    (changed, base_non_sym, side_non_sym)
}

/// Determine which canonical symbols changed (modified, added, or deleted) between
/// `base` and `side`, and whether any non-symbol bytes outside symbol spans changed.
///
/// Preserves all duplicate `canonical_id` occurrences so editing any duplicate
/// function, overload, or `impl` block is never silently dropped.
pub fn changed_symbols_between(
    path: &str,
    base: &[u8],
    side: &[u8],
) -> Result<(BTreeSet<String>, bool), KineticError> {
    let norm_path = normalize_graph_path(path)?;
    let base_syms = extract_symbols(&norm_path, base)?;
    let side_syms = extract_symbols(&norm_path, side)?;
    let (changed, base_non_sym, side_non_sym) =
        diff_symbol_spans(base, &base_syms, side, &side_syms);
    Ok((changed, base_non_sym != side_non_sym))
}

/// Coordinate a two-agent same-file merge against durable symbol leases in
/// `$GIT_COMMON_DIR/arks/leases/intent.json` and semantic AST `K-Merge`.
#[allow(clippy::too_many_arguments)]
pub fn merge_files_with_symbol_leases(
    common_dir: &Path,
    path: &str,
    base: &[u8],
    agent_a_holder: &str,
    agent_a_bytes: &[u8],
    agent_b_holder: &str,
    agent_b_bytes: &[u8],
) -> Result<SymbolGuidedMergeOutcome, KineticError> {
    let norm_path = normalize_graph_path(path)?;
    let store = IntentLeaseStore::open(common_dir)
        .map_err(|e| KineticError::InvalidOp(format!("intent lease store: {e}")))?;
    let now = now_ms();

    let parsed = (
        extract_symbols(&norm_path, base),
        extract_symbols(&norm_path, agent_a_bytes),
        extract_symbols(&norm_path, agent_b_bytes),
    );
    let (base_syms, a_syms, b_syms) = match parsed {
        (Ok(bs), Ok(as_), Ok(bs_)) => (bs, as_, bs_),
        _ => {
            // Check active whole-file / overlapping symbol leases BEFORE falling back
            // to algebraic conflict resolution on parse errors so malformed syntax
            // can never bypass another agent's lease.
            let mut parse_err_diags = Vec::new();
            let whole_file = vec![norm_path.clone()];
            if agent_a_bytes != base {
                match store.diagnose_conflicts_at(agent_a_holder, &whole_file, &[], None, now) {
                    Ok(Some(diag)) => parse_err_diags.push(diag),
                    Ok(None) => {}
                    Err(e) => return Err(KineticError::InvalidOp(e.to_string())),
                }
            }
            if agent_b_bytes != base {
                match store.diagnose_conflicts_at(agent_b_holder, &whole_file, &[], None, now) {
                    Ok(Some(diag)) => parse_err_diags.push(diag),
                    Ok(None) => {}
                    Err(e) => return Err(KineticError::InvalidOp(e.to_string())),
                }
            }
            if !parse_err_diags.is_empty() {
                return Ok(SymbolGuidedMergeOutcome::Rejected {
                    diagnostics: parse_err_diags,
                });
            }
            return Ok(SymbolGuidedMergeOutcome::FallbackToAlgebraic);
        }
    };

    let (a_changed, base_non_sym, a_non_sym) =
        diff_symbol_spans(base, &base_syms, agent_a_bytes, &a_syms);
    let (b_changed, _, b_non_sym) = diff_symbol_spans(base, &base_syms, agent_b_bytes, &b_syms);
    let a_non_symbol_changed = a_non_sym != base_non_sym;
    let b_non_symbol_changed = b_non_sym != base_non_sym;

    let mut diagnostics = Vec::new();

    // 1. Check direct and hierarchical symbol-level edit overlap between the two agents.
    for sym in a_changed.intersection(&b_changed) {
        diagnostics.push(IntentConflictDiagnostic {
            requested_resource: format!("symbol:{sym}"),
            held_resource: format!("symbol:{sym}"),
            holder: agent_a_holder.to_string(),
            workspace_id: String::new(),
            reason: format!(
                "concurrent overlapping edit on symbol `{sym}` by `{agent_a_holder}` and `{agent_b_holder}`"
            ),
        });
    }
    for sa in &a_changed {
        let Ok(pa) = parse_symbol_ref(sa) else {
            continue;
        };
        for sb in &b_changed {
            if sa == sb {
                continue;
            }
            if let Ok(pb) = parse_symbol_ref(sb) {
                if symbols_overlap(&pa, &pb) {
                    diagnostics.push(IntentConflictDiagnostic {
                        requested_resource: format!("symbol:{sb}"),
                        held_resource: format!("symbol:{sa}"),
                        holder: agent_a_holder.to_string(),
                        workspace_id: String::new(),
                        reason: format!(
                            "concurrent hierarchical symbol overlap (`{sa}` vs `{sb}`) by `{agent_a_holder}` and `{agent_b_holder}`"
                        ),
                    });
                }
            }
        }
    }

    // 2. Fail closed if both agents modified non-symbol bytes differently.
    if a_non_symbol_changed && b_non_symbol_changed && a_non_sym != b_non_sym {
        diagnostics.push(IntentConflictDiagnostic {
            requested_resource: format!("path:{norm_path}"),
            held_resource: format!("path:{norm_path}"),
            holder: agent_a_holder.to_string(),
            workspace_id: String::new(),
            reason: format!(
                "concurrent non-symbol edits in `{norm_path}` by `{agent_a_holder}` and `{agent_b_holder}`"
            ),
        });
    }

    // 3. Check each agent's touched symbols (and whole-file scope whenever non-symbol
    //    bytes changed or bytes changed without a symbol delta) against active leases.
    let a_vec: Vec<String> = a_changed.iter().cloned().collect();
    let b_vec: Vec<String> = b_changed.iter().cloned().collect();
    let a_paths: Vec<String> =
        if a_non_symbol_changed || (agent_a_bytes != base && a_vec.is_empty()) {
            vec![norm_path.clone()]
        } else {
            Vec::new()
        };
    let b_paths: Vec<String> =
        if b_non_symbol_changed || (agent_b_bytes != base && b_vec.is_empty()) {
            vec![norm_path.clone()]
        } else {
            Vec::new()
        };

    match store.diagnose_conflicts_at(agent_a_holder, &a_paths, &a_vec, None, now) {
        Ok(Some(diag)) => diagnostics.push(diag),
        Ok(None) => {}
        Err(e) => return Err(KineticError::InvalidOp(e.to_string())),
    }
    match store.diagnose_conflicts_at(agent_b_holder, &b_paths, &b_vec, None, now) {
        Ok(Some(diag)) => diagnostics.push(diag),
        Ok(None) => {}
        Err(e) => return Err(KineticError::InvalidOp(e.to_string())),
    }

    if !diagnostics.is_empty() {
        return Ok(SymbolGuidedMergeOutcome::Rejected { diagnostics });
    }

    // 4. Disjoint symbols verified against active leases -> auto-merge via AST K-Merge.
    match merge_ast_semantic(
        &norm_path,
        &[Some(agent_a_bytes), Some(agent_b_bytes)],
        &[Some(base)],
    ) {
        Some(bytes) => Ok(SymbolGuidedMergeOutcome::Merged {
            bytes,
            agent_a_symbols: a_vec,
            agent_b_symbols: b_vec,
        }),
        None => Ok(SymbolGuidedMergeOutcome::FallbackToAlgebraic),
    }
}
