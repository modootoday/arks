//! Standalone compile-time embedded asset registry with deterministic weak ETag
//! (`304 Not Modified`) support, independent of repository discovery.

use crate::http::{HttpRequest, HttpResponse};

const STYLESHEET: &[u8] = include_bytes!("../../web_ui.css");
const HTMX_JS: &[u8] = include_bytes!("../../assets/htmx.min.js");
const DIFF2HTML_JS: &[u8] = include_bytes!("../../assets/diff2html.min.js");
const DIFF2HTML_CSS: &[u8] = include_bytes!("../../assets/diff2html.min.css");
const APP_JS: &[u8] = include_bytes!("../../assets/app.js");
const FAVICON_SVG: &[u8] = include_bytes!("../../assets/favicon.svg");

/// A compile-time embedded static asset served by `arks serve`.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedAsset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
    pub immutable: bool,
}

impl EmbeddedAsset {
    /// Deterministic weak ETag computed via 64-bit FNV-1a over the embedded bytes.
    pub fn weak_etag(&self) -> String {
        let hash = fnv1a64(self.bytes);
        format!("W/\"{hash:016x}\"")
    }
}

/// Core shared Web UI assets embedded in both `v1.0` and `v2.0`.
pub const CORE_ASSETS: &[EmbeddedAsset] = &[
    EmbeddedAsset {
        path: "/style.css",
        content_type: "text/css; charset=utf-8",
        bytes: STYLESHEET,
        immutable: false,
    },
    EmbeddedAsset {
        path: "/assets/htmx.min.js",
        content_type: "application/javascript; charset=utf-8",
        bytes: HTMX_JS,
        immutable: true,
    },
    EmbeddedAsset {
        path: "/assets/diff2html.min.js",
        content_type: "application/javascript; charset=utf-8",
        bytes: DIFF2HTML_JS,
        immutable: true,
    },
    EmbeddedAsset {
        path: "/assets/diff2html.min.css",
        content_type: "text/css; charset=utf-8",
        bytes: DIFF2HTML_CSS,
        immutable: true,
    },
    EmbeddedAsset {
        path: "/assets/app.js",
        content_type: "application/javascript; charset=utf-8",
        bytes: APP_JS,
        immutable: false,
    },
    EmbeddedAsset {
        path: "/favicon.svg",
        content_type: "image/svg+xml",
        bytes: FAVICON_SVG,
        immutable: false,
    },
];

/// `v2.0` Kinetic Graph embedded assets registered alongside [`CORE_ASSETS`].
pub const V2_EXTENSION_ASSETS: &[EmbeddedAsset] = &[
    EmbeddedAsset {
        path: "/assets/kinetic_graph.js",
        content_type: "application/javascript; charset=utf-8",
        bytes: crate::web_ui::kinetic_ui::KINETIC_GRAPH_JS,
        immutable: false,
    },
    EmbeddedAsset {
        path: "/assets/kinetic_graph.css",
        content_type: "text/css; charset=utf-8",
        bytes: crate::web_ui::kinetic_ui::KINETIC_GRAPH_CSS,
        immutable: false,
    },
];

/// Extensible asset registry allowing `v2.0` (e.g. Kinetic Graph assets) to mount
/// additional embedded assets without modifying [`CORE_ASSETS`].
#[derive(Debug, Clone, Default)]
pub struct AssetRegistry {
    extra: Vec<EmbeddedAsset>,
}

impl AssetRegistry {
    pub fn with_core() -> Self {
        Self { extra: Vec::new() }
    }

    pub fn register(&mut self, asset: EmbeddedAsset) -> &mut Self {
        self.extra.push(asset);
        self
    }

    pub fn find(&self, path: &str) -> Option<&EmbeddedAsset> {
        self.extra
            .iter()
            .chain(CORE_ASSETS.iter())
            .chain(V2_EXTENSION_ASSETS.iter())
            .find(|a| a.path == path)
    }

    /// Serve a matching `GET` asset with ETag / `304 Not Modified` and `Cache-Control`.
    pub fn serve(&self, req: &HttpRequest) -> Option<HttpResponse> {
        if req.method != "GET" {
            return None;
        }
        let asset = self.find(req.path.as_str())?;
        Some(build_asset_response(asset, req))
    }
}

/// Return the default core asset slice.
pub const fn core_assets() -> &'static [EmbeddedAsset] {
    CORE_ASSETS
}

/// Serve a core or `v2.0` embedded asset directly (usable in both single-repo and empty multi-repo roots).
pub fn serve_core_asset(req: &HttpRequest) -> Option<HttpResponse> {
    if req.method != "GET" {
        return None;
    }
    let asset = CORE_ASSETS
        .iter()
        .chain(V2_EXTENSION_ASSETS.iter())
        .find(|a| a.path == req.path.as_str())?;
    Some(build_asset_response(asset, req))
}

fn build_asset_response(asset: &EmbeddedAsset, req: &HttpRequest) -> HttpResponse {
    let etag = asset.weak_etag();
    let cache = if asset.immutable {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=86400"
    };
    if let Some(inm) = req.header("if-none-match") {
        let matched = inm
            .split(',')
            .any(|tag| tag.trim() == etag || tag.trim() == "*");
        if matched {
            return HttpResponse {
                status: 304,
                content_type: asset.content_type.into(),
                body: Vec::new(),
                www_authenticate: None,
                extra_headers: vec![
                    ("ETag".into(), etag),
                    ("Cache-Control".into(), cache.into()),
                    ("X-Content-Type-Options".into(), "nosniff".into()),
                ],
            };
        }
    }
    HttpResponse {
        status: 200,
        content_type: asset.content_type.into(),
        body: asset.bytes.to_vec(),
        www_authenticate: None,
        extra_headers: vec![
            ("ETag".into(), etag),
            ("Cache-Control".into(), cache.into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_assets_serve_200_and_304_on_matching_etag() {
        let req = HttpRequest::new("GET", "/assets/app.js", "", Vec::new());
        let resp = serve_core_asset(&req).expect("app.js must be served");
        assert_eq!(resp.status, 200);
        assert!(!resp.body.is_empty());
        let etag = resp
            .extra_headers
            .iter()
            .find(|(k, _)| k == "ETag")
            .map(|(_, v)| v.clone())
            .expect("ETag header missing");

        let req_304 = HttpRequest::new("GET", "/assets/app.js", "", Vec::new())
            .with_header("If-None-Match", etag);
        let resp_304 = serve_core_asset(&req_304).expect("304 expected");
        assert_eq!(resp_304.status, 304);
        assert!(resp_304.body.is_empty());
    }

    #[test]
    fn registry_supports_v2_extension_assets() {
        let mut reg = AssetRegistry::with_core();
        reg.register(EmbeddedAsset {
            path: "/assets/kinetic_graph.js",
            content_type: "application/javascript; charset=utf-8",
            bytes: b"// kinetic",
            immutable: false,
        });
        let req = HttpRequest::new("GET", "/assets/kinetic_graph.js", "", Vec::new());
        let resp = reg.serve(&req).expect("extension asset served");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"// kinetic");
    }
}
