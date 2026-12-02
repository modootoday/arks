use crate::http::{HttpRequest, HttpResponse};
use crate::web_ui::store::{
    ForgeStore, WebhookDelivery, WebhookRecord, now_unix, parse_form_urlencoded,
};
use crate::web_ui::{ActiveTab, RepoContext, format_timestamp, html_escape, render_page};
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::net::ToSocketAddrs;

/// Pure-Rust RFC 2104 HMAC-SHA256 hex digest (zero external crates).
pub fn hmac_sha256_hex(secret: &[u8], message: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut key = [0u8; BLOCK];
    if secret.len() > BLOCK {
        let h = Sha256::digest(secret);
        key[..32].copy_from_slice(&h);
    } else {
        key[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let digest = outer.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Render `GET /settings/webhooks`.
pub fn render_webhooks(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let mut rows = String::new();
    for wh in &store.webhooks {
        rows.push_str(&format!(
            "<tr><td><strong>{}</strong> <span class=\"badge\">{}</span></td>\
             <td class=\"u-right u-flex u-gap-1 u-end\">\
               <form method=\"post\" action=\"{m}/settings/webhooks/{}/test\">\
                 {csrf}\
                 <button class=\"btn\" type=\"submit\">Send Ping</button></form>\
               <form method=\"post\" action=\"{m}/settings/webhooks/{}/delete\">\
                 {csrf}\
                 <button class=\"btn\" type=\"submit\">Delete</button></form></td></tr>",
            html_escape(&wh.url),
            html_escape(&wh.events.join(",")),
            wh.id,
            wh.id,
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"2\" class=\"muted\">No webhooks configured.</td></tr>");
    }
    let mut del_rows = String::new();
    for d in store.webhook_deliveries.iter().rev().take(15) {
        del_rows.push_str(&format!(
            "<tr><td>Hook #{} · <code>{}</code></td><td>HTTP {}</td><td class=\"muted\">{}</td></tr>",
            d.webhook_id,
            html_escape(&d.event),
            d.status,
            html_escape(&format_timestamp(d.created_at)),
        ));
    }
    if del_rows.is_empty() {
        del_rows.push_str("<tr><td colspan=\"3\" class=\"muted\">No deliveries yet.</td></tr>");
    }

    let body = format!(
        "<div class=\"toolbar\"><strong>Webhooks (HMAC-SHA256)</strong></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Configured Webhooks</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Add Webhook</strong></div>\
         <form class=\"card-body u-flex u-gap-2 u-wrap\" method=\"post\" action=\"{m}/settings/webhooks\">\
           {csrf}\
           <input class=\"input u-grow-2\" type=\"url\" name=\"url\" placeholder=\"http://127.0.0.1:9000/hook\" required />\
           <input class=\"input\" type=\"text\" name=\"secret\" placeholder=\"HMAC secret\" />\
           <input class=\"input\" type=\"text\" name=\"events\" value=\"push,issues,pull_request,release\" />\
           <button class=\"btn btn-primary\" type=\"submit\">Add Webhook</button>\
         </form></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Recent Deliveries</strong></div>\
         <table class=\"tree-table\">{del_rows}</table></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Webhooks — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/webhooks`.
pub fn handle_create_webhook(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let url = form.get("url").map(|s| s.trim()).unwrap_or("");
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid URL",
            "Webhook URL must start with http:// or https://",
        );
    }
    let secret = form.get("secret").cloned().unwrap_or_default();
    let events: Vec<String> = form
        .get("events")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_else(|| vec!["push".into()]);
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let id = store.next_webhook_id.max(1);
    store.next_webhook_id = id + 1;
    store.webhooks.push(WebhookRecord {
        id,
        url: url.to_string(),
        secret,
        events,
        active: true,
        created_at: now_unix(),
    });
    let _ = store.commit();
    ctx.redirect("/settings/webhooks")
}

/// Handle `POST /settings/webhooks/<id>/delete`.
pub fn handle_delete_webhook(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        store.webhooks.retain(|w| w.id != id);
        let _ = store.commit();
    }
    ctx.redirect("/settings/webhooks")
}

/// Handle `POST /settings/webhooks/<id>/test` delivering an HMAC-SHA256 signed ping.
pub fn handle_test_webhook(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return ctx.redirect("/settings/webhooks");
    };
    let wh = {
        let store = ctx.forge_store(repo.common_dir());
        store.webhooks.iter().find(|w| w.id == id).cloned()
    };
    let Some(wh) = wh else {
        return ctx.redirect("/settings/webhooks");
    };
    let payload = serde_json::json!({
        "event": "ping",
        "repository": ctx.name,
        "timestamp": now_unix(),
    })
    .to_string();
    let sig_header = format!(
        "sha256={}",
        hmac_sha256_hex(wh.secret.as_bytes(), payload.as_bytes())
    );
    let status =
        deliver_webhook_ureq_for(repo.common_dir(), &wh.url, "ping", &sig_header, &payload);
    let _ = ForgeStore::update(repo.common_dir(), |store| {
        let del_id = store
            .webhook_deliveries
            .iter()
            .map(|d| d.id)
            .max()
            .unwrap_or(0)
            + 1;
        store.webhook_deliveries.push(WebhookDelivery {
            id: del_id,
            webhook_id: id,
            event: "ping".into(),
            status,
            created_at: now_unix(),
        });
    });
    ctx.redirect("/settings/webhooks")
}

/// Dispatch an HMAC-SHA256 signed webhook event to all active webhooks subscribed to `event` (or `*`),
/// recording each delivery in `ForgeStore`.
pub fn dispatch_webhook_event(common_dir: &std::path::Path, event: &str, payload_json: &str) {
    let store = ForgeStore::load_shared(common_dir);
    let targets: Vec<(u64, String, String)> = store
        .webhooks
        .iter()
        .filter(|w| {
            w.active && (w.events.iter().any(|e| e == "*" || e == event) || w.events.is_empty())
        })
        .map(|w| (w.id, w.url.clone(), w.secret.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let delivered_at = now_unix();
    let mut recorded = Vec::new();
    for (wh_id, url, secret) in &targets {
        let sig = format!(
            "sha256={}",
            hmac_sha256_hex(secret.as_bytes(), payload_json.as_bytes())
        );
        // Real HTTP/HTTPS POST delivery with HMAC-SHA256 signature; records honest HTTP status (0 on network error).
        let status_code = deliver_webhook_ureq_for(common_dir, url, event, &sig, payload_json);
        recorded.push((*wh_id, status_code));
    }
    let _ = ForgeStore::update(common_dir, |s| {
        for (wh_id, status_code) in recorded {
            let next_del_id = s.webhook_deliveries.iter().map(|d| d.id).max().unwrap_or(0) + 1;
            s.webhook_deliveries.push(WebhookDelivery {
                id: next_del_id,
                webhook_id: wh_id,
                event: event.to_string(),
                status: status_code,
                created_at: delivered_at,
            });
        }
    });
}

fn parse_http_host_and_port(url: &str) -> Option<(String, u16)> {
    let (rest, default_port) = if let Some(r) = url.strip_prefix("http://") {
        (r, 80u16)
    } else {
        (url.strip_prefix("https://")?, 443u16)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority).trim();
    let (host, port_opt) = arks_net::ipv6::parse_authority_host_port(host_port).ok()?;
    Some((host.to_ascii_lowercase(), port_opt.unwrap_or(default_port)))
}

/// Returns `true` when `url` targets a forbidden scheme or private/metadata IP range (SSRF guard).
pub fn is_ssrf_blocked_url_strict(url: &str, allow_loopback: bool) -> bool {
    let Some((host, _)) = parse_http_host_and_port(url) else {
        return true;
    };
    if host.is_empty()
        || host.contains('%')
        || host == "metadata.google.internal"
        || host == "metadata"
        || host.ends_with(".internal")
    {
        return true;
    }
    if host == "localhost" || host.ends_with(".localhost") {
        return !allow_loopback;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return is_forbidden_ip(ip, allow_loopback);
    }
    false
}

fn is_forbidden_ip(ip: std::net::IpAddr, allow_loopback: bool) -> bool {
    arks_net::ipv6::is_forbidden_ssrf_ip(ip, false, allow_loopback)
}

/// Default SSRF check (fail-closed for loopback & private ranges unless explicitly allowed via
/// `ARKS_WEBHOOK_ALLOW_LOOPBACK=1` or `ARKS_WEBHOOK_ALLOW_PRIVATE=1`).
pub fn is_ssrf_blocked_url(url: &str) -> bool {
    if std::env::var("ARKS_WEBHOOK_ALLOW_PRIVATE").as_deref() == Ok("1") {
        return false;
    }
    let allow_loopback = std::env::var("ARKS_WEBHOOK_ALLOW_LOOPBACK").as_deref() == Ok("1");
    is_ssrf_blocked_url_strict(url, allow_loopback)
}

#[cfg(test)]
pub(super) fn check_resolved_dns_ssrf(
    url: &str,
    allow_private: bool,
    allow_loopback: bool,
) -> Result<(), u16> {
    if allow_private {
        return Ok(());
    }
    if is_ssrf_blocked_url_strict(url, allow_loopback) {
        return Err(403);
    }
    let Some((host, port)) = parse_http_host_and_port(url) else {
        return Err(403);
    };
    let addrs: Vec<std::net::SocketAddr> = match (host.as_str(), port).to_socket_addrs() {
        Ok(it) => it.collect(),
        Err(_) => return Err(0),
    };
    if addrs.is_empty() {
        return Err(0);
    }
    if addrs
        .iter()
        .any(|addr| is_forbidden_ip(addr.ip(), allow_loopback))
    {
        return Err(403);
    }
    Ok(())
}

fn loopback_webhook_allowlist()
-> &'static std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, usize>> {
    static ALLOWLIST: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, usize>>,
    > = std::sync::OnceLock::new();
    ALLOWLIST.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

fn canonical_webhook_repo_key(common_dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf())
}

/// RAII guard permitting loopback webhook delivery strictly for a single repository `common_dir`
/// without mutating process-wide environment variables.
pub struct LoopbackWebhookGuard {
    key: std::path::PathBuf,
}

impl Drop for LoopbackWebhookGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = loopback_webhook_allowlist().lock() {
            if let Some(count) = map.get_mut(&self.key) {
                if *count <= 1 {
                    map.remove(&self.key);
                } else {
                    *count -= 1;
                }
            }
        }
    }
}

/// Explicitly allow loopback webhook targets for `common_dir` while the returned guard is alive.
pub fn allow_loopback_webhooks_for_repo(common_dir: &std::path::Path) -> LoopbackWebhookGuard {
    let key = canonical_webhook_repo_key(common_dir);
    if let Ok(mut map) = loopback_webhook_allowlist().lock() {
        *map.entry(key.clone()).or_insert(0) += 1;
    }
    LoopbackWebhookGuard { key }
}

fn is_loopback_allowed_for_repo(common_dir: &std::path::Path) -> bool {
    let key = canonical_webhook_repo_key(common_dir);
    loopback_webhook_allowlist()
        .lock()
        .map(|map| map.get(&key).copied().unwrap_or(0) > 0)
        .unwrap_or(false)
}

fn deliver_webhook_ureq_for(
    common_dir: &std::path::Path,
    url: &str,
    event: &str,
    sig: &str,
    body: &str,
) -> u16 {
    let allow_private = std::env::var("ARKS_WEBHOOK_ALLOW_PRIVATE").as_deref() == Ok("1");
    let allow_loopback = allow_private
        || std::env::var("ARKS_WEBHOOK_ALLOW_LOOPBACK").as_deref() == Ok("1")
        || is_loopback_allowed_for_repo(common_dir);
    deliver_webhook_ureq_with_policy(url, event, sig, body, allow_private, allow_loopback)
}

fn std_socket_lookup(netloc: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
    netloc.to_socket_addrs().map(|it| it.collect())
}

pub(super) struct SsrfGuardedResolver<F> {
    pub(super) allow_private: bool,
    pub(super) allow_loopback: bool,
    pub(super) lookup: F,
}

impl<F> std::fmt::Debug for SsrfGuardedResolver<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SsrfGuardedResolver")
            .field("allow_private", &self.allow_private)
            .field("allow_loopback", &self.allow_loopback)
            .finish()
    }
}

