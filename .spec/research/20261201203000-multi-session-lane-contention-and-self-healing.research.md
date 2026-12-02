---
id: research:root/20261201203000
title: Multi-session lane contention, priority inversion, and unattended self-healing analysis
status: active
created: 2026-12-01T20:30:00Z
updated: 2026-12-02T15:35:00Z
tags: [research, governance, multi-line, concurrency, lane-arbitration, self-healing, priority, agy]
verify: manual
rel:
  depends_on:
    - sot:root/agy-automated-development
    - sot:root/multi-line-maintenance-and-session-topology
    - sot:root/autonomous-operation
    - research:root/20261128034500
    - adr:root/20261128035000
    - adr:root/20261130113500
---

# Multi-session lane contention, priority inversion, and unattended self-healing analysis

Survey date: **2026-12-01 UTC**. Tip surveyed on `origin/main`: **`c91bea5b`**.
Scope: forensic post-mortem of the 2026-12-01 high-concurrency multi-session wave across `main`, `v1.0`, and `v2.0` (PRs `#414`–`#461`, Issues `#418`–`#457`, and Actions runs `#46674527054`–`#46736024656`), plus architectural evaluation of unattended self-healing remediation. This note makes no product Claimed assertion.

## 1. Incident Evidence (2026-12-01 Multi-Session Wave)

During an active 5-hour window (`14:53Z`–`20:17Z`) in which `S-v1` (dogfooding Cycles 3–5 on `v1.0`), `S-v2` (Wave 3/4A Kinetic PRs on `v2.0`), `S-docs` (release ledger sync on `main`), and `S-sec` (automated `auto-port` + `Daily S-sec Patrol` Layer 2) operated concurrently, **13 `port-conflict` issues** (`#418`–`#457`) were generated and **5 concrete control-plane failure modes** surfaced:

| Finding | Concrete Artifact / Run Evidence | Root Cause | Operational Impact |
|---|---|---|---|
| **F1: Per-base lane & file overlap** | `agy-hygiene` run `#46712766004` (`PR #450` on `v2.0`): `lane collision on 'v2.0': L-security is also claimed by open PR #445`; PRs `#450`, `#459`, and `#445` all appended tests to `crates/arks/tests/dogfood_core_remote_cli.rs` | `daily-sec-patrol.yml` scoped concurrency per issue (`${event}-${issue}-${label}`) and Layer 1 did not check occupied `(target_branch, L-security)` locks before invoking Layer 2; `agy-governance-check.py` checked only 12 static `HOT_FILES`, missing arbitrary shared-file overlaps | Two `L-security` PRs raced on `v2.0`; merging `#450` (and later `#459`) immediately invalidated `#445` into `mergeStateStatus: DIRTY` |
| **F2: Priority inversion & `DIRTY` PR deadlock** | PR `#445` (`Fixes #444`, opened `18:00:43Z`) became `DIRTY` after newer PR `#450` (`#449`, opened `18:16:13Z`) merged at `18:28:53Z`; PR `#445` sat deadlocked for >2 hours | `daily-sec-patrol.py` treated any issue referenced by an open PR (`Fixes #444`) as `in_flight_pr` and skipped it even when the PR's `mergeable == CONFLICTING` / `mergeStateStatus == DIRTY`; no deterministic auto-rebase or `dirty-pr` escalation existed | A conflicted agent PR deadlocked permanently until manual intervention |
| **F3: Multi-commit port truncation** | PR `#442` contained 5 commits (`2fdd2069`, `f04b8221`, `256893f1`, `0a83eced`, `cc942022`); Issue `#444` listed only `failing_sha = 2fdd2069`; Layer 2 opened PR `#445` with only 1/5 commits | `scripts/port-control.py` `create_or_update_conflict_issue()` emitted only the first failing commit SHA rather than the complete ordered `commits` list from `extract_topic_commits()` | 4 of 5 fixes from `#442` (symlinks, filemode, `.gitattributes`, gitconfig isolation) were silently dropped on `v2.0` until manual rescue |
| **F4: Stale feature-frozen `auto-port` PR pollution** | PR `#416` (`#411` `feat(hub)` -> `v1.0`) sat open for 4+ hours touching `Cargo.lock`, causing `agy-hygiene` run `#46714857109` (`chore(release): prepare v1.3.6`) to fail with `hot-file collision on 'v1.0' with open PR #416: Cargo.lock` | No automated reconciler closed stale non-maintenance `auto-port` PRs targeting a `feature_freeze: true` branch | Blocked clean release preparation and occupied 1 of 3 per-base PR slots on `v1.0` |
| **F5: Layer 2 1200s sandbox timeouts with no automatic retry** | Runs `#46674527054` (Issue `#419`, `15:03Z`) and `#46691125770` (Issue `#435`, `16:26Z`) both ended in `Final Status: timed_out` after `1200s` | Ephemeral sandboxes without preinstalled `cargo`/`cc` attempted full `rustup` install + cold workspace builds inside `agy-governance-check.py gate`; failed `issues: [labeled]` runs had no retry trigger until the next day's `07:17 UTC` cron | Issues `#419` and `#435` stayed stranded open for 4–5 hours despite simple 1-commit conflict resolutions |

