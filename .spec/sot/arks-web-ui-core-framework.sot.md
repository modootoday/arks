---
id: sot:root/arks-web-ui-core-framework
title: arks embedded Rust SSR Web UI core framework interface and dual-line rollout
status: active
created: 2026-11-30T10:25:00Z
updated: 2026-11-30T10:25:00Z
tags: [web-ui, ssr, framework, csp, security, serve, multi-repo, htmx, maintainability, dual-line]
verify: manual
rel:
  depends_on:
    - sot:root/arks-self-host-server
    - sot:root/arks-server
    - sot:root/crate-architecture
    - sot:root/structural-conventions
    - sot:root/product-verification-clean-room
  governs:
    - crates/arks-server/src/web/
    - crates/arks-server/src/web_ui/
    - crates/arks-server/src/web_ui.css
    - crates/arks-server/src/assets/app.js
---

# arks embedded Rust SSR Web UI core framework interface and dual-line rollout

Version **0.1.0**. Normative architecture and core interface contract for the embedded Rust
server-side rendered (SSR) Web UI inside `arks-server` (`arks serve`), shared across both
the `v1.0` (`1.x` GA maintenance) and `v2.0` (`2.x` next-major) release lines.

Honesty status: **design / Partial** until Phase 1–4 migration completes and Docker
clean-room + real-browser strict-CSP verification receipts are recorded per
[[sot:root/product-verification-clean-room]]. Host unit tests are advisory evidence only.

## 1. Problem statement & audit baseline

Audit of the embedded Web UI (`crates/arks-server/src/web_ui/`) across `v1.0` (~14k LOC)
and `v2.0` (~19.9k LOC) identified structural maintainability and security defects:

1. **Strict CSP vs inline styles (P0):** `WEB_UI_CSP = "default-src 'self'; script-src 'self'"`
   forbids inline styles under CSP Level 3 fallback, yet 165 (`v1.0`) to 177 (`v2.0`)
   `style="..."` attributes exist across HTML renderers and are silently blocked by browsers.
2. **Opt-in escaping via `format!()` (P0):** Dynamic values rely on 318–359 manual
   `html_escape()` calls inside raw `format!()` / `push_str()` strings, with zero
   compile-time protection against XSS omission or malformed markup.
3. **Post-render HTML string rewriting (P0):** `decorate_html_for_session()` mutates
   rendered HTML strings to inject session badges and `_csrf` hidden inputs, and
   `rewrite_repo_prefix_html()` rewrites root-relative attributes after render for
   multi-repo mounts. Client-side `app.js` shortcuts (`/issues`, `/pulls`) bypass rewriting
   and break under `/<repo>/...`, while empty multi-repo roots fail to serve `/assets/*`.
4. **Imperative routing & duplicate I/O (P1):** 80+ routes are dispatched through nested
   `if`/`strip_prefix` chains; `HttpRequest` lacks general header lookup (`HX-Request`,
   `HX-Boosted`, `HX-Target`, `If-None-Match`, `X-CSRF-Token`); `ForgeStore::load_shared`
   runs multiple times per request; and `app.js` binds duplicate conflicting `/` listeners.

## 2. Hard constraints

- **Single binary, zero Node.js, zero external CDN:** All HTML, CSS, JS, and SVG assets
  MUST remain compile-time embedded (`include_str!` / `include_bytes!`).
- **Zero new external Cargo dependencies:** The core SSR framework MUST be implemented in
  pure workspace Rust (`std` + existing workspace crates) to preserve `0/135` OSV/RustSec
  hygiene, MSRV `1.88`, and release thin-LTO build budgets.
- **Strict CSP enforcement:** Every HTML response MUST emit
  `Content-Security-Policy: default-src 'self'; script-src 'self'` (plus `X-Content-Type-Options: nosniff`,
  `X-Frame-Options: DENY`, `Referrer-Policy: same-origin`) with **zero inline `style="..."`**
  and **zero inline `on*="..."`** attributes in core-rendered output.
- **Zero product `git`/`gh` subprocesses:** Unchanged (`rules/30`).
- **Protocol non-interference:** Git Smart/Dumb HTTP (`info/refs`, `git-upload-pack`,
  `git-receive-pack`, `objects/`, `HEAD`), WebDAV, and Git LFS (`info/lfs/`) MUST never be
  intercepted by Web UI routing.
