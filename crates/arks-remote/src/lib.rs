//! Generic Git remote **client** (M6 Wave H + M16 Sy-4 SSH + `git://` + R2).
//!
//! Claimed subset: `http://` and `https://` smart HTTP protocol v1
//! (`info/refs` + `git-upload-pack` / `git-receive-pack`), additive dumb
//! HTTP fetch/clone fallback and WebDAV dumb push ([gitprotocol-http] /
//! [git-http-push] / RFC 4918), OpenSSH client transport for `ssh://` and
//! SCP-like `user@host:path`, `git://` daemon pack-protocol client
//! (clone/fetch/push), fetch, clone, push with `report-status` /
//! `delete-refs` when advertised, remote config, additive local path /
//! same-host `file://` clone via object-directory copy, G9/G35
//! `--depth N` shallow on pack transports, and R3/S1
//! `--filter=blob:none|tree:0` partial-clone (promisor + extensions.partialClone).
//! GitHub-class hosts are a verify-peer label, not a special code path.
//!
//! Primary:
//! - <https://git-scm.com/docs/gitprotocol-http>
//! - <https://git-scm.com/docs/gitprotocol-pack>
//! - <https://git-scm.com/docs/gitprotocol-capabilities>
//! - <https://git-scm.com/docs/partial-clone>
//! - <https://git-scm.com/docs/git-clone#Documentation/git-clone.txt---depthltdepthgt>
//!
//! Cite: `.spec/sot/arks-remote.sot.md`,
//! `.spec/sot/remote-host-compatibility-surface.sot.md`,
//! `.spec/sot/cli-flag-parity-complete.sot.md` (Sy-4)
//!
//! No `gix`. No CELIR. No lease runtime. No product server. No forge APIs.
//! Native Git LFS v1 client (pointer/store/filter-process/Batch+Basic, E6).
//! No product-path `git`/`gh` subprocess (OpenSSH `ssh` helper is claimed).

#![deny(unsafe_code)]

mod advertise;
mod cache;
mod checkout;
mod clone;
mod config;
mod credential;
mod dumb;
mod error;
mod feed;
mod fetch;
mod filter_required;
mod git;
mod http;
pub mod kinetic;
pub mod lfs;
mod local;
mod ls_remote;
mod move_ref;
mod of_remote;
mod os_store;
mod plain_http;
mod push;
mod shallow;
mod smudge_rules;
mod ssh;
pub mod ssh_agent;
pub mod ssh_config;
mod store_refs;
mod transport;
mod unfinished;
mod url;
mod walk;
#[allow(unsafe_code)] // Windows Cred* FFI for first-party wincred helper only.
mod wallet;

pub use cache::{
    CacheStore, DEFAULT_CACHE_TIMEOUT, cache_client, default_cache_socket, run_cache_daemon,
};
pub use checkout::{
    checkout_commit, checkout_commit_except, checkout_tree, missing_blob_oids,
    missing_checkout_oids, smudge_worktree_blob,
};
pub use clone::{
    clone_git, clone_git_with, clone_http, clone_http_with, clone_local, clone_local_with,
    clone_ssh, clone_ssh_with,
};
pub use config::{
    RemoteConfig, add_remote, get_remote, list_remotes, map_refspec, remove_remote, set_remote_url,
};
pub use credential::{
    Credential, CredentialSource, approve as credential_approve, fill as credential_fill,
    reject as credential_reject, run_helper as credential_run_helper,
};
pub use dumb::{ListingLock, head_branch_without_file, own_files_of_refs};
pub use error::RemoteError;
pub use feed::feed_and_wait;
pub use fetch::{
    FetchOptions, FetchOutcome, fetch_git, fetch_git_with, fetch_http, fetch_http_with,
    fetch_object_info_v2_http, fetch_remote, fetch_remote_with, fetch_ssh, fetch_ssh_with,
    validate_claimed_filter,
};
pub use filter_required::filter_required;
pub use http::{UreqTransport, http_get};
pub use kinetic::{
    FabricDraftClientSummary, FabricHeadClientEntry, FabricRecoverClientResponse,
    FabricSyncClientRequest, FabricSyncClientResponse, PushOntoClientRequest,
    PushOntoClientResponse, PushOntoRewrittenCommit, build_pack_for_commits, encode_pack_b64,
    fabric_list_http, fabric_recover_http, fabric_sync_http, ingest_pack_b64_into_repo,
    kinetic_api_base, kinetic_v1_command_http, kinetic_v1_command_ssh, probe_kinetic_v1_v2_http,
    push_onto_http,
};
pub use local::{
    copy_objects, is_local_remote, local_refs, open_local_remote, start_relative_paths_at,
};
pub use ls_remote::{RemoteRef, ls_remote, ls_remote_for_push, ls_remote_with_head};
pub use move_ref::MoveRef;
pub use of_remote::{RemoteName, talk_to_new_remote, talk_to_remote};
pub use os_store::{OsStore, run_os_store_helper, select_os_store};
pub use push::{
    PushOptions, PushRefResult, PushRefStatus, PushUpdate, push_git, push_git_report,
    push_git_with, push_http, push_http_report, push_http_with, push_remote, push_remote_report,
    push_remote_with, push_ssh, push_ssh_report, push_ssh_with,
};
pub use store_refs::KeptTag;
pub use transport::{HttpRequest, HttpResponse, RecordedExchange, RecordedTransport, Transport};
pub use unfinished::{UnfinishedClone, clear_unfinished_clones, clones_are_ending};
pub use url::{GitDaemonUrl, HttpRemoteUrl, LocalRemoteUrl, SshRemoteUrl};
pub use wallet::{WalletKind, cmd_wallet_helper, is_os_wallet_helper, wallet_helper_kind};

