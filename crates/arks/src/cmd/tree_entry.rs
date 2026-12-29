//! One path in a tree, without reading the whole tree.

use arks_oid::Oid;
use arks_repo::Repository;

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
        let (mode, oid) = tree_single_entry_bytes(repo, &cur, oid_kind, comp.as_bytes())?;
        cur_mode = mode;
        cur = oid;
    }
    Some((cur_mode, cur))
}

/// Zero-allocation walk of pre-split raw path components inside `tree`, returning `(TreeMode, Oid)`.
pub(crate) fn tree_entry_mode_at_parts(
    repo: &Repository,
    tree: &Oid,
    parts: &[&[u8]],
) -> Option<(arks_object::TreeMode, Oid)> {
    let mut cur = *tree;
    let mut cur_mode = arks_object::TreeMode::Tree;
    let oid_kind = repo.oid_kind();
    for &comp in parts {
        if !cur_mode.is_tree() {
            return None;
        }
        let (mode, oid) = tree_single_entry_bytes(repo, &cur, oid_kind, comp)?;
        cur_mode = mode;
        cur = oid;
    }
    Some((cur_mode, cur))
}

#[inline]
pub(crate) fn tree_single_entry_bytes(
    repo: &Repository,
    tree: &Oid,
    oid_kind: arks_oid::OidKind,
    name: &[u8],
) -> Option<(arks_object::TreeMode, Oid)> {
    let obj = repo.store().get_shared(tree).ok()?;
    if obj.kind != arks_object::ObjectKind::Tree {
        return None;
    }
    arks_object::Tree::find_raw_entry(&obj.payload, oid_kind, name).ok()?
}

#[inline]
fn tree_single_entry(
    repo: &Repository,
    tree: &Oid,
    oid_kind: arks_oid::OidKind,
    name: &str,
) -> Option<(arks_object::TreeMode, Oid)> {
    tree_single_entry_bytes(repo, tree, oid_kind, name.as_bytes())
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