## 2. Design Options Evaluated

### Option A — Strict Global Single-PR Lock (Rejected)
- Allow only 1 open agent PR repository-wide across all 3 release lines.
- **Reject rationale:** Destroys the 4-session multi-line throughput (`S-v1`, `S-v2`, `S-docs`, `S-sec`) where `main`, `v1.0`, and `v2.0` are genuinely independent branches.

### Option B — Rely on GitHub Merge Queue Alone (Insufficient)
- GitHub Merge Queue requires Enterprise/Team ruleset upgrades or changes to branch protection (Level A2) and does not solve Layer 2 `port-conflict` multi-commit truncation (F3), `DIRTY` PR conflict resolution (F2), or per-base `L-security` spawn collisions (F1).

### Option C — Deterministic Layer 1 Arbitration + Event-Driven Self-Healing Queue (Recommended & Adopted)
Combine five zero-human-touch control-plane upgrades strictly within existing branch protection (zero weakening of the 7 required checks, zero A2 ruleset mutations):

1. **Per-Base Serialized Priority Queue & Lane Arbitration (`daily-sec-patrol.py` + `daily-sec-patrol.yml`):**
   - Enforce deterministic priority order: `P0 security-tracking` > `P1 ci-regression` > `P2 dirty-pr` > `P3 port-conflict` (FIFO oldest-first per target branch) > `P4 agy-approved`.
   - Before invoking Layer 2 for a `port-conflict` targeting branch `B`, verify `(B, L-security)` is not occupied by a healthy in-flight PR and `open_agent_prs_by_base[B] < max_per_base`. Defer colliding items (`lane_occupied`) instead of spawning parallel conflicting agents on the same branch.
   - Skip `needs-owner` issues cleanly (`needs_owner`) to prevent wasted Layer 2 loops on A2 owner-blocked trackers (e.g., Issue `#457`).
   - Serialize Layer 2 `remediate` job concurrency per target branch (`daily-sec-patrol-remediate-${target_branch || 'global'}`).
2. **Deterministic Layer 1 PR Self-Healing (`port-control.py reconcile-open-ports`):**
   - Automatically close trust-verified stale non-maintenance `auto-port` PRs targeting `feature_freeze: true` branches (`v1.0`), freeing hot files (`Cargo.lock`) and PR slots at zero LLM cost.
   - Automatically attempt clean `git rebase origin/<base>` + `--force-with-lease` (with safe H7 auto-merge disable/re-enable) on trust-verified `CONFLICTING`/`DIRTY` `auto-port` (`agy/fix/port-*`) PRs.
   - If rebase hits a real conflict, abort cleanly and surface the PR as a **P2 `dirty-pr`** actionable item to Layer 2 so the agent resolves conflicts in place (never deadlocking behind `in_flight_pr`).
3. **Complete Multi-Commit Context in Conflict Trackers (`port-control.py`):**
   - Record all ordered topic commits (`Source Commits (N)`) and the complete `git cherry-pick -x <sha1> ... <shaN>` command in every `port-conflict` issue body, and pass `all_commits` + `target_branch` to Layer 2.
4. **Post-Merge Queue Drain + 2-Hour Zero-Cost Watchdog (`close-port-conflicts.yml` + `daily-sec-patrol.yml`):**
   - Whenever any PR merges into an active line, `close-port-conflicts.yml` closes resolved `port-conflict` issues, runs deterministic `reconcile-open-ports --base <branch>`, and best-effort dispatches `daily-sec-patrol.yml` whenever queued `port-conflict`/`dirty-pr` items are waiting for that newly freed branch.
   - Shift `daily-sec-patrol.yml` schedule from once-daily to a lightweight 2-hour Layer 1 watchdog (`17 */2 * * *`) while preserving the **zero-cost idle guarantee** (`0` Gemini API calls when clean), ensuring any transient Layer 2 timeout self-recovers automatically within ≤2 hours.
5. **Arbitrary File-Level Overlap & Timeout-Resilient Layer 2 (`agy-governance-check.py` + `invoke-antigravity-agent.py` + `sec-autonomous-triage`):**
   - Extend `agy-governance-check.py` (`sweep` and `pr-check`) to detect arbitrary file-level overlaps across open PRs targeting the same base branch (not just the 12 static `HOT_FILES`) and detect `mergeStateStatus == "DIRTY"` as conflicting.
   - Instruct Layer 2 to run scoped crate checks when `cargo` is present and use `agy-governance-check.py gate --skip-rust` when an ephemeral sandbox lacks `cargo`/`cc` (relying on GitHub Actions 3-OS CI + native `--auto --merge` instead of timing out on cold 18-crate builds).

## 3. Security & Honesty Boundaries Preserved

