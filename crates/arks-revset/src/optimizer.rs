//! Cost-based AST optimizer for Kinetic Revsets.
//!
//! Performs algebraic identities (`none() & x => none()`, `all() & x => x`,
//! `~~x => x`, `x | none() => x`) and orders intersection operands from lowest
//! to highest evaluation cost so O(1) DAG/sidecar predicates filter before
//! commit-object or tree scans.

use crate::ast::RevsetExpr;

/// Optimize a parsed `RevsetExpr` preserving exact set semantics.
pub fn optimize(expr: RevsetExpr) -> RevsetExpr {
    match expr {
        RevsetExpr::Not(inner) => match optimize(*inner) {
            RevsetExpr::Not(double) => *double,
            RevsetExpr::All => RevsetExpr::None,
            RevsetExpr::None => RevsetExpr::All,
            other => RevsetExpr::Not(Box::new(other)),
        },
        RevsetExpr::Intersection(a, b) => {
            let oa = optimize(*a);
            let ob = optimize(*b);
            match (&oa, &ob) {
                (RevsetExpr::None, _) | (_, RevsetExpr::None) => RevsetExpr::None,
                (RevsetExpr::All, _) => ob,
                (_, RevsetExpr::All) => oa,
                _ if oa == ob => oa,
                _ => {
                    // Evaluate cheaper operand first.
                    if estimated_cost(&oa) <= estimated_cost(&ob) {
                        RevsetExpr::Intersection(Box::new(oa), Box::new(ob))
                    } else {
                        RevsetExpr::Intersection(Box::new(ob), Box::new(oa))
                    }
                }
            }
        }
        RevsetExpr::Union(a, b) => {
            let oa = optimize(*a);
            let ob = optimize(*b);
            match (&oa, &ob) {
                (RevsetExpr::None, _) => ob,
                (_, RevsetExpr::None) => oa,
                (RevsetExpr::All, _) | (_, RevsetExpr::All) => RevsetExpr::All,
                _ if oa == ob => oa,
                _ => RevsetExpr::Union(Box::new(oa), Box::new(ob)),
            }
        }
        RevsetExpr::Difference(a, b) => {
            let oa = optimize(*a);
            let ob = optimize(*b);
            match (&oa, &ob) {
                (RevsetExpr::None, _) | (_, RevsetExpr::All) => RevsetExpr::None,
                (_, RevsetExpr::None) => oa,
                _ if oa == ob => RevsetExpr::None,
                _ => RevsetExpr::Difference(Box::new(oa), Box::new(ob)),
            }
        }
        RevsetExpr::Parents(x) => RevsetExpr::Parents(Box::new(optimize(*x))),
        RevsetExpr::Children(x) => RevsetExpr::Children(Box::new(optimize(*x))),
        RevsetExpr::Ancestors(x) => RevsetExpr::Ancestors(Box::new(optimize(*x))),
        RevsetExpr::Descendants(x) => RevsetExpr::Descendants(Box::new(optimize(*x))),
        RevsetExpr::Range(a, b) => {
            RevsetExpr::Range(Box::new(optimize(*a)), Box::new(optimize(*b)))
        }
        RevsetExpr::DagRange(a, b) => {
            RevsetExpr::DagRange(Box::new(optimize(*a)), Box::new(optimize(*b)))
        }
        RevsetExpr::Heads(x) => RevsetExpr::Heads(Box::new(optimize(*x))),
        RevsetExpr::Roots(x) => RevsetExpr::Roots(Box::new(optimize(*x))),
        leaf => leaf,
    }
}

fn estimated_cost(expr: &RevsetExpr) -> u32 {
    match expr {
        RevsetExpr::None
        | RevsetExpr::WorkingCopy
        | RevsetExpr::Trunk
        | RevsetExpr::Symbol(_)
        | RevsetExpr::Bookmark(_)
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
        RevsetExpr::Not(x) => 10 + estimated_cost(x),
        RevsetExpr::Intersection(a, b) => estimated_cost(a).min(estimated_cost(b)) + 5,
        RevsetExpr::Union(a, b) | RevsetExpr::Difference(a, b) => {
            estimated_cost(a).saturating_add(estimated_cost(b))
        }
    }
}