- **Crate & module boundary:** Core interfaces live under `crates/arks-server/src/web/`
  (`core/`, `ui/`, `views/`) with zero circular dependency on Kinetic or legacy `web_ui/`
  modules, preserving a clean extraction seam to a future `crates/arks-web` crate if needed.

## 3. Core framework interfaces (`crates/arks-server/src/web/`)

### 3.1 HTTP header extension (`arks-server::http` / `serve`)

`HttpRequest` MUST preserve all existing fields and `HttpRequest::new()` compatibility while
adding case-insensitive `headers: Vec<(String, String)>` and `header(&self, name: &str) -> Option<&str>`.
`serve.rs` MUST populate `headers` during HTTP/1.x request parsing so Web UI middleware can
inspect `HX-Request`, `HX-Boosted`, `HX-Target`, `HX-Trigger`, `Accept`, `If-None-Match`,
and `X-CSRF-Token`.

### 3.2 Escape-by-default SSR engine (`web::core::html`)

- `HtmlBuf`: Single-allocation HTML writer (`String` wrapper) providing `text(&str)`
  (always HTML-entity-escaped), `raw_trusted(TrustedHtml)`, `raw_sanitized(&SanitizedHtml)`,
  `el(tag, attrs, children)`, and `void_el(tag, attrs)`.
- `TrustedHtml(&'static str)`: Sealed compile-time literal wrapper for audited static SVG
  icons and static chrome fragments; MUST NOT accept arbitrary runtime `String`.
- `SanitizedHtml`: Explicit wrapper for audited dynamic HTML producers (syntax highlighter
  and sanitized Markdown renderer).
- `Render` trait: `fn render_to(&self, out: &mut HtmlBuf);` implemented by default with
  mandatory HTML escaping for `&str`, `String`, numeric scalars, `Option<T>`, slices, and
  closures.
- `Attr<'a>`: Typed attribute enum (`Class`, `Id`, `Href`, `Src`, `Action`, `Method`,
  `Name`, `Value`, `Type`, `Placeholder`, `Title`, `Rel`, `Role`, `Target`, `Alt`,
  `Width`, `Height`, `Rows`, `Colspan`, `Data(&'static str, &'a str)`,
  `Aria(&'static str, &'a str)`, `Hx(&'static str, &'a str)`, boolean flags `Required`,
  `Hidden`, `Disabled`, `Checked`, `Selected`, `Defer`). `Attr` MUST NOT expose inline
  `style` or `on*` event handler constructors.

### 3.3 Request context, mount prefix & HTMX negotiation (`web::core::ctx`)

- `MountPrefix`: Normalized mount prefix (`""` for single-repo root, `"/<repo>"` for
  multi-repo child, or reverse-proxy `base_path`). `MountPrefix::path(rel)` and
  `MountPrefix::asset(path)` generate root-safe URLs at render time, eliminating
  post-render `rewrite_repo_prefix_html()`.
- `HtmxInfo`: Parsed once from `HttpRequest::header(...)` (`is_htmx`, `is_boosted`,
  `target`, `trigger`, `current_url`).
- `SessionCtx`: Authenticated username, role, and bound CSRF token resolved once per
  request, eliminating post-render `decorate_html_for_session()`.
- `RequestCtx<'a>`: Aggregates `req`, `params: RouteParams`, `query: QueryMap`, `mount`,
  `htmx`, `session`, and `store: Option<Arc<ForgeStore>>` so handlers perform one store
  load per request.

### 3.4 Declarative router, typed routes & access policies (`web::core::route`, `router`)

- `AppRoute<'a>`: Typed route enum generating percent-encoded, mount-prefixed URLs via
  `RequestCtx::url(AppRoute)` across both `1.x` routes and optional extension routes
  (`Custom(&'a str)` for `v2.0` `/graph`, `/stacks`, `/agents/topology`).
- `AccessPolicy`: `Public`, `ReadRepo`, `WriteRepo`, `WriteRepoUnarchive`, `Admin`.
- `Router`: Segment-based matcher supporting static segments, named parameters (`:id`,
  `:branch`), and tail wildcards (`*path`), returning typed `RouteMatch` (`Matched`,
  `MethodNotAllowed(allow)`, `NotFound`).

