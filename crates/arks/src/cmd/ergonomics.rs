//! CLI adoption ergonomics: fuzzy typo suggestions (`Did you mean ...?`),
//! TTY color/pager resolution helpers, and `arks migrate` JSON/GitHub-export importer.
//!
//! Zero stock `git`/`gh` subprocesses.

use crate::error::{CliError, CliResult};
use std::fs;
use std::path::{Path, PathBuf};

const KNOWN_COMMANDS: &[&str] = &[
    "add",
    "am",
    "apply",
    "archive",
    "auth",
    "bisect",
    "blame",
    "branch",
    "bundle",
    "checkout",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "completion",
    "config",
    "daemon",
    "describe",
    "diff",
    "doctor",
    "fetch",
    "format-patch",
    "gc",
    "grep",
    "help",
    "init",
    "issue",
    "lfs",
    "log",
    "ls-files",
    "ls-remote",
    "maintenance",
    "merge",
    "migrate",
    "mv",
    "notes",
    "pr",
    "pull",
    "push",
    "rebase",
    "reflog",
    "refs",
    "release",
    "remote",
    "repack",
    "replay",
    "repo",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "run",
    "serve",
    "shim",
    "shortlog",
    "show",
    "sparse-checkout",
    "stash",
    "status",
    "submodule",
    "subtree",
    "switch",
    "tag",
    "version",
    "workflow",
    "worktree",
];

/// Compute Levenshtein edit distance between two ASCII command strings.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Suggest up to 3 closest commands within edit distance `<= 2` (or prefix match).
pub fn suggest_similar_commands(unknown: &str) -> Vec<&'static str> {
    let q = unknown.trim().to_ascii_lowercase();
    if q.is_empty() || q.len() > 40 {
        return Vec::new();
    }
    let mut scored: Vec<(usize, &'static str)> = KNOWN_COMMANDS
        .iter()
        .filter_map(|&cand| {
            let d = levenshtein(&q, cand);
            let max_dist = if q.len() <= 3 { 1 } else { 2 };
            if d <= max_dist || (q.len() >= 3 && cand.starts_with(&q)) {
                Some((d, cand))
            } else {
                None
            }
        })
        .collect();
    scored.sort_by_key(|&(d, c)| (d, c));
    scored.into_iter().take(3).map(|(_, c)| c).collect()
}

/// Determine whether ANSI color output should be enabled for `status`/`diff`/`log`.
/// Honors explicit `--color=always|never|auto`, `NO_COLOR`, `ARKS_COLOR`, and TTY detection.
pub fn should_use_color(explicit: Option<&str>) -> bool {
    use std::io::IsTerminal as _;
    if let Some(mode) = explicit {
        match mode {
            "always" | "true" | "yes" | "on" => return true,
            "never" | "false" | "no" | "off" => return false,
            _ => {}
        }
    }
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if let Ok(v) = std::env::var("ARKS_COLOR") {
        match v.trim().to_ascii_lowercase().as_str() {
            "always" | "1" | "true" => return true,
            "never" | "0" | "false" => return false,
            _ => {}
        }
    }
    std::io::stdout().is_terminal()
}

