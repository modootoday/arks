---
title: Completeness
description: Honest readiness summary for arks — what is clean-room verified, what is bounded, and what is out of scope
nav_order: 66
schema: {faq: auto}
sections:
  - milestone
  - pillars
  - {c: chart, name: coverage, type: bar, horizontal: true, data: symmetry-pillars}
  - {c: chart, name: growth, type: bar, data: verified-growth}
  - {c: details, name: inventory}
  - {c: cta, name: next}
---

# Completeness

Short public answer to "is arks ready?" without overstating coverage or inventing passing results.

## Readiness summary

**Operator status: VERIFIED (clean-room).** All **185/185** surveyed Git CLI commands (**0** unverified), `arks daemon`, the flat forge client (**171/171**), and the single-process self-hosted forge (`arks serve`) pass Docker clean-room verification against stock Git 2.39.5. Nightly clean-room CI guards these surfaces continuously. Live third-party forge latency benchmarks remain secrets-gated and stay outside the automated claim bar.

| Layer | Status |
|-------|--------|
| **Behavioral symmetry** | Everyday Git commands, `arks daemon`, and flat forge client (`arks pr` / `issue` / `auth`) pass Docker verification against stock Git 2.39.5. |
| **CLI survey** | **185/185 commands verified** with zero remaining unverified rows ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json)). |
| **Self-hosted forge** | Single-process `arks serve` (HTTP, SSH, TLS, REST API, SSR Web UI, RBAC, 2FA, LFS, atomic store, audit chain) passes Docker verification. |
| **Arks Kinetic** | **21/21** opt-in Kinetic, zero-coercion interop & engine integrity clean-room suites pass on `v2.0` (**0** `v1.x` regressions, **0/140** OSV advisories; `/dev/fuse` host-gated). |
| **Honest boundaries** | Unsupported flags and out-of-scope command groups fail closed with non-zero exit codes rather than stubbing behavior. |

