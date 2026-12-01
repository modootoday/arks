//! Single-source HTTP security and caching headers for `arks serve` Web UI responses
//! (governed by `web-platform-baseline.sot.md` WP-HDR-1..4 and WP-CACHE-1).
//!
//! Git Smart HTTP (`info/refs`, `git-upload-pack`, `git-receive-pack`), Git LFS (`info/lfs/*`),
//! and WebDAV paths are intentionally excluded from these HTML headers.

/// Strict Content-Security-Policy for HTTP Web UI responses (WP-HDR-1).
pub const WEB_UI_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; manifest-src 'self'; worker-src 'self'";

/// Strict Content-Security-Policy for HTTPS Web UI responses (adds `upgrade-insecure-requests`).
pub const WEB_UI_CSP_HTTPS: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; manifest-src 'self'; worker-src 'self'; upgrade-insecure-requests";

/// Permissions-Policy header (WP-HDR-2).
pub const PERMISSIONS_POLICY: &str =
    "camera=(), microphone=(), geolocation=(), payment=(), usb=(), interest-cohort=()";

/// Cross-Origin-Opener-Policy header (WP-HDR-2).
pub const COOP: &str = "same-origin";

/// Cross-Origin-Resource-Policy header (WP-HDR-2).
pub const CORP: &str = "same-origin";

/// X-Content-Type-Options header (WP-HDR-3).
pub const X_CONTENT_TYPE_OPTIONS: &str = "nosniff";

/// X-Frame-Options header (WP-HDR-3).
pub const X_FRAME_OPTIONS: &str = "DENY";

/// Referrer-Policy header (WP-HDR-3).
pub const REFERRER_POLICY: &str = "strict-origin-when-cross-origin";

/// Strict-Transport-Security header (HTTPS only, WP-HDR-3).
pub const HSTS: &str = "max-age=31536000; includeSubDomains";

/// Return the standard HTML security header pairs for `arks serve` Web UI responses.
pub fn html_security_headers(is_https: bool) -> Vec<(String, String)> {
    let csp = if is_https {
        WEB_UI_CSP_HTTPS
    } else {
        WEB_UI_CSP
    };
    vec![
        ("Content-Security-Policy".into(), csp.into()),
        ("Permissions-Policy".into(), PERMISSIONS_POLICY.into()),
        ("Cross-Origin-Opener-Policy".into(), COOP.into()),
        ("Cross-Origin-Resource-Policy".into(), CORP.into()),
        (
            "X-Content-Type-Options".into(),
            X_CONTENT_TYPE_OPTIONS.into(),
        ),
        ("X-Frame-Options".into(), X_FRAME_OPTIONS.into()),
        ("Referrer-Policy".into(), REFERRER_POLICY.into()),
    ]
}

/// Return HTML `Cache-Control` and `Vary` headers (WP-CACHE-1).
///
/// Authenticated responses use `no-store`; anonymous HTML uses `private, no-cache`.
/// Both emit `Vary: HX-Request, Cookie` so HTMX partials and session states never collide.
pub fn html_cache_headers(has_session: bool) -> Vec<(String, String)> {
    let cc = if has_session {
        "no-store"
    } else {
        "private, no-cache"
    };
    vec![
        ("Cache-Control".into(), cc.into()),
        ("Vary".into(), "HX-Request, Cookie".into()),
    ]
}

/// Returns `true` if `path` belongs to Git Smart/Dumb HTTP, Git LFS, or WebDAV
/// and must never receive Web UI HTML security headers.
pub fn is_git_wire_path(path: &str) -> bool {
    path.contains("/info/refs")
        || path.contains("/git-upload-pack")
        || path.contains("/git-receive-pack")
        || path.contains("/info/lfs/")
        || path.starts_with("/objects/")
        || path.contains("/objects/")
        || path == "/HEAD"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csp_contains_all_required_directives() {
        for directive in [
            "default-src 'self'",
            "script-src 'self'",
            "style-src 'self'",
            "img-src 'self' data:",
            "connect-src 'self'",
            "font-src 'self'",
            "object-src 'none'",
            "base-uri 'none'",
            "form-action 'self'",
            "frame-ancestors 'none'",
            "manifest-src 'self'",
            "worker-src 'self'",
        ] {
            assert!(
                WEB_UI_CSP.contains(directive),
                "missing CSP directive: {directive}"
            );
            assert!(
                WEB_UI_CSP_HTTPS.contains(directive),
                "missing HTTPS CSP directive: {directive}"
            );
        }
        assert!(!WEB_UI_CSP.contains("upgrade-insecure-requests"));
        assert!(WEB_UI_CSP_HTTPS.contains("upgrade-insecure-requests"));
    }

    #[test]
    fn cache_headers_distinguish_authenticated_and_anonymous() {
        let auth = html_cache_headers(true);
        assert!(auth.contains(&("Cache-Control".into(), "no-store".into())));
        assert!(auth.contains(&("Vary".into(), "HX-Request, Cookie".into())));

        let anon = html_cache_headers(false);
        assert!(anon.contains(&("Cache-Control".into(), "private, no-cache".into())));
        assert!(anon.contains(&("Vary".into(), "HX-Request, Cookie".into())));
    }

    #[test]
    fn git_wire_paths_are_excluded() {
        assert!(is_git_wire_path("/info/refs"));
        assert!(is_git_wire_path("/repo.git/info/refs"));
        assert!(is_git_wire_path("/repo.git/git-upload-pack"));
        assert!(is_git_wire_path("/repo.git/git-receive-pack"));
        assert!(is_git_wire_path("/repo.git/info/lfs/objects/batch"));
        assert!(!is_git_wire_path("/"));
        assert!(!is_git_wire_path("/alpha/issues"));
        assert!(!is_git_wire_path("/api/v1/openapi.json"));
    }
}
