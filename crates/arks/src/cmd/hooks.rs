//! Sync Git hook runner (M15 Fs-1).
//!
//! Cite: <https://git-scm.com/docs/githooks>
//! Sync hooks only — no async / out-of-band scheduler (no L3).

use crate::cmd::hook_env::HookPlace;
use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_config::{ConfigScope, ConfigSet};
use arks_repo::Repository;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_HOOK_NONCE: AtomicU64 = AtomicU64::new(1);

/// Return `false` if repo-local Git config disables hooks via `arks.hooks = off|false|none`.
pub(crate) fn hooks_enabled_in_config(repo: &Repository) -> bool {
    let cfg = ConfigSet::load(Some(repo.common_dir()));
    if let Some(mode) = cfg.get("arks.hooks") {
        let m = mode.trim();
        if m.eq_ignore_ascii_case("off")
            || m.eq_ignore_ascii_case("false")
            || m.eq_ignore_ascii_case("none")
        {
            return false;
        }
    }
    true
}

/// RAII guard for temporary hook index files (`GIT_INDEX_FILE`), removing both
/// the temp index and any stray `.lock` file when dropped.
pub(crate) struct TempIndexGuard {
    path: PathBuf,
}

impl TempIndexGuard {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let mut lock = self.path.as_os_str().to_os_string();
        lock.push(".lock");
        let _ = fs::remove_file(PathBuf::from(lock));
    }
}

struct TempMsgFileGuard {
    path: PathBuf,
}

impl Drop for TempMsgFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

