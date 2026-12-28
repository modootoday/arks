//! The upstream of a rebase, and whether its reflog counts: it names the commits that upstream had
//! before it was rewritten, and those are not replayed.
//!
//! Cite: git-rebase(1), `--fork-point` and `--keep-base`, <https://git-scm.com/docs/git-rebase>;
//! `rebase.forkPoint` in git-config(1), <https://git-scm.com/docs/git-config>. Every rule was
//! measured with git 2.43.0 and 2.56.1.

use super::Parsed;
use crate::cmd::shared::{ObjKind, current_branch_name, peel_to_kind, resolve_rev};
use crate::cmd::show_branch::full_name;
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_oid::Oid;
use arks_repo::Repository;

pub(super) struct Upstream {
    pub oid: Oid,
    /// As it was given, or the full name of the configured one.
    pub name: String,
}

impl Upstream {
    /// What `given` names, else the upstream of the branch. With `--root` there is none.
    pub fn find(repo: &Repository, given: Option<&str>, root: bool) -> CliResult<Option<Self>> {
        if root {
            return Ok(None);
        }
        if let Some(name) = given {
            let oid = resolve_rev(repo, name)
                .and_then(|oid| peel_to_kind(repo, &oid, ObjKind::Commit, name))
                .map_err(|_| CliError::fatal(format!("invalid upstream '{name}'")))?;
            let name = match name.strip_suffix("@{u}") {
                Some(branch) => configured(repo, branch).unwrap_or_default(),
                None => name.to_string(),
            };
            return Ok(Some(Self { oid, name }));
        }
        let found = configured(repo, "").and_then(|name| {
            let oid = repo.refs().resolve(&name).ok()?;
            Some(Self { oid, name })
        });
        if found.is_none() {
            let branch = current_branch_name(repo).unwrap_or_else(|_| "<branch>".into());
            print!(
                "There is no tracking information for the current branch.\nPlease specify which branch you want to rebase against.\nSee git-rebase(1) for details.\n\n    git rebase '<branch>'\n\nIf you wish to set tracking information for this branch you can do so with:\n\n    git branch --set-upstream-to=<remote>/<branch> {branch}\n\n"
            );
            return Err(CliError::silent(1));
        }
        Ok(found)
    }

    /// The full name of the ref whose reflog counts.
    pub fn log_of(&self, repo: &Repository) -> CliResult<String> {
        full_name(repo, &self.name)
            .ok_or_else(|| CliError::fatal(format!("No such ref: '{}'", self.name)))
    }
}

/// The remote-tracking or local branch that `branch`, or the current one, follows.
fn configured(repo: &Repository, branch: &str) -> Option<String> {
    let current = || current_branch_name(repo).ok();
    let branch = Some(branch.to_string()).filter(|name| !name.is_empty());
    let branch = branch.or_else(current)?;
    let config = ConfigSet::load(Some(repo.common_dir()));
    let remote = config.get(&format!("branch.{branch}.remote"))?;
    let merge = config.get(&format!("branch.{branch}.merge"))?;
    let short = merge.trim_start_matches("refs/heads/");
    Some(if remote == "." {
        format!("refs/heads/{short}")
    } else {
        format!("refs/remotes/{remote}/{short}")
    })
}

/// Whether the reflog of the upstream counts: with `--fork-point`; without it when no upstream
/// is named, unless `rebase.forkPoint` is false or the branch stays on its base.
pub(super) fn counts_log(repo: &Repository, p: &Parsed) -> CliResult<bool> {
    let key = "rebase.forkpoint";
    let setting = match ConfigSet::load(Some(repo.git_dir())).get(key) {
        Some(value) => crate::cmd::config::bool_value(Some(&value)).ok_or_else(|| {
            CliError::fatal(format!("bad boolean config value '{value}' for '{key}'"))
        })?,
        None => true,
    };
    let asked = p.flag("fork-point");
    if asked == Some(true) && p.on("root") {
        return Err(CliError::fatal(
            "options '--root' and '--fork-point' cannot be used together",
        ));
    }
    let is_named = !p.args().is_empty() || !p.after_dashdash().is_empty();
    Ok(asked.unwrap_or(setting && !is_named && !p.on("keep-base") && !p.on("root")))
}
