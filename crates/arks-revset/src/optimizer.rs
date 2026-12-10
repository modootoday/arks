//! Cost-based AST optimizer for Kinetic Revsets.
//!
//! Performs algebraic identities (`none() & x => none()`, `all() & x => x`,
//! `~~x => x`, `x | none() => x`) and orders intersection operands from lowest
//! to highest evaluation cost so O(1) DAG/sidecar predicates filter before
//! commit-object or tree scans.

use crate::ast::{FilesetExpr, RevsetExpr};

/// Maximum AST recursion depth traversed by [`optimize`].
/// Subtrees deeper than this bound are returned as-is without risking stack overflow.
pub const MAX_OPT_DEPTH: usize = 128;

/// Optimize a parsed `RevsetExpr` preserving exact set semantics.
pub fn optimize(expr: RevsetExpr) -> RevsetExpr {
    optimize_depth(expr, 0)
}

fn optimize_depth(expr: RevsetExpr, depth: usize) -> RevsetExpr {
    if depth >= MAX_OPT_DEPTH {
        return expr;
    }
    let next = depth + 1;
    match expr {
        RevsetExpr::Not(inner) => match optimize_depth(*inner, next) {
            RevsetExpr::Not(double) => *double,
            RevsetExpr::All => RevsetExpr::None,
            RevsetExpr::None => RevsetExpr::All,
            other => RevsetExpr::Not(Box::new(other)),
        },
        RevsetExpr::Intersection(a, b) => {
            let oa = optimize_depth(*a, next);
            let ob = optimize_depth(*b, next);
            match (&oa, &ob) {
                (RevsetExpr::None, rhs) if is_infallible(rhs, next) => RevsetExpr::None,
                (lhs, RevsetExpr::None) if is_infallible(lhs, next) => RevsetExpr::None,
                (RevsetExpr::All, _) => ob,
                (_, RevsetExpr::All) => oa,
                _ if expr_eq_bounded(&oa, &ob, 0) => oa,
                _ => {
                    // Reorder by cost whenever at least one operand is infallible: because
                    // `eval.rs` only short-circuits empty LHS on an infallible RHS, at most
                    // one operand can fail and both orders produce identical Ok/Err results.
                    if (is_infallible(&oa, next) || is_infallible(&ob, next))
                        && estimated_cost_depth(&ob, 0) < estimated_cost_depth(&oa, 0)
                    {
                        RevsetExpr::Intersection(Box::new(ob), Box::new(oa))
                    } else {
                        RevsetExpr::Intersection(Box::new(oa), Box::new(ob))
                    }
                }
            }
        }
        RevsetExpr::Union(a, b) => {
            let oa = optimize_depth(*a, next);
            let ob = optimize_depth(*b, next);
            match (&oa, &ob) {
                (RevsetExpr::None, _) => ob,
                (_, RevsetExpr::None) => oa,
                (RevsetExpr::All, rhs) if is_infallible(rhs, next) => RevsetExpr::All,
                (lhs, RevsetExpr::All) if is_infallible(lhs, next) => RevsetExpr::All,
                _ if expr_eq_bounded(&oa, &ob, 0) => oa,
                _ => RevsetExpr::Union(Box::new(oa), Box::new(ob)),
            }
        }
        RevsetExpr::Difference(a, b) => {
            let oa = optimize_depth(*a, next);
            let ob = optimize_depth(*b, next);
            match (&oa, &ob) {
                (RevsetExpr::None, rhs) if is_infallible(rhs, next) => RevsetExpr::None,
                (lhs, RevsetExpr::All) if is_infallible(lhs, next) => RevsetExpr::None,
                (_, RevsetExpr::None) => oa,
                _ if expr_eq_bounded(&oa, &ob, 0) && is_infallible(&oa, next) => RevsetExpr::None,
                _ => RevsetExpr::Difference(Box::new(oa), Box::new(ob)),
            }
        }
        RevsetExpr::Parents(x) => RevsetExpr::Parents(Box::new(optimize_depth(*x, next))),
        RevsetExpr::Children(x) => RevsetExpr::Children(Box::new(optimize_depth(*x, next))),
        RevsetExpr::Ancestors(x) => RevsetExpr::Ancestors(Box::new(optimize_depth(*x, next))),
        RevsetExpr::Descendants(x) => RevsetExpr::Descendants(Box::new(optimize_depth(*x, next))),
        RevsetExpr::Range(a, b) => RevsetExpr::Range(
            Box::new(optimize_depth(*a, next)),
            Box::new(optimize_depth(*b, next)),
        ),
        RevsetExpr::DagRange(a, b) => RevsetExpr::DagRange(
            Box::new(optimize_depth(*a, next)),
            Box::new(optimize_depth(*b, next)),
        ),
        RevsetExpr::Heads(x) => RevsetExpr::Heads(Box::new(optimize_depth(*x, next))),
        RevsetExpr::Roots(x) => RevsetExpr::Roots(Box::new(optimize_depth(*x, next))),
        leaf => leaf,
    }
}

