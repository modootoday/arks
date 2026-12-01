---
id: sot:root/web-platform-baseline
title: arks serve Web platform baseline (headers, caching, HTTP semantics, WCAG, PWA)
status: active
created: 2026-12-01T05:50:00Z
updated: 2026-12-01T05:50:00Z
tags: [web, csp, headers, cache, wcag, a11y, pwa, theme, compression, serve, dual-line]
verify: manual
rel:
  depends_on:
    - sot:root/arks-web-ui-core-framework
    - sot:root/arks-self-host-server
    - sot:root/rest-api-standards
    - sot:root/product-verification-clean-room
  governs:
    - crates/arks-server/src/web
    - crates/arks-server/src/web_ui/mod.rs
    - crates/arks-server/src/assets
---

# arks serve Web platform baseline

Version **0.1.0**. Normative browser-platform contract for the server-rendered Web UI of
`arks serve` on both `v1.0` and `v2.0`. Lockstep unless a row says `v2.0 only`. Visual design
tokens and component structure stay in [[sot:root/arks-web-ui-core-framework]]; this SoT owns the
platform behavior around them. Statuses are honest; nothing here is Verified without a clean-room
receipt per [[sot:root/product-verification-clean-room]].

**Exclusion rule (applies to every row):** security headers, HTML caching rules, compression, and
the service worker never alter responses on Git Smart HTTP (`info/refs`, `git-upload-pack`,
`git-receive-pack`), Git LFS (`info/lfs/*`), or WebDAV paths. Each exclusion has a test.

## 1. Primary sources

- RFC 9110 HTTP Semantics — https://www.rfc-editor.org/rfc/rfc9110 (§9.3.2 HEAD, §9.3.7 OPTIONS, §10.2.1 Allow, §12.5.3 Accept-Encoding)
- RFC 9111 HTTP Caching — https://www.rfc-editor.org/rfc/rfc9111 (§5.2 Cache-Control, §4.1 Vary)
- RFC 8246 HTTP immutable responses — https://www.rfc-editor.org/rfc/rfc8246
- RFC 1952 gzip — https://www.rfc-editor.org/rfc/rfc1952
- W3C Content Security Policy Level 3 — https://www.w3.org/TR/CSP3/
- W3C Permissions Policy — https://www.w3.org/TR/permissions-policy-1/
- HTML Standard COOP — https://html.spec.whatwg.org/multipage/browsers.html#cross-origin-opener-policies ; Fetch CORP — https://fetch.spec.whatwg.org/#cross-origin-resource-policy-header
- W3C WCAG 2.2 — https://www.w3.org/TR/WCAG22/ (2.1.4 character key shortcuts, 2.4.1 bypass blocks, 2.4.7 focus visible, 2.4.11 focus not obscured, 2.3.3 animation from interactions, 3.3.2 labels, 4.1.2 name/role/value, 4.1.3 status messages)
- W3C Web Application Manifest — https://www.w3.org/TR/appmanifest/
- W3C Service Workers — https://www.w3.org/TR/service-workers/ (§ Service-Worker-Allowed)
- Media Queries Level 5 `prefers-color-scheme`, `prefers-reduced-motion`, `forced-colors` — https://www.w3.org/TR/mediaqueries-5/
- Lucide icons (ISC license) — https://lucide.dev/license

## 2. Requirements

### 2.1 Security headers (W-1)

| ID | Requirement | Status |
|---|---|---|
| WP-HDR-1 | One constant in `web::core::headers` defines HTML response headers. CSP: `default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; manifest-src 'self'; worker-src 'self'`, plus `upgrade-insecure-requests` only when served over HTTPS. | Partial (`default-src`/`script-src` only) |
| WP-HDR-2 | `Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=()`, `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Resource-Policy: same-origin`. | Missing |
| WP-HDR-3 | HSTS (HTTPS only), `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: strict-origin-when-cross-origin`. | Implemented |
| WP-HDR-4 | No inline `style=` attributes or `on*` handlers in product markup (strict CSP). Trusted Types are evaluated later. | Implemented (guard test) |

### 2.2 Caching and assets (W-2)

| ID | Requirement | Status |
|---|---|---|
| WP-CACHE-1 | HTML with a session → `Cache-Control: no-store`; without → `private, no-cache`; both with `Vary: HX-Request, Cookie`. | Missing |
| WP-CACHE-2 | Static assets are served at fingerprinted URLs `/assets/<name>.<hash>.<ext>` (hash computed from embedded bytes, cached in a `OnceLock` manifest). Only fingerprinted URLs get `public, max-age=31536000, immutable` (RFC 8246); unfingerprinted URLs get `no-cache`. | Missing (immutable on unhashed URLs) |
| WP-CACHE-3 | Page-specific bundles (for example diff rendering) load only on pages that use them. | Missing |

### 2.3 HTTP method semantics (W-3)

