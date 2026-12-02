---
id: sot:root/public-surface
title: Public surface
status: active
created: 2026-11-08T08:32:38Z
updated: 2026-11-30T14:40:00Z
tags: [public, docs, pages, license, security, agents, naming, honesty, alias, dot-git, perf, celir-index, g028-live-private-arks, l3, self-host, sub-brands, hero, release-docs-sync]
verify: manual
rel:
  depends_on:
    - sot:root/language-english-only
    - sot:root/product-naming
    - sot:root/agent-governance
    - sot:root/product-verification-clean-room
    - sot:root/git-compat-surface
    - sot:root/cli-surface
    - sot:root/program-roadmap
    - sot:root/clean-room-journey-compare
    - sot:root/production-residual-register
    - sot:root/multi-line-maintenance-and-session-topology
    - evidence:root/20261109212500
    - evidence:root/20261109213400
  governs:
    - docs/
    - README.md
    - SECURITY.md
    - .agents/rules/80-public-surface.md
    - .agents/skills/docs-release-sync/SKILL.md
    - .github/workflows/release-docs-sync.yml
    - scripts/release-docs-sync.py
    - verify/scripts/test_release_docs_sync.py
---

# Public surface

Version **0.3.9**. Normative principles for what **arks** exposes when the repository is (or becomes) **public**, and what must remain non-public. Product naming: [[sot:root/product-naming]] (tagline **arks for Git**; working expansion **Agent Revision Kinetic System** at most once; Option B sub-brand family **Arks Core**, **Arks Kinetic**, **Arks Hub**, **Arks Serve**, **Arks Daemon**). Language: [[sot:root/language-english-only]]. Agent routing: [[sot:root/agent-governance]]. Compatibility claims in public copy MUST NOT contradict [[sot:root/git-compat-surface]] (same `.git`) or [[sot:root/cli-surface]] (CLI symmetry + alias drop-in). “Verified” claims MUST follow [[sot:root/product-verification-clean-room]]. Production wording MUST follow [[sot:root/program-roadmap]] (**CLI-parity production = M9**; **active alias bar = M16**; **L3 Claimed = M23**; **CELIR index dual-path = M24**; **M25** server transports G29–G32 Claimed; **M26** shared-index G34 Claimed; **G28** live-private journeys Claimed with receipts; tip operator honesty **PARTIAL** after FS_final; residual honesty = [[sot:root/production-residual-register]]). Performance / “faster than Git” wording MUST follow [[sot:root/clean-room-journey-compare]] (clean-room receipts; prefer `.spec/evidence/`). Human Pages SHOULD lead with the multi-agent / concurrent-session contention motive from [[sot:root/product-intent]] without implying arks is an agent framework. Optional **`arks agent`** (LLM review / CEV) is an explicit CLI extension on the same binary ([[sot:root/arks-agent-product-intent]]) — do not market it as a general chatbot or separate release; design ≠ Claimed.

This SoT owns **public-vs-private placement**, **human-readable vs agent-governance vocabulary**, and **public-repo obligations**. It does not invent marketing copy, license body text, or Git semantics. Root SPDX identity is locked below to match `workspace.package.license`.

## Rule

### What is the public surface

1. The **public surface** is every path and artifact that is intended for anonymous or downstream consumers once `modootoday/arks` is public (and any already-published Pages site). It includes at least:
   - `docs/` — GitHub Pages site (`remote_theme: modootoday/jekyll-theme-modootoday`); human-facing product narrative.
   - Root `README.md` — first-contact summary, not a Specfold dump.
   - `LICENSE` (or equivalent SPDX-identified license file) — required before/at public release.
   - `CONTRIBUTING.md` — when contribution process is offered.
   - `SECURITY.md` (or linked security policy) — required at public release for vulnerability reporting.
   - `.github/CODEOWNERS` — ownership hints for reviews; not a substitute for SoT ownership.
   - **crates.io publish surface** — crate name `arks`, package metadata, crate README excerpts, and (later) docs.rs API docs for published crates.
