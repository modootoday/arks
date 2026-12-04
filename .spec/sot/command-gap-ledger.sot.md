---
id: sot:root/command-gap-ledger
title: arks command gap ledger
status: active
created: 2026-12-04T06:45:00Z
updated: 2026-12-04T06:45:00Z
tags: [command-gap, ledger, cli-parity, governance, verification, agy]
verify: automated
rel:
  depends_on:
    - sot:root/cli-surface
    - sot:root/arks-hub-gh-command-matrix
    - sot:root/cli-git-help-matrix
    - sot:root/public-surface
    - sot:root/agy-automated-development
    - sot:root/arks-self-host-server
  governs:
    - .spec/sot/command-gap-ledger.csv
---

# arks command gap ledger

Version **0.1.0**. Canonical **command-gap capture and promotion ledger** for unsupported/failing `arks` commands, missing flags, and observed `git` or `gh` fallback gaps discovered during live operator and AI-agent sessions.

This SoT and its machine table live exclusively on **`main`** (`control-plane-and-public-surface` per `.github/release-lines.json`).

## 4-Layer Lifecycle

1. **Layer 1 — Local Capture (Untracked Journal):**
   - Global AGY plugin hooks (`arks-gap-hook.mjs`) and explicit `record` calls append scrubbed command-shape JSONL events to `~/.local/state/arks/command-gaps.jsonl` (or `$ARKS_GAP_JOURNAL`).
   - Capture hooks MUST remain strictly **fail-open** and MUST NEVER mutate tracked repository files directly.
2. **Layer 2 — Anti-False-Fallback & Live Verification:**
   - `verify/scripts/command-gap-ledger.py verify-local` re-probes the active `arks` binary (`arks help --json`, `arks <subcmd> --help`) and cross-checks `.spec/sot/arks-hub-gh-command-matrix.csv` and `verify/matrices/cli-git-help-matrix.csv`.
   - Commands already supported by `arks` that triggered an unnecessary fallback are classified as `false-fallback-ux` (discoverability or UX friction), not `true-gap`.
3. **Layer 3 — Canonical Promotion (PR-Gated):**
   - `verify/scripts/command-gap-ledger.py promote` merges verified entries into `.spec/sot/command-gap-ledger.csv`, sorts deterministically by `gap_id`, increments `hit_count`, preserves `first_seen_version`, and opens a task-scoped PR on `main`.
4. **Layer 4 — CI Schema & Hygiene Gate:**
   - `verify/scripts/command-gap-ledger.py check` enforces the normative CSV contract, deterministic ordering, valid SoT references, zero Hangul, and zero secret or local-path leaks.

## Normative CSV Schema

File: `.spec/sot/command-gap-ledger.csv` (UTF-8, LF line endings, 12 columns):

| Column | Contract |
|---|---|
| `gap_id` | Unique semantic key `<domain>:<area>:<slug>` (`^[a-z0-9]+:[a-z0-9-]+:[a-z0-9-]+(:[a-z0-9-]+)?$`), sorted ascending |
| `surface` | `arks`, `git-compat`, `hub`, `kinetic`, `serve`, `daemon`, or `agent` |
| `peer_cli` | `git`, `gh`, `arks`, or `none` |
| `command_shape` | Normalized scrubbed command template using `<placeholder>` tokens, never raw values |
| `classification` | `true-gap`, `false-fallback-ux`, or `out-of-scope` |
| `status` | `open`, `triaged`, `planned`, `fixed`, or `wontfix` |
| `first_seen_version` | Semver version string where the gap was first observed |
| `last_seen_version` | Semver version string where the gap was most recently observed |
| `hit_count` | Positive integer (`>= 1`) |
| `sot_ref` | Valid owning SoT ID (`sot:root/<name>`) resolving to `.spec/sot/<name>.sot.md` |
| `tracking_ref` | PR or issue reference (e.g., `#703`). Required whenever `status` is `fixed` |
| `notes` | Concise ASCII/English factual summary with zero secrets, paths, or Hangul |

## Privacy, Scrubbing, and Evidence Honesty

- **Zero secrets or PII:** Journals and ledger rows MUST never contain tokens (`ghp_`, `github_pat_`, `Bearer `, `sk-`), credentials, emails, private URLs, or local filesystem paths (`C:\Users\`, `/Users/`, `/home/`).
- **English-only (`sot:root/language-english-only`):** Committed SoT prose, CSV cells, and tool outputs MUST contain zero Hangul characters.
- **Advisory vs Canonical:** Local JSONL captures are advisory session evidence until verified against live `arks` and promoted to `.spec/sot/command-gap-ledger.csv` via PR review.
- **Oracle Exclusion:** Intentional stock-Git verification runs (e.g., `git fsck` or commands annotated `# arks-oracle`) are excluded from fallback gap capture.
