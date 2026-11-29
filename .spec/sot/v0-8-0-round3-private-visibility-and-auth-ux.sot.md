---
id: sot:root/v0-8-0-round3-private-visibility-and-auth-ux
title: v0.8.0 Round 3 private repository visibility enforcement across Web UI, REST API, and multi-repo search (J1–J3)
status: active
created: 2026-11-28T19:52:00Z
updated: 2026-11-28T19:52:00Z
tags: [sot, v0-8-0, visibility, private-repo, rbac, 2fa, security]
rel:
  depends_on:
    - sot:root/v0-7-0-round2-hardening-and-parity
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261128195200-v0-8-0-round3-private-visibility-and-auth-ux.plan.md
---

# v0.8.0 Round 3 private repository visibility enforcement across Web UI, REST API, and multi-repo search (J1–J3)

Version **0.2.0** (**Verified (Docker)** — verified in `arks-verify-m1:0.1.0` clean-room receipt `.spec/evidence/20261128201500-v0-8-0-cleanroom/receipt.json`).

Normative specification closing the P0 private-repository read-visibility leak and P1 multi-repo
auth/RBAC edge cases discovered during post-v0.7.0 Round 3 six-persona code auditing on `main`.

Executable delivery plan: [[plan:root/20261128195200]].

---

## 1. Epics (J1–J3)

| Epic | Scope (Round 3 P0–P1 Findings) | Target crate(s) | Status |
|------|--------------------------------|-----------------|--------|
| **J1** | Add `enforce_read_visibility` (`auth_api.rs`) and enforce `store.visibility == "private"` across all Web UI GET routes (`web_ui/mod.rs`), all `/repos/*` & `/api/v1/*` REST API read routes (`auth_api.rs`), multi-repo root dashboard `/` listing, and cross-repo `/search` (`multi_repo.rs`) | `arks-server` | **Verified (Docker)** |
| **J2** | Add visible optional `totp` / recovery-code input to multi-repo root `GET /login` form, and enforce repo-local `ForgeStore` RBAC fallback on `POST /<repo>/settings/repo/delete` when global auth has no users | `arks-server` | **Verified (Docker)** |
| **J3** | Authoritative Docker clean-room verification gate (`verify/scripts/run-v080-round3-cleanroom.sh`) & `.spec/evidence/20261128201500-v0-8-0-cleanroom/receipt.json` | `verify/`, `.spec/evidence/` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Zero private-repo data leakage:** When `ForgeStore::visibility == "private"`, unauthenticated callers MUST receive `401 Unauthorized` on Web UI pages (except `/login`, `/register`, `/login/device`, `/robots.txt`, static assets) and REST API read routes, and MUST NOT see private repository names, issues, or file paths on multi-repo `/` or `/search`.
2. **Collaborator & role access:** `admin`, `maintainer`, and explicitly listed `store.collaborators` retain full read access to private repositories via session cookie, PAT Bearer, or Basic auth.
3. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`, no release cut without owner authorization.**
