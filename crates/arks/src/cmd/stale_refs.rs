//! Refs that `--prune` takes away, and the symbolic refs that then point to nothing.

use crate::cmd::remote_local::parse_refspec;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;

/// Is this a symbolic ref? git does not prune one: `refs/remotes/<remote>/HEAD` has no branch
/// of its own in the remote repository.
pub(crate) fn is_symbolic(repo: &Repository, name: &str) -> bool {
    matches!(repo.refs().read(name), Ok(RefTarget::Symbolic(_)))
}

/// Tracking refs whose remote branch is gone (prune / show).
pub(crate) fn stale_refs(
    repo: &Repository,
    specs: &[String],
    remote_refs: &[(String, Oid)],
) -> CliResult<Vec<String>> {
    let local = repo.refs().list_refs("refs/")?;
    let mut out = Vec::new();
    for spec in specs
        .iter()
        .map(|s| parse_refspec(s))
        .filter(|s| !s.negative)
    {
        for (n, _) in &local {
            if let Some(src) = spec.map_dst(n)
                && !remote_refs.iter().any(|(r, _)| *r == src)
                && !out.contains(n)
                && !is_symbolic(repo, n)
            {
                out.push(n.clone());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// What git tells of the symbolic refs that point to nothing once the refs `gone` are deleted.
/// Ask before they are.
pub(crate) fn dangling_after(
    repo: &Repository,
    gone: &[String],
    dry_run: bool,
) -> CliResult<Vec<String>> {
    if gone.is_empty() {
        return Ok(Vec::new());
    }
    let (will, is) = if dry_run {
        ("will", "is")
    } else {
        ("has", "was")
    };
    let mut lines = Vec::new();
    let refs = repo.refs().list_refs("refs/")?;
    let ids: Vec<Oid> = refs
        .iter()
        .filter(|(name, _)| gone.contains(name))
        .map(|(_, oid)| *oid)
        .collect();
    // Only a ref with the value of a deleted one can point to it; to read them all is slow.
    for (name, _) in refs.iter().filter(|(_, oid)| ids.contains(oid)) {
        let mut end = name.clone();
        // The list holds only names that lead to an object, so this ends.
        while let Ok(RefTarget::Symbolic(next)) = repo.refs().read(&end) {
            end = next;
        }
        if end != *name && gone.contains(&end) {
            lines.push(format!(
                "{name} {will} become dangling after {end} {is} deleted"
            ));
        }
    }
    Ok(lines)
}
