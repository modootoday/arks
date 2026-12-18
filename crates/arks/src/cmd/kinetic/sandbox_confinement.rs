//! OS-level sandbox confinement for `arks sandbox eval`:
//! - Linux: `bwrap` (mount/PID/IPC/UTS/network namespaces) with `.git` / `$GIT_COMMON_DIR`
//!   read-only protection and secret dotdir masking; Landlock ABI v1–v3 + `PR_SET_NO_NEW_PRIVS`
//!   fallback when `bwrap` is unavailable.
//! - macOS: `sandbox-exec` Seatbelt profile.
//! - Universal: secret environment scrubbing, bounded wall-clock timeout with pipe draining,
//!   and `RLIMIT_CORE=0` / optional `RLIMIT_AS` on Unix.

use crate::error::{CliError, CliResult};
use arks_kinetic::ConfinementAttestation;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::OnceLock;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt as _;

#[cfg(any(target_os = "linux", target_os = "macos"))]
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
static BWRAP_AVAILABLE: OnceLock<bool> = OnceLock::new();

#[cfg(target_os = "macos")]
static SANDBOX_EXEC_AVAILABLE: OnceLock<bool> = OnceLock::new();

pub const DEFAULT_EVAL_TIMEOUT_SECS: u64 = 300;
const TIMEOUT_EXIT_CODE: i32 = 124;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfinementMode {
    Auto,
    Strict,
    None,
}

