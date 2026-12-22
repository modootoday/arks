# AGENTS.md — arks

Cross-tool always-on rules. Keep this file **short** — details load on demand.
This file is a **router**, not a second Source of Truth. Normative product intent lives in `.spec/sot/`.

## Mission

Build **arks** (`arks for Git`; working expansion **Agent Revision Kinetic System** per naming SoT) — a Git-compatible replacement CLI and infra for multi-session revision contention.
**Standards compatibility first; performance second.** Do not invent Git semantics without a cited public Git project / git-scm primary document. Product/crate/bin name lock: `.spec/sot/product-naming.sot.md`.

**Single release = `arks` only.** Peers: `git`→`arks`; `git-daemon`→`arks daemon` (internal `arks-daemon`); `gh`→`arks hub …` (internal `arks-hub`); agent bots→`arks agent …` (internal `arks-agent`). Never spawn `git`/`gh` on product paths. Spec index: `.spec/README.md`.

## Hard constraints

1. **English only / Hangul ban** — all authored project text (Specfold docs, AGENTS, `.agents/**`, `docs/`, comments, commit/PR prose) is English. Proper nouns (`arks`, `CELIR`, `humanymous`) stay. **Chat with the owner MUST be in Korean**; Korean/Hangul may appear in chat/coordinator briefings only — never in committed Specfold or `docs/`. SoT: `.spec/sot/language-english-only.sot.md`; rule `05-english-only`.
2. **Standards-first** — object/pack/ref/index/protocol behavior from primary docs only (`git-compat-surface` + research catalog). Code is written from documents and observed behaviour, **never from git's source code** — rule `62-implementation-sources`.
3. **Clean-room authoritative** — product “verified” claims require Docker clean-room; host runs are advisory (`.spec/sot/product-verification-clean-room.sot.md`). **No invent Claimed/PASS** — rule `28-evidence-honesty`.
4. **No literal competing SoT** — do not restate or fork humanymous convention ledgers in this repo; cite live paths under `C:\workspaces\humanymous`.
5. **Object store / lease boundary** — filesystem `.git` is the sole Git-compat **object store**. **CELIR is not adopted**: it MUST NOT appear in the Cargo graph in any form; M24 and G22–G25 are Withdrawn (`.spec/adr/20261119200000-celir-not-adopted-withdraw-m24.adr.md`). Lease/concurrency has its own SoT. Never silently replace Git object-store semantics in Git-compat mode.
6. **Public surface** — repo will be public; no secrets in tracked paths; **human** (`docs/`, README, LICENSE, SECURITY) vs **agent** (`AGENTS.md`, `.agents/`, `.spec/`, `verify/` matrices) vocabulary split; thin Pages vs Specfold brain; English-only public copy; no “faster than Git” marketing outside receipts. SoT: `.spec/sot/public-surface.sot.md`; rules `80-public-surface`, `25-spec-classification`. `.spec.local/` stays gitignored.
7. **Structural conventions** — SRP, modularization, no flat dumps, naming compliance, context-based dirs, anti-fragmentation, and language-standard layouts (Rust Cargo workspace / crates members first; Specfold, docs, and agents are overlays). **One owner per responsibility; the core shared by 1.x and 2.x stays symmetric and changes in pairs** (ADR `20261222050535`). SoT: `.spec/sot/structural-conventions.sot.md`; rule `15-structural-conventions`.
8. **No folklore** — prefer updating `.spec/` over chat-only process invention. **Push scope:** `agy` agents push only their own task-scoped `agy/<lane>/<slug>` branch and open a PR in the same turn (legacy Claude sessions push only their own `claude/*` branch); merge by autonomy level (rules `91`, `95`, `96`).
9. **Commit order** — Specfold SoT meaning changes land **first**; implementation later, one concern per commit — rules `27-spec-first-commit-order`, `91-commit-hygiene`. SoT body `Version` ≠ product/crate release — rule `26-sot-version-vs-release` (details: `.spec/README.md`).
10. **CLI surface** — single bin `arks`; personalities `git|gh|arks`; never spawn stock `git`/`gh` on product paths; **`arks serve` ≠ `arks hub`**; ports normative≠demo — rules `30`, `32`, `33`, `34`; skills `guard-cli-surface`, `review-product-subprocess`, `self-host-serve`.
11. **Honesty wording** — stubs/Partial ≠ Claimed/Verified/PASS — rules `28`, `29`; hooks scan commit messages.
12. **Hooks** — `.cursor/hooks.json` denies force-push to main/master and staging `.spec.local`/secrets; asks on push / blind add / destructive git / `gh`; Hangul guards on edit + commit (rule `05`).
13. **Unattended & `agy` parallel operation** — loop, work order, Step 0 branch/PR sweep, Two-Tier parallelism (Tier A Integrator wave / Tier B disjoint lanes ≤3 open PRs + hot-file lock), zero-orphan PR binding, autonomy levels **A0** / **A1** (`needs-human`, measured) / **A2** (owner queue), stop signals, and final-completion condition — SoTs `.spec/sot/autonomous-operation.sot.md` + `.spec/sot/agy-automated-development.sot.md`; ADR `20261128035000`; rules `95`, `96`; skill `agy-parallel-orchestration`.