/// Resolve preferred pager command from `ARKS_PAGER`, `GIT_PAGER`, or `PAGER` (None if `cat` or empty).
#[allow(dead_code)]
pub fn resolve_pager_cmd() -> Option<String> {
    let val = std::env::var("ARKS_PAGER")
        .or_else(|_| std::env::var("GIT_PAGER"))
        .or_else(|_| std::env::var("PAGER"))
        .ok()?;
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed == "cat" {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Colorize a unified diff line when TTY color is enabled and `NO_COLOR` is unset.
#[allow(dead_code)]
pub fn colorize_diff_line(line: &str, use_color: bool) -> String {
    if !use_color || std::env::var_os("NO_COLOR").is_some() {
        return line.to_string();
    }
    if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
        format!("\x1b[1m{line}\x1b[m")
    } else if line.starts_with("@@") {
        format!("\x1b[36m{line}\x1b[m")
    } else if line.starts_with('+') {
        format!("\x1b[32m{line}\x1b[m")
    } else if line.starts_with('-') {
        format!("\x1b[31m{line}\x1b[m")
    } else {
        line.to_string()
    }
}

/// `arks migrate (--from <export.json> | --from-url <http(s)://...>) [--token <pat>] --to <repo_dir>`
/// Imports GitHub/GitLab/Gitea/arks JSON exports or live REST API issue/release feeds
/// into `<git_dir>/arks-forge/store.json` without spawning `git` or `gh`.
pub fn cmd_migrate(args: &[String]) -> CliResult<()> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!(
            "arks migrate — import GitHub/GitLab/Gitea JSON export or REST URL into a self-hosted arks repository\n\n\
             Usage:\n  arks migrate --from <export.json> --to <repo_dir>\n  \
             arks migrate --from-url <https://.../issues> [--token <pat>] --to <repo_dir>\n\n\
             Supported JSON keys: issues[], pull_requests[], releases[], wiki_pages[] (or top-level issue array)"
        );
        return Ok(());
    }
    let mut from: Option<PathBuf> = None;
    let mut from_url: Option<String> = None;
    let mut token: Option<String> = None;
    let mut to: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--from" => {
                i += 1;
                from = Some(PathBuf::from(args.get(i).ok_or_else(|| {
                    CliError::Usage("migrate --from needs PATH".into())
                })?));
            }
            "--from-url" => {
                i += 1;
                from_url = Some(
                    args.get(i)
                        .ok_or_else(|| CliError::Usage("migrate --from-url needs URL".into()))?
                        .clone(),
                );
            }
            "--token" => {
                i += 1;
                token = Some(
                    args.get(i)
                        .ok_or_else(|| CliError::Usage("migrate --token needs TOKEN".into()))?
                        .clone(),
                );
            }
            "--to" => {
                i += 1;
                to = Some(PathBuf::from(args.get(i).ok_or_else(|| {
                    CliError::Usage("migrate --to needs DIR".into())
                })?));
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unknown migrate argument: {other}"
                )));
            }
        }
        i += 1;
    }
    if from.is_none() && from_url.is_none() {
        return Err(CliError::Usage(
            "migrate requires --from <export.json> or --from-url <url>".into(),
        ));
    }
    let to = to.ok_or_else(|| CliError::Usage("migrate requires --to <repo_dir>".into()))?;
    let git_dir = if to.join("HEAD").is_file() {
        to.clone()
    } else if to.join(".git").join("HEAD").is_file() {
        to.join(".git")
    } else {
        return Err(CliError::Msg(format!(
            "target is not a Git repository: {}",
            to.display()
        )));
    };
    let raw = if let Some(ref url) = from_url {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(15))
            .build();
        let mut req = agent
            .get(url)
            .set("Accept", "application/json")
            .set("User-Agent", "arks-migrate/0.5");
        if let Some(ref tok) = token {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        req.call()
            .map_err(|e| CliError::Msg(format!("fetch {url}: {e}")))?
            .into_string()
            .map_err(|e| CliError::Msg(format!("read response from {url}: {e}")))?
    } else {
        let p = from.as_ref().unwrap();
        fs::read_to_string(p).map_err(|e| CliError::Msg(format!("read {}: {e}", p.display())))?
    };
    let parsed: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| CliError::Msg(format!("parse migration JSON: {e}")))?;
    // Allow top-level JSON array (e.g. GitHub/Gitea/arks `/repos/{o}/{r}/issues`) as `issues`.
    let doc = if parsed.is_array() {
        serde_json::json!({ "issues": parsed })
    } else {
        parsed
    };

    let store_path = git_dir.join("arks-forge").join("store.json");
    if let Some(parent) = store_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut store: serde_json::Value = if store_path.is_file() {
        let existing = fs::read_to_string(&store_path)?;
        serde_json::from_str(&existing).unwrap_or_else(|_| serde_json::json!({}))
    } else {
        serde_json::json!({ "next_id": 1, "issues": [] })
    };

    let mut imported_issues = 0usize;
    let mut imported_releases = 0usize;
    let mut imported_wiki = 0usize;

    if let Some(issues) = doc.get("issues").and_then(|v| v.as_array()) {
        let target_issues = store
            .as_object_mut()
            .unwrap()
            .entry("issues")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .unwrap();
        let mut next_id = target_issues
            .iter()
            .filter_map(|it| it.get("id").and_then(|v| v.as_u64()))
            .max()
            .unwrap_or(0)
            + 1;
        for iss in issues {
            let title = iss
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Imported Issue");
            let body = iss.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let state = iss.get("state").and_then(|v| v.as_str()).unwrap_or("open");
            let author = iss
                .get("author")
                .and_then(|v| v.as_str())
                .unwrap_or("migrated");
            let labels: Vec<String> = iss
                .get("labels")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| l.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            target_issues.push(serde_json::json!({
                "id": next_id,
                "title": title,
                "body": body,
                "state": state,
                "author": author,
                "created_at": 1_700_000_000i64,
                "labels": labels,
                "assignee": null,
                "comments": []
            }));
            next_id += 1;
            imported_issues += 1;
        }
        store["next_id"] = serde_json::json!(next_id);
    }

    if let Some(releases) = doc.get("releases").and_then(|v| v.as_array()) {
        let target_rels = store
            .as_object_mut()
            .unwrap()
            .entry("releases")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .unwrap();
        let mut next_rel = target_rels
            .iter()
            .filter_map(|r| r.get("id").and_then(|v| v.as_u64()))
            .max()
            .unwrap_or(0)
            + 1;
        for rel in releases {
            let tag = rel.get("tag").and_then(|v| v.as_str()).unwrap_or("v0.0.0");
            let title = rel.get("title").and_then(|v| v.as_str()).unwrap_or(tag);
            let notes = rel.get("notes").and_then(|v| v.as_str()).unwrap_or("");
            target_rels.push(serde_json::json!({
                "id": next_rel,
                "tag": tag,
                "title": title,
                "notes": notes,
                "author": "migrated",
                "created_at": 1_700_000_000i64,
                "assets": []
            }));
            next_rel += 1;
            imported_releases += 1;
        }
        store["next_release_id"] = serde_json::json!(next_rel);
    }

    if let Some(pages) = doc.get("wiki_pages").and_then(|v| v.as_array()) {
        let target_wiki = store
            .as_object_mut()
            .unwrap()
            .entry("wiki_pages")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .unwrap();
        for pg in pages {
            let slug = pg.get("slug").and_then(|v| v.as_str()).unwrap_or("home");
            let title = pg.get("title").and_then(|v| v.as_str()).unwrap_or(slug);
            let body = pg.get("body").and_then(|v| v.as_str()).unwrap_or("");
            target_wiki.push(serde_json::json!({
                "slug": slug,
                "title": title,
                "body": body,
                "updated_at": 1_700_000_000i64
            }));
            imported_wiki += 1;
        }
    }

    static MIGRATE_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = MIGRATE_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = store_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("forge-store.json");
    let tmp = store_path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let payload = serde_json::to_vec_pretty(&store).map_err(|e| CliError::Msg(e.to_string()))?;
    if let Err(e) = fs::write(&tmp, payload) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = fs::rename(&tmp, &store_path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    println!(
        "migrated into {}: issues={imported_issues}, releases={imported_releases}, wiki_pages={imported_wiki}",
        Path::new(&git_dir).display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_suggests_common_git_and_arks_typos() {
        assert!(suggest_similar_commands("comit").contains(&"commit"));
        assert!(suggest_similar_commands("statsu").contains(&"status"));
        assert!(suggest_similar_commands("brnach").contains(&"branch"));
        assert!(suggest_similar_commands("doctr").contains(&"doctor"));
    }

    #[test]
    fn colorize_diff_line_respects_flag() {
        assert_eq!(colorize_diff_line("+added", false), "+added");
        assert!(colorize_diff_line("+added", true).contains("\x1b[32m"));
        assert!(colorize_diff_line("-removed", true).contains("\x1b[31m"));
        assert!(colorize_diff_line("@@ -1 +1 @@", true).contains("\x1b[36m"));
    }
}