impl ConfinementMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Strict => "strict",
            Self::None => "none",
        }
    }

    pub fn parse(raw: &str) -> CliResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "strict" => Ok(Self::Strict),
            "none" => Ok(Self::None),
            other => Err(CliError::Usage(format!(
                "invalid `--confinement` value `{other}` (expected `auto`, `strict`, or `none`)"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ConfinementOptions {
    pub mode: ConfinementMode,
    pub allow_network: bool,
    pub pass_env: BTreeSet<String>,
    pub timeout_secs: u64,
    pub max_memory_mb: Option<u64>,
    pub sandbox_id: String,
    pub run_dir: PathBuf,
    pub common_dir: PathBuf,
    pub git_dir: PathBuf,
    pub extra_rw_dirs: Vec<PathBuf>,
    pub extra_ro_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ConfinementExecResult {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub confinement: ConfinementAttestation,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct PrivateTempDir(PathBuf);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl PrivateTempDir {
    fn create() -> CliResult<Self> {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("arks-sbx-tmp-{}-{seq}", std::process::id()));
        fs::create_dir_all(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
        }
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "GITHUB_TOKEN"
            | "GH_TOKEN"
            | "GITHUB_PAT"
            | "GITLAB_TOKEN"
            | "NPM_TOKEN"
            | "CARGO_REGISTRY_TOKEN"
            | "ARKS_LEASE_TOKEN"
            | "OPENAI_API_KEY"
            | "ANTHROPIC_API_KEY"
            | "GEMINI_API_KEY"
            | "GOOGLE_API_KEY"
            | "CLAUDE_CODE_OAUTH_TOKEN"
            | "SSH_AUTH_SOCK"
            | "SSH_AGENT_PID"
            | "GPG_AGENT_INFO"
            | "DOCKER_AUTH_CONFIG"
            | "AWS_ACCESS_KEY_ID"
            | "AWS_SECRET_ACCESS_KEY"
            | "AWS_SESSION_TOKEN"
            | "AWS_SECURITY_TOKEN"
            | "AZURE_CLIENT_SECRET"
            | "GCP_SERVICE_ACCOUNT_KEY"
            | "CLOUDFLARE_API_TOKEN"
            | "DATABASE_URL"
            | "REDIS_URL"
            | "STRIPE_SECRET_KEY"
    ) {
        return true;
    }
    const SENSITIVE_SUFFIXES: &[&str] = &[
        "_SECRET",
        "_SECRET_KEY",
        "_API_KEY",
        "_ACCESS_TOKEN",
        "_AUTH_TOKEN",
        "_PRIVATE_KEY",
        "_PASSWORD",
        "_PASSWD",
        "_CREDENTIAL",
        "_CREDENTIALS",
    ];
    if SENSITIVE_SUFFIXES.iter().any(|s| upper.ends_with(s)) {
        return true;
    }
    const SENSITIVE_PREFIXES: &[&str] = &["AWS_SECRET", "AWS_SESSION", "ARKS_SECRET", "ARKS_TOKEN"];
    SENSITIVE_PREFIXES.iter().any(|p| upper.starts_with(p))
}

pub fn build_scrubbed_env_from<I>(
    vars: I,
    opts: &ConfinementOptions,
    confined_flag: bool,
    private_tmp: Option<&Path>,
) -> (Vec<(OsString, OsString)>, usize)
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let scrub_enabled = opts.mode != ConfinementMode::None;
    let mut scrubbed_count = 0usize;
    let mut out = Vec::new();
    for (k, v) in vars {
        let key_str = k.to_string_lossy();
        if matches!(
            key_str.as_ref(),
            "GIT_CONFIG_NOSYSTEM" | "ARKS_SANDBOX_ID" | "ARKS_SANDBOX_CONFINED"
        ) {
            continue;
        }
        if private_tmp.is_some() && matches!(key_str.as_ref(), "TMPDIR" | "TEMP" | "TMP") {
            continue;
        }
        if scrub_enabled
            && is_sensitive_env_key(&key_str)
            && !opts.pass_env.contains(key_str.as_ref())
        {
            scrubbed_count += 1;
            continue;
        }
        out.push((k, v));
    }
    out.push((OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")));
    out.push((
        OsString::from("ARKS_SANDBOX_ID"),
        OsString::from(&opts.sandbox_id),
    ));
    out.push((
        OsString::from("ARKS_SANDBOX_CONFINED"),
        OsString::from(if confined_flag { "1" } else { "0" }),
    ));
    if let Some(tmp) = private_tmp {
        for var in ["TMPDIR", "TEMP", "TMP"] {
            out.push((OsString::from(var), tmp.as_os_str().to_os_string()));
        }
    }
    (out, scrubbed_count)
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn is_protected_git_subpath(candidate: &Path, canon_common: &Path, canon_git: &Path) -> bool {
    let protected_subdirs = ["refs", "objects", "hooks", "info", "logs", "worktrees"];
    let protected_files = ["config", "HEAD", "index", "packed-refs"];
    for root in [canon_common, canon_git] {
        if let Ok(rel) = candidate.strip_prefix(root) {
            let first = rel
                .components()
                .next()
                .and_then(|c| c.as_os_str().to_str())
                .unwrap_or("");
            if rel.as_os_str().is_empty()
                || protected_subdirs.contains(&first)
                || protected_files.contains(&first)
            {
                return true;
            }
        }
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn build_bwrap_args(
    cmd_vec: &[String],
    opts: &ConfinementOptions,
    home_dir: Option<&Path>,
) -> Vec<OsString> {
    let canon_run = canonical_or_self(&opts.run_dir);
    let canon_common = canonical_or_self(&opts.common_dir);
    let canon_git = canonical_or_self(&opts.git_dir);

    let mut args: Vec<OsString> = Vec::new();
    let push_pair = |a: &mut Vec<OsString>, flag: &str, p1: &Path, p2: &Path| {
        a.push(OsString::from(flag));
        a.push(p1.as_os_str().to_os_string());
        a.push(p2.as_os_str().to_os_string());
    };

    args.extend(["--ro-bind", "/", "/"].into_iter().map(OsString::from));
    args.extend(["--dev", "/dev"].into_iter().map(OsString::from));
    args.extend(["--proc", "/proc"].into_iter().map(OsString::from));
    args.extend(["--tmpfs", "/tmp"].into_iter().map(OsString::from));

    // Bind sandbox working directory RW inside the namespace.
    push_pair(&mut args, "--bind", &canon_run, &canon_run);

    // Explicitly enforce read-only protection over `.git` / `$GIT_COMMON_DIR` AFTER `--bind run_dir`
    // so colocated checkouts inside `run_dir` cannot mutate repository history or hooks.
    push_pair(&mut args, "--ro-bind", &canon_common, &canon_common);
    if canon_git != canon_common {
        push_pair(&mut args, "--ro-bind", &canon_git, &canon_git);
    }
    let dotgit_in_run = canon_run.join(".git");
    if dotgit_in_run.exists() {
        push_pair(&mut args, "--ro-bind", &dotgit_in_run, &dotgit_in_run);
    }

    for ro in &opts.extra_ro_dirs {
        let canon_ro = canonical_or_self(ro);
        if canon_ro.exists() {
            push_pair(&mut args, "--ro-bind", &canon_ro, &canon_ro);
        }
    }
    for rw in &opts.extra_rw_dirs {
        let canon_rw = canonical_or_self(rw);
        if canon_rw.exists() && !is_protected_git_subpath(&canon_rw, &canon_common, &canon_git) {
            push_pair(&mut args, "--bind", &canon_rw, &canon_rw);
        }
    }

    // Mask sensitive credential directories under `$HOME` with empty tmpfs mounts.
    if let Some(home) = home_dir {
        let canon_home = canonical_or_self(home);
        let cmd_path = Path::new(&cmd_vec[0]);
        let canon_cmd = if cmd_path.is_absolute() || cmd_vec[0].contains('/') {
            Some(canonical_or_self(cmd_path))
        } else {
            None
        };
        for rel in [".ssh", ".aws", ".gnupg", ".config/gh", ".kube", ".docker"] {
            let target = canon_home.join(rel);
            if !target.is_dir() {
                continue;
            }
            let conflicts_with_run = canon_run.starts_with(&target);
            let conflicts_with_cmd = canon_cmd.as_ref().is_some_and(|c| c.starts_with(&target));
            let conflicts_with_extra = opts
                .extra_rw_dirs
                .iter()
                .chain(opts.extra_ro_dirs.iter())
                .map(|p| canonical_or_self(p))
                .any(|p| p.starts_with(&target));
            if !conflicts_with_run && !conflicts_with_cmd && !conflicts_with_extra {
                args.push(OsString::from("--tmpfs"));
                args.push(target.into_os_string());
            }
        }
    }

    for flag in [
        "--unshare-ipc",
        "--unshare-pid",
        "--unshare-uts",
        "--die-with-parent",
        "--new-session",
    ] {
        args.push(OsString::from(flag));
    }
    if !opts.allow_network {
        args.push(OsString::from("--unshare-net"));
    }
    args.push(OsString::from("--chdir"));
    args.push(canon_run.into_os_string());
    args.push(OsString::from("--"));
    for part in cmd_vec {
        args.push(OsString::from(part));
    }
    args
}

#[cfg(target_os = "linux")]
fn probe_bwrap_supported() -> bool {
    *BWRAP_AVAILABLE.get_or_init(|| {
        Command::new("bwrap")
            .args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
                "--unshare-net",
                "--unshare-pid",
                "--die-with-parent",
                "--new-session",
                "--",
                "/bin/true",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

#[cfg(target_os = "macos")]
fn escape_sbpl_string(raw: &Path) -> String {
    let s = raw.to_string_lossy();
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[cfg(target_os = "macos")]
fn build_seatbelt_profile(opts: &ConfinementOptions, private_tmp: &Path) -> String {
    let canon_run = canonical_or_self(&opts.run_dir);
    let canon_common = canonical_or_self(&opts.common_dir);
    let canon_git = canonical_or_self(&opts.git_dir);
    let canon_tmp = canonical_or_self(private_tmp);

    let mut writable_rules = vec![
        format!("(subpath \"{}\")", escape_sbpl_string(&canon_run)),
        format!("(subpath \"{}\")", escape_sbpl_string(&canon_tmp)),
        "(literal \"/dev/null\")".to_string(),
        "(literal \"/dev/zero\")".to_string(),
        "(literal \"/dev/tty\")".to_string(),
    ];
    for rw in &opts.extra_rw_dirs {
        let canon_rw = canonical_or_self(rw);
        if canon_rw.exists() && !is_protected_git_subpath(&canon_rw, &canon_common, &canon_git) {
            writable_rules.push(format!("(subpath \"{}\")", escape_sbpl_string(&canon_rw)));
        }
    }

    let mut profile =
        String::from("(version 1)\n(allow default)\n(deny file-write* (subpath \"/\"))\n");
    profile.push_str(&format!(
        "(allow file-write* (require-all (require-any {}) (require-not (subpath \"{}\"))",
        writable_rules.join(" "),
        escape_sbpl_string(&canon_common),
    ));
    if canon_git != canon_common {
        profile.push_str(&format!(
            " (require-not (subpath \"{}\"))",
            escape_sbpl_string(&canon_git)
        ));
    }
    let dotgit = canon_run.join(".git");
    if dotgit.exists() {
        profile.push_str(&format!(
            " (require-not (subpath \"{}\"))",
            escape_sbpl_string(&dotgit)
        ));
    }
    profile.push_str("))\n");
    if !opts.allow_network {
        profile.push_str("(deny network*)\n");
    }
    profile
}

#[cfg(target_os = "macos")]
fn probe_sandbox_exec_supported() -> bool {
    *SANDBOX_EXEC_AVAILABLE.get_or_init(|| {
        Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

#[cfg(target_os = "linux")]
mod landlock_linux {
    use super::canonical_or_self;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
    const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
    pub(super) const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

    const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1;
    const LANDLOCK_RULE_PATH_BENEATH: libc::c_uint = 1;

    const ACCESS_EXECUTE: u64 = 1 << 0;
    const ACCESS_WRITE_FILE: u64 = 1 << 1;
    const ACCESS_READ_FILE: u64 = 1 << 2;
    const ACCESS_READ_DIR: u64 = 1 << 3;
    const ACCESS_ALL_V1: u64 = (1 << 13) - 1;
    const ACCESS_REFER: u64 = 1 << 13;
    const ACCESS_TRUNCATE: u64 = 1 << 14;

    #[repr(C)]
    struct LandlockRulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct LandlockPathBeneathAttr {
        allowed_access: u64,
        parent_fd: libc::c_int,
    }

    fn detect_abi_version() -> Option<i32> {
        // SAFETY: passing null attr with size 0 and `LANDLOCK_CREATE_RULESET_VERSION` queries kernel ABI version without side effects.
        let abi = unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                std::ptr::null::<LandlockRulesetAttr>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        if abi >= 1 { Some(abi as i32) } else { None }
    }

    fn add_path_rule(
        ruleset_fd: libc::c_int,
        path: &Path,
        full_access: u64,
        file_mask: u64,
    ) -> bool {
        let canon = canonical_or_self(path);
        let Ok(cpath) = CString::new(canon.as_os_str().as_bytes()) else {
            return false;
        };
        let is_dir = canon.is_dir();
        let allowed = if is_dir {
            full_access
        } else {
            full_access & file_mask
        };
        // SAFETY: `cpath` is valid NUL-terminated bytes; `fd` is closed before returning.
        let path_fd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if path_fd < 0 {
            return false;
        }
        let attr = LandlockPathBeneathAttr {
            allowed_access: allowed,
            parent_fd: path_fd,
        };
        // SAFETY: valid `ruleset_fd`, valid `LandlockPathBeneathAttr` pointer, flags=0.
        let rc = unsafe {
            libc::syscall(
                SYS_LANDLOCK_ADD_RULE,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &attr as *const LandlockPathBeneathAttr,
                0 as libc::c_uint,
            )
        };
        // SAFETY: closing our local `O_PATH` descriptor.
        unsafe { libc::close(path_fd) };
        rc == 0
    }

    pub(super) struct PreparedRuleset {
        pub(super) fd: libc::c_int,
    }

    impl Drop for PreparedRuleset {
        fn drop(&mut self) {
            if self.fd >= 0 {
                // SAFETY: `self.fd` is an open owned file descriptor created by `landlock_create_ruleset`.
                unsafe { libc::close(self.fd) };
                self.fd = -1;
            }
        }
    }

    pub(super) fn prepare_ruleset(
        run_dir: &Path,
        private_tmp: &Path,
        extra_rw: &[PathBufHolder],
    ) -> Option<PreparedRuleset> {
        let abi = detect_abi_version()?;
        let mut handled = ACCESS_ALL_V1;
        let mut file_mask = ACCESS_EXECUTE | ACCESS_WRITE_FILE | ACCESS_READ_FILE;
        if abi >= 2 {
            handled |= ACCESS_REFER;
        }
        if abi >= 3 {
            handled |= ACCESS_TRUNCATE;
            file_mask |= ACCESS_TRUNCATE;
        }
        let ro_dir_access = ACCESS_EXECUTE | ACCESS_READ_FILE | ACCESS_READ_DIR;
        let ruleset_attr = LandlockRulesetAttr {
            handled_access_fs: handled,
        };
        // SAFETY: valid `LandlockRulesetAttr` pointer with exact struct size and flags=0.
        let fd = unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                &ruleset_attr as *const LandlockRulesetAttr,
                std::mem::size_of::<LandlockRulesetAttr>(),
                0 as libc::c_uint,
            )
        };
        if fd < 0 {
            return None;
        }
        let ruleset = PreparedRuleset {
            fd: fd as libc::c_int,
        };

        if !add_path_rule(ruleset.fd, Path::new("/"), ro_dir_access, file_mask) {
            return None;
        }
        if !add_path_rule(ruleset.fd, run_dir, handled, file_mask) {
            return None;
        }
        if !add_path_rule(ruleset.fd, private_tmp, handled, file_mask) {
            return None;
        }
        let _ = add_path_rule(ruleset.fd, Path::new("/dev"), handled, file_mask);
        for extra in extra_rw {
            if extra.0.exists() {
                let _ = add_path_rule(ruleset.fd, &extra.0, handled, file_mask);
            }
        }
        Some(ruleset)
    }

    pub(super) struct PathBufHolder(pub(super) std::path::PathBuf);
}

#[cfg(unix)]
fn apply_unix_process_hardening(max_memory_mb: Option<u64>) {
    // SAFETY: async-signal-safe `setrlimit` setting `RLIMIT_CORE = 0` inside `pre_exec`.
    unsafe {
        let zero_core = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        libc::setrlimit(libc::RLIMIT_CORE, &zero_core);
        if let Some(mb) = max_memory_mb {
            let bytes = mb.saturating_mul(1024 * 1024) as libc::rlim_t;
            let as_lim = libc::rlimit {
                rlim_cur: bytes,
                rlim_max: bytes,
            };
            libc::setrlimit(libc::RLIMIT_AS, &as_lim);
        }
    }
    #[cfg(target_os = "linux")]
    // SAFETY: async-signal-safe `prctl(PR_SET_NO_NEW_PRIVS, 1, ...)` inside `pre_exec`.
    unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
    }
}

fn kill_child_process_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Ok(pgid) = libc::pid_t::try_from(child.id())
            && pgid > 0
        {
            // SAFETY: negative pid targets the isolated process group created via `process_group(0)`.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

fn spawn_and_wait_with_timeout(
    mut cmd: Command,
    timeout_secs: u64,
    confinement: ConfinementAttestation,
) -> CliResult<ConfinementExecResult> {
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child: Child = cmd
        .spawn()
        .map_err(|e| CliError::Msg(format!("failed to execute sandboxed command: {e}")))?;

    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CliError::Msg("missing piped stdout".into()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CliError::Msg("missing piped stderr".into()))?;

    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = if timeout_secs > 0 {
        Some(Instant::now() + Duration::from_secs(timeout_secs))
    } else {
        None
    };

    let mut timed_out = false;
    let exit_code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(1),
            Ok(None) => {
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    timed_out = true;
                    kill_child_process_tree(&mut child);
                    let _ = child.wait();
                    break TIMEOUT_EXIT_CODE;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                kill_child_process_tree(&mut child);
                let _ = child.wait();
                return Err(CliError::Msg(format!(
                    "failed waiting on sandboxed command: {e}"
                )));
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let mut stderr = err_handle.join().unwrap_or_default();
    if timed_out {
        let note = format!("\n[arks sandbox] terminated after {timeout_secs}s timeout\n");
        stderr.extend_from_slice(note.as_bytes());
    }

    Ok(ConfinementExecResult {
        exit_code,
        stdout,
        stderr,
        timed_out,
        confinement,
    })
}

pub fn execute_confined(
    cmd_vec: &[String],
    opts: &ConfinementOptions,
) -> CliResult<ConfinementExecResult> {
    if cmd_vec.is_empty() {
        return Err(CliError::Usage("missing command after `--`".into()));
    }
    let canon_run = canonical_or_self(&opts.run_dir);
    let max_mem = opts.max_memory_mb;

    if opts.mode == ConfinementMode::None {
        let (env_pairs, scrubbed_env_count) =
            build_scrubbed_env_from(std::env::vars_os(), opts, false, None);
        let mut cmd = Command::new(&cmd_vec[0]);
        cmd.args(&cmd_vec[1..])
            .current_dir(&canon_run)
            .env_clear()
            .envs(env_pairs);
        return spawn_and_wait_with_timeout(
            cmd,
            opts.timeout_secs,
            ConfinementAttestation {
                requested_mode: opts.mode.as_str().into(),
                backend: "none".into(),
                enforced: false,
                network_isolated: false,
                git_dir_protected: false,
                env_scrubbed: false,
                scrubbed_env_count,
                reason: Some("disabled via --confinement none".into()),
            },
        );
    }

    #[cfg(target_os = "linux")]
    {
        if probe_bwrap_supported() {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let bwrap_args = build_bwrap_args(cmd_vec, opts, home.as_deref());
            let (env_pairs, scrubbed_env_count) =
                build_scrubbed_env_from(std::env::vars_os(), opts, true, None);
            let mut cmd = Command::new("bwrap");
            cmd.args(&bwrap_args).env_clear().envs(env_pairs);
            // SAFETY: only calls async-signal-safe `setrlimit` and `prctl`.
            unsafe {
                cmd.pre_exec(move || {
                    apply_unix_process_hardening(max_mem);
                    Ok(())
                });
            }
            return spawn_and_wait_with_timeout(
                cmd,
                opts.timeout_secs,
                ConfinementAttestation {
                    requested_mode: opts.mode.as_str().into(),
                    backend: "linux-bwrap".into(),
                    enforced: true,
                    network_isolated: !opts.allow_network,
                    git_dir_protected: true,
                    env_scrubbed: true,
                    scrubbed_env_count,
                    reason: None,
                },
            );
        }

        let canon_common = canonical_or_self(&opts.common_dir);
        let canon_git = canonical_or_self(&opts.git_dir);
        let private_tmp = PrivateTempDir::create()?;
        let rw_holders: Vec<landlock_linux::PathBufHolder> = opts
            .extra_rw_dirs
            .iter()
            .filter(|p| {
                let cp = canonical_or_self(p);
                !is_protected_git_subpath(&cp, &canon_common, &canon_git)
            })
            .map(|p| landlock_linux::PathBufHolder(p.clone()))
            .collect();
        if let Some(ruleset) =
            landlock_linux::prepare_ruleset(&canon_run, private_tmp.path(), &rw_holders)
        {
            let git_protected = !canon_common.starts_with(&canon_run)
                && !canon_git.starts_with(&canon_run)
                && !canon_run.join(".git").is_dir();
            let (env_pairs, scrubbed_env_count) =
                build_scrubbed_env_from(std::env::vars_os(), opts, true, Some(private_tmp.path()));
            let mut cmd = Command::new(&cmd_vec[0]);
            cmd.args(&cmd_vec[1..])
                .current_dir(&canon_run)
                .env_clear()
                .envs(env_pairs);
            let ll_fd = ruleset.fd;
            // SAFETY: pre_exec executes only async-signal-safe `setrlimit`, `prctl`, `syscall(landlock_restrict_self)`, and `close`.
            unsafe {
                cmd.pre_exec(move || {
                    apply_unix_process_hardening(max_mem);
                    let rc = libc::syscall(
                        landlock_linux::SYS_LANDLOCK_RESTRICT_SELF,
                        ll_fd,
                        0 as libc::c_uint,
                    );
                    let err = std::io::Error::last_os_error();
                    libc::close(ll_fd);
                    if rc != 0 {
                        return Err(err);
                    }
                    Ok(())
                });
            }
            let res = spawn_and_wait_with_timeout(
                cmd,
                opts.timeout_secs,
                ConfinementAttestation {
                    requested_mode: opts.mode.as_str().into(),
                    backend: "linux-landlock".into(),
                    enforced: true,
                    network_isolated: false,
                    git_dir_protected: git_protected,
                    env_scrubbed: true,
                    scrubbed_env_count,
                    reason: Some(
                        "bwrap unavailable; enforced Landlock filesystem restriction".into(),
                    ),
                },
            );
            drop(ruleset);
            return res;
        }
    }

    #[cfg(target_os = "macos")]
    {
        if probe_sandbox_exec_supported() {
            let private_tmp = PrivateTempDir::create()?;
            let profile = build_seatbelt_profile(opts, private_tmp.path());
            let (env_pairs, scrubbed_env_count) =
                build_scrubbed_env_from(std::env::vars_os(), opts, true, Some(private_tmp.path()));
            let mut cmd = Command::new("/usr/bin/sandbox-exec");
            cmd.arg("-p")
                .arg(&profile)
                .args(cmd_vec)
                .current_dir(&canon_run)
                .env_clear()
                .envs(env_pairs);
            // SAFETY: async-signal-safe `setrlimit`.
            unsafe {
                cmd.pre_exec(move || {
                    apply_unix_process_hardening(max_mem);
                    Ok(())
                });
            }
            return spawn_and_wait_with_timeout(
                cmd,
                opts.timeout_secs,
                ConfinementAttestation {
                    requested_mode: opts.mode.as_str().into(),
                    backend: "macos-sandbox-exec".into(),
                    enforced: true,
                    network_isolated: !opts.allow_network,
                    git_dir_protected: true,
                    env_scrubbed: true,
                    scrubbed_env_count,
                    reason: None,
                },
            );
        }
    }

    let unavailable_reason = if cfg!(target_os = "linux") {
        "neither `bwrap` namespaces nor Landlock kernel ABI is available"
    } else if cfg!(target_os = "macos") {
        "`/usr/bin/sandbox-exec` is unavailable"
    } else {
        "OS-level filesystem confinement is unsupported on this host OS"
    };

    if opts.mode == ConfinementMode::Strict {
        return Err(CliError::Msg(format!(
            "sandbox confinement `--confinement strict` failed closed: {unavailable_reason}"
        )));
    }

    let (env_pairs, scrubbed_env_count) =
        build_scrubbed_env_from(std::env::vars_os(), opts, false, None);
    let mut cmd = Command::new(&cmd_vec[0]);
    cmd.args(&cmd_vec[1..])
        .current_dir(&canon_run)
        .env_clear()
        .envs(env_pairs);
    #[cfg(unix)]
    // SAFETY: async-signal-safe `setrlimit` / `prctl`.
    unsafe {
        cmd.pre_exec(move || {
            apply_unix_process_hardening(max_mem);
            Ok(())
        });
    }
    #[cfg(not(unix))]
    let _ = max_mem;

    spawn_and_wait_with_timeout(
        cmd,
        opts.timeout_secs,
        ConfinementAttestation {
            requested_mode: opts.mode.as_str().into(),
            backend: "env-only".into(),
            enforced: false,
            network_isolated: false,
            git_dir_protected: false,
            env_scrubbed: true,
            scrubbed_env_count,
            reason: Some(unavailable_reason.into()),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_opts(
        mode: ConfinementMode,
        run_dir: PathBuf,
        common_dir: PathBuf,
    ) -> ConfinementOptions {
        ConfinementOptions {
            mode,
            allow_network: false,
            pass_env: BTreeSet::new(),
            timeout_secs: DEFAULT_EVAL_TIMEOUT_SECS,
            max_memory_mb: None,
            sandbox_id: "sbx-00".into(),
            run_dir,
            git_dir: common_dir.clone(),
            common_dir,
            extra_rw_dirs: Vec::new(),
            extra_ro_dirs: Vec::new(),
        }
    }

    #[test]
    fn confinement_mode_parse_valid_and_rejects_unknown() {
        assert_eq!(
            ConfinementMode::parse("auto").unwrap(),
            ConfinementMode::Auto
        );
        assert_eq!(
            ConfinementMode::parse("STRICT").unwrap(),
            ConfinementMode::Strict
        );
        assert_eq!(
            ConfinementMode::parse("none").unwrap(),
            ConfinementMode::None
        );
        assert!(ConfinementMode::parse("invalid").is_err());
    }

    #[test]
    fn build_scrubbed_env_removes_secrets_unless_pass_env_allowlists() {
        let vars = vec![
            (OsString::from("PATH"), OsString::from("/usr/bin")),
            (OsString::from("BENIGN_FLAG"), OsString::from("1")),
            (OsString::from("GITHUB_TOKEN"), OsString::from("ghp_123")),
            (
                OsString::from("AWS_SECRET_ACCESS_KEY"),
                OsString::from("aws_123"),
            ),
            (OsString::from("CUSTOM_API_KEY"), OsString::from("api_123")),
            (
                OsString::from("MY_SERVICE_PASSWORD"),
                OsString::from("pw_123"),
            ),
        ];
        let mut opts = test_opts(
            ConfinementMode::Auto,
            PathBuf::from("/tmp/run"),
            PathBuf::from("/tmp/repo/.git"),
        );
        opts.pass_env.insert("CUSTOM_API_KEY".into());

        let (kept, scrubbed) = build_scrubbed_env_from(vars, &opts, true, None);
        assert_eq!(scrubbed, 3);
        let keys: BTreeSet<String> = kept
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert!(keys.contains("PATH"));
        assert!(keys.contains("BENIGN_FLAG"));
        assert!(keys.contains("CUSTOM_API_KEY"));
        assert!(keys.contains("ARKS_SANDBOX_CONFINED"));
        assert!(!keys.contains("GITHUB_TOKEN"));
        assert!(!keys.contains("AWS_SECRET_ACCESS_KEY"));
        assert!(!keys.contains("MY_SERVICE_PASSWORD"));
    }

    #[test]
    fn bwrap_args_mount_git_dirs_ro_after_bind_run_dir() {
        let dir = PathBuf::from("/tmp/nonexistent-sbx-dir");
        let common = PathBuf::from("/tmp/nonexistent-repo/.git");
        let opts = test_opts(ConfinementMode::Strict, dir.clone(), common.clone());
        let args: Vec<String> = build_bwrap_args(&["cargo".into(), "test".into()], &opts, None)
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();

        let bind_idx = args
            .windows(2)
            .position(|w| w[0] == "--bind" && w[1] == dir.to_string_lossy())
            .expect("--bind run_dir present");
        let ro_common_idx = args
            .windows(2)
            .position(|w| w[0] == "--ro-bind" && w[1] == common.to_string_lossy())
            .expect("--ro-bind common_dir present");
        assert!(ro_common_idx > bind_idx);
        assert!(args.contains(&"--unshare-net".into()));
        assert!(args.contains(&"--unshare-pid".into()));
        assert!(args.contains(&"--die-with-parent".into()));
    }
}
