---
title: Completeness
description: Honest readiness summary for arks — what is clean-room verified, what is partial, and what is out of scope
nav_order: 66
schema: {faq: auto}
sections:
  - milestone
  - pillars
  - {c: chart, name: coverage, type: bar, horizontal: true, data: symmetry-pillars}
  - {c: chart, name: growth, type: bar, data: verified-growth}
  - partial
  - non-goals
  - timings
  - verify
  - {c: cta, name: next}
---

# Completeness

Short public answer to "is arks ready?" without overstating coverage or inventing passing results.

## Readiness summary

**One-word operator status: VERIFIED (clean-room).** All **185/185** CLI survey Git commands (`0 Partial`, `0 Parity-candidate`), `arks daemon` parity, flat forge client (`171/171`), and the single-process self-hosted forge (`arks serve`) are **clean-room verified in Docker** against stock Git 2.39.5 and guarded by nightly clean-room CI. Secrets-gated live third-party forge scale latency benchmarks remain explicitly outside the automated claim bar.

| Layer | Status |
|-------|--------|
| **Behavioral symmetry** | Everyday Git porcelain, `arks daemon` parity, and flat forge client (`arks pr` / `issue` / `auth` / …) pass Docker clean-room verification against stock Git 2.39.5 |
| **CLI survey** | **185/185 commands Verified, 0 Partial, 0 Parity-candidate** ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json), [11-cmd promotion receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128144000-cli-partial-promotions-11-cmds/receipt.json), [survey receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125033117-cli-survey-currency-q20/receipt.json)) |
| **Self-hosted forge** | Single-process `arks serve` (Smart HTTP, SSH/TLS, config reload, REST API, SSR Web UI, RBAC, 2FA, LFS, webhooks, atomic store, hash-chained audit, 56-thread stress) passes Docker clean-room verification |
| **Honest boundaries** | Unimplemented flags and out-of-scope groups fail closed with non-zero exit codes rather than silently stubbing behavior |

