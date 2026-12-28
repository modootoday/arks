//! Loopback smart-HTTP listener for clean-room / local serve.
//!
//! Optional in-process TLS terminate via operator-supplied PEMs
//! ([[sot:root/arks-claimed-residual-gates]] B9). Dual-bind drain on rebind
//! supports B7 Claimed evidence when harnessed.

mod connection;
mod dispatch;
#[cfg(test)]
mod tests;

use crate::auth::BasicAuthConfig;
use crate::error::ServerError;
use crate::http::{HttpRequest, HttpResponse};
use connection::{handle_connection, send_fast_503};
use rustls::ServerConfig;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

static HTTP_REQUESTS_TOTAL: AtomicU64 = AtomicU64::new(0);
static HTTP_ACTIVE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);
static GIT_UPLOAD_PACK_TOTAL: AtomicU64 = AtomicU64::new(0);
static GIT_RECEIVE_PACK_TOTAL: AtomicU64 = AtomicU64::new(0);
static LFS_BYTES_TOTAL: AtomicU64 = AtomicU64::new(0);
static SERVER_START: OnceLock<Instant> = OnceLock::new();
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Mark the process as shutting down so `/readyz` flips to 503 during drain (O-1).
pub fn mark_shutting_down() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
}

/// Returns `true` once graceful shutdown has been initiated.
pub fn is_shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::SeqCst)
}

/// Real readiness probe check for `/readyz` and `/healthz` (SO-PROBE-1).
fn check_server_readiness(git_dir: &Path, opts: &ServeHttpOptions) -> Result<(), &'static str> {
    if is_shutting_down()
        || opts
            .shutdown_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::SeqCst))
    {
        return Err("shutting_down");
    }
    let meta = std::fs::metadata(git_dir).map_err(|_| "data_dir_missing")?;
    if !meta.is_dir() || meta.permissions().readonly() {
        return Err("data_dir_unwritable");
    }
    if !opts.multi_repo_root {
        let store = crate::web_ui::store::ForgeStore::load_shared(git_dir);
        if store.corrupt {
            return Err("store_corrupt");
        }
    }
    Ok(())
}

/// Gate `/metrics` to loopback peers or a valid `Authorization: Bearer <metrics_token>` (SO-MET-1).
fn metrics_authorized(
    peer_ip: std::net::IpAddr,
    authorization: Option<&str>,
    opts: &ServeHttpOptions,
) -> bool {
    use subtle::ConstantTimeEq as _;
    let token = opts
        .metrics_token
        .clone()
        .or_else(|| crate::ops::resolve_secret_env("ARKS_METRICS_TOKEN"))
        .filter(|t| !t.trim().is_empty());
    if let (Some(expected), Some(auth)) = (token.as_deref(), authorization)
        && let Some(presented) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
    {
        let a = expected.as_bytes();
        let b = presented.trim().as_bytes();
        if a.len() == b.len() && bool::from(a.ct_eq(b)) {
            return true;
        }
    }
    peer_ip.is_loopback() && !opts.metrics_require_token
}

fn max_http_body_bytes() -> usize {
    std::env::var("ARKS_HTTP_MAX_BODY_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(64 * 1024 * 1024)
}

fn max_http_concurrency() -> usize {
    std::env::var("ARKS_HTTP_MAX_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(128)
}

fn max_http_header_timeout() -> Duration {
    let secs = std::env::var("ARKS_HTTP_HEADER_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(10);
    Duration::from_secs(secs)
}

fn max_http_body_timeout() -> Duration {
    let secs = std::env::var("ARKS_HTTP_BODY_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(60);
    Duration::from_secs(secs)
}

/// Returns true for transient `accept()` errors (FD exhaustion `EMFILE`/`ENFILE`,
/// aborted handshake, or interrupt) where the listener must back off rather than exit.
pub(crate) fn is_transient_accept_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        // ENOMEM (12), ENFILE (23), EMFILE (24), macOS ENOBUFS (55), Linux ENOBUFS (105).
        if matches!(err.raw_os_error(), Some(12 | 23 | 24 | 55 | 105)) {
            return true;
        }
    }
    #[cfg(windows)]
    {
        // WSAEMFILE (10024), WSAECONNRESET (10054), WSAENOBUFS (10055).
        if matches!(err.raw_os_error(), Some(10024 | 10054 | 10055)) {
            return true;
        }
    }
    false
}

pub(crate) struct ActiveConnGuard {
    server_active: Option<Arc<AtomicUsize>>,
}
impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        if let Some(counter) = &self.server_active {
            counter.fetch_sub(1, Ordering::Release);
        }
        HTTP_ACTIVE_CONNECTIONS.fetch_sub(1, Ordering::Release);
    }
}

