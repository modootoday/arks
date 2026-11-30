//! Sync Git hook runner (M15 Fs-1).
//!
//! Cite: <https://git-scm.com/docs/githooks>
//! Sync hooks only — no async / out-of-band scheduler (no L3).

use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_config::{ConfigScope, ConfigSet};
use arks_repo::Repository;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Resolve the active Git hooks directory (`core.hooksPath` first, then `$GIT_COMMON_DIR/hooks`).
///
/// Cite: <https://git-scm.com/docs/githooks>, <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corehooksPath>.
pub(crate) fn resolve_hooks_dir(repo: &Repository) -> PathBuf {
    let mut cfg = ConfigSet::load(Some(repo.common_dir()));
    if repo.git_dir() != repo.common_dir() {
        let wt_cfg = repo.git_dir().join("config.worktree");
        if wt_cfg.is_file() {
            let _ = cfg.add_file(&wt_cfg, ConfigScope::Local);
        }
    }
    if let Some(raw) = cfg.get("core.hookspath") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let expanded = expand_tilde_path(trimmed);
            if expanded.is_absolute() {
                return expanded;
            }
            if let Ok(wt) = work_tree(repo) {
                return wt.join(expanded);
            }
            return repo.common_dir().join(expanded);
        }
    }
    repo.common_dir().join("hooks")
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        if let Some(h) = home {
            if raw == "~" {
                return h;
            }
            return h.join(&raw[2..]);
        }
    }
    PathBuf::from(raw)
}

fn executable_hook_path(repo: &Repository, name: &str) -> CliResult<Option<PathBuf>> {
    let hooks_dir = resolve_hooks_dir(repo);
    if !hooks_dir.is_dir() {
        return Ok(None);
    }
    let path = hooks_dir.join(name);
    if !path.is_file() {
        return Ok(None);
    }
    // Ignore installer samples (not executable product hooks).
    if path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.ends_with(".sample"))
    {
        return Ok(None);
    }
    let meta = fs::metadata(&path).map_err(|e| CliError::Msg(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Ok(None);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
    }
    Ok(Some(path))
}

/// Returns true if an executable sync hook `name` exists in the resolved hooks directory.
pub(crate) fn has_executable_hook(repo: &Repository, name: &str) -> bool {
    executable_hook_path(repo, name).ok().flatten().is_some()
}

/// Run one named sync hook with positional arguments and optional stdin unless `no_verify`.
pub(crate) fn run_sync_hook_with_args(
    repo: &Repository,
    no_verify: bool,
    name: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> CliResult<()> {
    if no_verify {
        return Ok(());
    }
    let Some(path) = executable_hook_path(repo, name)? else {
        return Ok(());
    };
    let work = work_tree(repo).ok();
    exec_hook_file(repo, work.as_deref(), &path, name, args, stdin)
}

fn exec_hook_file(
    repo: &Repository,
    work: Option<&Path>,
    path: &Path,
    name: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> CliResult<()> {
    // Unix: execute hook path. Windows host advisory: prefer bash (Git for
    // Windows) so #!/bin/sh hooks match clean-room Linux behavior.
    let mut cmd = {
        #[cfg(windows)]
        {
            let mut c = Command::new("bash");
            c.arg(path);
            c
        }
        #[cfg(not(windows))]
        {
            Command::new(path)
        }
    };
    cmd.args(args);
    cmd.env("GIT_DIR", repo.git_dir());
    if let Some(wt) = work {
        cmd.current_dir(wt);
        cmd.env("GIT_WORK_TREE", wt);
    }
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    let mut child = cmd
        .spawn()
        .map_err(|e| CliError::Msg(format!("hook {name}: {e}")))?;
    if let Some(bytes) = stdin {
        if let Some(mut hin) = child.stdin.take() {
            hin.write_all(bytes)
                .map_err(|e| CliError::Msg(format!("hook {name} stdin: {e}")))?;
        }
    }
    let status = child
        .wait()
        .map_err(|e| CliError::Msg(format!("hook {name}: {e}")))?;
    if !status.success() {
        return Err(CliError::Msg(format!(
            "hook {name} failed with {}",
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into())
        )));
    }
    Ok(())
}

/// Run named sync hooks from the resolved hooks directory (`core.hooksPath` or
/// `$GIT_COMMON_DIR/hooks`) unless `no_verify`.
///
/// `.sample` files are ignored (stock Git install samples). Non-zero hook
/// exit aborts the porcelain command (Git semantics).
pub(crate) fn run_sync_hooks(
    repo: &Repository,
    no_verify: bool,
    names: &[&str],
    stdin: Option<&[u8]>,
) -> CliResult<()> {
    if no_verify {
        return Ok(());
    }
    for name in names {
        run_sync_hook_with_args(repo, false, name, &[], stdin)?;
    }
    Ok(())
}
