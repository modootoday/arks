---
id: sot:root/v0-6-0-ui-wiring-and-enforcement
title: v0.6.0 full Web UI control wiring, archived-repo enforcement, unified REST writes, and CLI color parity (D1–D6)
status: active
created: 2026-11-28T19:15:00Z
updated: 2026-11-28T19:15:00Z
tags: [sot, v0-6-0, archived-enforcement, web-ui-wiring, rest-api, cli-color, security-headers]
rel:
  depends_on:
    - sot:root/v0-5-0-production-hardening-and-unified-forge
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261128191500-v0-6-0-ui-wiring-and-enforcement.plan.md
---

# v0.6.0 full Web UI control wiring, archived-repo enforcement, unified REST writes, and CLI color parity (D1–D6)

Version **0.2.0** (**Verified (Docker)** — verified in `arks-verify-m1:0.1.0` clean-room receipt `.spec/evidence/20261128193000-v0-6-0-cleanroom/receipt.json`).

Normative specification closing all 14 P0–P3 enforcement, HTML UI control wiring, unified REST
write-API, CLI color parity, and security-header gaps discovered during post-v0.5.0 Round 1
persona auditing.

Executable delivery plan: [[plan:root/20261128191500]].

---

## 1. Epics (D1–D6)

| Epic | Scope (P0–P3 Items #1–#14) | Target crate(s) | Status |
|------|----------------------------|-----------------|--------|
| **D1** | Archived repository read-only enforcement on `git-receive-pack` & Web UI POST mutations (#1), multi-repo root `POST /login` rate limiting (`429`) & recovery codes (#2), RBAC-protected multi-repo `POST /<repo>/settings/repo/delete` (#3) | `arks-server` | **Verified (Docker)** |
| **D2** | Visible HTML UI controls on Issue detail (Edit/Delete, Comment Delete, Emoji Reactions, Markdown Preview) (#4), PR detail (Draft toggle, Reviewers, Close/Reopen, `.patch`/`.diff`) (#5), Code pages (`.tar.gz`/`.zip` downloads) (#6) | `arks-server` | **Verified (Docker)** |
| **D3** | Visible HTMX live log polling & `Re-run` button on Actions run detail (#7), visible `Force Unlock` buttons on `/agents` & complete `/settings` navigation links (#8) | `arks-server` | **Verified (Docker)** |
| **D4** | Complete unified GitHub-compatible `/repos/{o}/{r}/*` write endpoints on `:8080` (`POST /pulls`, `POST /issues/{id}/comments`, `PATCH /issues/{id}`, `POST /releases`) (#9) | `arks-server` | **Verified (Docker)** |
| **D5** | Wire `ergonomics::should_use_color` ANSI color into `arks status` (#10), central Web UI `X-Frame-Options: DENY` + `Referrer-Policy: same-origin` + `GET /robots.txt` (#13), `ForgeStore` audit-log retention cap (`ARKS_AUDIT_MAX_ENTRIES`, default 10,000) (#14) | `arks`, `arks-server` | **Verified (Docker)** |
| **D6** | Authoritative Docker clean-room verification gate (`verify/scripts/run-v060-ui-wiring-cleanroom.sh`) & `.spec/evidence/20261128193000-v0-6-0-cleanroom/receipt.json` | `verify/`, `.spec/evidence/` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Archived enforcement:** When `ForgeStore::archived == true`, `git-receive-pack` MUST reject pushes (`403 Forbidden`) and Web UI POST mutations (other than `/settings/repo` to unarchive and `/login`/`/logout`) MUST return `403 Forbidden`.
2. **End-to-end UI discoverability:** Every v0.5.0/v0.6.0 browser action MUST have a visible, clickable HTML form or link rendered on its corresponding page (zero backend-only dead routes).
3. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`, no release cut without owner authorization.**
