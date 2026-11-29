---
id: sot:root/v1-4-0-oauth-device-auth-and-ci-node24
title: OAuth Device Flow authentication/CSRF enforcement, zero-unwrap server hygiene, and Node 24 zero-warning CI (T1–T3)
status: active
created: 2026-11-29T04:00:00Z
updated: 2026-11-29T04:00:00Z
tags: [sot, verified, oauth, csrf, security, panic-free, ci-node24]
rel:
  depends_on:
    - sot:root/v1-3-0-cve-zero-security-and-durability
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261129040000-v1-4-0-oauth-device-auth-and-ci-node24.plan.md
---

# OAuth Device Flow authentication/CSRF enforcement, zero-unwrap server hygiene, and Node 24 zero-warning CI (T1–T3)

Version **1.0.0** (**Verified (Docker)** — receipt `.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/receipt.json`, `in_docker: true`, `stock_git: git version 2.39.5`, `tip_sha: c08eaa9`).

Normative specification closing the Round 2 deep-audit findings: enforcing authentication,
anti-impersonation, and cookie-session CSRF on `POST /login/device`, removing the final production
`.unwrap()` call in `arks-server`, and upgrading artifact actions to native Node 24 (`@v7`/`@v8`)
so nightly clean-room CI runs with zero Node 20 deprecation warnings.

Executable delivery plan: [[plan:root/20261129040000]].

---

## 1. Epics (T1–T3)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **T1** | OAuth Device Flow approval security (`POST /login/device`): when accounts exist, require authenticated actor (`401` if anonymous), enforce cookie-session CSRF (`verify_csrf_if_mutating`, `403` if missing/invalid), and bind `approved_user` strictly to the authenticated actor (never trust a form-supplied `username` field) | `crates/arks-server/src/web_ui/auth_api.rs`, `crates/arks/tests/serve_web_ui_cli.rs` | **Verified (Docker)** |
| **T2** | Zero production `.unwrap()` hygiene in `arks-server`: replace the last non-test `.unwrap()` in `crates/arks-server/src/web_ui/code.rs` with safe pattern matching | `crates/arks-server/src/web_ui/code.rs` | **Verified (Docker)** |
| **T3** | Zero-warning Node 24 CI & authoritative Docker clean-room gate: upgrade `actions/upload-artifact@v5` → `@v7` and `actions/download-artifact@v5` → `@v8` across workflows, add `verify/scripts/run-v140-oauth-device-auth-and-ci-cleanroom.sh`, land Docker receipt in `.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/`, promote SoT, and verify 0-warning live Nightly CI | `.github/workflows/{nightly-cleanroom,release-symmetry,release}.yml`, `verify/scripts/`, `docs/completion.md` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Authenticated & CSRF-protected Device Approval:** Once at least one user account exists, `POST /login/device` MUST return `401` for unauthenticated requests, `403` for cookie-authenticated requests lacking a valid `_csrf` token, and MUST ignore any form-supplied `username` parameter in favor of the authenticated actor.
2. **Zero non-test `.unwrap()` in `arks-server`:** Production code under `crates/arks-server/src/` (excluding `#[cfg(test)]` and `tests.rs`) MUST contain `0` `.unwrap()` calls on request/rendering paths.
3. **Zero Node 20 deprecation warnings in Nightly CI:** `.github/workflows/nightly-cleanroom.yml` MUST complete GREEN with zero Node 20 deprecation annotations.
4. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`, zero OSV.dev advisories.**