fn estimated_cost_depth(expr: &RevsetExpr, depth: usize) -> u32 {
    if depth >= MAX_OPT_DEPTH {
        return 100;
    }
    let next = depth + 1;
    match expr {
        RevsetExpr::None
        | RevsetExpr::WorkingCopy
        | RevsetExpr::Trunk
        | RevsetExpr::Symbol(_)
        | RevsetExpr::Bookmark(_)
        | RevsetExpr::Lane(_)
        | RevsetExpr::Change(_) => 1,
        RevsetExpr::Conflicts
        | RevsetExpr::Divergent
        | RevsetExpr::Verified
        | RevsetExpr::Unverified
        | RevsetExpr::Leased => 5,
        RevsetExpr::Mutable
        | RevsetExpr::Immutable
        | RevsetExpr::Parents(_)
        | RevsetExpr::Children(_) => 10,
        RevsetExpr::Ancestors(_)
        | RevsetExpr::Descendants(_)
        | RevsetExpr::Range(_, _)
        | RevsetExpr::DagRange(_, _)
        | RevsetExpr::Heads(_)
        | RevsetExpr::Roots(_) => 20,
        RevsetExpr::Agent(_)
        | RevsetExpr::Mine
        | RevsetExpr::Author(_)
        | RevsetExpr::Description(_) => 40,
        RevsetExpr::File(_) => 80,
        RevsetExpr::All => 100,
        RevsetExpr::Not(x) => 10u32.saturating_add(estimated_cost_depth(x, next)),
        RevsetExpr::Intersection(a, b) => estimated_cost_depth(a, next)
            .min(estimated_cost_depth(b, next))
            .saturating_add(5),
        RevsetExpr::Union(a, b) | RevsetExpr::Difference(a, b) => {
            estimated_cost_depth(a, next).saturating_add(estimated_cost_depth(b, next))
        }
    }
}

