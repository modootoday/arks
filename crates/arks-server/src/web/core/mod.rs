//! Core SSR infrastructure: escape-by-default HTML engine, per-request context,
//! mount-aware typed routes, segment router, and ETag-backed embedded asset registry.

pub mod assets;
pub mod ctx;
pub mod headers;
pub mod html;
pub mod pwa;
pub mod route;
pub mod router;

pub use assets::{
    AssetRegistry, EmbeddedAsset, core_asset_url, core_assets, core_manifest_hash, serve_core_asset,
};
pub use ctx::{HtmxInfo, MountPrefix, QueryMap, RequestCtx, RouteParams, SessionCtx, UserRole};
pub use headers::{
    COOP, CORP, HSTS, PERMISSIONS_POLICY, REFERRER_POLICY, WEB_UI_CSP, WEB_UI_CSP_HTTPS,
    X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS, html_cache_headers, html_security_headers,
    is_git_wire_path,
};
pub use html::{Attr, HtmlBuf, Render, SanitizedHtml, TrustedHtml, url_encode_component};
pub use pwa::{pwa_enabled, serve_pwa_route};
pub use route::{AccessPolicy, AppRoute};
pub use router::{Method, RouteDef, RouteMatch, Router, format_allow_header};