2. Public surface copy MUST be **English only** ([[sot:root/language-english-only]]).
3. Tagline form on the public surface MUST follow the lock: **arks for Git** ([[sot:root/product-naming]]). The working expansion **Agent Revision Kinetic System** MAY appear **once** near first brand contact; afterward use short name `arks` and the tagline. Do not put a literal `git` substring in the crate, bin, or product/sub-brand short name.

### Human-readable vs agent-governance surfaces

4. Tracked paths fall into two audience lanes. Do not mix them casually:

| Lane | Paths (normative home) | Audience | Vocabulary |
|------|------------------------|----------|------------|
| **Human-readable** | `docs/`, root `README.md`, `LICENSE*`, `SECURITY.md`, `CONTRIBUTING.md` (when present), crates.io / docs.rs blurbs | Downstream humans | Plain product language: what arks is, how to try it, honesty limits. Prefer “clean-room receipt” / “evidence” over gate folklore dumps |
| **Agent-governance** | `AGENTS.md`, `.agents/**`, `.spec/**` (SoTs, plans, research, evidence catalogs), `verify/**` matrices and harness READMEs | Agents + maintainers | Specfold IDs, milestone/gate codes (M9, G14, G16, …), residual registers, claim-set ledgers — precise and non-duplicative |

5. **Human-readable** copy MUST NOT:
   - Dump Specfold process folklore (wave letters, claim-set IDs, residual plan filenames, chat process).
   - Overshare unfinished design, CELIR/lease internals, or raw evidence JSON.
   - Lead with gate catalogs (G0–G21 tables) — link to `verify/` or `.spec/` when detail is needed.
6. **Agent-governance** copy MUST:
   - Keep milestone/gate/evidence IDs precise and cross-linked.
   - Prefer updating owning SoTs over expanding `AGENTS.md` into a second ledger ([[sot:root/agent-governance]]).
   - Avoid restating humanymous mega ledgers; cite live paths under `C:\workspaces\humanymous`.
7. Root `README.md` is **human-first** but MAY include a short honest bar table with milestone names and evidence links. Deep residual disposition stays in [[sot:root/production-residual-register]].

### What must stay private / non-public

8. The following MUST NOT be committed to tracked public paths, published to Pages, or shipped in crates.io packages:

| Class | Examples | Normative handling |
|-------|----------|--------------------|
| Specfold local | `.spec.local/` | Already gitignored; never promote into tracked `.spec/` or `docs/` |
| Secrets / credentials | PATs, API keys, private keys, `.env`, cookies, CI secret values | Env/CI secrets only; scrub fixtures ([[sot:root/remote-host-compatibility-surface]]) |
| Private evidence raw | Unredacted remote traces, host logs with tokens, personal paths with credentials | Keep out of tree or redact before any commit |
| Unreleased differentiator internals | Invented CELIR APIs, unfinished lease wire, lab-only adapters | Boundary SoTs may stay in `.spec/` as **intent**; do not publish as shipped public API or Pages “how it works” until the owning SoT flips readiness ([[sot:root/storage-celir-boundary]], [[sot:root/lease-concurrency-intent]]) |
| Proprietary third-party | Non-redistributable vendor dumps, leaked partner docs | Forbidden in-tree |

9. Agents and humans MUST treat “will be public” as the default for every new tracked path: if it would be embarrassing or harmful on a public GitHub tree, do not add it.

### `.spec/` vs `docs/` (when the repo is public)

10. **`.spec/` is the product brain** — normative SoTs, plans, research, evidence catalogs. When the repository goes public, `.spec/` MAY become world-readable with the tree (see Public-flip decisions). It is **not** the default Pages content.
11. **`docs/` is the human-facing public narrative** — short product explanations, getting-started, and summaries suitable for GitHub Pages. It MUST NOT dump full SoT / research / plan trees by default.
12. Relationship:

