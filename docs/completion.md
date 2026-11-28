---
title: Completeness
description: Completion milestone — design-complete CLI shell and honest Partial vs Claimed
nav_order: 66
schema: {faq: auto}
sections:
  - milestone
  - pillars
  - partial
  - non-goals
  - verify
  - {c: cta, name: next}
---

# Completeness

Short public answer to “is arks **done**?” — without inventing Claimed or PASS.

## Completion milestone (what “done” means here)

This site’s **completion milestone** is **design-complete + CLI-shell coherent**, not “every surface Claimed.”

| Layer | Milestone meaning |
|-------|-------------------|
| Design SoTs | Product intent, self-host (`arks serve`), personality factory, hub/daemon/agent intents, symmetry matrix, port policy — **active and cross-linked** |
| CLI shell | Single binary `arks`; personalities `git` \| `gh` \| `arks`; serve umbrella; flat forge leaves; daemon + agent groups **dispatchable** |
| Honesty | **Partial** / **Refuse** / **Missing** / fail-closed surfaces are **named in public docs** — stubs are not marketed as Claimed |
| Claimed bodies | Only where clean-room receipts exist (porcelain inventory, HTTP git wire, residual B-gates below, leases, timing bars, …) |

**One-word operator summary:** **PARTIAL** — live G8 / **L9** remain Not Claimed; crypto immunity Impossible. Separately, the **behavioral** clean-room DoD is **met** ([arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md)): everyday porcelain peer actions + daemon Parity + hub Claimed-or-Refuse — **not** “Missing=0 alone.” Residual Claimed gates **B1/B2/B3/B4/B5/B5+/B7(HTTP+SSH+forge)/B9** carry receipts; IW-FORGE-SERVE hosting e2e Claimed; hub flat+expand+mutate Claimed; personality sample+expand+named exit tables Claimed; the CLI survey is derived from the argv receipt: 128 commands Verified, 36 Partial with a cited reason each ([cli-survey-currency](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125033117-cli-survey-currency-q20/receipt.json)), outside the behavioral bar.

> [!IMPORTANT]
> Do **not** read this page as “all Claimed.” Design intent ≠ Claimed. Smoke/SKIP ≠ PASS. Inventory **Missing=0** is a **floor**, not product-complete. Behavioral SoT: [arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md). Residual gate SoT: [arks-claimed-residual-gates](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-claimed-residual-gates.sot.md).

## Three symmetry DoD pillars

Public clean-room Definition of Done is **three peer pillars** under the behavioral bar ([arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md)). Self-host is **adjacent**, not a fourth Claimed pillar. Missing=0 inventory floors alone do **not** mean DoD met.

| Pillar | Stock peer | Product entry | Tip honesty (public) |
|--------|------------|---------------|----------------------|
| **1. CLI** | `git` | `arks <cmd>` / personality `git` | Inventory Claimed where matrices + receipts say so; unfinished flags fail closed |
| **2. Daemon** | `git-daemon` | `arks daemon` | Every option **Parity**, compared with stock `git daemon` 2.39.5 in a Docker clean-room receipt (Linux; Windows behaviour host-tested in CI); archive byte-identical **B5 Claimed**; syslog facility **B5+ Claimed** |
| **3. Forge client** | `gh` | flat `arks pr` / `issue` / `auth` / … | All v1 rows **Claimed** (Docker re-receipt); no `later` rows left; **B3** HTTPS remote **Claimed**; nested `arks hub …` transitional |

**Related hosting:** `arks serve` (HTTP + SSH + forge API umbrella). HTTP git wire Claimed where G15 / G29–G32 / G36 evidence; in-process SSH **B1/B2 Claimed**; product in-process TLS **B9 Claimed**; HTTP+SSH+forge zero-downtime rebind **B7 Claimed**; forge-in-serve hosting e2e **Claimed** ([20261111011425-self-host-forge-e2e](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111011425-self-host-forge-e2e)). See [Self-host](../self-host/) and [Ports](../ports/).