impl<F> ureq::unversioned::resolver::Resolver for SsrfGuardedResolver<F>
where
    F: Fn(&str) -> std::io::Result<Vec<std::net::SocketAddr>> + Send + Sync + 'static,
{
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let Some(scheme) = uri.scheme() else {
            return Err(ureq::Error::HostNotFound);
        };
        let Some(authority) = uri.authority() else {
            return Err(ureq::Error::HostNotFound);
        };
        let Some(netloc) =
            ureq::unversioned::resolver::DefaultResolver::host_and_port(scheme, authority)
        else {
            return Err(ureq::Error::HostNotFound);
        };
        let addrs = (self.lookup)(&netloc).map_err(ureq::Error::Io)?;
        if addrs.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        if addrs.iter().any(|addr| {
            arks_net::ipv6::is_forbidden_ssrf_ip(addr.ip(), self.allow_private, self.allow_loopback)
        }) {
            return Err(ureq::Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "webhook target blocked by SSRF guard",
            )));
        }
        let mut resolved = self.empty();
        for addr in addrs.into_iter().take(16) {
            resolved.push(addr);
        }
        Ok(resolved)
    }
}

pub(super) fn deliver_webhook_ureq_with_policy(
    url: &str,
    event: &str,
    sig: &str,
    body: &str,
    allow_private: bool,
    allow_loopback: bool,
) -> u16 {
    if !allow_private && is_ssrf_blocked_url_strict(url, allow_loopback) {
        return 403;
    }
    let resolver = SsrfGuardedResolver {
        allow_private,
        allow_loopback,
        lookup: std_socket_lookup,
    };
    deliver_webhook_ureq_with_resolver(url, event, sig, body, resolver)
}