> [!IMPORTANT]
> Design notes and CLI placeholders never count as verified. Smoke checks and skipped secrets-gated runs never report as PASS. Maintainer tracking lives in [arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md) and [production-residual-register](https://github.com/modootoday/arks/blob/main/.spec/sot/production-residual-register.sot.md).

## Three peer-symmetry pillars

| Pillar | Stock peer | Product entry | Clean-room status |
|--------|------------|---------------|-------------------|
| **1. CLI** | `git` | `arks <cmd>` / personality `git` | **185/185 verified**; **1,852/1,852** Git 2.39.5 options accepted; **4,446/4,549** flag lines identical (**0** unreasoned diffs). |
| **2. Daemon** | `git-daemon` | `arks daemon` | **37/37 options verified** (+ 2 arks-only, **0** missing) vs `git daemon 2.39.5` in Docker and Windows CI. |
| **3. Forge client** | `gh` | Flat `arks pr` / `issue` / `auth` | **171/171 v1 commands verified** (**0** missing, **0** deferred); HTTPS client verified; `arks hub …` kept as alias. |

**Adjacent self-hosting:** `arks serve` runs an independent single-process Git HTTP, SSH, TLS, Forge API, and Web UI host. See [Self-host](../self-host/) and [Ports](../ports/).

## Three-pillar verification coverage

*Clean-room Docker percentages across Git CLI options (1,852/1,852), flag corpus (4,446/4,549 identical, 0 unreasoned), CLI survey (185/185 verified), `arks daemon` (37/37 verified), and Forge client v1 (171/171 verified).*

## CLI verification progression

*Receipt-backed Docker clean-room CLI survey progression from initial 128 verified commands to 185/185 verified (`0` remaining gaps).*

## Verified surface inventory

| Surface | Class | Clean-room summary & receipt |
|---------|-------|------------------------------|
| **Git CLI & personalities** (`git` / `gh` / `arks`) | **Verified (Docker)** | **185/185** commands verified, 1:1 stock-Git oracle PASS, **19/19** journeys faster, **22/24** `v1.3.0` scale workloads `≤1.00×` ([receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/receipt.json)). |
| **Arks Kinetic (opt-in)** | **Verified (Docker)** | **21/21** Kinetic, zero-coercion & integrity suites PASS (**0** `v1.x` regressions, **0/140** CVEs; `/dev/fuse` host-gated): 23 verbs incl. `history`, 100 workspaces, 100k graph, 32-agent `push --onto`, 24-agent swarm ([integrated](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) · [integrity](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json)). |
| **Self-hosted forge (`arks serve`)** | **Verified (Docker)** | HTTP, SSH, TLS, `SIGHUP`/mtime reload, atomic `ForgeStoreTx`, RBAC/2FA/CSRF, LFS, webhooks, Keep-Alive `fd_delta=0`, 6/6 overload & chaos suites ([receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json)). |
| **Daemon & forge client** | **Verified (Docker)** | **37/37** `arks daemon` options + syslog; **171/171** forge client v1 commands + 12-agent concurrent forge journeys ([receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125044100-hub-local-multi-agent/receipt.json)). |
| **Hosted agents & optional LLM review** | **Verified (Docker)** | Proxy/CA/SSH-sign agent drop-in (147/147 tier-A); `arks agent` OpenAI-compatible fixture E2E + advisory HTTPS smoke ([receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110231959-claimed-agent-llm)). |
| **Live third-party forge SLOs & publish timing** | **Not claimed** | Secrets-absent skips never report as PASS; registry publish timing follows maintainer release policy. |

### Detailed release & hardening verification log

| Release / milestone | Scope verified | Clean-room receipt |
|---------------------|----------------|--------------------|
| **Personalities & exit tables** | Drop-in `git` / `gh` / `arks` dispatch, flag expansion, and named exit tables. | [pre-release receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128052500-final-pre-release-receipt/receipt.json) |
| **In-process SSH, TLS & live reload** | ChaCha SSH wire, rustls TLS termination, and zero-downtime `SIGHUP`/mtime config rebind. | [SSH receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031426-claimed-ssh) · [TLS receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls) |
| **Core expansion (`v0.2.0`)** | OAuth Device Flow, Actions CLI, `arks replay`, `maintenance`/`subtree`, Reftable, native LFS, SSR Web UI. | [v0.2.0 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128140500-v0-2-0-e1-e8-cleanroom/receipt.json) |
| **Adoption & multi-repo UX** | `completion`/`shim`/`doctor`, pure-Rust `--jq`, Web File Editor, GFM, RBAC, PR diffs, Releases, Webhooks, `--root`. | [adoption receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128170000-v0-3-0-adoption-cleanroom/receipt.json) |
| **Enterprise multi-repo forge** | `base_path`, unified HTTP/PAT auth, PR reviews, multi-repo SSH, Actions artifacts, `arks migrate`, `/agents`, TOTP 2FA. | [enterprise receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom/receipt.json) |
| **Security hardening & headers** | PBKDF2, mandatory CSRF/`Secure` cookies, auto `authorized_keys`, async Actions, `/healthz`, `/metrics`, HSTS, archived `403`. | [hardening receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom/receipt.json) |
| **Private visibility & revocation** | Private-repo `401` across UI/REST/search, global logout child-repo revocation, and LFS `PUT` write guards. | [revocation receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128203000-v0-9-0-cleanroom/receipt.json) |
| **Zero-partial production gate** | 185/185 CLI verified, atomic `ForgeStore::update`, Webhook SSRF guard, SHA-256 audit chain, fuzzing, 56-thread stress. | [zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json) |
| **Edge parity, TLS+SSH+LFS soak & SBOM** | `bisect skip`/`run`/`reset`, `cherry-pick -m`, `lease --json`, 128-req TLS+SSH+LFS soak (`fd_delta=0`), CycloneDX SBOM. | [soak receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json) |
| **Atomic ForgeStore & Protocol v2** | All 68 `web_ui` write paths on RAII `ForgeStoreTx`, 60-thread write stress (`0` lost updates), Wire Protocol v2 `fetch`. | [atomic store receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json) |
| **CVE-zero & zero-unwrap server** | `0/135` OSV advisories, admin-only repo delete, Device Flow anti-impersonation, `0` prod `.unwrap()` in `web_ui`. | [CVE-zero receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json) |
| **Perf Rounds 1–2 & Keep-Alive** | O(N) `stat_change`, zero-alloc `xdiff`, unique sibling `.tmp` writes, 64 req/conn Keep-Alive (`fd_delta=0`), gzip cap `413`. | [Perf Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json) |
| **1:1 stock-Git exhaustive oracle** | Symlink `120000` staging, `porcelain=v2` unmerged records, global `--git-dir`/`--work-tree`, unborn `HEAD`, plumbing stdin. | [CLI oracle receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json) |
| **Overload, 10k monorepo & chaos** | 6/6 cgroup-capped suites PASS (**0** findings): 100-agent `71.0 c/s`, 340-client Forge storm, `SIGKILL`/`ENOSPC`/`EMFILE`, 5m soak. | [stress receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json) |
| **Large-scale Git engine (`v1.3.0`)** | Paged `.idx` v2 reader, `OBJ_OFS_DELTA` repack, `commit-graph`, `TREE` cache-tree, parallel `grep`/`add`/`fsck` (`0.697×` geomean). | [scale receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/receipt.json) |
| **Arks Kinetic (opt-in, `v2.0` R&D)** | 21/21 suites, 23 verbs incl. `history`, `.git/arks/kinetic/`, zero-coercion interop, 100 workspaces, 100k graph, 32-agent `push --onto`, 24-agent swarm, chaos oracle; `/dev/fuse` host-gated. | [integrated](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) · [interop](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json) · [integrity](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json) |

### Documented non-goals

- Absolute SHA-1 collision immunity (detect-and-refuse is verified)
- Desktop Tk GUI embeds (`gitk`, `git-gui`, `citool`, `gui.tcl`; `arks ui` is a separate zero-Node browser UI)
- GitHub-proprietary ecosystem groups (`codespace`, `copilot`, `extension`, `agent-task`, `event*`, `skill`)
- Cloud-sync / hostfs product CLI (`arks host-env` trimmed)
- Distributed consensus databases (Raft/ZooKeeper) as a local or single-node `arks serve` prerequisite
- CELIR (not adopted; withdrawn from the Cargo workspace)
- Live third-party forge scale latency PASS without operator secrets
- Treating `arks hub serve` as the primary host story (superseded by `arks serve`)
- Spawning `git` or `gh` on product paths (strictly forbidden; stock peers are clean-room test oracles only)

### Clean-room timings & how maintainers verify

All **19/19** measured clean-room journeys run faster than stock Git 2.39.5 (`0.17x–0.73x`). Representative medians include large file diff (`0.515x`), local commit cycle (`0.57x`), and submodule operations (`0.17x`). Under the stricter ≤0.5× bar, the sole Docker hardlink run reaches **19/19** ([hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19)). Details: [Performance](../performance/).

Authoritative checks run inside Docker clean-room containers against stock Git 2.39.5 via `verify/docker-compose.yml` and `.github/workflows/nightly-cleanroom.yml`. Suites cover both `v1.x` (all 185 CLI commands + 1:1 oracle, 27 self-hosted forge E2E & soak suites) and `v2.0` (all 21 opt-in Arks Kinetic, zero-coercion interop & engine integrity clean-room suites, `0/140` OSV advisories; `/dev/fuse` host-gated). Host CI runs are advisory only; every receipt lives under `.spec/evidence/`.

## Next

[Arks Kinetic](../kinetic/) [Git vs arks](../git-vs-arks/) [Performance](../performance/) [Limits](../limits/)
