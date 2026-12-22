# agy parallel-development governance

Canon: `.spec/sot/agy-automated-development.sot.md`, `.spec/sot/multi-line-maintenance-and-session-topology.sot.md`; decisions `.spec/adr/20261128035000-agy-parallel-governance-and-branch-taxonomy.adr.md`, `.spec/adr/20261130113500-centralized-multi-line-maintenance-and-4-session-topology.adr.md`; runbook skill `agy-parallel-orchestration`.

## Must

1. **Multi-line Step 0 sweep first:** before starting new work, run `python3 -I verify/scripts/agy-governance-check.py sweep` to check all active branches in `.github/release-lines.json` (`main`, `v1.0`, `v2.0`), orphan branches, per-base PR caps, per-base lane/hot-file locks, and open `port-conflict` / `security-tracking` issues.
2. **Task-scoped branch taxonomy:** create one fresh branch `agy/<lane>/<slug>` (`lane` in `feat|fix|refactor|docs|test|verify|gov|int|revert`) from `origin/<target-line>` per work package or wave. Never reuse an old branch across unrelated PRs.
3. **Zero-orphan invariant:** every push of an `agy/*` branch MUST open a Draft or Ready PR in the same turn.
4. **Two-Tier & 4-Session parallelism:**
   - **Tier A (default):** one Integrator session fans out `invoke_subagent` workers on strictly disjoint paths, integrates serially, runs the portable fast gate once, and opens **one PR**. Subagents never push, open PRs, or merge.
   - **Tier B (cross-session / 4-session model):** `S-v1` (`v1.0`), `S-v2` (`v2.0`), `S-docs` (`main` / `L-docs`), and `S-sec` (control plane + cross-line CVE/bugs / `L-security` + `L-gov`). Open agent PRs are capped at **3 per base branch / 6 repo-wide**. Ownership Lanes (`L-core`, `L-cli`, `L-remote`, `L-hub`, `L-serve`, `L-agent`, `L-verify`, `L-docs`, `L-security`, `L-gov`), Hot-File locks, and same-base file-overlap locks are enforced **per target base branch**.
   - **Priority hierarchy (per base branch):** `P0 security-tracking` > `P1 ci-regression` > `P2 dirty-pr` (conflicting open `auto-port` / `L-security` PR) > `P3 port-conflict` (FIFO oldest-first, serialized 1 active `L-security` PR per base) > `P4 agy-approved` > `P5` routine features.
5. **Port-policy declaration:** every `fix`/`security`/`revert` PR or PR modifying `crates/`, `Cargo.toml`, `Cargo.lock`, or `SECURITY.md` MUST declare a `port/*` label (`port/all-active`, `port/<branch>`, or `port/none` with `Port-Waiver: <reason>` in the PR body). Keep shared-core security/bugfix commits atomic and separate from version-only commits. Feature-frozen (`v1.0`) means no new features; structural pairs for shared code land there too, with the label that names that line, because the all-active label skips `refactor` there (rule `15`).
6. **Portable pre-push gate:** before pushing, run `python3 -I verify/scripts/agy-governance-check.py gate --base origin/<target-line>` to verify Rust `fmt`/`clippy`/`test`, H1–H7 commit history, zero Hangul, zero secrets/private terms, and Specfold integrity.
7. **PR Lease Header & Autonomy Levels:** include `Parallel Lease` (`Runtime`, `Tier`, `Lane`, `Hot files touched`, `Base tip`, plus `Port policy`), `Verification`, and `Class` (`A0` auto-merge, `A1` `needs-human` + measurement, `A2` owner-only via `needs-owner` issue / Korean chat).

## Must not

- Push protected branches (`main`, `v*`, `release/*`), tags, `claude/*`, or another session's `agy/*` branch.
- Leave a pushed `agy/*` branch without a linked Pull Request.
- Delete foreign or legacy remote branches without explicit owner authorization (A2).
- Modify a Hot File, overlap a file edited by another open PR, or claim an Ownership Lane concurrently with another open PR **targeting the same base branch**, or exceed the per-base (3) / repo-wide (6) PR cap.
- Duplicate marketing/brand redesigns onto feature-frozen maintenance lines (`v1.0`) or edit `.claude/settings*.json` / `.cursor/hooks*` / weaken required CI checks.
- Run concurrent Docker clean-room sessions on the same host (sole-runner lock applies).
