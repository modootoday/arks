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

**One-word operator status: VERIFIED (clean-room).** All **185/185** CLI survey Git commands (`0` partial, `0` remaining gaps), `arks daemon` parity, flat forge client (`171/171`), and the single-process self-hosted forge (`arks serve`) are **clean-room verified in Docker** against stock Git 2.39.5 and guarded by nightly clean-room CI. Secrets-gated live third-party forge scale latency benchmarks remain explicitly outside the automated claim bar.

| Layer | Status |
|-------|--------|
| **Behavioral symmetry** | Everyday Git porcelain, `arks daemon` parity, and flat forge client (`arks pr` / `issue` / `auth` / …) pass Docker clean-room verification against stock Git 2.39.5 |
| **CLI survey** | **185/185 commands Verified (`0` partial)** ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json), [11-cmd promotion receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128144000-cli-partial-promotions-11-cmds/receipt.json), [survey receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125033117-cli-survey-currency-q20/receipt.json)) |
| **Self-hosted forge** | Single-process `arks serve` (Smart HTTP, SSH, TLS, hot reload, REST API, SSR Web UI, RBAC, 2FA, LFS, SSRF-guarded webhooks, atomic store, SHA-256 audit log, fuzzing & stress) passes Docker verification |
| **Honest boundaries** | Unimplemented flags and out-of-scope groups fail closed with non-zero exit codes rather than silently stubbing behavior |