/// Atomically reserve a per-server HTTP concurrency slot up to `limit` before spawning a worker
/// thread, while also incrementing the process-wide `HTTP_ACTIVE_CONNECTIONS` gauge for `/metrics`.
pub(crate) fn try_reserve_http_slot_for(
    server_active: &Arc<AtomicUsize>,
    limit: usize,
) -> Option<ActiveConnGuard> {
    let mut cur = server_active.load(Ordering::Acquire);
    loop {
        if cur >= limit {
            return None;
        }
        match server_active.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                HTTP_ACTIVE_CONNECTIONS.fetch_add(1, Ordering::AcqRel);
                return Some(ActiveConnGuard {
                    server_active: Some(Arc::clone(server_active)),
                });
            }
            Err(observed) => cur = observed,
        }
    }
}

/// Atomically reserve a process-global HTTP concurrency slot up to `limit`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn try_reserve_http_slot_with_limit(limit: usize) -> Option<ActiveConnGuard> {
    let mut cur = HTTP_ACTIVE_CONNECTIONS.load(Ordering::Acquire);
    loop {
        if cur >= limit {
            return None;
        }
        match HTTP_ACTIVE_CONNECTIONS.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                return Some(ActiveConnGuard {
                    server_active: None,
                });
            }
            Err(observed) => cur = observed,
        }
    }
}

/// Returns the number of currently active in-flight HTTP requests (for graceful drain).
#[allow(dead_code)]
pub fn active_http_connections() -> usize {
    HTTP_ACTIVE_CONNECTIONS.load(Ordering::Acquire)
}

type LoopbackHttp = (
    SocketAddr,
    Arc<AtomicBool>,
    thread::JoinHandle<Result<(), ServerError>>,
);

/// Shared slot: when set to `Some(addr)`, the HTTP accept loop performs a
/// bounded dual-bind rebind. B7 is Claimed for the evidenced HTTP scenario;
/// SSH/forge rebind and OpenSSH-class interop are separate gates.
pub type ListenRebindSlot = Arc<Mutex<Option<SocketAddr>>>;

/// Optional page handler consulted for `GET` requests before git HTTP; it
/// answers `Some(response)` for the paths it owns and `None` for the rest
/// (used by `instaweb` for its repository browser pages).
pub type PageHandler = Arc<dyn Fn(&HttpRequest) -> Option<HttpResponse> + Send + Sync>;

