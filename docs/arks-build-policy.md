---
title: Lease Guard & Policy Gate
description: Configure .arks-app.toml for deterministic PR Lease Guard hot-file collision checks, Policy & Evidence Gate rules, and PR UX automation
nav_order: 46
sections:
  - lease-guard
  - policy-gate
  - schema
  - globs
  - {c: cta, name: next}
---

# Lease Guard & Policy Gate

**Arks Build** evaluates every pull request using two deterministic, zero-LLM Rust engines compiled from the same pure `arks-lease` core (`wasm32-unknown-unknown` compatible, zero filesystem or network I/O).

## PR Lease Guard (`[lease_guard]`)

When multiple developers or autonomous agents open pull requests against the same base branch, silent hot-file collisions waste CI minutes and cause cascading rebases. **Lease Guard** inspects open PR file lists and publishes a Check Run showing:

- **Overlapping files** across active pull requests targeting the same base branch
- **Hot-file lock collisions** (for example `Cargo.toml`, `Cargo.lock`, or command routers)
- **Concurrent PR ceiling violations** when `max_concurrent_prs` is exceeded
- **Recommended merge order** so teams land non-conflicting PRs first

| Option | Type | Default | Meaning |
|--------|------|---------|---------|
| `enabled` | `bool` | `true` | Enable or disable Lease Guard evaluation |
| `hot_files` | `string[]` | vendor-neutral defaults | Glob patterns treated as exclusive hot-file locks |
| `fail_on_hot_file_collision` | `bool` | `true` | Fail the Check Run when two open PRs touch the same hot file |
| `max_concurrent_prs` | `integer` | `0` | Maximum concurrent open PRs per base branch (`0` = unlimited) |

## Policy & Evidence Gate (`[policy_gate]`)

**Policy & Evidence Gate** enforces repository hygiene rules deterministically at zero LLM cost:

| Option | Type | Default | Meaning |
|--------|------|---------|---------|
| `enabled` | `bool` | `true` | Enable or disable policy evaluation |
| `forbid_paths` | `string[]` | `[]` | Glob patterns forbidden in PR diffs (for example `.env*`, `.spec.local/**`) |
| `max_changed_files` | `integer` | `0` | Ceiling on changed files per PR (`0` = unlimited) |
| `require_conventional_title` | `bool` | `false` | Require Conventional Commits PR titles |
| `require_port_label` | `bool` | `false` | Require a multi-line `port/*` label on eligible PRs |
| `port_label_prefix` | `string` | `"port/"` | Prefix matched when `require_port_label = true` |
| `require_port_waiver_for_none` | `bool` | `true` | Require a `Port-Waiver:` rationale when `port/none` is applied |
| `require_evidence_for_claimed` | `bool` | `true` | Guard against unverified claimed wording without linked evidence |
| `min_body_length` | `integer` | `20` | Minimum PR description length in characters |

## Complete `.arks-app.toml` example

Place `.arks-app.toml` at your repository root. Unrecognized keys and sections are ignored safely for forward compatibility:

```toml
[lease_guard]
enabled = true
hot_files = [
  "Cargo.toml",
  "Cargo.lock",
  "crates/arks/src/cmd/mod.rs",
]
fail_on_hot_file_collision = true
max_concurrent_prs = 3

[policy_gate]
enabled = true
forbid_paths = [".env*", ".spec.local/**"]
max_changed_files = 50
require_conventional_title = true
require_port_label = false
port_label_prefix = "port/"
require_port_waiver_for_none = true
require_evidence_for_claimed = true
min_body_length = 20

[ux]
sticky_comment = true
auto_labels = false
slash_commands = false
```

## Glob semantics & UX flags

- **Polynomial-time globs:** Both `hot_files` and `forbid_paths` support `*` (single segment), `**` (recursive segments), `?` (single character), and trailing `/` directory prefixes without catastrophic backtracking.
- **PR UX (`[ux]`):** `sticky_comment` maintains a single updated summary comment per PR; `auto_labels` and `slash_commands` remain opt-in (`false` by default).

## Next

[Arks Build overview](../arks-build/) [CLI & Checks API](../arks-build-cli/) [BYO Webhook Server](../arks-build-server/) [Concurrent sessions](../concurrent-sessions/)