const HOOK_INDEX_PREFIX: &str = "arks-hook-index-";
/// Age after which a leftover hook index is removed when the host gives no
/// way to tell whether its owning process is still running.
const HOOK_INDEX_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Remove hook index files left behind by a process that died while a hook
/// ran (SIGKILL, OOM, host restart), so each crash does not leave a file the
/// size of the index forever (#980).
///
/// A file is removed when its owning process is gone. Where that cannot be
/// decided (no `/proc` on this Unix), only files older than a day are removed,
/// so a hook that is still running never loses its index.
pub(crate) fn sweep_stale_hook_indexes(git_dir: &Path) -> usize {
    let liveness_known = cfg!(windows) || Path::new("/proc/self").exists();
    let own_pid = std::process::id();
    let Ok(entries) = fs::read_dir(git_dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name
            .to_str()
            .and_then(|n| n.strip_prefix(HOOK_INDEX_PREFIX))
        else {
            continue;
        };
        let Some(pid) = rest.split('-').next().and_then(|p| p.parse::<u32>().ok()) else {
            continue;
        };
        if pid == own_pid {
            continue;
        }
        let stale = if liveness_known {
            !crate::cmd::lock::pid_is_alive(pid)
        } else {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > HOOK_INDEX_MAX_AGE)
        };
        if stale && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Build a temporary Git index file under `repo.git_dir()` holding `tree_oid`
/// for hook inspection (`GIT_INDEX_FILE`), removed automatically on drop.
pub(crate) fn build_temp_index_for_tree(
    repo: &Repository,
    wt: Option<&Path>,
    tree_oid: &arks_oid::Oid,
) -> CliResult<TempIndexGuard> {
    sweep_stale_hook_indexes(repo.git_dir());
    let nonce = TEMP_HOOK_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp_path = repo
        .git_dir()
        .join(format!("{HOOK_INDEX_PREFIX}{}-{nonce}", std::process::id()));
    let guard = TempIndexGuard {
        path: tmp_path.clone(),
    };
    crate::cmd::kinetic::colocated::sync_index_to_tree_oid_at(repo, wt, &tmp_path, tree_oid, None)?;
    Ok(guard)
}

/// Resolve the active Git hooks directory (`core.hooksPath` first, then `$GIT_COMMON_DIR/hooks`).
///
/// Cite: <https://git-scm.com/docs/githooks>, <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corehooksPath>.
pub(crate) fn resolve_hooks_dir(repo: &Repository) -> PathBuf {
    let cfg = ConfigSet::load(Some(repo.common_dir()));
    let env_or_cmd = cfg
        .entries()
        .iter()
        .rev()
        .find(|e| {
            e.key == "core.hookspath" && matches!(e.scope, ConfigScope::Env | ConfigScope::Command)
        })
        .map(|e| e.value.clone().unwrap_or_else(|| "true".into()));
    let wt_val = if env_or_cmd.is_none() {
        let wt_cfg_path = repo.git_dir().join("config.worktree");
        if wt_cfg_path.is_file() {
            let mut wt_cfg = ConfigSet::new();
            let _ = wt_cfg.add_file_with_git_dir(
                &wt_cfg_path,
                ConfigScope::Local,
                Some(repo.common_dir()),
            );
            wt_cfg.get("core.hookspath")
        } else {
            None
        }
    } else {
        None
    };
    if let Some(raw) = env_or_cmd.or(wt_val).or_else(|| cfg.get("core.hookspath")) {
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

pub(crate) fn executable_hook_path(repo: &Repository, name: &str) -> CliResult<Option<PathBuf>> {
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
    run_sync_hook_with_env(repo, no_verify, name, args, stdin, &[])
}

/// Run one named sync hook with positional arguments, optional stdin, and extra env vars unless `no_verify`.
pub(crate) fn run_sync_hook_with_env(
    repo: &Repository,
    no_verify: bool,
    name: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
    extra_envs: &[(&str, &OsStr)],
) -> CliResult<()> {
    if no_verify {
        return Ok(());
    }
    let Some(path) = executable_hook_path(repo, name)? else {
        return Ok(());
    };
    exec_hook_file(repo, &path, name, args, stdin, extra_envs)
}

pub(crate) use arks_remote::win_shell::{apply_windows_shell_path, shell_path_arg};

/// The shell for a command line that a setting, an option or a file names: an editor, a merge
/// driver, `rebase --exec`. It works in the repository that the options name.
pub(crate) fn shell_command() -> Command {
    arks_index::forget_seen_indexes();
    let mut shell = arks_remote::win_shell::shell_command();
    crate::util::export_named_repository(&mut shell);
    shell
}

#[cfg(windows)]
pub(crate) use arks_remote::win_shell::{normalize_shell_path, resolve_windows_program};

pub(crate) fn hook_command(path: &Path) -> Command {
    // What the hook does to the index belongs to this command.
    arks_index::forget_seen_indexes();
    #[cfg(windows)]
    let mut c = {
        let mut c = shell_command();
        c.arg(normalize_shell_path(path));
        c
    };
    #[cfg(not(windows))]
    let mut c = Command::new(path);
    crate::util::apply_global_child_env(&mut c);
    super::pathspec_args::export_options(&mut c);
    c
}

/// `path` as a hook finds it in its environment. Stock Git, which hooks commonly
/// call, rejects Windows verbatim (`\\?\`) paths.
pub(crate) fn hook_env_path(path: &Path) -> OsString {
    #[cfg(windows)]
    {
        normalize_shell_path(path).into()
    }
    #[cfg(not(windows))]
    {
        path.into()
    }
}

/// Run the hook in `path`. When it refuses, it has said why itself, and git adds nothing. For
/// a lane (`extra_envs`) the message names the hook.
fn exec_hook_file(
    repo: &Repository,
    path: &Path,
    name: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
    extra_envs: &[(&str, &OsStr)],
) -> CliResult<()> {
    match hook_status(
        &HookPlace::of(repo),
        repo,
        path,
        name,
        args,
        stdin,
        extra_envs,
    )? {
        0 => Ok(()),
        code if !extra_envs.is_empty() => {
            Err(CliError::Msg(format!("hook {name} failed with {code}")))
        }
        _ => Err(CliError::silent(1)),
    }
}

/// The exit status of the hook in `path`; one that a signal ends has 128 and the signal.
fn hook_status(
    place: &HookPlace,
    repo: &Repository,
    path: &Path,
    name: &str,
    args: &[&str],
    stdin: Option<&[u8]>,
    extra_envs: &[(&str, &OsStr)],
) -> CliResult<i32> {
    // Unix: execute hook path directly. Windows host advisory: prefer Git for
    // Windows `sh.exe` (with Git `usr/bin` and `bin` on `PATH`) rather than
    // `bash` so we never hit the Windows System32 WSL `bash.exe` stub when
    // running `#!/bin/sh` hooks.
    let start = |mut cmd: Command| {
        cmd.args(args);
        place.apply(&mut cmd, name);
        cmd.envs(extra_envs.iter().copied());
        let mut active_slugs: std::collections::BTreeSet<String> =
            arks_kinetic::active_lock_slugs().into_iter().collect();
        if let Ok(inherited) = std::env::var("ARKS_ACTIVE_LOCKS") {
            for tok in inherited
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                active_slugs.insert(tok.to_string());
            }
        }
        if !active_slugs.is_empty() {
            let joined = active_slugs.into_iter().collect::<Vec<_>>().join(",");
            cmd.env("ARKS_ACTIVE_LOCKS", joined);
        }
        cmd.stdin(match stdin {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        });
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());
        cmd.spawn()
    };
    let shown = place.shown(repo, path);
    let mut child = match start(hook_command(path)) {
        // Without a `#!` line it is for the shell.
        Err(e) if cfg!(unix) && e.raw_os_error() == Some(NO_EXEC) => start(through_shell(path)),
        started => started,
    }
    .map_err(|e| {
        let why = super::mail::plain_io(&e);
        eprintln!("fatal: cannot exec '{shown}': {why}");
        CliError::silent(1)
    })?;
    if let Some(bytes) = stdin
        && let Some(mut hin) = child.stdin.take()
    {
        match hin.write_all(bytes) {
            // The hook does not have to read it.
            Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
                return Err(CliError::Msg(format!("hook {name} stdin: {e}")));
            }
            _ => {}
        }
    }
    let status = child
        .wait()
        .map_err(|e| CliError::Msg(format!("hook {name}: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // Those that a user or a closed pipe sends are not reported.
        if let Some(signal) = status.signal().filter(|n| ![2, 3, 13].contains(n)) {
            eprintln!("error: {shown} died of signal {signal}");
        }
    }
    Ok(super::bridge::proc::code_of(&status))
}

/// `ENOEXEC`: the file is no program and has no `#!` line.
const NO_EXEC: i32 = 8;

fn through_shell(path: &Path) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg(path);
    crate::util::apply_global_child_env(&mut cmd);
    super::pathspec_args::export_options(&mut cmd);
    cmd
}

/// Run the hook `name` and give its exit status; 0 when there is none.
pub(crate) fn status_of_hook(repo: &Repository, name: &str, args: &[&str]) -> CliResult<i32> {
    match executable_hook_path(repo, name)? {
        Some(path) => {
            let place = HookPlace::of(repo);
            hook_status(&place, repo, &path, name, args, None, &[])
        }
        None => Ok(0),
    }
}

/// [`status_of_hook`] for a hook that starts at `place`.
pub(crate) fn status_of_hook_at(
    place: &HookPlace,
    caller: &Repository,
    repo: &Repository,
    name: &str,
    args: &[&str],
) -> CliResult<i32> {
    match executable_hook_path(caller, name)? {
        Some(path) => hook_status(place, repo, &path, name, args, None, &[]),
        None => Ok(0),
    }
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
    let arg_str = format_hook_arg_path(repo, &msg_path);
    exec_hook_file(
        repo,
        &hook_path,
        "commit-msg",
        &[arg_str.as_str()],
        None,
        &[],
    )?;
    if let Ok(updated) = fs::read_to_string(&msg_path) {
        *message = updated;
    }
    Ok(())
}

/// `post-rewrite <command>` with one `<old> <new>` line per rewritten
/// commit on stdin. Runs after the fact and cannot change the outcome
/// (githooks(5)).
pub(crate) fn run_post_rewrite_best_effort(
    repo: &Repository,
    command: &str,
    pairs: &[(arks_oid::Oid, arks_oid::Oid)],
) {
    if pairs.is_empty() {
        return;
    }
    let stdin: String = pairs
        .iter()
        .map(|(old, new)| format!("{} {}\n", old.to_hex(), new.to_hex()))
        .collect();
    let _ = run_sync_hook_with_args(
        repo,
        false,
        "post-rewrite",
        &[command],
        Some(stdin.as_bytes()),
    );
}

/// `post-checkout <old> <new> 1` after a command moved `HEAD` to another
/// commit as a branch checkout. Cannot change the outcome.
pub(crate) fn run_post_checkout_best_effort(
    repo: &Repository,
    old: &arks_oid::Oid,
    new: &arks_oid::Oid,
) {
    let _ = run_sync_hook_with_args(
        repo,
        false,
        "post-checkout",
        &[old.to_hex().as_str(), new.to_hex().as_str(), "1"],
        None,
    );
}

/// A file of the repository as a hook gets it for an argument.
pub(crate) fn format_hook_arg_path(repo: &Repository, path: &Path) -> String {
    HookPlace::of(repo).shown(repo, path)
}

/// Run `prepare-commit-msg <file> <source> [sha]` with extra env vars and read back edits on success.
pub(crate) fn run_prepare_commit_msg_hook_with_env(
    repo: &Repository,
    no_verify: bool,
    message: &mut String,
    source: &str,
    sha: Option<&str>,
    extra_envs: &[(&str, &OsStr)],
) -> CliResult<()> {
    if no_verify {
        return Ok(());
    }
    let Some(hook_path) = executable_hook_path(repo, "prepare-commit-msg")? else {
        return Ok(());
    };
    // A command of git gives the hook the usual file; the lanes run side by side.
    let (msg_path, _guard) = if extra_envs.is_empty() {
        (repo.git_dir().join("COMMIT_EDITMSG"), None)
    } else {
        let nonce = TEMP_HOOK_NONCE.fetch_add(1, Ordering::Relaxed);
        let path = repo.git_dir().join(format!(
            "KINETIC_COMMIT_EDITMSG_{}_{nonce}",
            std::process::id()
        ));
        (path.clone(), Some(TempMsgFileGuard { path }))
    };
    fs::write(&msg_path, message.as_bytes()).map_err(|e| CliError::Msg(e.to_string()))?;
    let arg_str = format_hook_arg_path(repo, &msg_path);
    // Without a source (a plain `commit` that opens the editor) Git passes
    // the message file only.
    let mut hook_args = vec![arg_str.as_str()];
    if !source.is_empty() {
        hook_args.push(source);
        if let Some(s) = sha {
            hook_args.push(s);
        }
    }
    exec_hook_file(
        repo,
        &hook_path,
        "prepare-commit-msg",
        &hook_args,
        None,
        extra_envs,
    )?;
    if let Ok(updated) = fs::read_to_string(&msg_path) {
        *message = updated;
    }
    Ok(())
}

/// Run `commit-msg <file>` using an isolated temp message file and extra env vars, reading back edits on success.
pub(crate) fn run_commit_msg_hook_with_env(
    repo: &Repository,
    no_verify: bool,
    message: &mut String,
    extra_envs: &[(&str, &OsStr)],
) -> CliResult<()> {
    if no_verify {
        return Ok(());
    }
    let Some(hook_path) = executable_hook_path(repo, "commit-msg")? else {
        return Ok(());
    };
    let nonce = TEMP_HOOK_NONCE.fetch_add(1, Ordering::Relaxed);
    let msg_path = repo.git_dir().join(format!(
        "KINETIC_COMMIT_EDITMSG_{}_{nonce}",
        std::process::id()
    ));
    let _guard = TempMsgFileGuard {
        path: msg_path.clone(),
    };
    fs::write(&msg_path, message.as_bytes()).map_err(|e| CliError::Msg(e.to_string()))?;
    let arg_str = format_hook_arg_path(repo, &msg_path);
    exec_hook_file(
        repo,
        &hook_path,
        "commit-msg",
        &[arg_str.as_str()],
        None,
        extra_envs,
    )?;
    if let Ok(updated) = fs::read_to_string(&msg_path) {
        *message = updated;
    }
    Ok(())
}

/// Run `post-commit` best-effort per `githooks(5)` (exit code does not abort already-created commit).
pub(crate) fn run_post_commit_hook_best_effort(
    repo: &Repository,
    no_verify: bool,
    extra_envs: &[(&str, &OsStr)],
) {
    if no_verify {
        return;
    }
    let _ = run_sync_hook_with_env(repo, false, "post-commit", &[], None, extra_envs);
}
