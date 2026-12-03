//! Bounded-parallel cache-miss file reading, CRLF normalization, secret scanning, and ODB writes.

use super::{SecretFinding, SecretGuardMode, SnapshotPolicy};
use crate::error::KineticError;
use arks_hash::ObjectFormat;
use arks_object::{ObjectKind, RawObject, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const PARALLEL_MIN_TASKS: usize = 16;
const PARALLEL_MIN_BYTES: u64 = 512 * 1024;
const MAX_PARALLEL_WORKERS: usize = 8;

pub(super) struct CacheMissTask {
    pub(super) rel: String,
    pub(super) full: PathBuf,
    pub(super) already_tracked: bool,
    pub(super) size: u64,
    pub(super) mt: u128,
    pub(super) ct: u128,
    pub(super) ino: u64,
    pub(super) dev: u64,
    pub(super) exec: bool,
    pub(super) mode: TreeMode,
    pub(super) prev_oid: Option<Oid>,
    pub(super) prev_regular_oid: Option<Oid>,
}

pub(super) struct PreparedCacheMiss {
    pub(super) oid: Option<Oid>,
    pub(super) orig_read_len: u64,
    pub(super) secret: Option<SecretFinding>,
    pub(super) wrote_loose: bool,
}

/// Inspect a repository-relative path and optional content prefix for high-precision secret signals.
pub fn detect_secret(rel_path: &str, content: &[u8]) -> Option<String> {
    let fname = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let lower_name = fname.to_ascii_lowercase();

    // 1. High-precision secret filenames (allowing benign example/template variants).
    let is_env_template = lower_name.ends_with(".example")
        || lower_name.ends_with(".sample")
        || lower_name.ends_with(".template");
    if !is_env_template && (lower_name == ".env" || lower_name.starts_with(".env.")) {
        return Some("dotenv-secret-file".into());
    }
    if matches!(
        lower_name.as_str(),
        "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa" | "credentials.json"
    ) || lower_name.ends_with(".pem")
        || lower_name.ends_with(".key")
    {
        return Some("private-key-or-credential-filename".into());
    }

    // 2. High-precision content signatures (inspect first 64 KiB for speed).
    let sample = &content[..content.len().min(65_536)];
    let text_opt = match std::str::from_utf8(sample) {
        Ok(s) => Some(s),
        Err(err) if err.error_len().is_none() => {
            std::str::from_utf8(&sample[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    if let Some(text) = text_opt {
        if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
            return Some("pem-private-key-header".into());
        }
        if has_token_prefix(text, "ghp_", 20) || has_token_prefix(text, "github_pat_", 20) {
            return Some("github-personal-access-token".into());
        }
        if has_aws_access_key(text) {
            return Some("aws-access-key-id".into());
        }
        if has_token_prefix(text, "xoxb-", 12) || has_token_prefix(text, "xoxp-", 12) {
            return Some("slack-token".into());
        }
        if lower_name == ".npmrc" && text.contains("_authToken=") {
            return Some("npmrc-auth-token".into());
        }
    }
    None
}

fn has_token_prefix(text: &str, prefix: &str, min_tail_len: usize) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        let after = &rest[pos + prefix.len()..];
        let run = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .count();
        if run >= min_tail_len {
            return true;
        }
        rest = after;
    }
    false
}

fn has_aws_access_key(text: &str) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find("AKIA") {
        let after = &rest[pos + 4..];
        if after.len() >= 16
            && after.as_bytes()[..16]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return true;
        }
        rest = after;
    }
    false
}

#[cfg(unix)]
pub(super) fn read_link_target_bytes(path: &Path) -> Result<Vec<u8>, std::io::Error> {
    use std::os::unix::ffi::OsStrExt;
    let target = fs::read_link(path)?;
    Ok(target.as_os_str().as_bytes().to_vec())
}

#[cfg(not(unix))]
pub(super) fn read_link_target_bytes(path: &Path) -> Result<Vec<u8>, std::io::Error> {
    let target = fs::read_link(path)?;
    #[cfg(windows)]
    {
        Ok(crate::atomic::normalize_windows_symlink_target(&target.to_string_lossy()).into_bytes())
    }
    #[cfg(not(windows))]
    {
        Ok(target.to_string_lossy().into_owned().into_bytes())
    }
}

#[cfg(unix)]
pub(super) fn detect_file_mode(meta: &fs::Metadata) -> TreeMode {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        TreeMode::Executable
    } else {
        TreeMode::File
    }
}

#[cfg(not(unix))]
pub(super) fn detect_file_mode(_meta: &fs::Metadata) -> TreeMode {
    TreeMode::File
}

pub(super) fn has_crlf(bytes: &[u8]) -> bool {
    let mut offset = 0usize;
    while let Some(rel) = bytes[offset..].iter().position(|&b| b == b'\r') {
        let idx = offset + rel;
        if bytes.get(idx + 1) == Some(&b'\n') {
            return true;
        }
        offset = idx + 1;
    }
    false
}

pub(super) fn strip_crlf_in_place(bytes: &mut Vec<u8>) {
    let mut read = 0usize;
    let mut write = 0usize;
    let len = bytes.len();
    while let Some(rel) = bytes[read..].iter().position(|&b| b == b'\r') {
        let cr = read + rel;
        if cr + 1 < len && bytes[cr + 1] == b'\n' {
            let chunk_len = cr - read;
            if write != read && chunk_len > 0 {
                bytes.copy_within(read..cr, write);
            }
            write += chunk_len;
            bytes[write] = b'\n';
            write += 1;
            read = cr + 2;
        } else {
            let end = cr + 1;
            let chunk_len = end - read;
            if write != read && chunk_len > 0 {
                bytes.copy_within(read..end, write);
            }
            write += chunk_len;
            read = end;
        }
    }
    if read < len {
        let rem = len - read;
        if write != read {
            bytes.copy_within(read..len, write);
        }
        write += rem;
    }
    bytes.truncate(write);
}

