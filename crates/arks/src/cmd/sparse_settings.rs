//! The settings of a sparse checkout, and where they are kept.
//!
//! Primary: <https://git-scm.com/docs/git-sparse-checkout> ("INTERNALS") and
//! <https://git-scm.com/docs/git-worktree> ("CONFIGURATION FILE").

use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_repo::Repository;
use std::fs;
use std::path::{Path, PathBuf};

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

/// Set `key` for this work tree, unless it has that value already.
pub(crate) fn set(repo: &Repository, key: &str, value: bool) -> CliResult<()> {
    if config(repo).get_bool(key) == Some(value) {
        return Ok(());
    }
    set_at(&file(repo)?, key, value)
}

fn set_at(path: &Path, key: &str, value: bool) -> CliResult<()> {
    let text = crate::cmd::config::read_to_edit(path)?;
    let value = if value { "true" } else { "false" };
    fs::write(path, config_set_simple(&text, key, value)?)?;
    Ok(())
}

/// The file with the settings of this work tree: beside other work trees each has its own,
/// `config.worktree`.
fn file(repo: &Repository) -> CliResult<PathBuf> {
    const OWN: &str = "extensions.worktreeConfig";
    let common = repo.common_dir();
    let is_linked = repo.git_dir() != common;
    let has_linked = || fs::read_dir(common.join("worktrees")).is_ok_and(|d| d.count() > 0);
    let config = config(repo);
    let mut has_own = config.get_bool(OWN) == Some(true);
    // These two would have to move to the settings of the main work tree first.
    let is_bare = config.get_bool("core.bare") == Some(true);
    let has_place = config.get("core.worktree").is_some();
    if !has_own && !is_bare && !has_place && (is_linked || has_linked()) {
        set_at(&common.join("config"), OWN, true)?;
        has_own = true;
    }
    let name = if is_linked || has_own {
        "config.worktree"
    } else {
        "config"
    };
    Ok(repo.git_dir().join(name))
}

fn config_set_simple(text: &str, key: &str, value: &str) -> CliResult<String> {
    let (section, name) = key
        .rsplit_once('.')
        .ok_or_else(|| CliError::Usage(format!("bad config key {key}")))?;
    // Reuse the same append/replace strategy as cmd/config.rs (local only).
    if let Some(existing) = config_get_simple(text, section, name) {
        if existing == value {
            return Ok(text.to_string());
        }
        let mut out = String::new();
        let mut cur: Option<String> = None;
        for line in text.split_inclusive('\n') {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                cur = Some(t[1..t.len() - 1].trim().trim_matches('"').to_string());
                out.push_str(line);
                continue;
            }
            if let Some(sec) = &cur
                && sec.eq_ignore_ascii_case(section)
                && t.split_once('=')
                    .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            {
                out.push_str(&format!("\t{name} = {value}\n"));
                continue;
            }
            out.push_str(line);
        }
        return Ok(out);
    }
    let mut text = text.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("[{section}]\n\t{name} = {value}\n"));
    Ok(text)
}

fn config_get_simple(text: &str, section: &str, name: &str) -> Option<String> {
    let mut cur: Option<String> = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur = Some(t[1..t.len() - 1].trim().trim_matches('"').to_string());
            continue;
        }
        if let Some(sec) = &cur
            && sec.eq_ignore_ascii_case(section)
            && let Some((k, v)) = t.split_once('=')
            && k.trim().eq_ignore_ascii_case(name)
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_set_in_its_section() {
        let text = "[core]\n\tbare = false\n";
        let set = config_set_simple(text, "core.sparseCheckout", "true").unwrap();
        assert_eq!(
            config_get_simple(&set, "core", "sparseCheckout").as_deref(),
            Some("true")
        );
        let changed = config_set_simple(&set, "core.sparsecheckout", "false").unwrap();
        assert_eq!(
            config_get_simple(&changed, "core", "sparseCheckout").as_deref(),
            Some("false")
        );
        assert_eq!(
            config_get_simple(&changed, "core", "bare").as_deref(),
            Some("false")
        );
    }
}
