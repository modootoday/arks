//! Core SSR infrastructure: escape-by-default HTML engine, per-request context,
//! mount-aware typed routes, segment router, and ETag-backed embedded asset registry.

pub mod assets;
pub mod ctx;
pub mod html;
pub mod route;
pub mod router;

pub use assets::{AssetRegistry, EmbeddedAsset, core_assets, serve_core_asset};
pub use ctx::{HtmxInfo, MountPrefix, QueryMap, RequestCtx, RouteParams, SessionCtx, UserRole};
pub use html::{Attr, HtmlBuf, Render, SanitizedHtml, TrustedHtml, url_encode_component};
pub use route::{AccessPolicy, AppRoute};
pub use router::{Method, RouteDef, RouteMatch, Router};
