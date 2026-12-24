//! The settings of a sparse checkout, and where they are kept.
//!
//! Primary: <https://git-scm.com/docs/git-sparse-checkout> ("INTERNALS") and
//! <https://git-scm.com/docs/git-worktree> ("CONFIGURATION FILE").

use crate::cmd::config::cmd_config;
use crate::error::CliResult;
use arks_config::{ConfigScope, ConfigSet};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

fn config(repo: &Repository) -> ConfigSet {
    ConfigSet::load(Some(repo.git_dir()))
}

pub(crate) fn is_sparse(repo: &Repository) -> bool {
    config(repo).get_bool("core.sparseCheckout") == Some(true)
}

/// `core.sparseCheckoutCone` of a work tree that has patterns. Unset, they are in no cone.
pub(crate) fn is_cone(repo: &Repository) -> bool {
    config(repo).get_bool("core.sparseCheckoutCone") == Some(true)
}

/// The content of `info/sparse-checkout`, when it can be read.
pub(crate) fn pattern_file(repo: &Repository) -> Option<String> {
    let bytes = fs::read(repo.git_dir().join("info/sparse-checkout")).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Set `key` for this work tree, in its own `config.worktree`.
pub(crate) fn set(repo: &Repository, key: &str, value: bool) -> CliResult<()> {
    let own = repo.git_dir().join("config.worktree");
    let value = if value { "true" } else { "false" };
    if ConfigSet::load(Some(repo.git_dir())).get_bool("extensions.worktreeConfig") != Some(true) {
        give_each_work_tree_its_settings(repo.common_dir())?;
    }
    edit(&own, &[key, value])
}

/// Turn `extensions.worktreeConfig` on. `core.bare` and `core.worktree` are for the main work tree
/// alone, so they move to its own file.
fn give_each_work_tree_its_settings(common: &Path) -> CliResult<()> {
    let shared = common.join("config");
    let mut settings = ConfigSet::new();
    let _ = settings.add_file(&shared, ConfigScope::Local);
    let bare = settings
        .get_bool("core.bare")
        .filter(|&bare| bare)
        .map(|_| "true".to_string());
    let moved = [
        ("core.bare", bare),
        ("core.worktree", settings.get("core.worktree")),
    ];
    let moved: Vec<_> = moved
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect();
    for (key, value) in &moved {
        edit(&common.join("config.worktree"), &[key, value])?;
    }
    edit(&shared, &["extensions.worktreeConfig", "true"])?;
    for (key, _) in &moved {
        edit(&shared, &["--unset-all", key])?;
    }
    Ok(())
}

/// `config --file <path> <words>`.
fn edit(path: &Path, words: &[&str]) -> CliResult<()> {
    let mut args = vec!["--file".to_string(), path.to_string_lossy().into_owned()];
    args.extend(words.iter().map(|word| word.to_string()));
    cmd_config(&args)
}