fn expr_eq_bounded(a: &RevsetExpr, b: &RevsetExpr, depth: usize) -> bool {
    if depth >= MAX_OPT_DEPTH {
        return false;
    }
    let next = depth + 1;
    match (a, b) {
        (RevsetExpr::WorkingCopy, RevsetExpr::WorkingCopy)
        | (RevsetExpr::All, RevsetExpr::All)
        | (RevsetExpr::None, RevsetExpr::None)
        | (RevsetExpr::Trunk, RevsetExpr::Trunk)
        | (RevsetExpr::Mutable, RevsetExpr::Mutable)
        | (RevsetExpr::Immutable, RevsetExpr::Immutable)
        | (RevsetExpr::Conflicts, RevsetExpr::Conflicts)
        | (RevsetExpr::Divergent, RevsetExpr::Divergent)
        | (RevsetExpr::Mine, RevsetExpr::Mine)
        | (RevsetExpr::Verified, RevsetExpr::Verified)
        | (RevsetExpr::Unverified, RevsetExpr::Unverified)
        | (RevsetExpr::Leased, RevsetExpr::Leased) => true,
        (RevsetExpr::Symbol(x), RevsetExpr::Symbol(y))
        | (RevsetExpr::Author(x), RevsetExpr::Author(y))
        | (RevsetExpr::Description(x), RevsetExpr::Description(y))
        | (RevsetExpr::Change(x), RevsetExpr::Change(y))
        | (RevsetExpr::Agent(x), RevsetExpr::Agent(y)) => x == y,
        (RevsetExpr::Bookmark(x), RevsetExpr::Bookmark(y)) => x == y,
        (RevsetExpr::Lane(x), RevsetExpr::Lane(y)) => x == y,
        (RevsetExpr::File(x), RevsetExpr::File(y)) => fileset_eq_bounded(x, y, next),
        (RevsetExpr::Parents(x), RevsetExpr::Parents(y))
        | (RevsetExpr::Children(x), RevsetExpr::Children(y))
        | (RevsetExpr::Ancestors(x), RevsetExpr::Ancestors(y))
        | (RevsetExpr::Descendants(x), RevsetExpr::Descendants(y))
        | (RevsetExpr::Not(x), RevsetExpr::Not(y))
        | (RevsetExpr::Heads(x), RevsetExpr::Heads(y))
        | (RevsetExpr::Roots(x), RevsetExpr::Roots(y)) => expr_eq_bounded(x, y, next),
        (RevsetExpr::Range(a1, b1), RevsetExpr::Range(a2, b2))
        | (RevsetExpr::DagRange(a1, b1), RevsetExpr::DagRange(a2, b2))
        | (RevsetExpr::Union(a1, b1), RevsetExpr::Union(a2, b2))
        | (RevsetExpr::Intersection(a1, b1), RevsetExpr::Intersection(a2, b2))
        | (RevsetExpr::Difference(a1, b1), RevsetExpr::Difference(a2, b2)) => {
            expr_eq_bounded(a1, a2, next) && expr_eq_bounded(b1, b2, next)
        }
        _ => false,
    }
}

fn fileset_eq_bounded(a: &FilesetExpr, b: &FilesetExpr, depth: usize) -> bool {
    if depth >= MAX_OPT_DEPTH {
        return false;
    }
    let next = depth + 1;
    match (a, b) {
        (FilesetExpr::All, FilesetExpr::All) | (FilesetExpr::None, FilesetExpr::None) => true,
        (FilesetExpr::RootPrefix(x), FilesetExpr::RootPrefix(y))
        | (FilesetExpr::Glob(x), FilesetExpr::Glob(y)) => x == y,
        (FilesetExpr::Not(x), FilesetExpr::Not(y)) => fileset_eq_bounded(x, y, next),
        (FilesetExpr::Union(a1, b1), FilesetExpr::Union(a2, b2))
        | (FilesetExpr::Intersection(a1, b1), FilesetExpr::Intersection(a2, b2))
        | (FilesetExpr::Difference(a1, b1), FilesetExpr::Difference(a2, b2)) => {
            fileset_eq_bounded(a1, a2, next) && fileset_eq_bounded(b1, b2, next)
        }
        _ => false,
    }
}