#[derive(Clone, Default)]
pub struct ServeHttpOptions {
    /// When true, answer `info/refs` (even with `service=`) as dumb text/plain so
    /// smart clients fall back to dumb HTTP (gitprotocol-http). Used by G29.
    pub dumb_only: bool,
    /// Optional in-process HTTP Basic (G36). Unset = unauthenticated (G15).
    pub basic_auth: Option<BasicAuthConfig>,
    /// Optional live listen rebind target (Partial; polled in accept loop).
    pub rebind_desired: Option<ListenRebindSlot>,
    /// Optional rustls server config for in-process TLS terminate (B9).
    pub tls: Option<Arc<ServerConfig>>,
    /// Optional browser pages served beside git HTTP.
    pub pages: Option<PageHandler>,
    /// When true, disable the built-in `/info/lfs` Batch + Basic Transfer server (`--no-lfs`).
    pub disable_lfs: bool,
    /// When true, `git_dir` is a multi-repository root directory and `pages` handles all routes
    /// (Web UI + `/<repo>.git/...` Smart HTTP/LFS) without opening a single repo at `git_dir`.
    pub multi_repo_root: bool,
    /// Optional cumulative HTTP header-read deadline override (falls back to
    /// `ARKS_HTTP_HEADER_TIMEOUT_SECS`, default 10s).
    pub header_timeout: Option<Duration>,
    /// Optional trusted reverse-proxy CIDR configuration (falls back to
    /// `ARKS_TRUSTED_PROXIES`, default loopback-only).
    pub trusted_proxies: Option<crate::proxy::TrustedProxyConfig>,
    /// Optional per-server shutdown flag (used alongside global `SHUTTING_DOWN` for `/readyz`).
    pub shutdown_flag: Option<Arc<AtomicBool>>,
    /// Optional Bearer token authorizing `/metrics` from non-loopback peers
    /// (falls back to `ARKS_METRICS_TOKEN`).
    pub metrics_token: Option<String>,
    /// When true, `/metrics` requires the Bearer token even from loopback peers (used in tests
    /// and strict deployments).
    pub metrics_require_token: bool,
    /// Optional opt-in BYO GitHub App webhook handler (`--github-app-config <path>`).
    pub github_app_webhook: Option<Arc<crate::github_app_webhook::GithubAppWebhookState>>,
}

impl std::fmt::Debug for ServeHttpOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServeHttpOptions")
            .field("dumb_only", &self.dumb_only)
            .field("basic_auth", &self.basic_auth.as_ref().map(|_| "Some(..)"))
            .field("rebind_desired", &self.rebind_desired.is_some())
            .field("tls", &self.tls.is_some())
            .field("pages", &self.pages.is_some())
            .field("disable_lfs", &self.disable_lfs)
            .field("multi_repo_root", &self.multi_repo_root)
            .field("header_timeout", &self.header_timeout)
            .field("trusted_proxies", &self.trusted_proxies.is_some())
            .field("shutdown_flag", &self.shutdown_flag.is_some())
            .field("metrics_token", &self.metrics_token.is_some())
            .field("metrics_require_token", &self.metrics_require_token)
            .field("github_app_webhook", &self.github_app_webhook.is_some())
            .finish()
    }
}

/// Bind `addr` and serve `git_dir` over smart HTTP until `stop` is set or accept fails.
pub fn serve_http(
    git_dir: impl AsRef<Path>,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
) -> Result<(), ServerError> {
    serve_http_with_opts(git_dir, addr, stop, ServeHttpOptions::default())
}

/// Where the HTTP listener of this process listens, and whether it speaks TLS.
static HTTP_ADDRESS: Mutex<Option<(SocketAddr, bool)>> = Mutex::new(None);

fn set_http_address(addr: SocketAddr, is_tls: bool) {
    *HTTP_ADDRESS.lock().unwrap_or_else(|e| e.into_inner()) = Some((addr, is_tls));
}

/// The address of the HTTP listener for a client that has reached this server at `reached`.
pub(crate) fn http_base_url(reached: Option<IpAddr>) -> String {
    let known = *HTTP_ADDRESS.lock().unwrap_or_else(|e| e.into_inner());
    http_base_url_of(known, reached)
}

fn http_base_url_of(known: Option<(SocketAddr, bool)>, reached: Option<IpAddr>) -> String {
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (addr, is_tls) = known.unwrap_or((SocketAddr::new(loopback, 8080), false));
    let ip = if addr.ip().is_unspecified() {
        reached.map_or(loopback, |ip| ip.to_canonical())
    } else {
        addr.ip()
    };
    let scheme = if is_tls { "https" } else { "http" };
    format!("{scheme}://{}", SocketAddr::new(ip, addr.port()))
}

