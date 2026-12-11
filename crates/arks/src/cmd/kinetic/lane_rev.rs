//! `lane(<name>)` as a last-resort single-revision spelling for Git-shaped verbs (#953).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Lane Head Spelling).
//!
//! Stock-Git compatibility guard: this is only consulted after ordinary Git revision
//! resolution has already failed, only in a repository with Kinetic Mode enabled, only
//! for the exact `lane(<name>)` shape, and never when a path of that literal name exists
//! (Git would read such an argument as a path). Every other case keeps the caller's
//! existing "unknown revision" / "ambiguous argument" error.

use arks_kinetic::is_kinetic_enabled;
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::Path;

/// Lane name inside an exact `lane(<name>)` / `lane("<name>")` spelling.
fn lane_name(rev: &str) -> Option<&str> {
    let inner = rev.strip_prefix("lane(")?.strip_suffix(')')?;
    let name = inner
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(inner);
    let plain = !name.is_empty()
        && !name
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '"'));
    plain.then_some(name)
}

/// A path literally named `rev` exists relative to the current directory or the work tree.
fn names_existing_path(repo: &Repository, rev: &str) -> bool {
    Path::new(rev).exists() || repo.work_tree().is_some_and(|w| w.join(rev).exists())
}

/// Head commit of the virtual lane named by `rev`, when `rev` is `lane(<name>)`, Kinetic
/// Mode is enabled, the lane exists, and no path of that literal name exists.
pub(crate) fn lane_head_for_git_rev(repo: &Repository, rev: &str) -> Option<Oid> {
    let name = lane_name(rev)?;
    if !is_kinetic_enabled(repo.common_dir()) || names_existing_path(repo, rev) {
        return None;
    }
    arks_kinetic::list_lanes(repo.common_dir())
        .ok()?
        .into_iter()
        .find(|l| l.name == name)
        .and_then(|l| Oid::from_hex(&l.head_commit_oid).ok())
}

#[cfg(test)]
mod tests {
    use super::lane_name;

    #[test]
    fn only_the_exact_lane_shape_is_recognised() {
        assert_eq!(lane_name("lane(la)"), Some("la"));
        assert_eq!(lane_name("lane(\"feat/x\")"), Some("feat/x"));
        assert_eq!(lane_name("lane()"), None);
        assert_eq!(lane_name("lanes()"), None);
        assert_eq!(lane_name("lane(la"), None);
        assert_eq!(lane_name("xlane(la)"), None);
        assert_eq!(lane_name("lane(a) | lane(b)"), None);
        assert_eq!(lane_name("lane(a b)"), None);
    }
}