pub(crate) fn is_infallible(expr: &RevsetExpr, depth: usize) -> bool {
    if depth > crate::eval::MAX_EVAL_DEPTH {
        return false;
    }
    let next = depth + 1;
    match expr {
        // Symbols can fail with UnknownSymbol / AmbiguousPrefix, `lane(name)` fails for an
        // unknown lane, and Verified/Unverified read & decode attestation JSON from disk
        // (KineticError); never drop or bypass them.
        RevsetExpr::Symbol(_)
        | RevsetExpr::Lane(_)
        | RevsetExpr::Verified
        | RevsetExpr::Unverified => false,
        RevsetExpr::File(fs) => crate::fileset::validate_fileset_depth(fs).is_ok(),
        RevsetExpr::WorkingCopy
        | RevsetExpr::All
        | RevsetExpr::None
        | RevsetExpr::Trunk
        | RevsetExpr::Mutable
        | RevsetExpr::Immutable
        | RevsetExpr::Conflicts
        | RevsetExpr::Divergent
        | RevsetExpr::Mine
        | RevsetExpr::Leased
        | RevsetExpr::Author(_)
        | RevsetExpr::Description(_)
        | RevsetExpr::Bookmark(_)
        | RevsetExpr::Change(_)
        | RevsetExpr::Agent(_) => true,
        RevsetExpr::Parents(x)
        | RevsetExpr::Children(x)
        | RevsetExpr::Ancestors(x)
        | RevsetExpr::Descendants(x)
        | RevsetExpr::Not(x)
        | RevsetExpr::Heads(x)
        | RevsetExpr::Roots(x) => is_infallible(x, next),
        RevsetExpr::Range(a, b)
        | RevsetExpr::DagRange(a, b)
        | RevsetExpr::Union(a, b)
        | RevsetExpr::Intersection(a, b)
        | RevsetExpr::Difference(a, b) => is_infallible(a, next) && is_infallible(b, next),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_ast_beyond_max_opt_depth_returns_without_stack_overflow() {
        let mut expr = RevsetExpr::WorkingCopy;
        for _ in 0..(MAX_OPT_DEPTH + 64) {
            expr = RevsetExpr::Parents(Box::new(expr));
        }
        let optimized = optimize(expr.clone());
        assert_eq!(optimized, expr);

        // Deeply nested `Not` beyond `MAX_OPT_DEPTH` still preserves parity and never overflows.
        let mut not_expr = RevsetExpr::WorkingCopy;
        for _ in 0..(MAX_OPT_DEPTH + 40) {
            not_expr = RevsetExpr::Not(Box::new(not_expr));
        }
        let mut cur = optimize(not_expr);
        let mut remaining_nots = 0usize;
        while let RevsetExpr::Not(inner) = cur {
            remaining_nots += 1;
            cur = *inner;
        }
        assert_eq!(cur, RevsetExpr::WorkingCopy);
        assert_eq!(remaining_nots % 2, 0);
    }

    #[test]
    fn algebraic_identities_preserve_equivalence_shapes() {
        assert_eq!(
            optimize(RevsetExpr::Not(Box::new(RevsetExpr::All))),
            RevsetExpr::None
        );
        assert_eq!(
            optimize(RevsetExpr::Not(Box::new(RevsetExpr::None))),
            RevsetExpr::All
        );
        assert_eq!(
            optimize(RevsetExpr::Difference(
                Box::new(RevsetExpr::Mutable),
                Box::new(RevsetExpr::Mutable),
            )),
            RevsetExpr::None
        );
        assert_eq!(
            optimize(RevsetExpr::Difference(
                Box::new(RevsetExpr::Mutable),
                Box::new(RevsetExpr::All),
            )),
            RevsetExpr::None
        );
        assert_eq!(
            optimize(RevsetExpr::Difference(
                Box::new(RevsetExpr::Mutable),
                Box::new(RevsetExpr::None),
            )),
            RevsetExpr::Mutable
        );
        assert_eq!(
            optimize(RevsetExpr::Union(
                Box::new(RevsetExpr::WorkingCopy),
                Box::new(RevsetExpr::WorkingCopy),
            )),
            RevsetExpr::WorkingCopy
        );
        assert_eq!(
            optimize(RevsetExpr::Intersection(
                Box::new(RevsetExpr::WorkingCopy),
                Box::new(RevsetExpr::WorkingCopy),
            )),
            RevsetExpr::WorkingCopy
        );
    }

    #[test]
    fn fallible_symbol_is_not_dropped_by_absorbing_identities() {
        let sym = RevsetExpr::Symbol("ambig".into());
        assert_eq!(
            optimize(RevsetExpr::Union(
                Box::new(sym.clone()),
                Box::new(RevsetExpr::All),
            )),
            RevsetExpr::Union(Box::new(sym.clone()), Box::new(RevsetExpr::All))
        );
        assert_eq!(
            optimize(RevsetExpr::Intersection(
                Box::new(RevsetExpr::None),
                Box::new(sym.clone()),
            )),
            RevsetExpr::Intersection(Box::new(RevsetExpr::None), Box::new(sym.clone()))
        );
        assert_eq!(
            optimize(RevsetExpr::Difference(
                Box::new(sym.clone()),
                Box::new(sym.clone()),
            )),
            RevsetExpr::Difference(Box::new(sym.clone()), Box::new(sym))
        );
    }
}
