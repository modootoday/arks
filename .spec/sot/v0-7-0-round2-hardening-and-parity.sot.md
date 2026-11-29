---
id: sot:root/v0-7-0-round2-hardening-and-parity
title: v0.7.0 Round 2 archived REST/SSH enforcement, HSTS, complete Forge UI wiring, and CI/agent REST APIs (H1–H5)
status: active
created: 2026-11-28T19:35:00Z
updated: 2026-11-28T19:35:00Z
tags: [sot, v0-7-0, archived-enforcement, hsts, forge-ui, cli-color, actions-api, leases-api]
rel:
  depends_on:
    - sot:root/v0-6-0-ui-wiring-and-enforcement
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261128193500-v0-7-0-round2-hardening-and-parity.plan.md
---

# v0.7.0 Round 2 archived REST/SSH enforcement, HSTS, complete Forge UI wiring, and CI/agent REST APIs (H1–H5)

Version **0.2.0** (**Verified (Docker)** — verified in `arks-verify-m1:0.1.0` clean-room receipt `.spec/evidence/20261128200000-v0-7-0-cleanroom/receipt.json`).

Normative specification closing all Round 2 P0–P3 findings discovered during post-v0.6.0
six-persona code auditing on `main`.

Executable delivery plan: [[plan:root/20261128193500]].

---

## 1. Epics (H1–H5)

| Epic | Scope (Round 2 P0–P3 Findings) | Target crate(s) | Status |
|------|--------------------------------|-----------------|--------|
| **H1** | Enforce `ForgeStore::archived` (`403 Forbidden`) across all `/repos/{o}/{r}/*` and `/api/v1/*` write endpoints (`handle_unified_api`) and SSH `git-receive-pack` (`ssh_serve.rs`); route `PATCH`/`DELETE` through single-repo `serve.rs` & `web_ui/mod.rs`; emit `Strict-Transport-Security: max-age=31536000; includeSubDomains` when `X-Forwarded-Proto: https` or TLS is active (`serve.rs`) | `arks-server` | **Verified (Docker)** |
| **H2** | Wire remaining visible Forge UI controls: `.patch` link on `/commit/<oid>` (`diff.rs`), custom commit message input on PR Merge form (`forge.rs` → `merge.rs`), Edit PR form on PR detail, and Edit Comment form on Issue detail | `arks-server` | **Verified (Docker)** |
| **H3** | Multi-repo root dashboard (`/`) top navigation header with Cross-Repo Search form, `Sign in`, `Register`, and `/healthz` (`multi_repo.rs`); wire `ergonomics::should_use_color(None)` ANSI yellow commit headers into `arks log` (`log_cmd.rs`) | `arks-server`, `arks` | **Verified (Docker)** |
| **H4** | Unified CI/CD & Multi-Agent REST APIs: `GET /repos/{o}/{r}/actions/runs` (GitHub-compatible `workflow_runs`) and `GET /api/v1/leases` + `DELETE /api/v1/leases/<name>` (write-RBAC, archived-guarded, audited) | `arks-server` | **Verified (Docker)** |
| **H5** | Authoritative Docker clean-room verification gate (`verify/scripts/run-v070-round2-cleanroom.sh`) & `.spec/evidence/20261128200000-v0-7-0-cleanroom/receipt.json` | `verify/`, `.spec/evidence/` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Zero archived-repo bypasses:** Once `ForgeStore::archived == true`, HTTP `git-receive-pack`, SSH `git-receive-pack`, Web UI POST mutations (except `/settings/repo`), and REST API write endpoints (`/repos/*`, `/api/v1/*`) MUST all fail closed (`403` / SSH error).
2. **HSTS over HTTPS:** Any response served over TLS or with `X-Forwarded-Proto: https` MUST include `Strict-Transport-Security: max-age=31536000; includeSubDomains`.
3. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`, no release cut without owner authorization.**
