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
    } else if let Some(ref p) = from {
        fs::read_to_string(p).map_err(|e| CliError::Msg(format!("read {}: {e}", p.display())))?
    } else {
        return Err(CliError::Usage(
            "migrate requires --from <export.json> or --from-url <url>".into(),
        ));
    };
    let parsed: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| CliError::Msg(format!("parse migration JSON: {e}")))?;
    // Allow top-level JSON array (e.g. GitHub/Gitea/arks `/repos/{o}/{r}/issues`) as `issues`.
    let doc = if parsed.is_array() {
        serde_json::json!({ "issues": parsed })
    } else {
        parsed
    };

    let forge_dir = git_dir.join("arks-forge");
    let _store_lock = acquire_migrate_store_lock(&forge_dir)?;
    let store_path = forge_dir.join("store.json");
    let mut store: serde_json::Value = if store_path.is_file() {
        let existing = fs::read_to_string(&store_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&existing).map_err(|e| {
            CliError::Msg(format!(
                "refusing to overwrite corrupted forge store {}: {e}",
                store_path.display()
            ))
        })?;
        if !parsed.is_object() {
            return Err(CliError::Msg(format!(
                "refusing to overwrite non-object forge store {}",
                store_path.display()
            )));
        }
        parsed
    } else {
        serde_json::json!({ "next_id": 1, "issues": [] })
    };

    let mut imported_issues = 0usize;
    let mut imported_prs = 0usize;
    let mut imported_releases = 0usize;
    let mut imported_wiki = 0usize;

    if let Some(issues) = doc.get("issues").and_then(|v| v.as_array()) {
        let target_issues = store
            .as_object_mut()
            .ok_or_else(|| CliError::Msg("forge store root must be a JSON object".into()))?
            .entry("issues")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| {
                CliError::Msg("forge store `issues` field must be a JSON array".into())
            })?;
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
                .or_else(|| {
                    iss.get("user")
                        .and_then(|u| u.get("login"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("migrated");
            let labels: Vec<String> = iss
                .get("labels")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| {
                            l.as_str()
                                .or_else(|| l.get("name").and_then(|n| n.as_str()))
                                .map(String::from)
                        })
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

    if let Some(prs) = doc.get("pull_requests").and_then(|v| v.as_array()) {
        let target_prs = store
            .as_object_mut()
            .ok_or_else(|| CliError::Msg("forge store root must be a JSON object".into()))?
            .entry("pull_requests")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| {
                CliError::Msg("forge store `pull_requests` field must be a JSON array".into())
            })?;
        let mut next_pr = target_prs
            .iter()
            .filter_map(|p| p.get("number").and_then(|v| v.as_u64()))
            .max()
            .unwrap_or(0)
            + 1;
        for pr in prs {
            let number = pr
                .get("number")
                .and_then(|v| v.as_u64())
                .filter(|&n| n >= next_pr)
                .unwrap_or(next_pr);
            next_pr = next_pr.max(number + 1);
            let title = pr
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Imported Pull Request");
            let body = pr.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let head_branch = pr
                .get("head_branch")
                .and_then(|v| v.as_str())
                .or_else(|| pr.get("head").and_then(|v| v.as_str()))
                .or_else(|| {
                    pr.get("head")
                        .and_then(|h| h.get("ref"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("head");
            let base_branch = pr
                .get("base_branch")
                .and_then(|v| v.as_str())
                .or_else(|| pr.get("base").and_then(|v| v.as_str()))
                .or_else(|| {
                    pr.get("base")
                        .and_then(|b| b.get("ref"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("main");
            let draft = pr.get("draft").and_then(|v| v.as_bool()).unwrap_or(false);
            let state = pr.get("state").and_then(|v| v.as_str()).unwrap_or("open");
            let author = pr
                .get("author")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    pr.get("user")
                        .and_then(|u| u.get("login"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("migrated");
            target_prs.push(serde_json::json!({
                "number": number,
                "title": title,
                "body": body,
                "head_branch": head_branch,
                "base_branch": base_branch,
                "draft": draft,
                "state": state,
                "author": author,
                "created_at": 1_700_000_000i64,
                "inline_comments": [],
                "reviewers": []
            }));
            imported_prs += 1;
        }
        store["next_pr_number"] = serde_json::json!(next_pr);
    }

    if let Some(releases) = doc.get("releases").and_then(|v| v.as_array()) {
        let target_rels = store
            .as_object_mut()
            .ok_or_else(|| CliError::Msg("forge store root must be a JSON object".into()))?
            .entry("releases")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| {
                CliError::Msg("forge store `releases` field must be a JSON array".into())
            })?;
        let mut next_rel = target_rels
            .iter()
            .filter_map(|r| r.get("id").and_then(|v| v.as_u64()))
            .max()
            .unwrap_or(0)
            + 1;
        for rel in releases {
            let tag = rel
                .get("tag")
                .or_else(|| rel.get("tag_name"))
                .and_then(|v| v.as_str())
                .unwrap_or("v0.0.0");
            let title = rel
                .get("title")
                .or_else(|| rel.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or(tag);
            let notes = rel
                .get("notes")
                .or_else(|| rel.get("body"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let draft = rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false);
            let prerelease = rel
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let author = rel
                .get("author")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    rel.get("author")
                        .and_then(|a| a.get("login"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("migrated");
            target_rels.push(serde_json::json!({
                "id": next_rel,
                "tag": tag,
                "title": title,
                "notes": notes,
                "draft": draft,
                "prerelease": prerelease,
                "author": author,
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
            .ok_or_else(|| CliError::Msg("forge store root must be a JSON object".into()))?
            .entry("wiki_pages")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| {
                CliError::Msg("forge store `wiki_pages` field must be a JSON array".into())
            })?;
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
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&payload)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = fs::rename(&tmp, &store_path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    println!(
        "migrated into {}: issues={imported_issues}, releases={imported_releases}, wiki_pages={imported_wiki}, pull_requests={imported_prs}",
        Path::new(&git_dir).display()
    );
    Ok(())
}

struct MigrateStoreLock {
    lock_path: PathBuf,
}

impl Drop for MigrateStoreLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn is_migrate_lock_dead_pid(lock_path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(lock_path) else {
        return false;
    };
    let Some(pid) = text
        .trim()
        .strip_prefix("pid=")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&p| p > 0)
    else {
        return false;
    };
    if pid == std::process::id() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if Path::new("/proc/self").exists() {
            return !Path::new(&format!("/proc/{pid}")).exists();
        }
    }
    false
}

fn acquire_migrate_store_lock(forge_dir: &Path) -> CliResult<MigrateStoreLock> {
    use std::io::Write as _;
    fs::create_dir_all(forge_dir)?;
    let lock_path = forge_dir.join("store.json.lock");
    let stale_after = std::time::Duration::from_secs(30);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut backoff_ms = 2u64;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut f) => {
                let payload = format!("pid={}\n", std::process::id());
                let _ = f.write_all(payload.as_bytes());
                drop(f);
                return Ok(MigrateStoreLock { lock_path });
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    || (cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied) =>
            {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    let stale = is_migrate_lock_dead_pid(&lock_path)
                        || fs::metadata(&lock_path)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|mt| mt.elapsed().ok())
                            .is_some_and(|age| age >= stale_after);
                    if stale {
                        let _ = fs::remove_file(&lock_path);
                        continue;
                    }
                }
                if std::time::Instant::now() >= deadline {
                    return Err(CliError::Msg(format!(
                        "timed out waiting for forge store lock {}",
                        lock_path.display()
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(20);
            }
            Err(e) => return Err(e.into()),
        }
    }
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

    #[test]
    fn migrate_refuses_corrupt_store_and_releases_lockfile() {
        static TEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "arks-migrate-hardening-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let repo_dir = root.join("repo");
        let git_dir = repo_dir.join(".git");
        let forge_dir = git_dir.join("arks-forge");
        fs::create_dir_all(&forge_dir).unwrap();
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();

        let export_path = root.join("export.json");
        fs::write(
            &export_path,
            br#"{"issues":[{"title":"Migrated issue","body":"details"}]}"#,
        )
        .unwrap();

        // 1. Corrupt existing store.json must fail closed and preserve original bytes.
        let store_path = forge_dir.join("store.json");
        let corrupt = b"{not-valid-json";
        fs::write(&store_path, corrupt).unwrap();
        let args = vec![
            "--from".into(),
            export_path.to_string_lossy().into_owned(),
            "--to".into(),
            repo_dir.to_string_lossy().into_owned(),
        ];
        let err = cmd_migrate(&args).unwrap_err();
        assert!(
            err.to_string().contains("corrupted forge store"),
            "unexpected error for corrupted store.json: {err}"
        );
        assert_eq!(fs::read(&store_path).unwrap(), corrupt);
        assert!(
            !forge_dir.join("store.json.lock").exists(),
            "lockfile must be released on fail-closed error"
        );

        // 2. Non-object JSON store must also fail closed.
        fs::write(&store_path, b"[1,2,3]").unwrap();
        let err2 = cmd_migrate(&args).unwrap_err();
        assert!(
            err2.to_string().contains("non-object forge store"),
            "unexpected error for non-object store.json: {err2}"
        );
        assert_eq!(fs::read(&store_path).unwrap(), b"[1,2,3]");

        // 3. Valid store + dead-PID lockfile (on Linux) succeeds and releases lockfile.
        fs::remove_file(&store_path).unwrap();
        #[cfg(target_os = "linux")]
        fs::write(forge_dir.join("store.json.lock"), b"pid=999999999\n").unwrap();
        cmd_migrate(&args).expect("valid migrate should succeed");
        assert!(
            !forge_dir.join("store.json.lock").exists(),
            "lockfile must be removed after successful migrate"
        );
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&store_path).unwrap()).unwrap();
        assert_eq!(saved["issues"].as_array().unwrap().len(), 1);
        assert_eq!(saved["issues"][0]["title"], "Migrated issue");

        let _ = fs::remove_dir_all(&root);
    }
}