- **Trust gate unchanged:** `reconcile-open-ports` operates strictly on same-repository (non-fork) `auto-port`-labeled PRs matching `^agy/fix/port-\d+-to-`, never checking out untrusted PR code inside `pull_request_target`.
- **Branch protection untouched:** No A2 ruleset edits; every rebased or newly opened PR still merges strictly through GitHub native `--auto --merge` after all 7 required checks pass.
- **Clean-room honesty untouched:** Neither Layer 1 nor Layer 2 claims Docker clean-room "Verified" status from host/CI test runs.

## 4. Follow-Up Addendum (2026-12-02 UTC): F6 Red-PR Head-of-Line Blocking

After PR `#467` deployed lane arbitration and `P2 dirty-pr` self-healing, zero same-base lane
collisions and zero `DIRTY` PR deadlocks occurred across the subsequent multi-session wave.
However, a sixth failure mode surfaced live:

- **F6 (Red-PR Head-of-Line Blocking):** Open same-repo `auto-port` PR `#476` (`#469 -> main`,
  `Fixes #473`) remained `MERGEABLE` + `BLOCKED` for 14 hours after failing only
  `test (windows-2025)` (`parses_responses_over_32kib_and_skips_100_continue`), holding
  `(main, L-security)` and deferring queued `port-conflict` issues `#489` (`#488 -> main`) and
  `#493` (`#492 -> main`, which carried the exact Windows socket half-close fix needed by `#476`).
  Simultaneously on `v2.0`, `auto-port` PR `#479` (`#472 -> v2.0`) remained `MERGEABLE` +
  `BLOCKED` after failing `pack_e_fixes_cli.rs` (referencing legacy `.git/arks-forge/store.json`
  instead of `v2.0`'s canonical `.git/arks/forge/store.json`), holding `(v2.0, L-security)`.
- **Root cause:** `daily-sec-patrol.py` checked only `is_pr_conflicting(pr)` (`CONFLICTING`/`DIRTY`)
  and treated CI-failing (`FAILURE`/`TIMED_OUT`) `MERGEABLE` PRs as healthy lane occupants.
- **Resolution:** Extend Priority `P2` to synthesize **`red-pr`** items for trust-verified
  same-repo `auto-port`/`L-security` PRs whose required checks have completed with failure (never
  firing while checks are still in progress, never firing on advisory-only failures, and attaching
  queued same-base `port-conflict` context so Layer 2 can fold follow-up fixes in place).

## 5. Follow-Up Addendum (2026-12-02 UTC): F7 Patrol Trigger Storm, Ghost Dispatch & Concurrency Split

After PR `#500` landed (`P2 red-pr` successfully auto-healed PR `#520` at `14:00Z`), a rapid
multi-PR merge burst (`14:00Z`–`15:30Z`, PRs `#520`–`#550`) exposed **four trigger-amplification
defects** that caused `Daily S-sec Patrol` to fire 15 times in 90 minutes:

- **F7a (Eventual-consistency ghost dispatch):** In `close-port-conflicts` run `#46910183055`
  (`15:05Z`), `close-resolved-conflicts` closed `#541` at `15:05:00Z`, and 3 seconds later
  `reconcile-open-ports` queried `gh issue list --state open` which still returned `#541` from
  GitHub's search index, firing a spurious `workflow_dispatch` (`#46910252140`).
- **F7b (Un-gated post-merge dispatch):** `reconcile-open-ports` checked only whether any open
  `port-conflict` existed on `--base`, ignoring `in_flight` issues, `(base, L-security)` healthy
  lane occupancy (e.g., `#550` holding `v2.0:L-security` in run `#46913654839` -> no-op patrol
  `#46913708771`), per-base/total PR caps, and already-active `daily-sec-patrol.yml` runs.
- **F7c (Split concurrency groups & duplicate PR races):** `daily-sec-patrol.yml` scoped
  concurrency by `${event}-${issue}-${label}`, allowing `issues` (`#46907070979`) and
  `workflow_dispatch` (`#46908252136`) to execute concurrently before PRs were opened (producing
  duplicate `#540 -> v1.0` PRs `#544` and `#548`), while `--issue-number` on `issues` events
  bypassed `P2 dirty-pr`/`red-pr` preemption and oldest-first FIFO ordering.
- **F7d (Transient API crash without retry):** `port-control.py`'s `gh_json()` lacked retries
  (`close-port-conflicts` run `#46911784360` failed on a single transient `gh pr list` error).
- **Resolution:**
  1. Pass `closed_issues` from `close-resolved-conflicts` into `reconcile-open-ports --exclude-issues`.
  2. Pre-gate `reconcile-open-ports` dispatch against `in_flight` issues, healthy `(base, L-security)`
     lane occupancy, per-base/total PR caps, and active `daily-sec-patrol.yml` runs, plus add
     exponential-backoff retries to `port-control.py` `gh_json()`.
  3. Unify `daily-sec-patrol.yml` concurrency into a single `daily-sec-patrol-singleton` group
     (routing non-trigger `issues: labeled` labels like `needs-human` into disposable noop groups),
     run full prioritized sweeps on `issues` triggers (never bypassing `P0`–`P3` via `--issue-number`),
     and relax the idle watchdog cron from `17 */2 * * *` to `17 */6 * * *`.