| ID | Requirement | Status |
|---|---|---|
| WP-HTTP-1 | `HEAD` on every HTML and API GET route returns the GET headers with an empty body (RFC 9110 §9.3.2). | Missing (404) |
| WP-HTTP-2 | `OPTIONS` returns 204 with `Allow` listing supported methods; wrong method returns 405 with `Allow`. | Missing |

### 2.4 Accessibility baseline (W-4)

| ID | Requirement | Status |
|---|---|---|
| WP-A11Y-1 | Skip link to `#main` (2.4.1); active navigation tab carries `aria-current="page"`. | Missing |
| WP-A11Y-2 | Command palette uses native `<dialog>` with an existing labelled input (4.1.2). | Partial (no role, dangling id) |
| WP-A11Y-3 | Every form control has an associated `<label>` or `aria-label` (3.3.2). | Partial |
| WP-A11Y-4 | `:focus-visible` ring on all interactive elements; no bare `outline: none` (2.4.7). | Partial |
| WP-A11Y-5 | `prefers-reduced-motion` disables non-essential animation (2.3.3); toasts render in an `aria-live="polite"` region (4.1.3). | Missing |
| WP-A11Y-6 | Single-key shortcuts can be turned off (2.1.4). | Missing |
| WP-A11Y-7 | A Rust static lint test over rendered HTML fails on missing labels, duplicate ids, and dialogs without accessible names. | Missing |

### 2.5 Visual system hooks

| ID | Requirement | Status |
|---|---|---|
| WP-ICON-1 | Icons come from one vendored Lucide SVG sprite (`/assets/icons.svg`, ISC license file shipped) rendered via `web::ui::icon(Icon::…)`; a test asserts every `Icon` variant has a sprite symbol and a guard rejects emoji or glyph icons in templates. | Missing |
| WP-ICON-2 | The product mark is the existing A2-R2 arks logo; no invented marks. | Partial |
| WP-ICON-3 | `v2.0 only`: the Kinetic navigation tab shows a Lucide icon and no separator glyph. | Missing |

### 2.6 Theming, PWA, and polish (W-5, W-6, W-7)

| ID | Requirement | Status |
|---|---|---|
| WP-THEME-1 | Default theme follows `prefers-color-scheme`; a user choice cookie overrides; `<meta name="color-scheme" content="light dark">` and two `theme-color` metas; an external `theme-init.js` loaded first in `<head>` prevents a flash of the wrong theme; `forced-colors` and print styles. | Partial (hard-coded dark) |
| WP-PWA-1 | `/manifest.webmanifest` (`name`, `short_name`, `start_url: /`, `scope: /`, `display: standalone`, `theme_color`, `background_color`, icons incl. maskable SVG and 192/512/180 PNG derived from the A2-R2 mark). | Missing |
| WP-PWA-2 | `/sw.js` precaches fingerprinted assets and `/offline` only; authenticated HTML, API, Git, LFS, and WebDAV requests are network-only and never cached. Cache version = asset manifest hash. `sw.js` is `no-cache` with `Service-Worker-Allowed: /`. | Missing |
| WP-PWA-3 | PWA is on by default; `[web] pwa = false` makes the manifest return 404 and serves a `sw.js` that unregisters any existing worker. | Missing |
| WP-CMP-1 | gzip (flate2) for text responses ≥ 1 KiB when `Accept-Encoding` allows, with `Vary: Accept-Encoding`; Git/LFS/WebDAV excluded. | Missing |
| WP-ERR-1 | Typed HTML error pages for 401, 403, 404, 405, 429, 500, 503 share the app chrome. | Partial (500 is plain text) |
| WP-SEO-1 | `meta description`, `link rel=canonical`; private repositories send `X-Robots-Tag: noindex`. | Missing |
| WP-I18N-1 | `<time datetime>` with client-side relative formatting; message catalog keyed by `Accept-Language` with English default; logical CSS properties. | Missing |
| WP-UX-1 | Skeleton loading states with `aria-busy`; additional Atom feeds (issues, pulls, tags). | Missing |

### 2.7 Non-goals (recorded decisions)

| Item | Decision | Rationale |
|---|---|---|
| In-tree HTTP/2 | **Not planned** | Would need in-tree HPACK and framing under the zero-new-crate policy. Operators terminate h2 at the reverse proxy (Caddy and nginx configurations in `deploy/`). |
| Web Push (VAPID) | **Deferred-with-owner** | Possible with `ring` ES256 but no current requirement. |
| CDN-hosted assets | **Not adopted** | Zero-CDN rule; all assets are embedded. |

## 3. Verification

- Unit tests per row (header constant, cache headers, HEAD/OPTIONS, exclusion paths, sprite
  completeness, a11y lint, manifest JSON shape, SW network-only list, opt-out behavior).
- Live probe over loopback for headers and PWA endpoints; clean-room receipt required before any
  Verified wording.