> [!IMPORTANT]
> Design intent and CLI shells are never counted as Verified. Smoke checks and skipped secrets-gated harnesses are never reported as PASS. Maintainer specifications live in [arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md) and [production-residual-register](https://github.com/modootoday/arks/blob/main/.spec/sot/production-residual-register.sot.md).

## Three peer-symmetry pillars

| Pillar | Stock peer | Product entry | Clean-room status |
|--------|------------|---------------|-------------------|
| **1. CLI** | `git` | `arks <cmd>` / personality `git` | **185/185 commands Verified (0 Partial, 0 Parity-candidate)**; **1,852/1,852** Git 2.39.5 options accepted; **4,446/4,549** flag-corpus lines identical (**0 unreasoned diffs**); unfinished flags fail closed |
| **2. Daemon** | `git-daemon` | `arks daemon` | **37/37 options Parity** (+ 2 arks-only, Missing=0) against stock `git daemon 2.39.5` in Docker (Windows CI-tested); byte-identical archive and syslog verified |
| **3. Forge client** | `gh` | Flat `arks pr` / `issue` / `auth` / … | **171/171 v1 commands verified** (Missing=0, Deferred=0); HTTPS remote client verified; nested `arks hub …` kept as transitional alias |

**Adjacent self-hosting:** `arks serve` provides an independent single-process Git HTTP + SSH + TLS + Forge API + Web UI host. See [Self-host](../self-host/) and [Ports](../ports/).

## Three-pillar verification coverage

*Clean-room Docker percentages across Git CLI options (1,852/1,852), flag corpus (4,446/4,549 identical, 0 unreasoned), CLI survey (185/185 Verified, 0 Partial, 0 Parity-candidate), `arks daemon` (37/37 Parity), and Forge client v1 (171/171 Verified).*

## CLI verification progression

*Receipt-backed Docker clean-room CLI survey progression from initial 128 Verified commands to 185/185 Verified (`0 Partial`).*

## Verified surface inventory

| Surface | Class | Clean-room receipts & scope |
|---------|-------|-----------------------------|
| **Personalities & exit tables** (`git` / `gh` / `arks`) | **Verified (Docker)** | **185/185** CLI commands Verified (`0 Partial`), drop-in dispatch & exit tables ([zero-partial](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json), [personality expand](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111020515-personality-expand), [exit tables](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025151-personality-exit-tables), [pre-release](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128052500-final-pre-release-receipt/receipt.json)) |
| **Hosted agent drop-in** (proxy/CA, SSH signing) | **Verified (Docker)** | E2E clone, signed commit & push through egress proxy; 147/147 agent-tier & 166/168 tier-B commands match Git 2.39.5 ([cloud-agent-dropin](https://github.com/modootoday/arks/blob/main/.spec/sot/cloud-agent-dropin.sot.md)) |
| **In-process SSH & TLS** (`arks serve`) | **Verified (Docker)** | OpenSSH ChaCha wire + stock `git clone ssh://` ([SSH](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031426-claimed-ssh)); rustls PEM + `curl` ([TLS](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls)); ops SSHD/proxy also supported |
| **Zero-downtime config reload** | **Verified (Docker + Win CI)** | Dual-bind overlap across HTTP, SSH, and forge via `SIGHUP` on Unix ([rebind](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031427-claimed-rebind-q21)) and file-mtime polling on Windows CI |
| **Forge client (171 v1 commands)** | **Verified (Docker)** | All 171 v1 rows (PR diff/checks/revert/fork/sync, rulesets, releases, milestones) + 6/12-agent local-forge runs ([re-receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125030055-hub-matrix-rereceipt/receipt.json), [later rows](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125035438-hub-later-rows/receipt.json), [multi-agent](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125044100-hub-local-multi-agent/receipt.json)) |
| **`arks daemon`** | **Verified (Docker)** | 37/37 options parity, byte-identical ustar archive, and POSIX syslog ([syslog](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025206-daemon-b5-plus-syslog)); classic double-fork refuses cleanly |
| **`arks agent`** (optional extension) | **Verified (Docker fixture)** | Docker OpenAI-compatible review fixture ([agent LLM](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110231959-claimed-agent-llm)); plain-HTTP diagnostic ([smoke](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)); host-advisory HTTPS ([live smoke](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125063733-agent-live-https-smoke/receipt.json)) |
| **Core expansion** (`replay`, Reftable, LFS, Web UI) | **Verified (Docker)** | OAuth Device Flow, Actions CLI, `replay`→`git update-ref`, `files ↔ reftable` `fsck`, native LFS round-trip, SSR/CSP Web UI ([v0.2.0 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128140500-v0-2-0-e1-e8-cleanroom/receipt.json)) |
| **Adoption & multi-repo forge UX** | **Verified (Docker)** | `completion`/`shim`/`doctor`, `--jq`, Web editor, GFM, RBAC, PR diffs, HMAC webhooks, branch protection, `--root` multi-repo (82 unit + 8 E2E; [adoption](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128170000-v0-3-0-adoption-cleanroom/receipt.json)) |
| **Enterprise multi-repo forge** | **Verified (Docker)** | `base_path`, Smart HTTP/PAT auth, PR reviews, multi-repo SSH, Actions artifacts, `migrate`, `/agents`, `/admin` audit, `/search`, 2FA (83 unit + 13 E2E; [enterprise](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom/receipt.json)) |
| **Production security hardening** | **Verified (Docker)** | PBKDF2, CSRF & `Secure` cookies, HTTP/HTTPS webhooks, `/repos/*`, SSH `authorized_keys`, async Actions, 2FA QR, `/healthz`/`/metrics` (89 unit + 17 E2E; [hardening](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom/receipt.json)) |
| **UI controls, archival & security headers** | **Verified (Docker)** | Archived `403`, login rate limit, RBAC repo delete, `X-Frame-Options: DENY`, `Referrer-Policy`, `/robots.txt`, audit cap (89 unit + 18 E2E; [UI & archival](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128193000-v0-6-0-cleanroom/receipt.json)) |
| **Archived REST/SSH guards, HSTS & CI APIs** | **Verified (Docker)** | Archived `403` on `/repos/*`, `/api/v1/*`, SSH push; HTTPS HSTS; `.patch` links; Actions & leases REST APIs (90 unit + 19 E2E; [REST/SSH](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128200000-v0-7-0-cleanroom/receipt.json)) |
| **Private repo visibility & 2FA login UX** | **Verified (Docker)** | Private `401` hiding across Web UI, `/repos/*`, `/api/v1/*`, root `/`, and `/search`; optional 2FA input on `/login` (90 unit + 20 E2E; [visibility](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128201500-v0-8-0-cleanroom/receipt.json)) |
| **Global session revocation & LFS PUT guard** | **Verified (Docker)** | Root `POST /logout` prunes child-repo sessions (`401`); `PUT /info/lfs/*` auth/archived `401`/`403` (90 unit + 21 E2E; [revocation](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128203000-v0-9-0-cleanroom/receipt.json)) |
| **Zero-Partial & production Verified bar** | **Verified (Docker)** | **185/185** CLI Verified (`0 Partial`), atomic `ForgeStore::update`, webhook SSRF+retry, SHA-256 `audit.jsonl`, 4-suite fuzz, 56-thread stress, backup/restore ([zero-partial](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json)) |
| **CLI edge parity & TLS+SSH+LFS soak** | **Verified (Docker)** | `bisect`/`cherry-pick -m`/`lease --json`, all-in-one TLS+SSH+Web+LFS, 128-req soak (`fd_delta=0`), 171/171 forge matrix, SBOM ([soak](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json)) |
| **Atomic `ForgeStoreTx` & Protocol v2 fetch** | **Verified (Docker)** | All 68 `web_ui` write paths via RAII `ForgeStoreTx`, 60-thread stress (`0` lost updates), Protocol v2 packfile fetch (23 E2E; [atomic store](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json)) |
| **CVE-zero supply chain & RBAC durability** | **Verified (Docker)** | `0/135` OSV advisories (`url 2.5.9`, `rustls-pki-types`), `0` `gix`/`celir`, cookie CSRF, admin delete, Windows-safe `atomic_write_file` (24 E2E; [CVE-zero](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json)) |
| **OAuth Device Flow & zero-unwrap server** | **Verified (Docker)** | `/login/device` auth (`401`), CSRF (`403`), actor-bound anti-impersonation; `0` production `.unwrap()` in `web_ui/`; Node 24 CI (25 E2E; [OAuth](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/receipt.json)) |
| **CLI hot-path & server cache acceleration** | **Verified (Docker)** | **19/19** journeys `0.17×–0.73×` Git 2.39.5 (`commit 4×640` `0.53×`, `reflog 2000` `0.60×`); `ForgeStore` `RwLock` cache + `TCP_NODELAY` (26 E2E; [Perf Round 1](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json)) |
| **Zero-alloc `xdiff`, atomic `.tmp` & Keep-Alive** | **Verified (Docker)** | `xdiff` parity (`J-DIFF-01` `0.515×`), 32-thread lease/object & 16-thread LFS atomic `.tmp`, `503` cap, 256-req Keep-Alive soak `fd_delta=0`, gzip `413` ([Perf Round 2](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)) |
| **CLI 1:1 stock-Git exhaustive oracle** | **Verified (Docker)** | All 6 oracle suites PASS (symlinks `120000`, `porcelain=v2` unmerged `u`, `--git-dir`/`--work-tree`, unborn `HEAD`, `--help`, plumbing stdin; [CLI oracle](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json)) |
| **Overload, 10k monorepo, soak & chaos** | **Verified (Docker)** | **6/6 suites PASS · 0 open findings** (100-agent `100%`/`71 c/s`, `48/48` Slowloris `408`, 340-client storm, 5m soak `46,898/46,898` 200, `0.0 kB` RSS growth; [Resilience](../resilience/) · [receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json)) |
| **Large-scale Git engine overhaul (`v1.3.0`)** | **Verified (Docker)** | **22/24** 10k-monorepo & 1,000-commit workloads `≤ 1.00×` Git 2.43.0 (**`0.697×`** geomean, **`0.98×`** pack size, **`21.9 MiB`** RSS, `fsck` PASS; [Performance](../performance/) · [scale receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/receipt.json)) |
| **Live third-party forge latency & publish timing** | **Not claimed** | Secrets-absent SKIP is never reported as PASS; registry publish timing is owner policy |

## Documented non-goals

- Absolute SHA-1 collision immunity (detect-and-refuse is verified)
- Desktop GUI embeds (`gitk`, `git-gui`, `citool`, `gui.tcl`)
- GitHub-proprietary ecosystem groups (`codespace`, `copilot`, `extension`, `agent-task`, `event*`, `skill`)
- Cloud-sync / hostfs product CLI (`arks host-env` trimmed)
- CELIR (not adopted; withdrawn from the Cargo workspace)
- Live third-party forge scale latency PASS without operator secrets
- Treating `arks hub serve` as the primary host story (superseded by `arks serve`)
- Spawning `git` or `gh` on product paths (strictly forbidden; stock peers are clean-room test oracles only)

## Clean-room timing summary

All **19/19** measured clean-room journeys run faster than stock Git 2.39.5 (`0.17x–0.73x`; `J-DIFF-01` `0.515x`, `J-LOCAL-01` `0.57x`, `J-SUBMODULE-01` `0.17x`) and meet the ≤0.8× median wall-clock target. Under the stricter ≤0.5× target, the sole Docker hardlink run reaches **19/19** (`ALIAS` 0.4926, `REVERT` 0.4227; [hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19)); prior archival ([0.5489 archival](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g7-g19-alias-path-exec)) and historical 8/8 receipts remain archived. Details: [Performance](../performance/).

## How maintainers verify

Authoritative verification runs in Docker clean-room containers against stock Git 2.39.5 via `verify/docker-compose.yml` and the nightly clean-room workflow (`.github/workflows/nightly-cleanroom.yml`), covering CLI parity (`185/185 Verified` + 1:1 stock-Git oracle suite for global options, symlinks, porcelain v2 unmerged records, unborn HEAD, subcommand help, and pipe/stdin plumbing), 19-journey comparisons, flag-corpus symmetry, three-pillar symmetry, self-hosted forge E2E (27 suites including HTTP/1.1 Keep-Alive and 256-request `fd_delta == 0` soak), multi-agent 32-thread atomic contention tests, SSH/TLS/rebind, daemon archive/syslog, OSV.dev CVE-0 checks, and zero-partial Verified clean-room suites. Host CI is advisory. Receipts are committed under `.spec/evidence/`.

## Next

[Git vs arks](../git-vs-arks/) [Self-host](../self-host/) [CLI personality](../cli-personality/) [Limits](../limits/) [Performance](../performance/) [Contribute](../contribute/)