| Concern | Belongs in `.spec/` | Belongs in `docs/` |
|---------|---------------------|--------------------|
| Normative MUST/MAY for implementers | Yes | No (link or one-line summary only) |
| Primary-source research catalogs | Yes | No (cite outcomes in prose if needed) |
| Product elevator + overview | Optional pointer | Yes |
| Milestone / gate ledgers | Yes (`program-roadmap`, residual register, matrices) | Thin honesty only; no folklore dumps |
| “Verified” claims | Evidence + clean-room receipts under Specfold | Only when a clean-room receipt exists; no host-only “verified” |
| Marketing fluff | No | Avoid; prefer accurate thin copy |

13. Publishing a SoT slice into Pages is allowed only when **intentional** (explicit owner decision or plan): summarize, do not paste large primary Git documentation or unfinished design ledgers.

### Future public-repo obligations

14. Before or at the flip from private → public, the repository MUST have (or an accepted plan that lands them in the same change set):
    - An open-source **license** at the root: SPDX **`Apache-2.0 OR MIT`** (dual; matches `Cargo.toml` `workspace.package.license`). Root `LICENSE` is the dual selector; full bodies are `LICENSE-APACHE` and `LICENSE-MIT`.
    - A **security policy** (`SECURITY.md`) describing how to report vulnerabilities (private GitHub Security Advisories; supported versions = `main` until a stable release policy exists).
    - English README that states product name, tagline **arks for Git**, and points at `docs/` / source without inventing Git wire semantics.
15. **CODEOWNERS** MAY be added under `.github/`; it is recommended for a multi-maintainer public tree but is not a hard blocker for going public.
16. **Trademark care:** Use tagline **arks for Git** as locked. Do not imply Git trademark ownership, official Git project affiliation, or “drop-in Git trademark” branding beyond accurate compatibility claims. Domain / trademark counsel remains required before aggressive public launch branding ([[sot:root/product-naming]]).
17. **No proprietary third-party leaks** — cite public primary docs by URL; do not vendor copyrighted manuals wholesale into `docs/` or README (summarize + link).
18. crates.io / docs.rs publish MUST use the locked crate name `arks`, English metadata, and MUST NOT embed secrets or private evidence in package contents.

### Compatibility honesty (normative)

19. Public copy MAY state the **end-state intent**: same on-disk `.git` layout ([[sot:root/git-compat-surface]]), Git CLI symmetric compatibility, and `git`→`arks` alias drop-in ([[sot:root/cli-surface]]) with native engine + clean-room verification.
20. Public copy MUST NOT claim that full CLI parity, alias drop-in readiness, CLI-parity **production**, or “drop-in `git` replacement today” is **shipped/verified** without the matching clean-room receipts ([[sot:root/program-roadmap]], [[sot:root/production-residual-register]]).
21. **Active alias honesty:** cite **M16** (complete flag symmetry — implement or N/A only) as the active alias bar. **M9** remains the historical CLI-parity inventory close; **M15** remains the historical inventory residual close. Do not present M15 refuse leftovers as the lasting production bar.
22. **Journey / performance honesty:** Public copy MUST NOT claim **performance superiority** (“faster than Git”, leaner, higher-throughput) as marketing. Comparative clean-room measurements (including M14/M17 / G19 allow-list work) MAY be linked as **evidence**; wording MUST match [[sot:root/clean-room-journey-compare]] honesty limits. Prefer linking `.spec/evidence/` over Pages slogans. Host-only timings MUST NOT appear as verified.
23. Lease (**M10**) and production-server (**M11**) wording MUST keep those bars separate from CLI-parity / alias claims and MUST match carrying receipts.
24. Do not imply official Git project affiliation or trademark ownership beyond accurate compatibility claims ([[sot:root/product-naming]]).

### Agent rules (normative)