## Progressive disclosure (read more only when needed)

Convention canon for Specfold / agent layout: **cite** humanymous live trees
(`C:\workspaces\humanymous\AGENTS.md`, `C:\workspaces\humanymous\.agents\`,
`C:\workspaces\humanymous\.spec\sot\structural-development.sot.md`) — do not copy mega ledgers.

Before changing governed code or specs: `spec context <path>` → edit → `spec check`.

Current program honesty (pointers only — owning SoTs win): **`v1.3.0` GA live** on `main`/`v1.0` across GitHub Releases, GitHub Pages, `crates.io` (18 crates), `PyPI` (`arks-cli`), `npm` (`@modootoday/arks` + platform pkgs), and `RubyGems` (`arks`); **`v2.0` ongoing non-release R&D branch** (`Cargo.toml` frozen at `1.3.0`; promotion/tagging strictly Level A2 owner-only) adds opt-in **Kinetic Mode** and the **Frontier R&D suite** (`20` default workspace crates / `21` total adding `arks-kinetic`, `arks-revset`, and opt-in `--features vfs` `arks-vfs`; 23 `arks`-only Kinetic verbs + `arks update` self-updater + `arks mcp serve`; 21+ `/api/v1/kinetic/*` endpoints; SQLite WAL unified forge with SAML/Passkeys/Org-Team RBAC/SSE/Canvas `/graph`/3-way conflict UI/ISO 18004 QR/CI Actions/Merge Queue/trigram search/LFS+S3; Protocol v2 + PQ SSH `mlkem768x25519-sha256` + `arks backfill` + `compatObjectFormat`; `tree-sitter` AST K-Merge + Semantic Intent Graph; DSSE/SLSA attestations + signed `audit.jsonl` + streaming secret scanning + 8 `fuzz/` targets + `Miri`/`Kani` + `deny.toml`; `0/151` live OSV CVEs) with **31/31** clean-room gates (**G40–G49** + **G50–G54** + **G55–G60** + **G61–G70**) PASS (`1,043` integrated clean-room tests PASS, `0` failed, `0` `v1.x` regressions, `0` `G40` IP violations, `7/7` `G70` packaging dry-run checks PASS incl. `--binary` ELF audit; latest receipt `.spec/evidence/20261203125614-v200-g61-g70-frontier/receipt.json`; `/dev/fuse` kernel mount, live third-party forge secrets, native APFS/NTFS kernel drivers, and Level A2 external publishing remain honestly host/owner-gated). Operator status: **VERIFIED (clean-room)** (`docs/completion.md`): **185/185** CLI survey commands Verified (**0 Partial**, **0 Parity-candidate**), **1,852/1,852** pin-2.39.5 options accepted, 1:1 stock-Git exhaustive oracle PASS (`v1.7.0`), **19/19** journeys faster than stock Git 2.39.5 (`0.17x–0.73x`, Perf Rounds 1–2), **22/24** `v1.3.0` scale workloads `≤1.00×` (`0.697×` geomean), **37/37** `arks daemon` Parity, **171/171** forge client v1 Verified, hardened single-process `arks serve` (Smart HTTP, in-process SSH/TLS, SSR Web UI, REST API, LFS, RBAC/2FA/CSRF, atomic `ForgeStoreTx`, Keep-Alive soak `fd_delta=0`). Historical bars **M0–M26** / gates **G0–G38** + **G40–G70** / ladders **S0–S_final**, **FS0–FS_final**, **E1–E8** all Done; CELIR **not adopted** (**M24** + **G22–G25 Withdrawn**, ADR `20261119200000`). Live third-party forge latency SLOs remain secrets-gated (honest SKIP); do not invent live PASS and do not clash sole-runner Docker runs.

| If you are working on… | Read next |
|------------------------|-----------|
| **Kinetic Mode & Frontier R&D (`v2.0` Dual-Plane `.git/arks/kinetic/`, `arks-kinetic` / `arks-revset` / `arks-vfs`, `G40–G70` 31/31 receipts, `arks update`, Enterprise Forge, MCP/AST, DSSE/Fuzz/Miri/Kani)** | `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` + `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` + `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` + `.spec/sot/arks-repository-layout-and-history-preservation.sot.md` + `.spec/evidence/20261203125614-v200-g61-g70-frontier/receipt.json` + `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` |
| Product / crate / bin name | `.spec/sot/product-naming.sot.md` |
| Product intent | `.spec/sot/product-intent.sot.md` |
| Program roadmap / production exits (M9 CLI-parity; M11 server; M16 active alias; M17 journeys; M21 Deferred=0; M23 L3 Claimed; M24 CELIR Withdrawn; M25 server transports; M26 shared-index) / milestones | `.spec/sot/program-roadmap.sot.md` + `.spec/plan/*-program-milestones*.plan.md` + `.spec/plan/*-m[0-9]-*.plan.md` + `.spec/plan/*-m1[0-7]-*.plan.md` + `.spec/plan/*-m2[0-6]-*.plan.md` |
| Post-bar residual disposition (no bare development Opens; Deferred=0; §F W1–W5 Claimed honesty) | `.spec/sot/production-residual-register.sot.md` |
| Product-completion ladder (post-PF5 8/8; L0–L9 historical Done; L9 closed) | `.spec/research/20261110095142-product-completion-goal-ladder.research.md` |
| Git symmetry expanded DoD ladder (S0–S_final; Done) | `.spec/research/20261110105436-git-symmetry-expanded-dod-goal-ladder-s0-s-final.research.md` |
| Optional residuals O-ladder (O1–O_final; historical Done) | `.spec/research/20261110205403-optional-residuals-o-ladder-o1-o-final.research.md` |
| Full Symmetry ladder (FS0–FS_final; Done) | `.spec/research/20261110212414-full-symmetry-ladder-fs0-fs-final.research.md` |
| Historical PARTIAL completion unblock & currency notes | `.spec/research/20261111001816-partial-completion-unblock-roadmap.research.md` + `.spec/research/20261110225000-fs-final-completion-currency.research.md` + `docs/completion.md` |
| Gap classification + **G-ladder** (G1…G_final Best ROI) | `.spec/research/20261111022345-gap-classification-self-dep-ffi.research.md` + `.spec/research/20261111012840-still-blocked-external-deps-unblock.research.md` + `.spec/plan/20261111024440-gap-classification-g-ladder.plan.md` + `.spec/plan/20261111024441-g-ladder-goal-directive.plan.md` + roadmap tip table |
| Git CLI symmetric compatibility | `.spec/sot/cli-surface.sot.md` |
| Crate architecture | `.spec/sot/crate-architecture.sot.md` |
| Native engine vs wrapper; zero-gix end state | `.spec/adr/20261108083507-native-rust-git-engine-versus-wrapper-and-gix.adr.md` |
| Structural conventions (SRP / layout) | `.spec/sot/structural-conventions.sot.md` + rule `15-structural-conventions` |
| CLI surface | `.spec/sot/cli-surface.sot.md` |
| Core object model | `.spec/sot/core-object-model.sot.md` |
| Git formats / protocols | `.spec/sot/git-compat-surface.sot.md` + `.spec/research/*-git-*.research.md` |
| Remotes (generic client + GitHub-class verify) / Git server role | `.spec/sot/remote-host-compatibility-surface.sot.md` + M11 plan `.spec/plan/*-m11-*.plan.md` |
| Interop test matrix (G0–G38; G33 CRED / G34 shared-index / G35 depth / G36 Basic / G37 gpgsig SSH / G38 OpenPGP·X.509·tag-s) | `.spec/sot/interop-test-matrix.sot.md` |
| Clean-room verification | `.spec/sot/product-verification-clean-room.sot.md` + skill `verify-clean-room` |
| Journey-compare (G16 func + timing; 19/19 faster than stock Git) | `.spec/sot/clean-room-journey-compare.sot.md` + `verify/matrices/matrix-journey.md` |
| Live private forge journeys (G28 opt-in Claimed) | residual register + `.spec/sot/g28-live-private-arks-journeys.sot.md` + `verify/matrices/matrix-g28.md` |
| Credential helper / askpass (G33) | `.spec/sot/credential-helper-askpass.sot.md` + `verify/matrices/matrix-g33.md` |
| Shared-index N-way (M26 / G34) | `.spec/sot/shared-index-nway-clean-room.sot.md` + `verify/matrices/matrix-g34.md` |
| CELIR (not adopted; M24 / G22–G25 Withdrawn) | ADR `20261119200000` + `.spec/sot/storage-celir-boundary.sot.md` + skill `review-celir-boundary` |
| Lease / concurrency intent (incl. L3 Claimed shape; shared-index = M26) | `.spec/sot/lease-concurrency-intent.sot.md` + skill `review-lease` |
| Multi-agent Git concurrency scenarios (catalog; Deferred=0) | `.spec/sot/multi-agent-git-concurrency-scenarios.sot.md` + `.spec/research/*-multi-agent-git-concurrency*.research.md` |
| Agent governance / AGENTS role | `.spec/sot/agent-governance.sot.md` |
| Unattended operation (loop, work order, autonomy levels A0/A1/A2, stop signals, final completion, permission baseline) | `.spec/sot/autonomous-operation.sot.md` + rule `95-autonomous-operation` |
| `agy` automated & parallel development (task-scoped `agy/<lane>/<slug>`, Step 0 sweep, Two-Tier parallelism, hot-file lock, GitHub-native control plane) | `.spec/sot/agy-automated-development.sot.md` + ADR `20261128035000` + research `20261128034500` + rule `96-agy-parallel-governance` + skill `agy-parallel-orchestration` |
| Product finalization & release readiness (F1–F5 Done; `v1.0.0` GA live) | `.spec/sot/product-finalization-and-release-readiness.sot.md` + plan `20261128043000` (archived) + research `20261128043000` |
| External distribution & multi-registry OIDC publishing (D1–D6 Live: GitHub Releases, Pages, crates.io, PyPI, npm, RubyGems) | `.spec/sot/external-distribution-and-registry-publishing.sot.md` + plan `20261128070000` (archived) + research `20261110085731` |
| v0.2.0–v1.7.0 Verified expansion, hardening, perf & 1:1 oracle tracks (E1–E8, A1–X6) | `.spec/sot/v0-2-0-scope-expansion.sot.md` … `.spec/sot/v1-7-0-cli-global-opts-symlink-porcelain-unborn-and-oracle.sot.md` |
| Agent / Specfold readiness | `.spec/sot/agent-dev-readiness.sot.md` |
| Inherited conventions map | `.spec/sot/conventions-inherit.sot.md` |
| English-only / Hangul ban | `.spec/sot/language-english-only.sot.md` + rule `05-english-only` |
| SoT Version ≠ product release | `.spec/README.md` + rule `26-sot-version-vs-release` |
| Spec-first commit order | `.spec/README.md` + rule `27-spec-first-commit-order` + skill `commit-governance` |
| Evidence honesty (no invent Claimed) | rule `28-evidence-honesty` + residual register |
| Spec / design before code | skill `design-sot` → `.spec/sot/`, `.spec/plan/` |
| Implement accepted SoT slice | skill `implement-sot-slice` (bottom-up) + rule `70-bottom-up-build-order` |
| CLI personality / serve≠hub / no git-gh spawn | rules `30`, `32`, `33` + skill `guard-cli-surface` + `.spec/sot/arks-cli-personality-factory.sot.md` |
| Review Git-compat claims | skill `review-git-compat` |
| Review CELIR / lease seams | skills `review-celir-boundary`, `review-lease` |
| Rust style | rule `10-rust-conventions` → cite humanymous (no fork) |
| Session overlap + commit hygiene + commit history (playpilot H1–H7, merge commit) | rules `90-session-overlap`, `91-commit-hygiene`, `92-commit-history` + ADR `20261119220000` |
| Public surface / human vs agent vocabulary | `.spec/sot/public-surface.sot.md` + rule `80-public-surface`; site `docs/` (`remote_theme: modootoday/jekyll-theme-modootoday`) |
| Spec classification (`.spec` vs `.spec.local`) | `.spec/README.md` + rules `25-spec-classification`, `35-spec-local-journey` + `.spec/sot/agent-governance.sot.md` |
| Stub vs Claimed wording | rule `29-stub-vs-claimed` |
| Cloud agent drop-in (arks as git in hosted agent sessions; C-ladder) | `.spec/sot/cloud-agent-dropin.sot.md` + plan `20261119180000` + ADR `20261119180100` + rule `36-cloud-agent-dropin` |
| Ports normative vs demo | rule `34-ports-normative-vs-demo` + `.spec/sot/arks-self-host-server.sot.md` + research `20261111055609` |
| Cross-OS / pin honesty | rule `61-cross-os-pin-honesty` |
| Symmetry matrices / release gate | skills `run-symmetry-matrix`, `release-symmetry-gate` + `.spec/sot/verify-cleanroom-symmetry-matrix.sot.md` + `.spec/sot/release-symmetry-precheck.sot.md` |
| Self-host serve lane | skill `self-host-serve` + rules `33`, `34` |
| Research → SoT pipeline | skill `research-to-sot` |
| Product git/gh spawn review | skill `review-product-subprocess` + rule `30` |
| Governance gap matrix | `.spec/research/20261111061037-agent-governance-gap-matrix.research.md` |
| `arks hub` / `arks daemon` / `arks agent` / self-host | `.spec/sot/arks-hub-product-intent.sot.md` · `.spec/sot/arks-daemon-product-intent.sot.md` · `.spec/sot/arks-agent-product-intent.sot.md` · `.spec/sot/arks-self-host-server.sot.md` |
| Role perspectives | `.agents/agents/` |
| Cursor hooks (enforceable guards) | `.cursor/hooks.json` + `.cursor/hooks/*.ps1` |

## Done means

| Scope | Gate |
|-------|------|
| Spec / docs slice | Primary sources cited (URL + scope); no invented wire/object/index semantics; `spec check` clean (or residual warnings documented); summarize + link — do not paste large copyrighted text |
| Implementation slice | Owning SoT accepted; bottom-up order (rule `70`); scoped Rust tests/fmt/clippy as applicable; no Git-semantic invention |
| Product “verified” | Docker clean-room receipt per `.spec/sot/product-verification-clean-room.sot.md` — host green alone is **not** done |

## Skills & agents

Canon: `.agents/skills/`, `.agents/rules/`, `.agents/agents/` (registered in `spec.toml` `[[assets]]` when present).
Ops entry: skill `specfold-ops`.

## Ambiguity

If requirements conflict, SoT coverage is missing, or Git vs CELIR/lease scope is unclear: **stop and ask** before large edits (rule `40-ambiguity-ask`).