### 3.5 Standalone asset registry (`web::core::assets`)

- `AssetRegistry` / `serve_embedded_asset(req, extra_assets)`: Serves embedded `/style.css`,
  `/favicon.svg`, and `/assets/*` directly at the router root (never gated on
  `list_repos(root).next()`), computes deterministic weak ETags, and returns `304 Not Modified`
  when `If-None-Match` matches.
- Supports additive extension assets (e.g., `v2.0` `kinetic_graph.js` and
  `kinetic_graph.css`) without modifying the shared core registry.

### 3.6 Unified shell & strict-CSP UI primitives (`web::ui`)

- `PageShell` (`RepoShell`, `MultiRepoRoot`, `MinimalAuth`): Single canonical `<!doctype html>`
  shell emitting `<meta name="arks-mount" content="...">`, optional
  `<meta name="arks-csrf" content="...">`, per-page `extra_css` / `extra_js`, and automatic
  full-document vs HTMX partial fragment rendering (`HX-Request` + `HX-Target: main-content`).
- `ui::components`: `Card`, `Toolbar`, `DataTable`, `Badge`, `Button`, `Form` (automatic
  `_csrf` hidden field on `POST` from `RequestCtx::session`), `EmptyState`, `StatCard`,
  `Alert`.
- `web_ui.css`: Deduplicated responsive media queries and strict-CSP layout utility classes
  (`.u-flex`, `.u-stack`, `.u-gap-1/2/3`, `.u-between`, `.u-wrap`, `.u-grow`, `.u-truncate`,
  `.u-right`, `.u-inline-form`, `.u-w-sm`, `.u-pad-sm`) replacing all inline `style="..."`.
- `assets/app.js`: Single unified `/` shortcut handler, mount-aware `g i` / `g p`
  navigation via `<meta name="arks-mount">`, and automatic `X-CSRF-Token` attachment on
  HTMX requests via `htmx:configRequest`.

## 4. Dual-line (`v1.0` + `v2.0`) rollout contract (Strangler Fig)

To evolve `v1.0` (pure `1.x`, zero Kinetic) and `v2.0` (Kinetic + Stacks) simultaneously
without merge-conflict thrash:

| Phase | Target Line & Porting | Scope | Exit Bar |
|---|---|---|---|
| **Phase 1 (Core Foundation)** | Author on `v1.0` (`L-serve`), propagate to `v2.0` via `port/v2.0` | `HttpRequest::headers`, `web::core::{html, ctx, route, router, assets}`, `web::ui::{shell, components}`, full unit suite | Additive only; 100% existing `arks-server` & `serve_web_ui_cli` tests green on both `v1.0` and `v2.0` |
| **Phase 2 (Strict CSP & Shared Shell/Assets)** | Author on `v1.0`, port to `v2.0` via `port/v2.0` | Deduplicated `web_ui.css` + utility classes, mount-aware `app.js`, standalone root `/assets/*` serving, inline `style="..."` removal across shared renderers | Zero inline `style=` in migrated modules; multi-repo shortcuts & empty-root assets verified |
| **Phase 3 (View-by-View Migration)** | Shared `1.x` views on `v1.0` (`port/v2.0`); Kinetic/Stacks views on `v2.0` (`port/none`) | Migrate `multi_repo`/`auth` -> `code`/`diff`/`editor` -> `forge`/`actions`/`projects_wiki` -> `v2.0` `kinetic_ui`/`stacks` onto `web::core` + `web::ui` | Zero raw `format!()` HTML in migrated views; `HX-Request` partial swaps active |
| **Phase 4 (Legacy Removal & Browser CSP Gate)** | Both `v1.0` and `v2.0` | Delete `decorate_html_for_session()` and `rewrite_repo_prefix_html()`; add headless-browser Strict-CSP (0 violations) and accessibility gate | 0 inline `style=`, 0 post-render HTML rewrites, Docker clean-room receipt recorded |

## 5. Out of scope

- Adopting external Rust web frameworks (`axum`, `actix-web`, `leptos`, `dioxus`, `tokio`)
  or proc-macro template crates (`askama`, `maud`) inside `arks-server`.
- Introducing Node.js build pipelines, bundlers, or external CDNs.
- Altering Git Smart/Dumb HTTP, WebDAV, or Git LFS wire semantics.