25. Never write secrets, credentials, or unredacted private evidence into public paths (`docs/`, README, LICENSE-adjacent prose, CONTRIBUTING, SECURITY, crate READMEs, committed fixtures meant for public).
26. English only on the public surface (and on `.spec/` authored prose) — rule `.agents/rules/05-english-only.md` and `.agents/rules/80-public-surface.md`.
27. Do not contradict [[sot:root/git-compat-surface]] / [[sot:root/cli-surface]] in public compatibility claims; do not label host-only results as product-verified ([[sot:root/product-verification-clean-room]]).
28. Prefer updating this SoT over inventing chat-only “public docs policy.”
29. **CELIR honesty:** CELIR index feature is **ops/CI-only** (default OFF) after trim — MUST NOT market as product Claimed path. Historical dual-path receipts MAY be cited only with [[evidence:root/20261109205534]] (G23) and MUST state FS `.git` sole ObjectStore. Bare “CELIR-backed Git” / CELIR as object store remains forbidden ([[adr:root/20261109204916]], [[research:root/20261111035700]]).
30. **L3 / shared-index honesty:** Public copy MAY say high-concurrency leases ship in the **claimed** L3 shape (lease + batch-apply + worktree/ref-shard) ([[adr:root/20261109194200]]). Shared-index N-way MAY be cited as **M26 / G34 Claimed** with [[evidence:root/20261110074200]]; MUST NOT conflate it with M23 L3 or with G22/G24 CELIR index gates ([[adr:root/20261110074000]]).
31. **Live forge / crypto honesty:** Public copy MAY cite **G28 Claimed** only with [[evidence:root/20261109212500]] (live) + [[evidence:root/20261109213400]] (offline clones; checklist N/A=0). MUST NOT imply forge throughput or Checks/merge-queue. **gpgsig** SSH MAY be cited with [[evidence:root/20261110073800]] (**G37**); OpenPGP / X.509 / `tag -s` MAY be cited with [[evidence:root/20261110110800]] (**G38**). G8 live smoke is secrets-default-on harness honesty — SKIP without secrets; never invent PASS. Tokens stay in env only.
32. **Partial residual honesty:** Public copy MAY cite **`--filter=blob:none` / `tree:0` / FS4 `blob:limit`/`tree:<n>` / promisor** with [[evidence:root/20261110105855]] + [[evidence:root/20261110210500]]; MUST keep **exotic** unclaimed filter-specs **N/A**/refuse-with-reason, embedded forge OAuth **Refuse**/Impossible, and Pf5 tip honesty after U1 sole remasure ([[evidence:root/20261111003444]] / prior [[evidence:root/20261110224814]]; historical **8/8** at `79fc9bf` archival; no remasure thrash). Operator “fully complete?” MUST stay **PARTIAL** while live G8 latency / **L9** / crypto immunity / full cloud-sync remain non-FS ([[research:root/20261111001816]], `docs/completion.md`). Credential fill (G33) MAY cite TTY + first-party OS wallets; MUST NOT market forge OAuth under CRED. Forge collaboration belongs as **flat** leaves (`arks pr` / `issue` / …; transitional `arks hub …`) on the **same** `arks` binary ([[sot:root/arks-hub-product-intent]], [[sot:root/arks-hub-gh-command-matrix]]) — design intent until Claimed; MUST NOT advertise a separate `arks-hub` release or `gh`/`git` subprocess backends. Historical `arks forge` thin-wrap sketches are **superseded/trimmed**. **FS-007 / WIN-003 / host-env** product CLI is **trimmed**; full sync / hydration / LSM bypass remain Impossible. In-process LFS productization is **trimmed** (use `git-lfs`). **OBJ-004** MAY cite sha1cd **detect+refuse**; absolute collision immunity remains Impossible. Single published CLI = **`arks` only**.
33. **Self-host honesty:** Public copy MAY describe **arks-only** independent self-hosted forge (`arks serve` default HTTP+SSH+forge with `--no-http`/`--no-ssh`/`--no-forge`; `arks serve config`; transitional `serve-http` / `hub serve`; `arks daemon` as optional/legacy; stdio pack) for localhost / LAN / WAN per [[sot:root/arks-self-host-server]] and `docs/self-host.md`. MUST keep Git-aligned remote auth (HTTP Basic + TLS; SSH keys), forge-API auth for flat forge client (`arks auth` / `pr` / …), and arks-owned bind vs **ops** firewall / DNS / reverse-proxy TLS split. MUST cite residual Claimed rows only with [[sot:root/arks-claimed-residual-gates]] + matching receipts: **B1/B2** [[evidence:root/20261110235116-claimed-ssh]], **B3** [[evidence:root/20261110233655-claimed-hub-https]], **B4** [[evidence:root/20261110231959-claimed-agent-llm]], **B7(HTTP)** [[evidence:root/20261110233659-claimed-rebind]], **B9** [[evidence:root/20261110233652-claimed-tls]]; MUST keep **B5 Partial (terminal)** and **B5+ Refuse (terminal)**; MUST NOT invent Claimed beyond those Spec rows (smoke harnesses, forge-in-serve hosting, LAN/WAN umbrella e2e, SSH/forge rebind beyond B7 HTTP remain Partial). MUST NOT claim WAN “secure by default.” MUST fail-closed (not silent-degrade) when an enabled serve module is Missing. MUST NOT substitute stock `git-daemon` / `gh` for the arks self-host product story, and MUST NOT market `arks hub serve` as the primary host start. Wire receipts (G15/G29–G32/G36) alone do not invent hosting Claimed beyond residual B-gates.
34. **Sub-brands, Keynote Hero, and transparent vector Ark brand assets (2026-11-30):** Public surface docs and README MUST align to the Option B sub-brand family in [[sot:root/product-naming]] (**Arks Core**, **Arks Kinetic**, **Arks Hub**, **Arks Serve**, **Arks Daemon**) without version-suffix clutter (`Kinetic v2` → **Arks Kinetic**). The landing page (`docs/_layouts/landing.html`, `docs/assets/css/hero-stage.css`, `docs/assets/js/hero-stage.js`) uses a CSP-strict, zero-WebGL2 2D Canvas Keynote Dynamic Slide Hero directly beneath the untouched `jekyll-theme-modootoday` header, with lazy-fetched narration audio under `docs/assets/audio/hero/en/`, a true `0fps` reduced-motion canvas toggle that keeps slides advancing, and zero-leak lifecycle cleanup. Canonical brand icons use the unified-curve pure-vector 3/4 Ark mark with negative-space `</>` cutout: transparent light/dark-adaptive vector and RGBA raster assets for web headers, Hero canvas, browser favicons, README (`<picture>`), and the embedded `arks serve` Web UI (`docs/assets/icons/arks-icon.svg`, `arks-icon-mono.svg`, `arks-icon-dark.svg`, `arks-favicon.svg`, `docs/favicon.svg`, `docs/favicon.ico`, `arks-icon-{16,32,64,128}.png`, and `crates/arks-server/src/assets/favicon.svg`), paired with full-bleed `#000000` safe-zone raster assets (`arks-icon-{180,512,1024,2048}.png`) for Apple Touch, PWA maskable, and Open Graph / Schema publisher slots.
35. **Release-driven automated public-surface sync (2026-11-30):** To keep `docs/`, `docs/_data/charts/`, and `README.md` aligned with committed verification receipts whenever an official `v*` release ships without idle Gemini API spend, `main` hosts a two-layer pipeline (`.github/workflows/release-docs-sync.yml`, `scripts/release-docs-sync.py`, `.agents/skills/docs-release-sync/SKILL.md`) modeled on [[sot:root/multi-line-maintenance-and-session-topology]] §5:
    - **Layer 1 (`scripts/release-docs-sync.py extract`, deterministic, zero API cost):** Extracts ONLY committed artifacts from the target `v*` release tag or explicit `source_ref` (`Cargo.toml` workspace version, GitHub Release metadata, `.spec/evidence/**/receipt.json`, `verify/matrices/*.md` and `*.csv`, and `verify/scripts/public-surface-drift-check.py` drift results) into `out/release-docs/receipt-bundle.json`. Compares against `main`'s live public surface (`docs/completion.md`, `docs/release.md`, `docs/_data/charts/*.yml`, `README.md`) and sets `needs_agent=false` (skipping Layer 2) whenever no factual diff or drift exists, an open `L-docs` sync PR already exists, or open agent PR caps are reached.
    - **Single public-surface target (`main` only):** Even when receipts originate from a `v1.0` or `v2.0` tag, generated PRs ALWAYS target **`main` exclusively** (`--base main`, `Lane: L-docs`, `port/none` + `Port-Waiver: Public surface lives exclusively on main`); public-site copy MUST NEVER be replicated onto `v1.0` or `v2.0`.
    - **Layer 2 (`scripts/release-docs-sync.py invoke`, conditional `antigravity-preview-09-2026`):** Reuses the verified `v1beta/interactions` schema and helpers from `scripts/invoke-antigravity-agent.py` (`background: true`, `environment.type: "remote"`, `environment.network.allowlist` with Egress Proxy `transform` headers using existing `GEMINI_API_KEY` + `ARKS_PORT_BOT_TOKEN` secrets only, raw+base64 secret redaction, and `DELETE /v1beta/environments/{id}` cleanup). Default model is **`gemini-4-neon`** (choices `gemini-4-neon`, `gemini-4-argon`, `gemini-4-hydrogen`; deprecated `gemini-4-carbon` is rejected fail-closed). Sandbox egress is restricted to `api.github.com`, `github.com`, `raw.githubusercontent.com`, and `objects.githubusercontent.com`.
    - **Evidence honesty & write boundary:** The agent MUST cite ONLY committed numbers and paths from Layer 1's `receipt-bundle.json`, MUST NEVER fabricate metrics or promote host/CI greens to Docker clean-room `VERIFIED`, MUST keep secrets-gated/unverified boundaries honest, MUST edit ONLY `docs/**`, `docs/_data/**`, and `README.md` (NEVER `crates/**`, `Cargo.*`, `.github/workflows/**`, or `.spec/**`), and MUST pass both `public-surface-drift-check.py --strict` and `agy-governance-check.py gate --base origin/main` before pushing `agy/docs/release-sync-<tag>`.
    - **Autonomy & merge default:** Unattended `release: published` runs open **Level A1** (`needs-human`, `port/none`) PRs for owner review and merge; native GitHub auto-merge (`MERGE`, gated on all required checks) is enabled ONLY when `auto_merge=true` is explicitly requested on `workflow_dispatch`.