/// Compute Standard Webhooks signature header (`v1,<base64(HMAC-SHA256(secret, "{id}.{ts}.{body}"))>`).
pub fn standard_webhook_signature(secret: &str, msg_id: &str, ts: i64, body: &str) -> String {
    use base64::Engine as _;
    let payload = format!("{msg_id}.{ts}.{body}");
    let mac_hex = hmac_sha256_hex(secret.as_bytes(), payload.as_bytes());
    let mut mac_bytes = [0u8; 32];
    for (i, slot) in mac_bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&mac_hex[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(mac_bytes);
    format!("v1,{b64}")
}

pub(super) fn deliver_webhook_ureq_with_resolver(
    url: &str,
    event: &str,
    sig: &str,
    body: &str,
    resolver: impl ureq::unversioned::resolver::Resolver + 'static,
) -> u16 {
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(std::time::Duration::from_secs(3)))
        .timeout_global(Some(std::time::Duration::from_secs(5)))
        .build();
    let agent = ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        resolver,
    );
    let ts = now_unix();
    let msg_id = format!("msg_{ts}_{}", body.len());
    let std_sig = standard_webhook_signature(sig, &msg_id, ts, body);
    let backoffs_ms = [0u64, 50, 150];
    let mut last_status = 0u16;
    for (attempt, delay_ms) in backoffs_ms.iter().enumerate() {
        if attempt > 0 && *delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(*delay_ms));
        }
        match agent
            .post(url)
            .header("Content-Type", "application/json")
            .header("User-Agent", "arks-webhook/1.0")
            .header("X-Arks-Event", event)
            .header("X-Arks-Signature-256", sig)
            .header("X-GitHub-Event", event)
            .header("X-GitHub-Delivery", &msg_id)
            .header("X-Hub-Signature-256", sig)
            .header("webhook-id", &msg_id)
            .header("webhook-timestamp", &ts.to_string())
            .header("webhook-signature", &std_sig)
            .send(body)
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                last_status = code;
                if code < 500 {
                    return code;
                }
            }
            Err(ureq::Error::Io(ref io_err))
                if io_err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                return 403;
            }
            Err(_) => {
                last_status = 0;
            }
        }
    }
    last_status
}