pub mod win_shell {
    //! Cross-platform POSIX shell & Git-for-Windows tool resolution without spawning `git`.

    #[cfg(any(windows, test))]
    use std::ffi::OsStr;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Convert Windows paths (`C:\...`, `\\?\C:\...`, `\\?\UNC\...`) to forward-slash
    /// paths accepted by Git-for-Windows `sh.exe` and POSIX tools.
    pub fn normalize_shell_path(p: &Path) -> String {
        let raw = p.to_string_lossy();
        if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            return format!("//{}", unc.replace('\\', "/"));
        }
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        stripped.replace('\\', "/")
    }

    /// Format a path argument for `sh -c`: forward-slash normalized on Windows,
    /// verbatim lossy string elsewhere.
    pub fn shell_path_arg(p: &Path) -> String {
        #[cfg(windows)]
        {
            normalize_shell_path(p)
        }
        #[cfg(not(windows))]
        {
            p.to_string_lossy().into_owned()
        }
    }

    /// Candidate Git-for-Windows installation roots discovered from `PATH` (`git.exe`)
    /// and standard install locations. Never spawns `git`.
    #[cfg(any(windows, test))]
    fn git_install_roots_from(path_env: Option<&OsStr>) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !roots.contains(&p) {
                roots.push(p);
            }
        };

        if let Some(path_os) = path_env {
            for dir in std::env::split_paths(path_os) {
                if dir.join("git.exe").is_file() || dir.join("sh.exe").is_file() {
                    push_unique(dir.clone());
                    if let Some(p1) = dir.parent() {
                        push_unique(p1.to_path_buf());
                        if let Some(p2) = p1.parent() {
                            push_unique(p2.to_path_buf());
                        }
                    }
                }
            }
        }

        #[cfg(windows)]
        {
            for env_key in ["PROGRAMFILES", "PROGRAMFILES(X86)"] {
                if let Some(root) = std::env::var_os(env_key) {
                    push_unique(PathBuf::from(root).join("Git"));
                }
            }
            if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
                push_unique(PathBuf::from(local_app).join("Programs").join("Git"));
            }
            push_unique(PathBuf::from(r"C:\Program Files\Git"));
            push_unique(PathBuf::from(r"C:\Program Files (x86)\Git"));
        }

        roots
    }

    #[cfg(any(windows, test))]
    fn resolve_windows_sh_from(path_env: Option<&OsStr>, roots: &[PathBuf]) -> PathBuf {
        if let Some(path_os) = path_env {
            for dir in std::env::split_paths(path_os) {
                let cand = dir.join("sh.exe");
                if cand.is_file() {
                    return cand;
                }
            }
        }
        for root in roots {
            for rel in ["bin/sh.exe", "usr/bin/sh.exe"] {
                let cand = root.join(rel);
                if cand.is_file() {
                    return cand;
                }
            }
        }
        PathBuf::from("sh")
    }

    #[cfg(any(windows, test))]
    fn git_usr_bin_dirs_from(roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for root in roots {
            let usr_bin = root.join("usr").join("bin");
            if usr_bin.is_dir() && !dirs.contains(&usr_bin) {
                dirs.push(usr_bin);
            }
        }
        dirs
    }

    #[cfg(any(windows, test))]
    fn git_bin_dirs_from(roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for root in roots {
            let bin = root.join("bin");
            if bin.is_dir() && !dirs.contains(&bin) {
                dirs.push(bin);
            }
        }
        dirs
    }

    #[cfg(windows)]
    fn git_posix_bin_dirs_from(roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut dirs = git_usr_bin_dirs_from(roots);
        for d in git_bin_dirs_from(roots) {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
        dirs
    }

    #[cfg(any(windows, test))]
    fn augmented_windows_path_from(
        path_env: Option<&OsStr>,
        roots: &[PathBuf],
    ) -> Option<OsString> {
        let prepend = git_usr_bin_dirs_from(roots);
        let append = git_bin_dirs_from(roots);
        if prepend.is_empty() && append.is_empty() {
            return None;
        }
        // Prepend Git\usr\bin (POSIX utilities only, no git.exe) ahead of existing PATH,
        // and append Git\bin at the end so Git\bin\git.exe never shadows arks shims.
        let mut combined = Vec::new();
        for d in prepend {
            if !combined.contains(&d) {
                combined.push(d);
            }
        }
        if let Some(path_os) = path_env {
            for d in std::env::split_paths(path_os) {
                if !combined.contains(&d) {
                    combined.push(d);
                }
            }
        }
        for d in append {
            if !combined.contains(&d) {
                combined.push(d);
            }
        }
        std::env::join_paths(combined).ok()
    }

    /// Resolve `sh.exe` on Windows from `PATH`, relative to `git.exe` on `PATH`,
    /// or standard Git-for-Windows locations (`Program Files\Git\bin\sh.exe`, etc.).
    /// Returns `"sh"` on non-Windows.
    pub fn resolve_windows_sh() -> PathBuf {
        #[cfg(windows)]
        {
            let path_env = std::env::var_os("PATH");
            let roots = git_install_roots_from(path_env.as_deref());
            resolve_windows_sh_from(path_env.as_deref(), &roots)
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("sh")
        }
    }

    /// Return an augmented `PATH` prepending Git-for-Windows `usr\bin` (no `git.exe`)
    /// and appending `bin` when present on Windows, so POSIX tools inside `sh -c`
    /// (`true`, `grep`, `touch`, `ssh`, etc.) resolve reliably without shadowing `arks` shims.
    pub fn augmented_windows_path() -> Option<OsString> {
        #[cfg(windows)]
        {
            let path_env = std::env::var_os("PATH");
            let roots = git_install_roots_from(path_env.as_deref());
            augmented_windows_path_from(path_env.as_deref(), &roots)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Build a `Command` for `sh` (`sh.exe` on Windows with Git `usr\bin` prepended
    /// and `bin` appended to `PATH`).
    pub fn shell_command() -> Command {
        let mut cmd = Command::new(resolve_windows_sh());
        apply_windows_shell_path(&mut cmd);
        cmd
    }

    /// Prepend Git `usr\bin` and append `bin` to `cmd`'s `PATH` on Windows when present.
    pub fn apply_windows_shell_path(cmd: &mut Command) {
        if let Some(path) = augmented_windows_path() {
            cmd.env("PATH", path);
        }
    }

    /// Resolve a bare executable name (e.g. `ssh`, `true`, `grep`) across `PATH`,
    /// Git-for-Windows `usr\bin` / `bin`, and standard OpenSSH on Windows.
    pub fn resolve_windows_program(name: &str) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            let path_env = std::env::var_os("PATH");
            let roots = git_install_roots_from(path_env.as_deref());
            let candidates: Vec<String> = if name.to_ascii_lowercase().ends_with(".exe") {
                vec![name.to_string()]
            } else {
                vec![format!("{name}.exe"), name.to_string()]
            };

            if let Some(path_os) = path_env.as_deref() {
                for dir in std::env::split_paths(path_os) {
                    for cand_name in &candidates {
                        let p = dir.join(cand_name);
                        if p.is_file() {
                            return Some(p);
                        }
                    }
                }
            }

            for dir in git_posix_bin_dirs_from(&roots) {
                for cand_name in &candidates {
                    let p = dir.join(cand_name);
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }

            if name.eq_ignore_ascii_case("ssh")
                && let Some(sys_root) = std::env::var_os("SystemRoot")
            {
                let openssh = PathBuf::from(sys_root)
                    .join("System32")
                    .join("OpenSSH")
                    .join("ssh.exe");
                if openssh.is_file() {
                    return Some(openssh);
                }
            }
            None
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            None
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn normalize_shell_path_handles_drive_verbatim_and_unc() {
            assert_eq!(
                normalize_shell_path(Path::new(r"C:\repo\.git\hooks\pre-push")),
                "C:/repo/.git/hooks/pre-push"
            );
            assert_eq!(
                normalize_shell_path(Path::new(r"\\?\D:\proj\arks\test")),
                "D:/proj/arks/test"
            );
            assert_eq!(
                normalize_shell_path(Path::new(r"\\?\UNC\server\share\repo")),
                "//server/share/repo"
            );
        }

        #[test]
        fn resolve_windows_sh_and_augmented_path_from_git_root() {
            let tmp = tempfile::tempdir().unwrap();
            let git_root = tmp.path().join("Git");
            let cmd_dir = git_root.join("cmd");
            let bin_dir = git_root.join("bin");
            let usr_bin_dir = git_root.join("usr").join("bin");
            std::fs::create_dir_all(&cmd_dir).unwrap();
            std::fs::create_dir_all(&bin_dir).unwrap();
            std::fs::create_dir_all(&usr_bin_dir).unwrap();
            std::fs::write(cmd_dir.join("git.exe"), b"").unwrap();
            let sh_exe = bin_dir.join("sh.exe");
            std::fs::write(&sh_exe, b"").unwrap();

            let other_dir = tmp.path().join("other");
            std::fs::create_dir_all(&other_dir).unwrap();
            let path_env = std::env::join_paths([&other_dir, &cmd_dir]).unwrap();

            let roots = git_install_roots_from(Some(path_env.as_os_str()));
            assert!(roots.contains(&git_root));

            let resolved = resolve_windows_sh_from(Some(path_env.as_os_str()), &roots);
            assert_eq!(resolved, sh_exe);

            let aug = augmented_windows_path_from(Some(path_env.as_os_str()), &roots).unwrap();
            let parts: Vec<PathBuf> = std::env::split_paths(&aug).collect();
            let usr_bin_idx = parts.iter().position(|p| p == &usr_bin_dir).unwrap();
            let other_idx = parts.iter().position(|p| p == &other_dir).unwrap();
            let cmd_idx = parts.iter().position(|p| p == &cmd_dir).unwrap();
            let bin_idx = parts.iter().position(|p| p == &bin_dir).unwrap();
            assert_eq!(usr_bin_idx, 0);
            assert!(usr_bin_idx < other_idx);
            assert!(other_idx < bin_idx);
            assert!(cmd_idx < bin_idx);
        }

        #[test]
        fn augmented_windows_path_does_not_shadow_git_shim_with_git_bin() {
            let tmp = tempfile::tempdir().unwrap();
            let shim_dir = tmp.path().join("shims");
            let git_root = tmp.path().join("Git");
            let cmd_dir = git_root.join("cmd");
            let bin_dir = git_root.join("bin");
            let usr_bin_dir = git_root.join("usr").join("bin");
            std::fs::create_dir_all(&shim_dir).unwrap();
            std::fs::create_dir_all(&cmd_dir).unwrap();
            std::fs::create_dir_all(&bin_dir).unwrap();
            std::fs::create_dir_all(&usr_bin_dir).unwrap();
            std::fs::write(shim_dir.join("git.exe"), b"").unwrap();
            std::fs::write(cmd_dir.join("git.exe"), b"").unwrap();
            std::fs::write(bin_dir.join("git.exe"), b"").unwrap();
            std::fs::write(bin_dir.join("sh.exe"), b"").unwrap();
            std::fs::write(usr_bin_dir.join("sh.exe"), b"").unwrap();

            let path_env = std::env::join_paths([&shim_dir, &cmd_dir]).unwrap();
            let roots = git_install_roots_from(Some(path_env.as_os_str()));
            let aug = augmented_windows_path_from(Some(path_env.as_os_str()), &roots).unwrap();
            let parts: Vec<PathBuf> = std::env::split_paths(&aug).collect();

            let usr_bin_idx = parts.iter().position(|p| p == &usr_bin_dir).unwrap();
            let shim_idx = parts.iter().position(|p| p == &shim_dir).unwrap();
            let cmd_idx = parts.iter().position(|p| p == &cmd_dir).unwrap();
            let bin_idx = parts.iter().position(|p| p == &bin_dir).unwrap();
            assert_eq!(usr_bin_idx, 0);
            assert!(usr_bin_idx < shim_idx);
            assert!(shim_idx < cmd_idx);
            assert!(shim_idx < bin_idx);
        }

        #[test]
        fn resolve_windows_sh_prefers_path_sh_exe() {
            let tmp = tempfile::tempdir().unwrap();
            let custom_bin = tmp.path().join("custom");
            let git_bin = tmp.path().join("Git").join("bin");
            std::fs::create_dir_all(&custom_bin).unwrap();
            std::fs::create_dir_all(&git_bin).unwrap();
            let custom_sh = custom_bin.join("sh.exe");
            std::fs::write(&custom_sh, b"").unwrap();
            std::fs::write(git_bin.join("sh.exe"), b"").unwrap();

            let path_env = std::env::join_paths([&custom_bin]).unwrap();
            let resolved =
                resolve_windows_sh_from(Some(path_env.as_os_str()), &[tmp.path().join("Git")]);
            assert_eq!(resolved, custom_sh);
        }
    }
}

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;