36. **Unified `CHANGELOG.md` ledger & deterministic post-release `main` sync (2026-12-01):** Because `main` is the repository default branch and sole GitHub Pages (`https://arks.build/`) source while `1.x` GA patches cut from `v1.0` (and future `2.x` releases from `v2.0`), `main:CHANGELOG.md` is the **canonical unified release ledger** recording every shipped release across all release lines in descending SemVer order. Deterministic `scripts/sync-release-to-main.py` and `.github/workflows/release-main-sync.yml` synchronize every shipped `v*` tag's `CHANGELOG.md` section, `SECURITY.md` supported-version row, `docs/index.md` `softwareVersion`, and `docs/release.md` live channel versions onto `main` (`Lane: L-gov`, `port/none`) as a mandatory release DoD step. `verify/scripts/public-surface-drift-check.py` and `scripts/branch-parity-audit.py` audit that `main:CHANGELOG.md` contains every published `v*` release and that no live GitHub Release ships boilerplate notes.
37. **Brand-centric navigation, modern frontend readability, `README.md` authoring, and visual verification gate (2026-12-02):**
    - **Header & navigation IA budget (`docs/_data/nav/main.yml`, `footer.yml`):** Top-level navigation MUST center on the **arks** product family (**Start**, **Core**, **Kinetic**, **Serve**, **Build**, **Hub & Agent**, **Honesty**) in **≤ 7 slots** with short 1–2 word labels (`white-space: nowrap` at desktop breakpoints). MUST omit redundant `Home` (the top-left brand mark links to `/`) and MUST NOT append version/preview parentheticals (`(v2.0 Preview)`, `(beta)`) to header or footer labels — pre-GA status belongs in per-page `> [!NOTE]` callouts. Dropdown menus MUST stay balanced (**4–7 items** per group; no flat dumps exceeding 8 items). Footer columns MUST mirror the same brand pillars cleanly.
    - **Typography & readability floor (`docs/assets/css/site.css`):** Prose paragraphs and list items MUST maintain a comfortable reading measure (`max-width: 44rem`–`48rem` / ~65–74ch, never squeezed into overly narrow `< 38rem` columns on desktop) with generous vertical rhythm (`line-height >= 1.68` on body prose and lead paragraphs, `>= 1.60` on table cells, `>= 1.25` on headings). Inline `<code>` chips inside prose MUST NOT vertically collide across wrapped lines. Tables MUST use readable `>= 0.9375rem` font sizing and comfortable vertical padding (`>= 0.65rem`) with safe horizontal scrolling on narrow viewports.
    - **Modern `README.md` authoring standard:** Above-the-fold layout MUST pair the centered light/dark-adaptive brand mark, tagline, badges, a crisp 1-paragraph problem/solution summary, and copy-pasteable install commands. Markdown tables MUST stay scannable (concise 1–2 clause cells + links to receipts/docs; never pack 400+ character multi-sentence walls of text into a single table cell). The product overview MUST cover the complete active **arks** family — **Arks Core**, **Arks Kinetic**, **Arks Serve**, **Arks Build** (GitHub App `https://github.com/apps/arks-build`), **Arks Hub**, and **Arks Daemon** — while preserving clean-room evidence honesty.
    - **Mandatory visual verification gate:** Before claiming any public-surface navigation, layout, or typography change complete, capture and visually inspect rendered screenshots across desktop (`1440×900`), laptop (`1280×800`), and mobile (`390×844`) viewports (light and dark themes) verifying single-row desktop header fit, comfortable line-height and wrapping, zero horizontal overflow, and WCAG AA contrast.

