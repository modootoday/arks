//! What a step says about the paths it could not merge.

use super::tree_map;
use crate::cmd::merge_engine::MergeResult;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;

/// `trees` are the parent of the picked commit and the commit; `desc` names the commit.
pub(super) fn tell(
    repo: &Repository,
    result: &MergeResult,
    trees: [&Oid; 2],
    desc: &str,
    apply: bool,
) -> CliResult<()> {
    let [base, theirs] = trees;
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
    for p in result.spoken_of() {
        if !result.conflicts.contains(p) {
            let lines = result.merged_lines(p);
            lines.iter().for_each(|line| println!("{line}"));
            continue;
        }
        if let Some(words) = result.words.get(p) {
            words.iter().for_each(|line| println!("{line}"));
            continue;
        }
        let kind = match result.has(p) {
            [_, true, false] => {
                println!(
                    "CONFLICT (modify/delete): {p} deleted in {desc} and modified in HEAD.  Version HEAD of {p} left in tree."
                );
                continue;
            }
            [_, false, _] => {
                println!(
                    "CONFLICT (modify/delete): {p} deleted in HEAD and modified in {desc}.  Version {desc} of {p} left in tree."
                );
                continue;
            }
            [true, ..] => "content",
            [false, ..] => "add/add",
        };
        if result.auto_merged.contains(p) {
            println!("Auto-merging {p}");
        }
        println!("CONFLICT ({kind}): Merge conflict in {p}");
    }
    Ok(())
}
