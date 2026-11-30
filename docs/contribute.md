---
title: Contribute
description: How to contribute to arks — bugs, docs, and maintainer paths
nav_order: 80
sections:
  - {c: steps, name: humans}
  - branches
  - docs
  - maintainers
  - {c: cta, name: next}
---

# Contribute

Bug reports and pull requests are welcome on [modootoday/arks](https://github.com/modootoday/arks).

## For humans

1. Prefer English in product docs, issues, and PR descriptions.
2. Keep secrets out of the tree (tokens, `.env`, private keys, unredacted private traces).
3. Say what you tried with the **native** `arks` CLI (`arks --version` / build tip) when reporting bugs.
4. If the bug is multi-session contention, say how many writers / worktrees / remotes you used — without pasting credentials.

## Target branches & backports

Open pull requests against the branch that owns the surface you are changing:

| Change type | Target branch | Cross-line policy |
|-------------|---------------|-------------------|
| Public docs, `arks.build` site, shared workflows | `main` | Docs-only PRs use CI fast-pass (no Rust rebuild); do not duplicate docs to `v1.0`/`v2.0` (`main` is the sole site source) |
| `1.x` bug fixes, security fixes, stability hardening | `v1.0` | Feature-frozen GA LTS (planned EOL `2027-11-30`); label `port/all-active`, `port/<line>`, or `port/none` + `Port-Waiver:` |
| `2.x` features and next-major changes | `v2.0` | Active next-major line; bug/security fixes affecting `1.x` declare `port/v1.0` or `port/all-active` |

Report security vulnerabilities privately via [`SECURITY.md`](https://github.com/modootoday/arks/blob/main/SECURITY.md) (coordinated multi-line remediation). See [Release channels](../release/) for the full active release-line manifest.

## Docs on this site

Human-facing Pages live under `docs/`. Prefer short product language over dumping design specs. Lead with the multi-session contention motive when it helps; do not turn Pages into an agent-governance ledger. Design specs and verification matrices stay in `.spec/` and `verify/` for maintainers.

> [!NOTE]
> Use **Edit this page** in the page-actions menu (when present) to open the Markdown source on GitHub.

## For maintainers and agents

Start from [`AGENTS.md`](https://github.com/modootoday/arks/blob/main/AGENTS.md). Clean-room Docker runs prove claims; they are not the end-user install path. See [Performance](../performance/) and [Concurrent sessions](../concurrent-sessions/) for how verification framing is explained publicly.

Release-channel ops (OIDC Environments, tag dry-run, draft Releases): [Release channels](../release/). Dry-run readiness is not a registry publish PASS.

Secrets-gated live forge smoke / scale harness: [Forge scale harness](../forge-scale/). Dry-run readiness is not a live latency PASS.

Partial-clone `--filter=blob:none` / `tree:0` / `tree:<n>` / `blob:limit` / `object:type` / `combine:` / `sparse:oid=<hex>` and shallow `--depth` are supported on pack transports; unlisted filter specs fail closed — see [Limits](../limits/) and [Git vs arks](../git-vs-arks/). External `git-lfs` handles LFS workflows; forge client commands ship flat on the same `arks` binary (never shelling out to `git` or `gh`); `scalar` fails closed.

SSH, OpenPGP, and X.509 commit signing plus `tag -s` / `verify-tag` are clean-room verified. Hosted forge signature UX remains out of scope — see [Limits](../limits/) and [Git vs arks](../git-vs-arks/).

For the full feature matrix and honest readiness boundaries, see [Git vs arks](../git-vs-arks/) and [Completeness](../completion/). Clean-room Docker end-to-end verification is maintainer tooling — not the end-user install path.

## Next

[Getting started](../getting-started/) [Git vs arks](../git-vs-arks/) [Release channels](../release/) [Forge scale harness](../forge-scale/) [Limits](../limits/) [Source on GitHub](https://github.com/modootoday/arks)
