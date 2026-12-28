//! `clone` of a bundle file.
//!
//! Cite: <https://git-scm.com/docs/git-bundle>.

use super::{
    apply_cloned_refs_and_checkout, humanish_progress, init_clone_layout_and_config,
    start_unfinished,
};
use crate::cmd::opt_parse::Parsed;
use crate::cmd::remote_local::peel;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::path::Path;

/// Clone directly from a local v2/v3 Git bundle file.
pub(super) fn clone_bundle(
    p: &Parsed,
    url: &str,
    src_path: &Path,
    dest: &Path,
    bare: bool,
) -> CliResult<()> {
    let bundle_path = src_path.to_string_lossy();
    let bundle = crate::cmd::bundle::read_bundle(&bundle_path).map_err(|e| match e {
        CliError::Exit(_, why) => CliError::Exit(128, why),
        e => e,
    })?;
    if !bundle.prereqs.is_empty() {
        return Err(CliError::fatal(
            "cannot clone from a bundle with prerequisites",
        ));
    }
    let single = p.flag("single-branch").unwrap_or(false);
    let mirror = p.on("mirror");
    let origin = p.value("origin").unwrap_or_else(|| "origin".to_string());
    if origin.is_empty() || origin.contains(char::is_whitespace) || origin.contains("..") {
        return Err(CliError::fatal(format!(
            "'{origin}' is not a valid remote name"
        )));
    }

    let mut head_oid: Option<Oid> = None;
    let mut src_refs: Vec<(String, Oid)> = Vec::new();
    for (oid, name) in &bundle.refs {
        if name == "HEAD" {
            head_oid = Some(*oid);
        } else {
            src_refs.push((name.clone(), *oid));
        }
    }
    let head_branch = if let Some(h) = head_oid {
        ["refs/heads/main", "refs/heads/master"]
            .iter()
            .find(|cand| src_refs.iter().any(|(n, o)| n == *cand && *o == h))
            .map(|s| (*s).to_string())
            .or_else(|| {
                src_refs
                    .iter()
                    .find(|(n, o)| n.starts_with("refs/heads/") && *o == h)
                    .map(|(n, _)| n.clone())
            })
    } else {
        ["refs/heads/main", "refs/heads/master"]
            .iter()
            .find(|cand| src_refs.iter().any(|(n, _)| n == *cand))
            .map(|s| (*s).to_string())
            .or_else(|| {
                src_refs
                    .iter()
                    .find(|(n, _)| n.starts_with("refs/heads/"))
                    .map(|(n, _)| n.clone())
            })
    };

    let (branch, detach): (Option<String>, Option<Oid>) = match p.value("branch") {
        Some(b) => {
            let head = format!("refs/heads/{b}");
            let tag = format!("refs/tags/{b}");
            if src_refs.iter().any(|(n, _)| *n == head) {
                (Some(head), None)
            } else if let Some((_, o)) = src_refs.iter().find(|(n, _)| *n == tag) {
                (None, Some(*o))
            } else {
                return Err(CliError::fatal(format!(
                    "Remote branch {b} not found in upstream {origin}"
                )));
            }
        }
        None => (head_branch.clone(), None),
    };
    let detach = detach.or_else(|| {
        if branch.is_none() && p.value("branch").is_none() {
            head_oid
        } else {
            None
        }
    });

    humanish_progress(p, dest, bare);
    let unfinished = start_unfinished(p, dest, bare)?;
    let (dest_abs, git_dir, remote_url) = init_clone_layout_and_config(
        p,
        url,
        dest,
        bare,
        mirror,
        single,
        &origin,
        &branch,
        bundle.format,
    )?;
    let mut repo = Repository::open(&git_dir).map_err(|e| CliError::Msg(e.to_string()))?;
    let format = repo.object_format();
    let decoded = arks_pack::DecodedPack::decode(&bundle.pack, format)?;
    for object in &decoded.objects {
        let stored = repo.store_mut().put(format, &object.object)?;
        if stored != object.oid {
            return Err(CliError::Msg(format!(
                "pack object id mismatch for {}",
                object.oid.to_hex()
            )));
        }
    }
    drop(repo);

    let branch_oid = branch
        .as_deref()
        .and_then(|b| src_refs.iter().find(|(n, _)| n == b).map(|(_, o)| *o));
    let mut detach = detach;
    if let (None, Some(tag_oid)) = (&branch, detach) {
        let open_r = Repository::open(&git_dir).map_err(|e| CliError::Msg(e.to_string()))?;
        detach = Some(peel(&open_r, &tag_oid));
    }
    apply_cloned_refs_and_checkout(
        p,
        &dest_abs,
        &git_dir,
        &remote_url,
        &src_refs,
        bare,
        mirror,
        single,
        &origin,
        &branch,
        branch_oid,
        &head_branch,
        detach,
        unfinished,
    )?;
    if !p.on("quiet") {
        eprintln!("done.");
    }
    Ok(())
}