### Out of scope here

- Rewriting license body text (use upstream Apache-2.0 / MIT texts; do not invent terms).
- Writing full marketing site copy or visual brand system.
- Deciding whether humanymous / discrete-circuit private trees are ever vendored (they MUST NOT be; cite by path only when local).
- Implementing crates.io publish automation.
- Expanding `verify/` harness prose (owned by verification SoTs / matrices).

## Why

arks will eventually be a public repository. Without a canonical public-vs-private map and a human vs agent vocabulary split, agents dump Specfold into Pages, leave secrets near docs, or invent marketing that contradicts Git-compat and verification SoTs. One SoT keeps Pages thin, Specfold normative, and public-flip obligations explicit.

## Verification

Manual:

1. `spec check` clean for this document and linked assets.
2. Spot-check: no secrets under `docs/`, tracked `.spec/`, or root README/CONTRIBUTING/SECURITY when those files exist.
3. `docs/` does not contain a wholesale mirror of `.spec/sot/` or `.spec/research/`.
4. Public copy uses **arks** / **arks for Git** per naming lock (expansion at most once); English only.
5. Any “verified” claim on the public surface has a clean-room receipt path or is absent.
6. Any “CLI parity / alias drop-in / same `.git` / production / drop-in git replacement” claim matches roadmap milestone reality and residual register honesty, or is clearly marked as intent.
7. Human Pages do not dump Specfold process folklore; agent surfaces keep IDs precise without duplicating humanymous ledgers.
8. No “faster than Git” marketing without clean-room evidence + wording that matches journey-compare honesty.
9. `.gitignore` continues to exclude `.spec.local/` and common secret filename patterns listed there.
10. Automated release-docs sync passes `python3 -m unittest verify/scripts/test_release_docs_sync.py -v`, YAML validation of `.github/workflows/release-docs-sync.yml`, and a read-only `workflow_dispatch` smoke test (`force_smoke=true`, `model=gemini-4-neon`).
11. Public-surface layout, navigation, and typography changes pass `public-surface-drift-check.py --strict` plus Playwright/Chromium visual inspection across desktop (`1440px`), laptop (`1280px`), and mobile (`390px`) confirming single-row header fit, readable measure/line-height, and zero overflow.

