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

#[cfg(windows)]
fn resolve_windows_sh() -> PathBuf {
    for env_key in ["PROGRAMFILES", "PROGRAMFILES(X86)"] {
        if let Some(root) = std::env::var_os(env_key) {
            let base = PathBuf::from(root).join("Git");
            for rel in ["bin/sh.exe", "usr/bin/sh.exe"] {
                let cand = base.join(rel);
                if cand.is_file() {
                    return cand;
                }
            }
        }
    }
    PathBuf::from("sh")
}

#[cfg(windows)]
fn normalize_shell_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('\\', "/")
}

fn exec_hook_file(
    repo: &Repository,
    work: Option<&Path>,
    path: &Path,
    name: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> CliResult<()> {
    // Unix: execute hook path directly. Windows host advisory: prefer Git for
    // Windows `sh.exe` (or `sh` on PATH) rather than `bash` so we never hit
    // the Windows System32 WSL `bash.exe` stub when running `#!/bin/sh` hooks.
    let mut cmd = {
        #[cfg(windows)]
        {
            let mut c = Command::new(resolve_windows_sh());
            c.arg(normalize_shell_path(path));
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
    if let Some(bytes) = stdin
        && let Some(mut hin) = child.stdin.take()
    {
        hin.write_all(bytes)
            .map_err(|e| CliError::Msg(format!("hook {name} stdin: {e}")))?;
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

/// Run the `commit-msg` hook per `githooks(5)`: write `message` to
/// `<git_dir>/COMMIT_EDITMSG`, invoke `commit-msg <file>`, and read back any
/// edits made by the hook on success.
///
/// Cite: <https://git-scm.com/docs/githooks#_commit_msg>.
pub(crate) fn run_commit_msg_hook(
    repo: &Repository,
    no_verify: bool,
    message: &mut String,
) -> CliResult<()> {
    if no_verify {
        return Ok(());
    }
    let Some(hook_path) = executable_hook_path(repo, "commit-msg")? else {
        return Ok(());
    };
    let msg_path = repo.git_dir().join("COMMIT_EDITMSG");
    fs::write(&msg_path, message.as_bytes()).map_err(|e| CliError::Msg(e.to_string()))?;
    let work = work_tree(repo).ok();
    let arg_path = match &work {
        Some(wt) => msg_path
            .strip_prefix(wt)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| msg_path.clone()),
        None => msg_path.clone(),
    };
    let arg_str = {
        #[cfg(windows)]
        {
            normalize_shell_path(&arg_path)
        }
        #[cfg(not(windows))]
        {
            arg_path.to_string_lossy().into_owned()
        }
    };
    exec_hook_file(
        repo,
        work.as_deref(),
        &hook_path,
        "commit-msg",
        &[arg_str.as_str()],
        None,
    )?;
    if let Ok(updated) = fs::read_to_string(&msg_path) {
        *message = updated;
    }
    Ok(())
}
