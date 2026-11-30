---
id: sot:root/arks-cli-personality-factory
title: arks CLI personality dispatch and CommandLayer factory
status: active
created: 2026-11-10T20:15:00Z
updated: 2026-11-30T08:35:00Z
tags: [cli, personality, factory, command-layer, registry, overlap, exit-code, arks, git, gh, serve, daemon, design, partial]
verify: manual
rel:
  depends_on:
    - sot:root/cli-surface
    - sot:root/arks-cli-output-exit-contract
    - sot:root/arks-hub-product-intent
    - sot:root/arks-hub-cli-surface
    - sot:root/arks-hub-gh-command-matrix
    - sot:root/arks-self-host-server
    - sot:root/arks-daemon-product-intent
    - sot:root/arks-agent-cli-surface
    - sot:root/arks-partial-residual-wave
    - sot:root/arks-verify-docker-e2e-claim-wave
    - research:root/20261111093543
    - sot:root/product-naming
    - sot:root/crate-architecture
    - sot:root/public-surface
  evidence:
    - evidence:root/20261111014608-personality-dropin
---

# arks CLI personality dispatch and CommandLayer factory

Document revision **0.1.6** (SoT edit counter only — **not** a product/crate release). Normative **design** for (1) **personality dispatch** on the single published binary `arks`, (2) adaptive **CommandLayer + SSOT CommandRegistry** factory in `crates/arks`, and (3) **overlap** input/output/**exit-code** rules for the native `arks` personality.

**Honesty:** This SoT is **design intent**. Deep forge/SSH bodies remain **Partial / not Claimed**. CLI **skeleton** (PersonalityResolver + Registry + OverlapFacade + ExitCodePolicy + stubs) MAY land without inventing Claimed feature depth. **IW-PERSONALITY** drop-in **sample Claimed** via [[evidence:root/20261111014608-personality-dropin]]; **IW-PERSONALITY-FULL expand Claimed** via [[evidence:root/20261111020515-personality-expand]] ([[sot:root/arks-remaining-incompletes-wave]]); **IW-PERSONALITY-EXIT** named peer exit-table rows Claimed via [[evidence:root/20261111025151-personality-exit-tables]] ([[sot:root/arks-honesty-leftovers-wave]]); **IW-PERSONALITY-SURVEY** expand + survey2/3/4 Claimed via [[evidence:root/20261111050617-personality-survey]] ([[sot:root/arks-in-scope-leftovers-wave]]); ExitCodePolicy OR-of-failure unit greens **MUST NOT** invent full per-cmd table Claimed; cli survey Missing=0; CLI survey Partial remainder stay Partial beyond named+survey+survey2/3/4 expand (`gh` exit-codes 0/1/2/4). Normative stdout/stderr/exit **classes**: [[sot:root/arks-cli-output-exit-contract]]. Document revision ≠ crates.io/`arks` version bump.

Cross-owners: porcelain inventory [[sot:root/cli-surface]]; output/exit contract [[sot:root/arks-cli-output-exit-contract]]; forge client [[sot:root/arks-hub-product-intent]] / [[sot:root/arks-hub-cli-surface]]; host [[sot:root/arks-self-host-server]]; daemon [[sot:root/arks-daemon-product-intent]]; agent [[sot:root/arks-agent-cli-surface]].

## Rule

### Single binary

1. **Published binary is `arks` only.** No second release bin named `git` or `gh` ([[sot:root/product-naming]]). Drop-in is alias / PATH shim / env personality — not a rename of the crate.

### Personality dispatch (normative design)

2. **Personalities:** `git` | `gh` | `arks`.
3. **Resolution order (first wins):**
   1. Explicit `ARKS_PERSONALITY=git|gh|arks` (case-insensitive; unknown → fail-closed usage error).
   2. Else argv0 / shim basename: `git` / `git.exe` → `git`; `gh` / `gh.exe` → `gh`; `arks` / `arks.exe` → `arks`.
   3. Else default **`arks`**.
4. **Shell / Windows:**
   - `alias git=arks` (or PATH shim whose basename is `git`) → **git** personality.
   - `alias gh=arks` (or basename `gh`) → **gh** personality.
   - Bare `arks` → **arks** personality (git-first merged surface below — **not** gh-first).
5. **Peer-pure personalities:**
   - **`git`:** Git porcelain/plumbing argv + **git stdout/stderr shape** + **git exit-code semantics**. No forge unified sections. No requirement to emit forge client output.
   - **`gh`:** Surveyed `gh` leaf grammar + **gh stdout/stderr shape** + **gh exit-code semantics**. No git porcelain unless a surveyed `gh` leaf already owns that noun.
6. **CI / automation (normative guidance):** Scripts that today call `git` / `gh` SHOULD use **git** / **gh** personalities (alias, shim, or `ARKS_PERSONALITY`) so they receive **peer-native stdout and peer-native exit codes** — drop-in compatibility. The native **`arks` unified** path is for humans and for arks-native automation that **opts into** unified semantics (or forces a single peer via flags). **`arks` unified ≠ CI drop-in** unless flags force a single-peer mode (`--git-only`, `--forge-only`, `--porcelain`, …).

### Default `arks` personality = git-first merged surface

7. Bare `arks` is **git-first**, not gh-first: everyday bare status/config/porcelain parse as Git when the invocation is a valid/applicable Git form.
8. Forge client leaves that do **not** collide with Git top-level nouns sit **flat beside** Git (`pr`, `issue`, `auth`, `release`, `label`, `search`, `api`, `org`, …) per [[sot:root/arks-hub-cli-surface]].
9. Nested **`arks hub …`** is **transitional only** (HubAliasLayer forward) — not the taught primary forge noun.
10. **`arks serve`** = independent forge host umbrella (HTTP+SSH+forge API); flags `--no-http` / `--no-ssh` / `--no-forge`; nested `serve config`; SSH / forge-in-serve may be Missing / fail-closed ([[sot:root/arks-self-host-server]]).
11. **`arks daemon`** = `git-daemon` symmetry peer — **not** the product forge host.
12. **`arks agent …`** remains optional AgentLayer; not git-alias DoD.

### Overlap leaves — input priority + unified output (arks personality)

Applies to nouns that exist in **both** Git and `gh` inventories under the native `arks` argv space (at least: **`status`**, **`config`**, **`repo`**, and any future Registry-marked overlap).

13. **Do not hard-fork** overlapping leaves into separate primary top-level names. Keeping `inbox` / `forge-config` (or similar) is **demoted to optional aliases / discoverability synonyms only** if retained — **not** the primary story. This **supersedes** earlier hard-rename advice in [[sot:root/arks-hub-product-intent]] / [[sot:root/arks-hub-cli-surface]] that made `inbox` / `forge-config` the primary forge nouns for `status` / `config`.
14. **Input / argv parse priority (arks personality):**
    1. **Rank 0 — Git grammar:** try Git parse/applicability for this invocation first.
    2. **Rank 1 — gh grammar:** if not a valid/applicable Git parse for this invocation, fall through to gh/forge-client grammar.
    3. Exclusive Git-only or exclusive forge-only leaves skip the unused rank.
    4. **`repo` rank split:** Git grammar owns `repo info` / `repo structure` ([git-repo](https://git-scm.com/docs/git-repo)); every other `repo` subcommand (`autolink`, `deploy-key`, `list`, `view`, …) is gh grammar and runs the forge peer only. Bare `arks repo` keeps the unified view.
15. **Output (arks personality, default):** emit a **unified combined view** — Git section + Forge section (or one merged management layout) — **not** “pick one peer’s stdout only.”
16. **Single-peer opt-out flags (design names; Partial until Claimed):** automation MAY request single-peer output/exit via flags such as `--porcelain` (Git script form), `--git-only`, `--forge-only` (exact flag set Partial until clap surface Claimed). When set, output and exit follow that peer only.
17. **`git` / `gh` personalities** stay **peer-pure**: no unified multi-section output requirement; no cross-peer fallthrough unless that peer’s own CLI already behaves that way.

### Exit-code contract = triple personality

18. Exit codes follow the **same triple** as output personality:

| Personality | Exit-code policy |
|-------------|------------------|
| `git` | Stock **git** exit-code semantics for that command (alias drop-in / CI) |
| `gh` | Stock **gh** exit-code semantics for that command (alias drop-in / CI) |
| `arks` | **Unified exit-code policy** (below) |

19. **Unified default (lean fail-closed):** for an overlap (or multi-layer) `arks` invocation that runs more than one layer, exit **non-zero if either layer fails** (logical OR of failure). Success (0) only when every enabled layer that ran succeeded (or was honestly skipped as inapplicable).
20. **Single-peer flags** under `arks` force that peer’s exit semantics only.
21. **Structured multi-status** (e.g. machine-readable per-layer codes) MAY be added later behind an explicit flag; it is **not** the default. Default remains the fail-closed OR policy so scripts that forget flags do not treat a half-failed unified run as success.
22. **Honesty:** exact numeric tables per command are **Partial** until specified + evidenced. This SoT locks the **contract surface** (triple personality + fail-closed unified default) — **do not invent Claimed exit numbers** here. Stable skeleton classes (0 / 1 / 2) and stream rules: [[sot:root/arks-cli-output-exit-contract]].
22a. **Per-command exit tables, reconciled (queue Q20, 2026-11-25).** The tables are derived from receipts, one per personality, never hand-written:

| Personality | Per-command exit table | State |
|-------------|------------------------|-------|
| `git` | `exit_code_same` column of `.spec/evidence/20261125033117-cli-survey-currency-q20/derived-status.tsv`, derived by `verify/scripts/derive-cli-survey-status.py` from the argv receipt `.spec/evidence/20261125023636-argv-corpus-receipt-q-final/` (every corpus line runs under `ARKS_PERSONALITY=git` and compares the exit code with stock git 2.39.5) | **Verified for the 128 commands** whose CLI survey row is `Verified` ([[sot:root/cli-git-help-matrix]] rule 7): 3,962 of their 4,030 corpus lines exit as the pin; the other 68 are reasoned `post-pin` or `timing` DIFFs. The 36 survey rows still `Partial` carry no pin-compared exit table and keep the reason in their CSV note |
| `gh` | exit-code column of the gh argv inventory (`verify/scripts/run-gh-argv-inventory.py`, Q3) | **Partial (host-advisory):** the clean-room image has no gh oracle; the hub e2e matrix receipts check named rows only |
| `arks` (unified) | none | **Partial (design):** rule 19 OR-of-failure is the whole contract; no per-command numeric table is specified, so none is claimed |

### Adaptive CommandLayer + SSOT CommandRegistry factory (`crates/arks`)

23. Replace monolithic hand-written `match` trees and duplicated help/completion/typo lists with an **Adaptive CLI Core Interface** (`Command`, `CommandMeta`, `FlagExtension`, `CommandLayer`, `CommandFactory`, `CommandRegistry`) in `crates/arks/src/factory/`.

#### Core Interfaces (`v1.0` 7-layer domain)

```text
Personality: git | gh | arks
LayerId:     HubAlias | Agent | Ops | Overlap | Forge | Serve | Git
HelpMode:    CatalogSummary | Delegated   (+ preserve_short_h: bool)

trait Command: Send + Sync {
  fn meta(&self) -> &CommandMeta;
  fn execute(&self, ctx: &CommandContext, args: &[String]) -> ExitCode;
}

trait FlagExtension: Send + Sync {
  fn meta(&self) -> &FlagExtensionMeta;
  fn matches(&self, personality: Personality, cmd: &str, args: &[String]) -> bool;
  fn execute(&self, ctx: &CommandContext, cmd: &str, args: &[String]) -> ExitCode;
}

trait CommandLayer: Send + Sync {
  fn id(&self) -> LayerId;
  fn register(&self, builder: &mut CommandRegistryBuilder);
  fn fallback_dispatch(&self, _ctx: &CommandContext, _cmd: &str, _args: &[String]) -> Option<ExitCode>;
}

struct CommandFactory { layers: Vec<Box<dyn CommandLayer>> } // builds O(1) CommandRegistry
```

24. **Layers (`v1.0` registration set — strictly 7 layers):**

| Layer | Role |
|-------|------|
| `HubAliasLayer` | Transitional `hub …` namespace delegating to `arks-hub` |
| `AgentLayer` | `agent …` OpenAI-compatible / Ollama review & CEV bot (`arks-agent`) |
| `OpsLayer` | `help` (incl. `arks help --json`), `version`, `completion`, `shim`, `doctor`, `migrate` |
| `OverlapLayer` | Shared `git`/`gh` nouns (`status`, `config`, `repo`) routed via `OverlapFacade` |
| `ForgeClientLayer` | Flat `gh`-compatible forge leaves (`pr`, `issue`, `auth`, `release`, `api`, `search`, …) |
| `ServeLayer` | `serve` / transitional `serve-http` / nested `serve config` |
| `GitPorcelainLayer` | Core Git porcelain, full 185-command Git plumbing fallback, `daemon`, and `v1.x` durable resource `lease` (`grant|inspect|expire`) |

25. **Dispatch pipeline (normative):**
    1. Resolve **Personality** (`ARKS_PERSONALITY` or `argv[0]`).
    2. Parse leading global options (`git(1) §OPTIONS`: `-C`, `-c`, `--git-dir`, `--work-tree`, `--bare`, `--namespace`, `--config-env`, `--exec-path`, `--html-path`, `--man-path`, `--info-path`, `--no-pager`, `-p`/`--paginate`, pathspec flags) via `global_opts::parse_global_options`.
    3. Check registered **`FlagExtension`** interceptors matching `(personality, cmd, args)`.
    4. Lookup `(cmd, personality)` in **`CommandRegistry`** O(1) index:
       - If `HelpMode::CatalogSummary` and a help flag is requested (respecting `preserve_short_h`), render catalog summary help.
       - Otherwise invoke `Command::execute(&ctx, &args)` (`HelpMode::Delegated` commands own their `--help` and nested subcommand `--help` directly).
    5. If not directly indexed, consult layer `fallback_dispatch` (full 185-command Git inventory or `gh` peer rejection) and emit personality-filtered typo suggestions from `CommandRegistry::suggest_similar`.
    6. Unknown leaf → fail-closed refuse (non-zero).

26. **Single Source of Truth (SSOT) invariant:**
    - `CommandRegistry` is the sole authority for O(1) command dispatch, `--help`, `arks help --json`, `arks completion`, and personality-filtered fuzzy typo suggestions. New commands MUST be added by registering a `Command` / `FlagExtension` in their owning `CommandLayer` rather than adding parallel `if`/`match` branches or hardcoded command lists across separate files.

27. **Crate placement:** factory lives in outer CLI crate `arks` (`crates/arks/src/factory/`); layers call inward libs (`arks-*`, `arks-hub`, `arks-agent`, …). Libs MUST NOT depend on the CLI bin ([[sot:root/crate-architecture]]).

28. **Subcommand `--help` ownership & machine introspection (`arks help --json`):**
    - Top-level `--help` reflects the active personality: `arks` prints the unified `v1.0` domain catalog (Classic Git & Concurrency Lease, Forge Client, Self-Host Server / Daemon / Agent & Ops); `git` and `gh` personalities print peer-clean help.
    - Subcommand `--help` / `-h` MUST delegate to owning `HelpMode::Delegated` commands (`lease`, `serve`, `daemon`, `hub`, `agent`, `doctor`, `shim`, `migrate`, `completion`) whenever a handler defines detailed or nested subcommand help, never overwriting them with generic fallback prose. Commands whose stock Git short `-h` carries non-help semantics set `preserve_short_h: true`.
    - `arks help --json` dynamically serializes the live `CommandRegistry` (`arks-cli-help/v1`: commands, layers, domains, tiers, aliases, subcommands, personalities, flag extensions, and `--json` support) for automated tooling and AI agents.

29. **User-facing CLI vocabulary cleanliness ([[sot:root/public-surface]]):**
    - End-user CLI `--help`, stdout, and stderr MUST use plain human/operator language — never internal Specfold tokens (`[[sot:...]]`, `[[adr:...]]`, milestone/gate IDs such as `M13 Cd-1`, `AGENT-003`, `FS6`, `FS7`, `B4 Docker receipt`, or stale `Partial; not Claimed` / `design ≠ Claimed` banners on shipped commands).

### Relationship diagram

```text
argv0 / ARKS_PERSONALITY
        │
        ▼
┌────────────────────┐
│ PersonalityResolver│  → git | gh | arks
└─────────┬──────────┘
          ▼
┌────────────────────┐
│ global_opts parser │  → -C / -c / --git-dir / --work-tree / --bare / ...
└─────────┬──────────┘
          ▼
┌────────────────────┐
│ CommandRegistry    │  7 CommandLayers (O(1) SSOT index + FlagExtensions)
│  (CommandFactory)  │  → dispatch | --help | help --json | completion | typos
└─────────┬──────────┘
          ├─ Exclusive → Command::execute(&ctx, &args) → ExitCodePolicy
          └─ Overlap + arks → OverlapFacade
                    ├─ parse Git (0) → else gh (1)
                    ├─ render unified (unless --git-only/--forge-only/…)
                    └─ ExitCodePolicy(arks) = fail if either layer fails
```

### Tip honesty (Partial)

| Surface | Tip honesty (design SoT ≠ Claimed) |
|---------|-------------------------------------|
| PersonalityResolver / ARKS_PERSONALITY | **Partial** resolve; drop-in **sample Claimed** under Docker [[evidence:root/20261111014608-personality-dropin]] |
| CommandLayer + Registry factory | **Partial** (skeleton Registry wraps existing git match; not a Claimed rewrite) |
| OverlapFacade unified status/config/repo | **Partial** (git path preserved; forge section stub OK) |
| ExitCodePolicy triple | **Partial** skeleton + **named exit-table rows Claimed** ([[evidence:root/20261111025151-personality-exit-tables]]) + **survey expand Claimed** ([[evidence:root/20261111034718-personality-survey]]); Partial remainder open; **≠ drop-in Claimed alone**; **Q20:** `git` per-command exit table Verified for 128 commands from the argv receipt (rule 22a); `gh` host-advisory and `arks` unified tables stay Partial with the rule 22a reasons |
| Flat forge leaves on bare `arks` | **Partial** beyond Claimed subset; nested `hub` transitional; IW-HUB-FLAT subset Claimed elsewhere |
| `arks serve --no-forge` / forge-in-serve | Cohost + hosting e2e Claimed elsewhere (IW-FORGE-SERVE) |
| Git porcelain under `arks` / alias | Per [[sot:root/cli-surface]] Claimed inventory — unchanged by this SoT |
| `git`/`gh` personality drop-in Claimed | **Claimed sample+expand+named exit tables+survey expand** ([[evidence:root/20261111014608-personality-dropin]], [[evidence:root/20261111020515-personality-expand]], [[evidence:root/20261111025151-personality-exit-tables]], [[evidence:root/20261111034718-personality-survey]]); cli survey Missing=0; Partial remainder remain |

## Why

One binary can honestly serve three muscle memories: stock `git`, stock `gh`, and a human-centered `arks` merge. Keeping overlap nouns shared with **git-then-gh parse** and **unified render/exit** avoids teaching a third vocabulary (`inbox` / `forge-config`) while preserving CI drop-in via peer personalities. A small Registry/Facade/ExitCodePolicy factory keeps ownership explicit without growing an unreviewable `match`.

## Verification

1. `spec check` clean for this SoT.
2. No Claimed language for personality/factory/overlap/exit tables until evidence exists.
3. When implemented: clean-room recipes for `ARKS_PERSONALITY=git` and `=gh` match peer exit/stdout classes on sampled commands; `arks` overlap default fails closed if either layer fails; single-peer flags isolate one peer.
4. Docs/help list personality resolution and state that unified `arks` is not the CI drop-in path unless flags force single-peer.

## Open decisions

| Decision | Status | Notes |
|----------|--------|-------|
| Exact overlap leaf set beyond status/config/repo | **Open** | Registry-owned; amend when matrix proves more collisions |
| Exact clap names for `--git-only` / `--forge-only` / machine multi-status | **Partial** | Design names only until Claimed |
| Whether optional `inbox`/`forge-config` aliases ship | **Open** | Demoted; MAY omit entirely |
| Per-command unified numeric exit table | **Partial** | Default OR-of-failure until per-command rows land; `git` personality per-command table Verified for 128 commands (rule 22a, Q20) |