fn prepare_one_cache_miss(
    repo: &Repository,
    objects_dir: &Path,
    format: ObjectFormat,
    policy: &SnapshotPolicy,
    task: &CacheMissTask,
) -> Result<PreparedCacheMiss, KineticError> {
    let mut bytes = fs::read(&task.full)?;
    let orig_read_len = bytes.len() as u64;

    // Safety Gate 2: Secret Quarantine for untracked files.
    let mut secret = None;
    if !task.already_tracked
        && let Some(rule) = detect_secret(&task.rel, &bytes)
    {
        let blocked = policy.secret_guard == SecretGuardMode::Block;
        secret = Some(SecretFinding {
            path: task.rel.clone(),
            rule,
            blocked,
        });
        if blocked {
            return Ok(PreparedCacheMiss {
                oid: None,
                orig_read_len,
                secret,
                wrote_loose: false,
            });
        }
    }

    if policy.autocrlf
        && task.mode != TreeMode::Symlink
        && !bytes[..bytes.len().min(8000)].contains(&0)
        && has_crlf(&bytes)
    {
        let prev_had_crlf = task
            .prev_regular_oid
            .and_then(|prev_oid| {
                repo.store()
                    .visit_object(&prev_oid, |_, payload| has_crlf(payload))
                    .ok()
            })
            .unwrap_or(false);
        if !prev_had_crlf {
            strip_crlf_in_place(&mut bytes);
        }
    }

    let raw_obj = RawObject::new(ObjectKind::Blob, bytes);
    let oid = raw_obj.oid(format)?;
    let already_stored = task.prev_oid == Some(oid) || repo.store().exists(&oid)?;
    let wrote_loose = !already_stored;
    if wrote_loose {
        arks_object::write_loose(objects_dir, format, &raw_obj)?;
    }

    Ok(PreparedCacheMiss {
        oid: Some(oid),
        orig_read_len,
        secret,
        wrote_loose,
    })
}

pub(super) fn process_cache_misses(
    repo: &mut Repository,
    format: ObjectFormat,
    policy: &SnapshotPolicy,
    tasks: &[CacheMissTask],
) -> Result<Vec<PreparedCacheMiss>, KineticError> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }

    let mut wrote_any = false;
    let mut first_err: Option<KineticError> = None;
    let mut ordered = Vec::with_capacity(tasks.len());

    {
        let repo_ref: &Repository = &*repo;
        let objects_dir = repo_ref.store().objects_dir();
        let total_bytes: u64 = tasks.iter().fold(0u64, |acc, t| acc.saturating_add(t.size));
        let workers = if tasks.len() < PARALLEL_MIN_TASKS && total_bytes < PARALLEL_MIN_BYTES {
            1
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, MAX_PARALLEL_WORKERS)
                .min(tasks.len())
        };

        if workers <= 1 {
            for task in tasks {
                match prepare_one_cache_miss(repo_ref, objects_dir, format, policy, task) {
                    Ok(prepared) => {
                        wrote_any |= prepared.wrote_loose;
                        ordered.push(prepared);
                    }
                    Err(err) => {
                        first_err = Some(err);
                        break;
                    }
                }
            }
        } else {
            type WorkerChunk = Vec<(usize, Result<PreparedCacheMiss, KineticError>)>;
            let next_idx = AtomicUsize::new(0);
            let wrote_any_par = AtomicBool::new(false);
            let scope_res: Result<Vec<WorkerChunk>, KineticError> = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for _ in 0..workers {
                    handles.push(scope.spawn(|| {
                        let mut local = Vec::new();
                        loop {
                            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            if idx >= tasks.len() {
                                break;
                            }
                            let res = prepare_one_cache_miss(
                                repo_ref,
                                objects_dir,
                                format,
                                policy,
                                &tasks[idx],
                            );
                            if let Ok(ref prepared) = res
                                && prepared.wrote_loose
                            {
                                wrote_any_par.store(true, Ordering::Release);
                            }
                            local.push((idx, res));
                        }
                        local
                    }));
                }
                let mut all = Vec::with_capacity(workers);
                for h in handles {
                    match h.join() {
                        Ok(chunk) => all.push(chunk),
                        Err(_) => {
                            return Err(KineticError::InvalidOp(
                                "snapshot worker thread panicked".into(),
                            ));
                        }
                    }
                }
                Ok(all)
            });

            wrote_any |= wrote_any_par.load(Ordering::Acquire);
            match scope_res {
                Err(err) => {
                    first_err = Some(err);
                }
                Ok(mut worker_results) => {
                    let mut slots: Vec<Option<Result<PreparedCacheMiss, KineticError>>> =
                        std::iter::repeat_with(|| None).take(tasks.len()).collect();
                    for chunk in worker_results.drain(..) {
                        for (idx, res) in chunk {
                            slots[idx] = Some(res);
                        }
                    }
                    for slot in slots {
                        match slot {
                            Some(Ok(prepared)) => {
                                wrote_any |= prepared.wrote_loose;
                                ordered.push(prepared);
                            }
                            Some(Err(err)) => {
                                if first_err.is_none() {
                                    first_err = Some(err);
                                }
                            }
                            None => {
                                if first_err.is_none() {
                                    first_err = Some(KineticError::InvalidOp(
                                        "missing snapshot cache-miss worker outcome".into(),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if wrote_any {
        repo.store_mut().flush_pending_pack()?;
        *repo.store_mut() = repo.store().clone();
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(ordered)
}
