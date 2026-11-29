---
id: sot:root/v0-4-0-enterprise-forge-and-ergonomics
title: v0.4.0 enterprise self-hosted forge, multi-repo parity, and CLI ergonomics (B1–B8)
status: active
created: 2026-11-28T17:15:00Z
updated: 2026-11-28T17:48:42Z
tags: [sot, v0-4-0, enterprise-forge, multi-repo, webhooks, branch-protection, reviews, totp, audit, artifacts, migrate, cli-ergonomics]
rel:
  depends_on:
    - sot:root/v0-3-0-adoption-and-self-hosted-forge
    - sot:root/arks-self-host-server
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261128171500-v0-4-0-enterprise-forge-and-ergonomics.plan.md
---

# v0.4.0 enterprise self-hosted forge, multi-repo parity, and CLI ergonomics (B1–B8)

Version **0.2.0** (**Verified (Docker)** — verified in `arks-verify-m1:0.1.0` clean-room image; receipt: `.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom/receipt.json`).

Normative specification closing all 26 P0–P3 adoption, collaboration, and enterprise self-hosting
gaps discovered during post-v0.3.0 persona journey auditing, implemented natively inside the single
`arks` binary with zero stock `git`/`gh` subprocesses and zero external CDNs.

Executable delivery plan: [[plan:root/20261128171500]].

---

## 1. Epics (B1–B8)

| Epic | Wave | Scope (P0–P3 Items #1–#26) | Target crate(s) | Status |
|------|------|-----------------------------|-----------------|--------|
| **B1** | Wave 1 | Multi-repo `base_path` link & `Location` rewriting (#1), unified Smart HTTP + `ForgeStore` Basic/PAT auth (#2), header session/logout indicator + HTML `_csrf` hidden inputs (#3, #13) | `arks-server` | **Verified (Docker)** |
| **B2** | Wave 1 | Live event Webhook dispatcher (issues, PRs, releases, push) (#4), PR Review Verdicts (`approve`/`request_changes`/`comment`) (#6), Branch Protection enforcement (`required_reviews` on PR merge + `block_force_push` on receive) (#5) | `arks-server` | **Verified (Docker)** |
| **B3** | Wave 2 | `ForgeStore` concurrency lock (#8), multi-repo shared global auth store + multi-repo SSH (`--root`) routing (#7, #10), browser file delete/upload & branch/tag creation (#9), Actions auto-trigger on push/PR + PR commit status badge (#14) | `arks-server`, `arks` | **Verified (Docker)** |
| **B4** | Wave 3 | CLI fuzzy typo suggestions (`Did you mean ...?`) (#11), TTY color & pager defaults for `status`/`diff`/`log` (#12), PR/Issue template auto-load (#16), self-hosted OAuth loopback/LAN guidance (#18), `arks migrate` JSON/GitHub-export importer (#20), ops deploy templates (`systemd`, `docker-compose`, `Caddyfile`, `nginx.conf`, backup script) (#19) | `arks`, `arks-hub`, `arks-server`, `deploy/` | **Verified (Docker)** |
| **B5** | Wave 4 | Issues/PRs/Branches/Tags pagination & sorting (#15), PR merge-conflict file list & local resolution guide (#17), Multi-Agent & Lease Dashboard (`/agents`) (#21), Organizations/Teams/Private repo visibility & collaborators (#22), Notifications mark-read & Watch/Unwatch (#23) | `arks-server` | **Verified (Docker)** |
| **B6** | Wave 5 | Audit Log & Admin Dashboard (`/admin`) (#24), Actions build Artifacts storage & download (`/actions/runs/<id>/artifacts`) (#25) | `arks-server` | **Verified (Docker)** |
| **B7** | Wave 5 | Multi-repo global cross-repository search (`/search` at `--root`) & pure-Rust RFC 6238 TOTP 2FA (`/settings/2fa` + login challenge) (#26) | `arks-server` | **Verified (Docker)** |
| **B8** | Wave 6 | Authoritative Docker clean-room verification gate (`verify/scripts/run-v040-enterprise-cleanroom.sh`) & `.spec/evidence/` receipt | `verify/`, `.spec/evidence/` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Single binary & zero external CDN:** All Web UI assets remain compile-time embedded with strict `CSP: default-src 'self'; script-src 'self'`.
2. **Zero stock `git`/`gh` subprocesses** on product paths.
3. **Multi-repo URL fidelity:** Under `arks serve --root <dir>`, every link (`href="/..."`), form (`action="/..."`), and redirect (`Location: /...`) emitted for `/<repo>/...` MUST resolve under `/<repo>/...`, while shared static assets (`/style.css`, `/assets/*`, `/favicon.svg`) remain served from root.
4. **Unified authentication:** When `ForgeStore` has registered users, Git Smart HTTP (`git-upload-pack`, `git-receive-pack`) MUST accept `Basic` (`user:password` or `user:<pat>`) and `Bearer <pat>` verified against `ForgeStore`, honoring `admin`/`maintainer` write roles and `reader` read-only restrictions.
5. **RFC 6238 TOTP 2FA:** Pure-Rust HMAC-SHA1 HOTP/TOTP (30s step, 6 digits, ±1 step skew) verified against RFC 6238 / RFC 4226 known-answer test vectors.
6. **No release cut without explicit owner authorization.**
