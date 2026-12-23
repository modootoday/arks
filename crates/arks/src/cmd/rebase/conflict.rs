//! What a step says about the paths it could not merge.

use super::tree_map;
use crate::cmd::merge_engine::MergeResult;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;

/// `trees` are the parent of the picked commit, the commit, and HEAD; `desc`
/// names the commit.
pub(super) fn tell(
    repo: &Repository,
    result: &MergeResult,
    trees: [&Oid; 3],
    desc: &str,
    apply: bool,
) -> CliResult<()> {
    let [base, theirs, head] = trees;
    if apply {
        println!("Using index info to reconstruct a base tree...");
        let base_map = tree_map(repo, base)?;
        let new_map = tree_map(repo, theirs)?;
        let mut paths: Vec<&String> = base_map.keys().chain(new_map.keys()).collect();
        paths.sort();
        paths.dedup();
        for p in paths {
            let st = match (base_map.get(p), new_map.get(p)) {
                (None, Some(_)) => 'A',
                (Some(_), None) => 'D',
                (a, b) if a != b => 'M',
                _ => continue,
            };
            println!("{st}\t{p}");
        }
        println!("Falling back to patching base and 3-way merge...");
    }
    for p in result
        .auto_merged
        .iter()
        .filter(|p| !result.conflicts.contains(p))
    {
        println!("Auto-merging {p}");
    }
    let base_map = tree_map(repo, base)?;
    let head_map = tree_map(repo, head)?;
    for p in &result.conflicts {
        let kind = match (base_map.contains_key(p), head_map.contains_key(p)) {
            (true, true) => "content",
            (false, true) => "add/add",
            _ => "modify/delete",
        };
        if kind == "modify/delete" {
            println!(
                "CONFLICT (modify/delete): {p} deleted in HEAD and modified in {desc}.  Version {desc} of {p} left in tree."
            );
        } else {
            println!("Auto-merging {p}");
            println!("CONFLICT ({kind}): Merge conflict in {p}");
        }
    }
    Ok(())
}