Authoritative matrix: [verify-cleanroom-symmetry-matrix](https://github.com/modootoday/arks/blob/main/.spec/sot/verify-cleanroom-symmetry-matrix.sot.md). Residual ledger: [production residual register](https://github.com/modootoday/arks/blob/main/.spec/sot/production-residual-register.sot.md). Claimed residual gates: [arks-claimed-residual-gates](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-claimed-residual-gates.sot.md). Program ladder: [program roadmap](https://github.com/modootoday/arks/blob/main/.spec/sot/program-roadmap.sot.md).

## Tip honesty (Claimed / Partial / Refuse bounds)

| Surface | Class | Notes |
|---------|-------|-------|
| Personality / Registry / OverlapFacade | **Claimed sample+expand+named exit tables** | Drop-in + expand + named exit rows Claimed ([20261111020515-personality-expand](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111020515-personality-expand), [20261111025151-personality-exit-tables](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025151-personality-exit-tables)); `git` per-command exit table Verified for the 128 Verified CLI survey commands, 36 survey rows Partial with reasons; `gh` table host-advisory, `arks` unified table Partial ([cli-survey-currency](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125033117-cli-survey-currency-q20/receipt.json)) |
| `arks serve --no-ssh --no-forge` | HTTP wire **Claimed** where evidenced | Narrow Claimed hosting path |
| In-process SSH under `arks serve` | **B1/B2 Claimed** | OpenSSH-exact ChaCha wire + stock `git clone ssh://` e2e; durable §17(c) listen is the product path and carries no Partial label (B1/B2 + B7 re-run [20261125031426-claimed-ssh](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031426-claimed-ssh), [20261125031427-claimed-rebind-q21](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031427-claimed-rebind-q21)); ops SSHD + pack still valid |
| Product in-process TLS | **B9 Claimed** | rustls PEM terminate + stock curl; ops reverse-proxy remains valid |
| Forge API under `arks serve` | **IW-FORGE-SERVE Claimed** | Hosting e2e PR/issue journeys ([20261111011425-self-host-forge-e2e](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111011425-self-host-forge-e2e)); **B3** is client↔HTTPS remote (separate) |
| `arks serve config` rebind | **B7 Claimed (HTTP+SSH+forge)** | Held-connection + dual-bind overlap; reload trigger SIGHUP on unix, serve-config file-mtime on Windows (SIGHUP N/A) — the Windows path is **Claimed by CI** (`windows-2025` job runs `windows_serve_config_mtime_reload_rebinds_without_signal`) |
| `arks serve ssh-smoke` | **Claimed (diagnostic)** | Banner check / `--git-pack` self-listener KEXINIT; non-zero exit on failure ([20261125031425-claimed-smoke](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)); a smoke green is not the **B1/B2** proof |
| Flat forge leaves (`pr`, `issue`, …) | **Claimed** (all 171 v1 rows) | Docker re-receipt after the gh argv rework: nine hub paths pass in the clean-room image, covering every v1 row including assets, checkout, gh-argv leaves (diff, checks, update-branch, revert, fork, sync, search code / commits, issue develop / artifacts) and rulesets, whose push journey refuses a forbidden push ([hub-matrix-rereceipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125030055-hub-matrix-rereceipt/receipt.json)); **B3** Claimed; OUT refuse (incl. GitHub-platform-only groups such as Actions); the former `later` rows are closed: `milestone` leaves and the transitional `arks hub serve` listen/bind are **Claimed**, a top-level `review` group is refused in favour of `pr review` ([hub-later-rows](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125035438-hub-later-rows/receipt.json)); 6 and 12 agents working at once as separate accounts on one local forge (issues, comments, pull requests, reviews, merges with a conflict resolved, labels, releases, token isolation, search, and every v1 command per agent) pass in the clean-room image ([hub-local-multi-agent](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125044100-hub-local-multi-agent/receipt.json)) |
| `arks daemon` deepen | **B5 / B5+ Claimed** | Archive byte-identical Claimed; syslog facility/priority Claimed ([20261111025206-daemon-b5-plus-syslog](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025206-daemon-b5-plus-syslog)); classic double-fork **Refuse**; Windows honest Missing refuse |
| Honesty leftovers backlog | **Closed this wave** | [arks-honesty-leftovers-wave](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-honesty-leftovers-wave.sot.md) — hub mutate + named exit tables + B5+ collector Claimed |
| `arks agent` | **B4 Claimed** + smokes **Claimed (diagnostic)** | Docker fixture LLM chatbot/review e2e Claimed ([20261110231959-claimed-agent-llm](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110231959-claimed-agent-llm)); `provider smoke` / `review --smoke` Claimed as diagnostics over plain-HTTP openai-compat endpoints ([20261125031425-claimed-smoke](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)); `https://` endpoints reach providers through the git remote client's TLS stack (CA bundle + proxy; host-tested against a test CA); vendor endpoints stay **Partial** until a live run with an owner API key; a live run against an OpenAI-compatible vendor with the owner's key passed on 2026-11-25 (host-advisory, [agent-live-https-smoke](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125063733-agent-live-https-smoke/receipt.json)) |
| Live G8 latency / **L9** publish timing | **Not Claimed** | Secrets-absent SKIP ≠ PASS; L9 owner policy |
| `arks` as `git` in hosted agent sessions (proxy/CA, config identity, SSH signing, agent flag set) | **Claimed (Docker G42)** | Works end to end in hosted sandboxes (clone, signed commit, push through the egress proxy); Docker clean-room gate G42 passes all 15 required rows against stock git 2.39.5; in the same clean-room image, 147 of 147 agent-tier and 166 of 168 tier-B commands match stock git 2.39.5 on output, exit code and resulting repository state; installed in hosted sessions from `main` ([cloud-agent-dropin](https://github.com/modootoday/arks/blob/main/.spec/sot/cloud-agent-dropin.sot.md)) |
| argv symmetry with git (every command and option, pin 2.39.5) | **Claimed (Docker)** | In the clean-room image (`5d2dc88`), arks accepts all 1,852 options that stock git 2.39.5 lists in `-h` across 185 commands; 4,446 of 4,549 flag-corpus lines match on output, exit code and repository state (including the PR `#76` `format-patch` additions), and each of the other 103 is reasoned (77 post-pin options kept, 26 GUI / Windows-only rows the oracle image lacks, 0 timing, 0 open/unreasoned); `dod-symmetry-prerelease` passes with `ARKS_RELEASE_BLOCK_HUB_MISSING=1` (`Missing=0`, `untracked=0` across all three pillars) ([final-pre-release-receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128052500-final-pre-release-receipt/receipt.json)); an additional 31/31 SAME corpus (`family-v020-promotions.txt`) promotes 11 former `Partial` commands (`env--helper`, `fast-import`, `index-pack`, `maintenance`, `subtree`, `credential`, `pack-redundant`, `http-fetch`, `http-push`, `shell`, `bisect--helper`) to **Verified** (`139` Verified / `25` Partial; [cli-partial-promotions-11-cmds](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128144000-cli-partial-promotions-11-cmds/receipt.json)) |
| v0.2.0 scope expansion (E1–E8: OAuth Device Flow, Actions CLI + NaCl sealed-box, `arks replay`, `maintenance`/`subtree`, Reftable backend, native LFS client/server, `arks serve` embedded SSR Forge Web UI) | **Claimed (Docker)** | All 8 epics pass in the clean-room `arks-verify-m1:0.1.0` image (`git 2.39.5`, Rust `1.99.1`, zero `gix`, zero `celir`), including live `arks replay` → stock `git update-ref --stdin`, `files ↔ reftable` round-trip verified by stock `git fsck`, LFS Batch/object round-trip, and live `arks serve` SSR/CSP/interactive Forge merge coexisting with stock `git clone` ([v0-2-0-e1-e8-cleanroom](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128140500-v0-2-0-e1-e8-cleanroom/receipt.json)); live vendor OAuth/Actions API calls remain secrets-gated |
| v0.3.0 adoption ergonomics & complete self-hosted forge (A1–A8: IDE-compatible `git --version`, `completion`/`shim`/`doctor`, pure-Rust `--jq`, Web File Editor, code `grep`, GFM, `@mention` inbox, multi-user Auth/RBAC/SSH keys/PAT/OAuth Device Flow/unified `/api/v1/*`, PR creation & inline diff review, Releases + SHA-256, RFC 4231 HMAC-SHA256 Webhooks, Branch Protection Rules, multi-repo `arks serve --root`, `~/.ssh/config`, installers) | **Claimed (Docker)** | All 8 epics pass in the clean-room `arks-verify-m1:0.1.0` image (`git 2.39.5`, Rust `1.99.1`, zero `gix`, zero `celir`, zero external CDN), including 82 `arks-server` unit tests (with RFC 4231 HMAC-SHA256 KAT), 8/8 `serve_web_ui_cli` E2E suites, and live `arks serve --root` repo creation + stock `git 2.39.5` push/clone/`fsck --full --strict` + Web UI rendering ([v0-3-0-adoption-cleanroom](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128170000-v0-3-0-adoption-cleanroom/receipt.json)) |
| v0.4.0 enterprise self-hosted forge, multi-repo parity, and CLI ergonomics (B1–B8: multi-repo `base_path` rewrite, unified Smart HTTP/ForgeStore Basic+PAT auth, session/CSRF header, live HMAC-SHA256 webhooks, PR review verdicts & branch protection enforcement, `ForgeStore` mutex & global auth + multi-repo SSH, browser file/branch/tag ops, Actions auto-trigger & artifacts, CLI fuzzy typo & `arks migrate`, deploy templates, `/agents` dashboard, private repo visibility/collaborators, `/admin` audit log, cross-repo `/search`, RFC 4226/6238 TOTP 2FA) | **Claimed (Docker)** | All 8 epics (26 P0–P3 items) pass in the clean-room `arks-verify-m1:0.1.0` image (`git 2.39.5`, Rust `1.99.1`, zero `gix`, zero `celir`, zero external CDN), including 83 `arks-server` unit tests (RFC 4231 HMAC + RFC 4226/6238 TOTP KAT), 13/13 `serve_web_ui_cli` E2E suites, `onboarding_cli` + `device_flow` + 5 `deploy/` templates, and live `arks serve --root` `base_path` + `401`/`200` unified Smart HTTP auth + stock `git 2.39.5` push/clone/`fsck` + cross-repo `/search` ([v0-4-0-enterprise-cleanroom](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom/receipt.json)) |
| v0.5.0 production hardening, security, unified forge API, and CLI ergonomics (C1–C8: multi-repo root login/logout & `/new-repo` RBAC, strict `admin`-only `/admin`, 192-bit OS CSPRNG + salted 100k PBKDF2-HMAC-SHA256, mandatory CSRF & `Secure` cookie, real HTTP/HTTPS webhooks, unified GitHub-compat `/repos/*` on `:8080`, auto-wired SSH `authorized_keys`, async Actions + timeout + `/settings/secrets` redaction, 2FA auto-QR & recovery codes, Issue/PR/comment edit & delete, `413`/`503`/`429` limits, `/healthz`/`/metrics`, `.tar.gz`/`.zip`/`.patch`, CLI color wiring + `migrate --from-url` + `doctor --fix` + `completion --install`, repo/profile settings, Draft PR guard, `/agents` lease unlock, Atom/OpenGraph, audit CSV/JSONL export, graceful shutdown) | **Claimed (Docker)** | All 8 epics (32 P0–P3 items) pass in the clean-room `arks-verify-m1:0.1.0` image (`git 2.39.5`, Rust `1.99.1`, zero `gix`, zero `celir`, zero external CDN), including 89 `arks-server` unit tests (PBKDF2-HMAC-SHA256 + RFC 4231 HMAC + RFC 4226/6238 TOTP KAT + archive builders), 17/17 `serve_web_ui_cli` E2E suites, 5/5 `onboarding_cli` + 5/5 `device_flow`, and live `arks serve --root` `/healthz`/`/metrics` + `Secure` cookie + `401`/`403` RBAC/CSRF + stock `git 2.39.5` push/clone/`fsck` + `.tar.gz`/`.patch`/Atom ([v0-5-0-hardening-cleanroom](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom/receipt.json)) |

Git feature-symmetry DoD (**FS_final**) for claimed porcelain rows remains **YES** where receipts carry — residuals are Impossible / advisory / owner-policy, not casual N/A. Residual **B** rows above are Claimed / Partial / Refuse **only** as Spec + receipts name — do not invent beyond [arks-claimed-residual-gates](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-claimed-residual-gates.sot.md).

## Documented non-goals / trimmed

- Absolute SHA-1 collision **immunity** (detect+refuse is Claimed)
- Desktop GUI embeds (`gitk`, `git-gui`, `citool`, `gui.tcl`)
- GitHub-proprietary ecosystem groups (`codespace`, `copilot`, `extension`, `agent-task`, `event*`, `skill`)
- Cloud-sync / hostfs product CLI (`arks host-env` trimmed)
- CELIR (experimental indexing package) — not adopted; former index-only option withdrawn
- Live G8 / scale latency PASS without secrets (honest SKIP)
- crates.io / docs.rs publish timing (**L9** — owner policy)
- Treating `arks hub serve` as the **primary** host story (superseded by `arks serve`)
- Spawning `git` or `gh` on product paths (forbidden — peers are clean-room oracles only)
- The 36 CLI survey rows that stay Partial, as Verified (no pin-compared corpus line, or no pin oracle for the GUI and Windows-only helpers)

## Tip remasure notes (PF5)

G19 M17 ≤0.8× stays **19/19**. Aggressive ≤0.5×: hardlink + no PATH rewrite → **exactly one** sole Docker G19 → **claimed=19** / `aggressive_na=0` (ALIAS **0.4926**, REVERT **0.4227**) ([20261111032000-eng-hard-alias-hardlink-g19](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19)); prior G7 `aggressive_na` **0.5489** archival ([20261111025200-g-ladder-g7-g19-alias-path-exec](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g7-g19-alias-path-exec)); **no** stampede; halt OOM. Historical **Claimed 8/8** at `79fc9bf` remains archival. Details: [Performance](../performance/).

## How maintainers verify

Clean-room Docker only — L8 (`g014-cli-parity-production`→`g016-journey-compare`→`g020-cli-symmetric-parity`→`g021-cli-flag-symmetry`) and S6 (`g038-gpgsig-openpgp`→`g039-partial-clone-filter`→`g040-dumb-http-push-deletes`) plus the compose matrix. Symmetry smoke: `dod-symmetry` (git / daemon / hub pillars). Residual Claimed slots: `dod-claimed-residual` / `dod-claimed-ssh` / `dod-claimed-hub-https` / `dod-claimed-agent-llm` / `dod-claimed-rebind` / `dod-claimed-tls` / `dod-claimed-daemon-archive`. Host CI is advisory. Pre-release CLI symmetry inventory is the `release-symmetry` gate before tagged `dist`. Receipts live under `.spec/evidence/`. Never invent PASS for secrets-absent live gates.

## Next

[Git vs arks](../git-vs-arks/) [Self-host](../self-host/) [CLI personality](../cli-personality/) [Limits](../limits/) [Performance](../performance/) [Contribute](../contribute/)
