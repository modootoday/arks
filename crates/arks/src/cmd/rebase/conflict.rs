//! What a step says about the paths it could not merge.

use super::tree_map;
use crate::cmd::merge_engine::MergeResult;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeMap;

/// `trees` are the parent of the picked commit, the commit and `HEAD`; `desc` names the commit.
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
        let new_map = tree_map(repo, theirs)?;
        let head_map = tree_map(repo, head)?;
        // The files of the patch that `HEAD` does not have, or has with other content.
        for (path, before) in tree_map(repo, base)?
            .into_iter()
            .collect::<BTreeMap<_, _>>()
        {
            match head_map.get(&path) {
                _ if new_map.get(&path) == Some(&before) => {}
                None => println!("A\t{path}"),
                Some(now) if *now != before => println!("M\t{path}"),
                Some(_) => {}
            }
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
