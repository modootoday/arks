//! The files that `grep` searches, and the names it shows for them.

use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

pub(super) fn depth_ok(path: &str, specs: &[String], max: Option<i64>) -> bool {
    let Some(max) = max else { return true };
    let rel_depth = |rel: &str| rel.matches('/').count() as i64;
    if specs.is_empty() {
        return rel_depth(path) <= max;
    }
    specs.iter().any(|s| {
        if s.is_empty() {
            rel_depth(path) <= max
        } else if path == s {
            true
        } else if let Some(r) = path.strip_prefix(&format!("{s}/")) {
            rel_depth(r) <= max
        } else {
            false
        }
    })
}

/// Files below `dir` for `--no-index` (paths relative to `dir`).
pub(super) fn walk_dir(
    dir: &Path,
    rel: &str,
    ignore: &mut Option<crate::cmd::ignore::Ignore>,
    ig_base: &str,
    out: &mut Vec<String>,
) -> CliResult<()> {
    let mut ents: Vec<_> = fs::read_dir(dir)?.flatten().collect();
    ents.sort_by_key(|e| e.file_name());
    for e in ents {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let r = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let is_dir = e.path().is_dir();
        if let Some(ig) = ignore.as_mut() {
            let full = if ig_base.is_empty() {
                r.clone()
            } else {
                format!("{ig_base}/{r}")
            };
            if ig.is_ignored(&full, is_dir) {
                continue;
            }
        }
        if is_dir {
            walk_dir(&e.path(), &r, ignore, ig_base, out)?;
        } else {
            out.push(r);
        }
    }
    Ok(())
}

pub(super) fn format_display_path(path: &str, prefix: &str, full_name: bool) -> String {
    if prefix.is_empty() || full_name {
        return path.to_string();
    }
    let pre: Vec<&str> = prefix.split('/').collect();
    let comps: Vec<&str> = path.split('/').collect();
    let mut common = 0;
    while common < pre.len() && common + 1 < comps.len() && pre[common] == comps[common] {
        common += 1;
    }
    format!(
        "{}{}",
        "../".repeat(pre.len() - common),
        comps[common..].join("/")
    )
}

/// Where `cwd` is below `work`, with slashes; empty at the top and outside.
pub(super) fn path_below(work: &Path, cwd: &Path) -> String {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    match canon(cwd).strip_prefix(canon(work)) {
        Ok(below) => below.to_string_lossy().replace('\\', "/"),
        Err(_) => String::new(),
    }
}

/// Whether `path` is a symbolic link in the commit or the tree `oid`.
pub(super) fn is_link_in(repo: &Repository, oid: &Oid, path: &str) -> bool {
    let tree = crate::cmd::shared::commit_tree_fast(repo, oid).unwrap_or(*oid);
    let entry = crate::cmd::shared::tree_entry_mode_at(repo, &tree, path);
    entry.is_some_and(|(mode, _)| mode == arks_object::TreeMode::Symlink)
}