## Public-flip decisions (disposition)

| Decision | Disposition | Notes |
|----------|-------------|-------|
| Publish entire `.spec/` with the public repo? | **Closed (lean default)** | Default lean: **yes** (transparency). Owner may tighten at flip without reopening development debt. |
| Root LICENSE (SPDX) | **Done** | **`Apache-2.0 OR MIT`** — matches workspace Cargo license; `LICENSE` + `LICENSE-APACHE` + `LICENSE-MIT`. |
| `SECURITY.md` template depth | **Done** | Minimal: GitHub Security Advisories channel + pre-1.0 `main`-only supported versions; no secrets. |
| Root `CONTRIBUTING.md` | **Done** | Thin English pointer to `docs/contribute.md` + SECURITY/AGENTS; product-completion ladder L1 ([[research:root/20261110095142]]). |
| `.github/CODEOWNERS` | **Done** | Landed under `.github/CODEOWNERS` (`@modootoday`); ownership hints only. |
| Pages summaries of CELIR / lease | **Closed (honesty)** | Pages MUST stay high-level (“future storage / concurrency”) — no invented APIs until readiness SoT flips. |
| crates.io publish timing | **Closed (owner default)** | Name lock is not a reservation; publish/reserve before relying on exclusivity ([[sot:root/product-naming]]); timing remains operator choice, not a residual Open. Ladder **L9**. |
| Release-channel ops dry-run (OIDC Environments) | **Done (L4 ops only)** | Maintainer ops — **not** product DoD; dry-run ≠ live registry publish PASS; single publish story = **`arks`** ([[research:root/20261110085731]], [[research:root/20261110095142]]). |
| Forge-scale ops dry-run (secrets-gated G8) | **Done (L5 ops only)** | Maintainer harness — **not** product Claimed SLO; dry-run ≠ live forge latency PASS ([[research:root/20261110095142]]). |
| Partial-clone filter/promisor residual (R3) | **S1 Done (host wire)** | Claimed `--filter=blob:none` + promisor ([[evidence:root/20261110105855]]); other filter-specs refuse; clean-room twin = **S6**. Active order [[research:root/20261110105436]]. |
| OpenPGP / X.509 / `tag -s` residual (R4) | **S2 Done (G38)** | Claimed OpenPGP commit/tag + X.509 program spawn ([[evidence:root/20261110110800]]); SSH remains G37. Active order [[research:root/20261110105436]]. |
| Clean-room Docker multi-scenario e2e (L8) | **Done** | Sequential Docker PASS `g014-cli-parity-production`→`g016-journey-compare`(19/19)→`g020-cli-symmetric-parity`→`g021-cli-flag-symmetry` (`verify/matrices/matrix-l008-product-completion-e2e.md` / `run-l008-product-completion-e2e.sh`); host CI ≠ Verified; no invent PASS ([[research:root/20261110095142]]). |
| Git↔arks comparison matrix (L_final) | **Done** | Public `docs/git-vs-arks.md` + nav + Specfold residual/CLI honesty; Claimed/N/A/reopen-only only; never invent Claimed ([[research:root/20261110095142]]). |
| Whether `docs/` links into raw `.spec/` HTML on GitHub | **Closed (docs policy)** | Allowed as “source of truth on GitHub”; still do not Jekyll-publish full SoT trees by default. |
| Human vs agent vocabulary split | **Done (v0.3.0)** | Human Pages/README plain language; Specfold/AGENTS/`verify` keep precise IDs; no false “faster than Git” outside receipts. |