pub fn serve_http_with_opts(
    git_dir: impl AsRef<Path>,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    opts: ServeHttpOptions,
) -> Result<(), ServerError> {
    let git_dir = git_dir.as_ref().to_path_buf();
    let _ = crate::web_ui::store::sweep_stale_temps(&git_dir, opts.multi_repo_root);
    let mut listener = TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    let is_tls = opts.tls.is_some();
    set_http_address(listener.local_addr().unwrap_or(addr), is_tls);
    let server_active = Arc::new(AtomicUsize::new(0));
    let mut current = addr;
    // A successful rebind keeps prior listeners accepting for this bounded
    // overlap. Accepted handlers are independently owned and always drain.
    let mut draining: Vec<(TcpListener, SocketAddr, Instant)> = Vec::new();
    let mut last_accept_err_log: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        if let Some(slot) = &opts.rebind_desired
            && let Ok(mut g) = slot.lock()
            && let Some(new_addr) = g.take()
            && new_addr != current
        {
            match TcpListener::bind(new_addr) {
                Ok(l) => {
                    if let Err(e) = l.set_nonblocking(true) {
                        eprintln!(
                            "arks serve-http: live rebind Partial bind ok but \
                                         nonblocking fail ({e}); keeping {current}"
                        );
                        *g = Some(new_addr);
                    } else {
                        eprintln!(
                            "arks serve-http: live rebind dual-bind {current} → {new_addr}; \
                                         prior listener draining for 5s"
                        );
                        let old = std::mem::replace(&mut listener, l);
                        draining.push((old, current, Instant::now() + Duration::from_secs(5)));
                        current = new_addr;
                        set_http_address(listener.local_addr().unwrap_or(new_addr), is_tls);
                    }
                }
                Err(e) => {
                    eprintln!(
                        "arks serve-http: live rebind Partial fail {current} → \
                                     {new_addr} ({e}); keeping prior listen"
                    );
                }
            }
        }
        draining.retain(|(_, old_addr, deadline)| {
            if Instant::now() < *deadline {
                true
            } else {
                eprintln!("arks serve-http: rebind drain complete; closing {old_addr}");
                false
            }
        });
        match listener.accept() {
            Ok((stream, _)) => {
                dispatch_accepted_stream(stream, &git_dir, &opts, &server_active);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(e) if is_transient_accept_error(&e) => {
                if last_accept_err_log
                    .map(|t| t.elapsed() >= Duration::from_secs(1))
                    .unwrap_or(true)
                {
                    eprintln!(
                        "arks serve-http: transient accept error on {current} ({e}); backing off"
                    );
                    last_accept_err_log = Some(Instant::now());
                }
                thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => return Err(e.into()),
        }
        for (old_listener, _, _) in &draining {
            match old_listener.accept() {
                Ok((stream, _)) => {
                    dispatch_accepted_stream(stream, &git_dir, &opts, &server_active);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    if last_accept_err_log
                        .map(|t| t.elapsed() >= Duration::from_secs(1))
                        .unwrap_or(true)
                    {
                        eprintln!("arks serve-http: draining listener accept error: {e}");
                        last_accept_err_log = Some(Instant::now());
                    }
                }
            }
        }
    }
    // Graceful shutdown (O-1): stop accepting and wait for in-flight requests to finish
    // up to `ARKS_SHUTDOWN_GRACE_SECS` (default 30s; legacy alias `ARKS_SHUTDOWN_DRAIN_SECS`).
    drop(listener);
    drop(draining);
    let drain_secs = std::env::var("ARKS_SHUTDOWN_GRACE_SECS")
        .or_else(|_| std::env::var("ARKS_SHUTDOWN_DRAIN_SECS"))
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(30);
    let drain_deadline = Instant::now() + Duration::from_secs(drain_secs);
    while server_active.load(Ordering::Acquire) > 0 && Instant::now() < drain_deadline {
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

/// Bind an ephemeral port; return (bound addr, join handle, stop flag).
pub fn spawn_loopback(git_dir: PathBuf) -> Result<LoopbackHttp, ServerError> {
    spawn_loopback_with_opts(git_dir, ServeHttpOptions::default())
}

pub fn spawn_loopback_with_opts(
    git_dir: PathBuf,
    opts: ServeHttpOptions,
) -> Result<LoopbackHttp, ServerError> {
    let _ = crate::web_ui::store::sweep_stale_temps(&git_dir, opts.multi_repo_root);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let server_active = Arc::new(AtomicUsize::new(0));
    let handle = thread::spawn(move || {
        let mut last_accept_err_log: Option<Instant> = None;
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    dispatch_accepted_stream(stream, &git_dir, &opts, &server_active);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(e) if is_transient_accept_error(&e) => {
                    if last_accept_err_log
                        .map(|t| t.elapsed() >= Duration::from_secs(1))
                        .unwrap_or(true)
                    {
                        eprintln!(
                            "arks serve-http: transient loopback accept error ({e}); backing off"
                        );
                        last_accept_err_log = Some(Instant::now());
                    }
                    thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    });
    Ok((addr, stop, handle))
}

fn is_mutating_git_lfs_dav_request(req: &HttpRequest) -> bool {
    let method = req.method.to_ascii_uppercase();
    let is_receive_pack =
        req.path.ends_with("/git-receive-pack") || req.path.contains("/git-receive-pack");
    if is_receive_pack && !matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        return true;
    }
    if crate::lfs::is_lfs_path(&req.path) && method == "PUT" {
        return true;
    }
    matches!(
        method.as_str(),
        "PUT" | "MOVE" | "DELETE" | "LOCK" | "UNLOCK" | "MKCOL"
    )
}

/// Reject cross-origin mutating Git/LFS/WebDAV writes when browser pages are co-hosted (`INT-S03`).
pub(crate) fn check_cross_origin_write(
    opts: &ServeHttpOptions,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    if opts.pages.is_none() || !is_mutating_git_lfs_dav_request(req) {
        return None;
    }
    let Some(origin) = req
        .origin
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty())
    else {
        if req
            .sec_fetch_site
            .as_deref()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("cross-site"))
        {
            return Some(HttpResponse {
                status: 403,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"403 Forbidden: cross-origin write rejected\n".to_vec(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            });
        }
        return None;
    };
    let origin_host = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or("")
        .trim();
    let matches_host = req
        .host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .is_some_and(|h| origin_host.eq_ignore_ascii_case(h));
    if matches_host {
        None
    } else {
        Some(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"403 Forbidden: cross-origin write rejected\n".to_vec(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        })
    }
}

/// Atomically reserve a per-server concurrency slot and dispatch a worker thread (fail-closed on
/// saturation or OS thread exhaustion — never panics and never spawns above `ARKS_HTTP_MAX_CONCURRENCY`).
fn dispatch_accepted_stream(
    mut stream: TcpStream,
    git_dir: &Path,
    opts: &ServeHttpOptions,
    server_active: &Arc<AtomicUsize>,
) {
    let Some(guard) = try_reserve_http_slot_for(server_active, max_http_concurrency()) else {
        send_fast_503(&mut stream);
        return;
    };
    let dir = git_dir.to_path_buf();
    let opts = opts.clone();
    if let Err(e) = thread::Builder::new()
        .name("arks-http-worker".into())
        .spawn(move || {
            let _ = handle_connection(stream, &dir, &opts, guard);
        })
    {
        // Dropping the closure automatically drops `guard` (freeing the slot) and `stream`.
        eprintln!("arks serve-http: worker thread spawn failed ({e}); rejecting connection");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Scheme label for listen banners (`http` or `https`).
pub fn serve_http_scheme(opts: &ServeHttpOptions) -> &'static str {
    if opts.tls.is_some() { "https" } else { "http" }
}

const MAX_KEEP_ALIVE_REQUESTS: usize = 64;
const KEEP_ALIVE_IDLE_SECS: u64 = 5;