> [!IMPORTANT]
> Design intent and CLI shells are never counted as Verified. Smoke checks and skipped secrets-gated harnesses are never reported as PASS. Maintainer specifications live in [arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md) and [production-residual-register](https://github.com/modootoday/arks/blob/main/.spec/sot/production-residual-register.sot.md).

## Three peer-symmetry pillars

| Pillar | Stock peer | Product entry | Clean-room status |
|--------|------------|---------------|-------------------|
| **1. CLI** | `git` | `arks <cmd>` / personality `git` | **185/185 commands Verified (`0` partial)**; **1,852/1,852** Git 2.39.5 options accepted; **4,446/4,549** flag-corpus lines identical (**0 unreasoned diffs**); unfinished flags fail closed |
| **2. Daemon** | `git-daemon` | `arks daemon` | **37/37 options Parity** (+ 2 arks-only, Missing=0) against stock `git daemon 2.39.5` in Docker (Windows CI-tested); byte-identical archive and syslog verified |
| **3. Forge client** | `gh` | Flat `arks pr` / `issue` / `auth` / … | **171/171 v1 commands verified** (Missing=0, Deferred=0); HTTPS remote client verified; nested `arks hub …` kept as transitional alias |

**Adjacent self-hosting:** `arks serve` provides an independent single-process Git HTTP + SSH + TLS + Forge API + Web UI host. See [Self-host](../self-host/) and [Ports](../ports/).

## Three-pillar verification coverage

*Clean-room Docker percentages across Git CLI options (1,852/1,852), flag corpus (4,446/4,549 identical, 0 unreasoned), CLI survey (185/185 Verified, 0 partial), `arks daemon` (37/37 Parity), and Forge client v1 (171/171 Verified).*

## CLI verification progression

*Receipt-backed Docker clean-room CLI survey progression from initial 128 Verified commands to 185/185 Verified (`0 Partial`).*

## Verified surface inventory

| Surface | Class | Clean-room receipts & scope |
|---------|-------|-----------------------------|
| **Personalities & exit tables** (`git` / `gh` / `arks`) | **Verified (Docker)** | **185/185** CLI commands Verified (`0` partial); drop-in dispatch, flag expansion & exit tables verified ([zero-partial](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json), [personality](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111020515-personality-expand), [exits](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025151-personality-exit-tables), [pre-release](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128052500-final-pre-release-receipt/receipt.json)) |
| **Hosted agent drop-in** (proxy/CA, SSH signing, agent flag set) | **Verified (Docker)** | End-to-end clone, signed commit, and push through egress proxy; 147/147 agent-tier and 166/168 tier-B commands match stock Git 2.39.5 ([cloud-agent-dropin](https://github.com/modootoday/arks/blob/main/.spec/sot/cloud-agent-dropin.sot.md)) |
| **In-process SSH & TLS** (`arks serve`) | **Verified (Docker)** | OpenSSH-compatible ChaCha wire + stock `git clone ssh://` E2E ([SSH receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031426-claimed-ssh)); rustls PEM termination + stock `curl` ([TLS receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls)); ops SSHD + reverse-proxy remains supported |
| **Zero-downtime config reload** (`arks serve config`) | **Verified (Docker + Windows CI)** | Dual-bind overlap across HTTP, SSH, and forge via `SIGHUP` on Unix ([rebind receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031427-claimed-rebind-q21)) and config file-mtime polling on Windows CI |
| **Forge client (171 v1 commands)** | **Verified (Docker)** | Nine clean-room paths cover every v1 row including PR diff/checks/revert/fork/sync, rulesets, releases, and milestones ([hub re-receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125030055-hub-matrix-rereceipt/receipt.json), [later rows](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125035438-hub-later-rows/receipt.json)); 6-agent and 12-agent concurrent local-forge journeys pass ([multi-agent receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125044100-hub-local-multi-agent/receipt.json)) |
| **`arks daemon`** | **Verified (Docker)** | 37/37 options parity, byte-identical ustar archive, and POSIX syslog facility/priority ([syslog receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025206-daemon-b5-plus-syslog)); classic double-fork refuses cleanly |
| **`arks agent` (optional extension)** | **Verified (Docker fixture)** | Docker OpenAI-compatible fixture review E2E verified ([agent LLM receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110231959-claimed-agent-llm)); plain-HTTP smokes are diagnostic ([smoke receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)); live HTTPS vendor run passed host-advisory ([live smoke](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125063733-agent-live-https-smoke/receipt.json)) |
| **v0.2.0 core expansion** (OAuth Device Flow, Actions CLI, `arks replay`, `maintenance`/`subtree`, Reftable, native LFS, embedded SSR Web UI) | **Verified (Docker)** | Live `arks replay` → stock `git update-ref --stdin`, `files ↔ reftable` round-trip checked by `git fsck`, LFS Batch/object round-trip, and live `arks serve` SSR/CSP Forge Web UI ([v0.2.0 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128140500-v0-2-0-e1-e8-cleanroom/receipt.json)) |
| **v0.3.0 adoption & forge UX** (`completion`/`shim`/`doctor`, pure-Rust `--jq`, Web File Editor, GFM, `@mention` inbox, multi-user RBAC, PR inline diff, Releases, HMAC-SHA256 Webhooks, Branch Protection, `--root` multi-repo) | **Verified (Docker)** | 82 `arks-server` unit tests, 8/8 `serve_web_ui_cli` E2E suites, and live multi-repo creation + stock `git fsck --full --strict` ([adoption receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128170000-v0-3-0-adoption-cleanroom/receipt.json)) |
| **v0.3.0 enterprise multi-repo forge** (`base_path` rewrite, Smart HTTP/PAT auth, PR reviews, multi-repo SSH, Actions artifacts, `arks migrate`, `deploy/`, `/agents`, private repos, `/admin` audit, `/search`, 2FA) | **Verified (Docker)** | 83 `arks-server` unit tests (HMAC + TOTP KAT), 13/13 `serve_web_ui_cli` E2E suites, `onboarding_cli` + `device_flow`, and multi-repo stock Git interop ([enterprise receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom/receipt.json)) |
| **v0.3.0 production security hardening** (PBKDF2-HMAC-SHA256, CSRF & `Secure` cookies, webhooks, `/repos/*`, SSH `authorized_keys`, async Actions, 2FA QR/recovery, rate/body limits, `/healthz`/`/metrics`, archives, `doctor --fix`) | **Verified (Docker)** | 89 `arks-server` unit tests, 17/17 `serve_web_ui_cli` E2E suites, 5/5 `onboarding_cli` + 5/5 `device_flow`, `/healthz`/`/metrics` + RBAC/CSRF + stock Git interop ([hardening receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom/receipt.json)) |
| **v0.3.0 UI controls, archived guards & security headers** (archived `403`, root login rate limit, RBAC delete, Issue/PR/Actions/Lease UI, unified REST writes, color `status`, `X-Frame-Options`, `/robots.txt`, audit cap) | **Verified (Docker)** | 89 `arks-server` unit tests, 18/18 `serve_web_ui_cli` E2E suites, and live security headers + archived `403` + repo delete ([UI & archival receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128193000-v0-6-0-cleanroom/receipt.json)) |
| **v0.3.0 archived REST/SSH guards, HSTS & CI/agent APIs** (archived `403` on `/repos/*`, `/api/v1/*`, and SSH push; central HTTPS HSTS; commit `.patch` link; custom PR merge message + Edit UI; multi-repo root header; `arks log` color; Actions runs & leases REST APIs) | **Verified (Docker)** | 90 `arks-server` unit tests, 19/19 `serve_web_ui_cli` E2E suites, and live HSTS + Actions/leases API + archived REST `403` ([REST/SSH guard receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128200000-v0-7-0-cleanroom/receipt.json)) |
| **v0.3.0 private repository visibility & 2FA login UX** (`enforce_read_visibility` across Web UI, `/repos/*`, `/api/v1/*`, root `/`, and cross-repo `/search`; optional 2FA/recovery input on root `/login`; repo-local delete RBAC fallback) | **Verified (Docker)** | 90 `arks-server` unit tests, 20/20 `serve_web_ui_cli` E2E suites, and live private-repo `401` hiding + authenticated stock Git clone ([visibility receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128201500-v0-8-0-cleanroom/receipt.json)) |
| **v0.3.0 global session revocation & LFS PUT guard** (prune revoked global sessions across child repos on root `POST /logout`; `PUT /info/lfs/*` write and archived `401`/`403` enforcement) | **Verified (Docker)** | 90 `arks-server` unit tests, 21/21 `serve_web_ui_cli` E2E suites, and live LFS PUT `401`/`403` + global logout child-repo revocation `401` ([revocation receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128203000-v0-9-0-cleanroom/receipt.json)) |
| **Zero-Partial & production hardening** (`185/185` Verified, `0` partial; native `repo structure`/`history reword`/`diff-pairs`/`format-rev`; atomic store; SSRF webhooks; SHA-256 `audit.jsonl`; 4-suite fuzzing; 56-thread stress; backup/restore) | **Verified (Docker)** | 91 `arks-server` unit tests + 4/4 `fuzz_resilience`, 22/22 `serve_web_ui_cli` E2E suites, 5/5 `onboarding_cli`, live backup/restore + audit chain + stock Git `fsck` ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json)) |
| **CLI edge parity, TLS+SSH+LFS soak & SBOM** (`bisect skip`/`run`/`reset`/pathspec, `cherry-pick -m`/detached `HEAD`, `lease --json`, single-process HTTPS+SSH+LFS E2E, 128-req soak `fd_delta=0`, 171/171 forge matrix, CycloneDX SBOM) | **Verified (Docker)** | 4/4 `p1_edge_parity_cli`, live TLS + SSH + LFS + stock Git clone/push/`fsck`, 128-request soak (`fd_before=5`, `fd_after=5`, `fd_delta=0`) ([soak receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json)) |
| **Full atomic ForgeStore & Protocol v2 fetch** (all 68 `web_ui` writes on RAII `ForgeStoreTx` per-repo mutex transactions, `save` test-gated, 60-thread stress with 0 lost updates, Protocol v2 `fetch` packfile parsing) | **Verified (Docker)** | 0 non-atomic saves outside `store.rs`, 91 `arks-server` unit tests, 23/23 `serve_web_ui_cli` E2E suites, `arks-remote` v2 fetch pack unit test ([atomic store receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json)) |
| **CVE-zero supply chain, CSRF/RBAC & atomic durability** (`0` OSV.dev CVEs, `rustls-pki-types`, multi-repo/admin CSRF, admin-only repo delete, registration/role guards, Windows-safe `atomic_write_file`, nightly OSV + Node 24 CI) | **Verified (Docker)** | `0` OSV.dev advisories, 0 `rustls-pemfile`/`gix`/`celir`, 24/24 `serve_web_ui_cli` E2E suites, stock Git 2.39.5 `fsck --full --strict` ([CVE-zero receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json)) |
| **OAuth Device Flow auth/CSRF & zero-unwrap server** (`POST /login/device` enforces auth `401`, cookie CSRF `403`, and binds `approved_user` to actor; `0` production `.unwrap()` in `web_ui/`; Node 24 CI actions) | **Verified (Docker)** | 0 `web_ui` production `.unwrap()`, 25/25 `serve_web_ui_cli` E2E suites, stock Git `fsck --full --strict`, 0-warning Node 24 CI ([OAuth device auth receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/receipt.json)) |
| **CLI hot paths & Forge cache/TCP optimization** (O(N) `stat_change` & trimmed Myers, O(1) empty-commit check, `reflog` cache, `(mtime, len)` `ForgeStore` `RwLock` cache, `TCP_NODELAY`, single-buffer HTTP write) | **Verified (Docker)** | 19/19 journeys faster than stock Git (`0.17x–0.73x`), `commit 4x640` `4.99ms` vs `9.34ms` (`0.53x`), `reflog 2000` `4.49ms` vs `7.51ms` (`0.60x`), 26/26 E2E suites ([Perf Round 1 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json)) |
| **Zero-alloc `xdiff`, atomic temps & Keep-Alive** (`Cow` `LineOpts::key` & compact Myers trace, unique `.tmp` atomic writes across 5 durable paths, HTTP `503` concurrency cap, Keep-Alive 64 req/conn, gzip `413` cap) | **Verified (Docker)** | 4k-line diff byte-exact (`273ms` vs `530ms`, `0.515x`), 32-thread lease/object + 16-thread LFS contention PASS, 27/27 E2E suites + 256-req Keep-Alive `fd_delta=0` ([Perf Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)) |
| **CLI exhaustive compatibility & 1:1 stock-Git oracle** (symlink `120000` staging, `porcelain=v2` unmerged `u`, `--git-dir`/`--work-tree`, unborn `HEAD` exits, `--help` parity, merge-conflict & plumbing stdin oracle) | **Verified (Docker)** | All 6 exhaustive 1:1 stock-Git 2.39.5 oracle suites PASS in Docker clean-room + nightly CI ([CLI oracle receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json)) |
| **Overload stress, 10k monorepo, soak & chaos resilience** (100-agent `100%` / `71.0 c/s`, 320-client HTTP 5× + `48/48` Slowloris `408`, 340-client Forge, 10k repo `< 64 MiB` RSS, `SIGKILL`/`ENOSPC`/`EMFILE`/`SIGHUP` chaos, 5m soak) | **Verified (Docker)** | **6/6 PASS, 0 findings** (`46,898/46,898` 200, `0` lost updates, `0.0 kB` RSS growth, `fd_delta=0`, `git fsck` OK; [Stress & resilience](../resilience/) · [final stress receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json)) |
| **Large-scale Git engine overhaul (`v1.3.0`)** (random-access `.idx` v2 `PackReader`, `DeltaIndex` + `OBJ_OFS_DELTA` parallel `repack`, `commit-graph` + subtree pruning, `TREE` cache-tree + parallel `preload-index`/`grep`/`add`/`fsck`) | **Verified (Docker)** | **22/24** scale workloads `≤ 1.00×` Git 2.43.0 (`0 > 1.20×`, **`0.697×`** geomean, `0.98×` pack size, `21.9 MiB` RSS, `git fsck`/`verify-pack` PASS; [Performance](../performance/) · [scale receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/receipt.json)) |
| **Live third-party forge scale latency & registry publish timing** | **Not claimed** | Secrets-absent SKIP is never reported as PASS; registry publish timing is owner policy |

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

All **19/19** measured clean-room journeys run faster than stock Git 2.39.5 (`0.17x–0.73x`; 4k-line diff `0.515x`, local edit-commit `0.57x`, submodule `0.17x`) and meet the ≤0.8× median wall-clock target. Under the stricter ≤0.5× target, the sole Docker hardlink run reaches **19/19** (`ALIAS` 0.4926, `REVERT` 0.4227; [hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19)); prior archival ([0.5489 archival](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g7-g19-alias-path-exec)) and historical 8/8 receipts remain archived. Details: [Performance](../performance/).

## How maintainers verify

Authoritative verification runs in Docker clean-room containers against stock Git 2.39.5 via `verify/docker-compose.yml` and the nightly clean-room workflow (`.github/workflows/nightly-cleanroom.yml`), covering CLI parity (`185/185 Verified` + 1:1 stock-Git oracle suite for global options, symlinks, porcelain v2 unmerged records, unborn HEAD, subcommand help, and pipe/stdin plumbing), 19-journey comparisons, flag-corpus symmetry, three-pillar symmetry, self-hosted forge E2E (27 suites including HTTP/1.1 Keep-Alive and 256-request `fd_delta == 0` soak), multi-agent 32-thread atomic contention tests, SSH/TLS/rebind, daemon archive/syslog, OSV.dev CVE-0 checks, and zero-partial Verified clean-room suites. Host CI is advisory. Receipts are committed under `.spec/evidence/`.

## Next

[Git vs arks](../git-vs-arks/) [Self-host](../self-host/) [CLI personality](../cli-personality/) [Limits](../limits/) [Performance](../performance/) [Contribute](../contribute/)
