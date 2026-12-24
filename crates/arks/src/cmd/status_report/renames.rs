//! The renames and copies that `status` shows between `HEAD` and the index.
//!
//! Primary: <https://git-scm.com/docs/git-status> (`--renames`, `--find-renames`),
//! <https://git-scm.com/docs/git-config> (`status.renames`, `diff.renames`,
//! `status.renameLimit`, `diff.renameLimit`). How they work together is measured with git
//! 2.43.0 and 2.56.1.

use crate::cmd::diffcore::options::{Detect, DiffOptions, MAX_SCORE, parse_score};
use crate::cmd::diffcore::{self, Content, Pair, Side};
use crate::cmd::shared::commit_tree_fast;
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap};

/// What the command line says about renames; the settings decide the rest.
#[derive(Clone, Copy, Default)]
pub struct RenameChoice {
    /// The last of `--renames` and `--no-renames`.
    pub renames: Option<bool>,
    /// The last `--find-renames`, with its value.
    pub find: Option<Option<u32>>,
}

impl RenameChoice {
    /// The value of `--find-renames=<n>`. No number and 0 are the usual value.
    pub fn score(value: Option<&str>) -> Option<u32> {
        value.and_then(parse_score).filter(|score| *score > 0)
    }

    pub(super) fn options(self, cfg: &ConfigSet) -> CliResult<DiffOptions> {
        let general = setting(cfg, "diff.renames")?;
        let mut detect = setting(cfg, "status.renames")?
            .or(general)
            .unwrap_or(Detect::Renames);
        if let Some(on) = self.renames {
            detect = if on { Detect::Renames } else { Detect::Off };
        }
        if self.find.is_some() && detect == Detect::Off {
            detect = Detect::Renames;
        }
        let limit = |key| crate::cmd::diff_cmd::rename_limit(cfg, key);
        let general = limit("diff.renamelimit")?;
        let mut o = DiffOptions {
            detect,
            rename_limit: limit("status.renamelimit")?.or(general),
            ..DiffOptions::default()
        };
        if let Some(score) = self.find.flatten() {
            o.rename_score = score;
            o.copy_score = score;
        }
        Ok(o)
    }
}

fn setting(cfg: &ConfigSet, key: &str) -> CliResult<Option<Detect>> {
    let Some(value) = cfg.get(key) else {
        return Ok(None);
    };
    if matches!(value.to_ascii_lowercase().as_str(), "copies" | "copy") {
        return Ok(Some(Detect::Copies));
    }
    match cfg.get_bool(key) {
        Some(true) => Ok(Some(Detect::Renames)),
        Some(false) => Ok(Some(Detect::Off)),
        None => Err(CliError::fatal(format!(
            "bad boolean config value '{value}' for '{key}'"
        ))),
    }
}

/// Finds the renames and copies in `staged`, writes them there as `R` and `C`, and gives for
/// each new file the old one and how alike the two are, in percent.
pub(super) fn detect(
    repo: &Repository,
    head: Option<&Oid>,
    entries: &[IndexEntry],
    o: &DiffOptions,
    staged: &mut BTreeMap<String, char>,
) -> CliResult<BTreeMap<String, (String, u32)>> {
    let mut renames = BTreeMap::new();
    let copies = o.detect == Detect::Copies;
    let has = |codes: &[char]| staged.values().any(|code| codes.contains(code));
    let sources: &[char] = if copies { &['D', 'M', 'T'] } else { &['D'] };
    let (Some(head), true) = (head, o.detect != Detect::Off) else {
        return Ok(renames);
    };
    if !has(&['A']) || !has(sources) {
        return Ok(renames);
    }
    let before = diffcore::flat_tree(repo, &commit_tree_fast(repo, head)?)?;
    let now: HashMap<&str, &IndexEntry> = entries
        .iter()
        .filter(|e| e.stage() == 0 && !e.is_sparse_dir())
        .map(|e| (e.path.as_str(), e))
        .collect();
    let mut pairs = Vec::new();
    for (path, code) in staged.iter() {
        let old = before
            .get(path)
            .filter(|_| sources.contains(code))
            .map(|(mode, oid)| Side::blob(path, *mode, *oid));
        let new = now
            .get(path.as_str())
            .filter(|_| *code != 'D')
            .map(|e| Side::blob(path, e.mode, e.oid));
        if old.is_some() || *code == 'A' && new.is_some() {
            pairs.push(Pair::new(old, new));
        }
    }
    diffcore::rename::detect(&Content::new(repo), o, &mut pairs, &[], None)?;
    for pair in pairs {
        let (Some(code @ ('R' | 'C')), Some(old), Some(new)) = (pair.status, pair.old, pair.new)
        else {
            continue;
        };
        if code == 'R' {
            staged.remove(&old.path);
        }
        staged.insert(new.path.clone(), code);
        let percent = (u64::from(pair.score) * 100 / u64::from(MAX_SCORE)).min(100) as u32;
        renames.insert(new.path, (old.path, percent));
    }
    Ok(renames)
}
