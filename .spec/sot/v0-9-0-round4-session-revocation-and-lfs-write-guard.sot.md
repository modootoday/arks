---
id: sot:root/v0-9-0-round4-session-revocation-and-lfs-write-guard
title: v0.9.0 Round 4 multi-repo global session revocation propagation and LFS PUT write/archive guard (K1–K2)
status: active
created: 2026-11-28T20:10:00Z
updated: 2026-11-28T20:10:00Z
tags: [sot, v0-9-0, session-revocation, logout, lfs, security]
rel:
  depends_on:
    - sot:root/v0-8-0-round3-private-visibility-and-auth-ux
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261128201000-v0-9-0-round4-session-revocation-and-lfs-write-guard.plan.md
---

# v0.9.0 Round 4 multi-repo global session revocation propagation and LFS PUT write/archive guard (K1–K2)

Version **0.2.0** (**Verified (Docker)** — verified in `arks-verify-m1:0.1.0` clean-room receipt `.spec/evidence/20261128203000-v0-9-0-cleanroom/receipt.json`).

Normative specification closing the P0 multi-repo global session revocation leak (revoked
`arks_gsess_*` cookies remaining valid in child repos after root `POST /logout`) and P0 LFS `PUT`
unauthenticated/archived upload gap discovered during post-v0.8.0 Round 4 six-persona auditing.

Executable delivery plan: [[plan:root/20261128201000]].

---

## 1. Epics (K1–K2)

| Epic | Scope (Round 4 P0 Findings) | Target crate(s) | Status |
|------|-----------------------------|-----------------|--------|
| **K1** | Prune revoked `arks_gsess_*` sessions and sync updated user credentials/roles in `sync_global_auth_into_repo` + purge on root `POST /logout` (`multi_repo.rs`); treat `PUT /info/lfs/*` as `is_write = true` in `check_git_http_auth` (`multi_repo.rs`, `serve.rs`) | `arks-server` | **Verified (Docker)** |
| **K2** | Authoritative Docker clean-room verification gate (`verify/scripts/run-v090-round4-cleanroom.sh`) & `.spec/evidence/20261128203000-v0-9-0-cleanroom/receipt.json` | `verify/`, `.spec/evidence/` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Immediate multi-repo logout revocation:** Once a user signs out via root `POST /logout`, replaying the revoked `arks_session` cookie against ANY child repository Web UI or REST endpoint MUST fail (`401 Unauthorized`).
2. **LFS write & archived enforcement:** `PUT /info/lfs/*` MUST require write authentication when users exist (`401`) and MUST be rejected (`403`) on archived repositories.
3. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`, no release cut without owner authorization.**
