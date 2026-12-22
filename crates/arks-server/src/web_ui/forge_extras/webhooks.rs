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
    if host_port.is_empty() {
        return None;
    }
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let (host, tail) = bracketed.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().ok()?,
            None if tail.is_empty() => default_port,
            None => return None,
        };
        if host.is_empty() {
            return None;
        }
        return Some((host.to_ascii_lowercase(), port));
    }
    match host_port.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let port = p.parse::<u16>().ok()?;
            Some((h.to_ascii_lowercase(), port))
        }
        _ => Some((host_port.to_ascii_lowercase(), default_port)),
    }
}

/// Returns `true` when `url` targets a forbidden scheme or private/metadata IP range (SSRF guard).
pub fn is_ssrf_blocked_url_strict(url: &str, allow_loopback: bool) -> bool {
    let Some((host, _)) = parse_http_host_and_port(url) else {
        return true;
    };
    if host.is_empty()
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
    match ip {
        std::net::IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return !allow_loopback;
            }
            v4.octets()[0] == 0
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(std::net::IpAddr::V4(v4), allow_loopback);
            }
            if v6.is_loopback() {
                return !allow_loopback;
            }
            if v6.is_unspecified() {
                return true;
            }
            if let Some(v4) = v6.to_ipv4() {
                return is_forbidden_ip(std::net::IpAddr::V4(v4), allow_loopback);
            }
            let seg0 = v6.segments()[0];
            v6.is_multicast() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
        }
    }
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
        if let Ok(mut map) = loopback_webhook_allowlist().lock()
            && let Some(count) = map.get_mut(&self.key)
        {
            if *count <= 1 {
                map.remove(&self.key);
            } else {
                *count -= 1;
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

impl<F> ureq::Resolver for SsrfGuardedResolver<F>
where
    F: Fn(&str) -> std::io::Result<Vec<std::net::SocketAddr>> + Send + Sync,
{
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
        let addrs = (self.lookup)(netloc)?;
        if addrs.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                "webhook target resolved to no addresses",
            ));
        }
        if !self.allow_private
            && addrs
                .iter()
                .any(|addr| is_forbidden_ip(addr.ip(), self.allow_loopback))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "webhook target blocked by SSRF guard",
            ));
        }
        Ok(addrs)
    }
}

fn is_ssrf_permission_denied(transport: &ureq::Transport) -> bool {
    if transport.kind() != ureq::ErrorKind::Dns {
        return false;
    }
    let mut cur = std::error::Error::source(transport);
    while let Some(err) = cur {
        if let Some(io_err) = err.downcast_ref::<std::io::Error>()
            && io_err.kind() == std::io::ErrorKind::PermissionDenied
        {
            return true;
        }
        cur = std::error::Error::source(err);
    }
    false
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
    resolver: impl ureq::Resolver + 'static,
) -> u16 {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .resolver(resolver)
        .timeout_connect(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(5))
        .build();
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
            .set("Content-Type", "application/json")
            .set("User-Agent", "arks-webhook/1.0")
            .set("X-Arks-Event", event)
            .set("X-Arks-Signature-256", sig)
            .set("X-GitHub-Event", event)
            .set("X-GitHub-Delivery", &msg_id)
            .set("X-Hub-Signature-256", sig)
            .set("webhook-id", &msg_id)
            .set("webhook-timestamp", &ts.to_string())
            .set("webhook-signature", &std_sig)
            .send_string(body)
        {
            Ok(resp) => return resp.status(),
            Err(ureq::Error::Status(code, _)) => {
                last_status = code;
                if code < 500 {
                    return code;
                }
            }
            Err(ureq::Error::Transport(transport)) => {
                if is_ssrf_permission_denied(&transport) {
                    return 403;
                }
                last_status = 0;
            }
        }
    }
    last_status
}
