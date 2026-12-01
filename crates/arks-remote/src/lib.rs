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
mod fetch;
mod git;
mod http;
pub mod kinetic;
pub mod lfs;
mod local;
mod ls_remote;
mod os_store;
mod push;
mod shallow;
mod ssh;
pub mod ssh_agent;
pub mod ssh_config;
mod transport;
mod url;
mod walk;
#[allow(unsafe_code)] // Windows Cred* FFI for first-party wincred helper only.
mod wallet;

pub use cache::{
    CacheStore, DEFAULT_CACHE_TIMEOUT, cache_client, default_cache_socket, run_cache_daemon,
};
pub use checkout::{
    checkout_commit, checkout_tree, missing_blob_oids, missing_checkout_oids, smudge_worktree_blob,
};
pub use clone::{
    clone_git, clone_git_with, clone_http, clone_http_with, clone_local, clone_local_with,
    clone_ssh, clone_ssh_with,
};
pub use config::{
    RemoteConfig, add_remote, get_remote, list_remotes, remove_remote, set_remote_url,
};
pub use credential::{
    Credential, CredentialSource, approve as credential_approve, fill as credential_fill,
    reject as credential_reject, run_helper as credential_run_helper,
};
pub use error::RemoteError;
pub use fetch::{
    FetchOptions, FetchOutcome, fetch_git, fetch_git_with, fetch_http, fetch_http_with,
    fetch_object_info_v2_http, fetch_remote, fetch_remote_with, fetch_ssh, fetch_ssh_with,
    validate_claimed_filter,
};
pub use http::{UreqTransport, http_get};
pub use kinetic::{
    FabricDraftClientSummary, FabricHeadClientEntry, FabricRecoverClientResponse,
    FabricSyncClientRequest, FabricSyncClientResponse, PushOntoClientRequest,
    PushOntoClientResponse, PushOntoRewrittenCommit, build_pack_for_commits, encode_pack_b64,
    fabric_list_http, fabric_recover_http, fabric_sync_http, ingest_pack_b64_into_repo,
    kinetic_api_base, kinetic_v1_command_http, kinetic_v1_command_ssh, probe_kinetic_v1_v2_http,
    push_onto_http,
};
pub use local::{copy_objects, is_local_remote, local_refs, open_local_remote};
pub use ls_remote::{RemoteRef, ls_remote, ls_remote_for_push, ls_remote_with_head};
pub use os_store::{OsStore, run_os_store_helper, select_os_store};
pub use push::{
    PushOptions, PushRefResult, PushRefStatus, PushUpdate, push_git, push_git_report,
    push_git_with, push_http, push_http_report, push_http_with, push_remote, push_remote_report,
    push_remote_with, push_ssh, push_ssh_report, push_ssh_with,
};
pub use transport::{HttpRequest, HttpResponse, RecordedExchange, RecordedTransport, Transport};
pub use url::{GitDaemonUrl, HttpRemoteUrl, LocalRemoteUrl, SshRemoteUrl};
pub use wallet::{WalletKind, cmd_wallet_helper, is_os_wallet_helper, wallet_helper_kind};

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;
