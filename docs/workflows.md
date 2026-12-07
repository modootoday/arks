---
title: Workflows
description: Everyday Git-compatible workflows with the native arks CLI
nav_order: 50
sections:
  - {name: daily, filter: true}
  - branches
  - stacks
  - remotes
  - signing
  - modern
  - forge
  - {c: cta, name: next}
---

# Workflows

These are common day-to-day flows with the **native** `arks` binary — the same shapes multi-session environments already expect from Git. For the full command list, run `arks --help`. For contention and leases, see [Concurrent sessions](../concurrent-sessions/).

> [!TIP]
> Filter the daily table below, or open site search with `kbd:Ctrl+K`.

## Daily local work

| Goal | Commands |
|------|----------|
| Create a repo | `arks init` |
| Stage and commit | `arks add`, `arks commit -m "…"` |
| Inspect | `arks status`, `arks diff`, `arks show`, `arks log` |
| Undo / move tips | `arks reset` (`--soft` / `--mixed` / `--hard`) |
| Paths | `arks rm`, `arks mv`, `arks restore` |
| Stash | `arks stash push`, `arks stash list`, `arks stash pop` |

## Branches and history

| Goal | Commands |
|------|----------|
| Branches | `arks branch`, `arks checkout` / `arks switch` |
| Fast-forward merge | `arks merge --ff-only <topic>` |
| Rebase (non-interactive) | `arks rebase <onto>` |
| Cherry-pick / revert | `arks cherry-pick`, `arks revert` |
| Tags | `arks tag -a -m "…"`, `arks tag` |
| Reflog | `arks reflog` |

## Stacked PRs and Change-Id hygiene

For multi-layer work or parallel agent sessions, pair native `arks` commands with the 8 canonical skills (`parallel-lane`, `stacked-pr`, `change-id`, `merge-order` for Core, plus `kinetic-flow`, `kinetic-workspaces`, `kinetic-swarm`, `kinetic-stack-push` on `v2` Kinetic repos):

```bash
arks checkout -b feat/topic-01 origin/main
arks commit -m "feat(core): slice" -m "Arks-Change-Id: chg-a4e91c7b20f3"
arks log -n 5 --format="%h %s %(trailers:key=Arks-Change-Id,valueonly,separator= )"
arks rebase --onto origin/main feat/topic-01 feat/topic-02 && arks push --force-with-lease
```

Always-on `AGENTS.md` rules and copy-paste prompts: [Built-in Agent Skills](../agent-skills/#activate-in-every-session-always-on-rules).

## Remotes and packaging

| Goal | Commands |
|------|----------|
| Clone / fetch / pull / push | `arks clone`, `arks fetch`, `arks pull`, `arks push` |
| Remotes | `arks remote` |
| Bundle | `arks bundle create`, `arks bundle verify` |
| Archive | `arks archive --format=tar -o … HEAD` |
| Repack | `arks repack -ad` |
| Worktree | `arks worktree add` / `list` / `move` / `remove` |
| Submodule (claimed forms) | `arks submodule add` / `status` / `deinit` / `init` / `update` |

## Signed commits and tags

With `gpg.format=ssh` configured:

```bash
arks commit -S -m "Signed change"
arks verify-commit HEAD
```

With `gpg.format=openpgp` (or `x509`) and a local GnuPG/`gpgsm` program:

```bash
arks tag -s v1.0 -m "Signed tag"
arks verify-tag v1.0
```

> [!NOTE]
> OpenPGP / X.509 commit signing and `tag -s` / `verify-tag` are clean-room verified via spawned `gpg` / `gpgsm`. Hosted forge signature verification UX is out of scope — see [Limits](../limits/) and [Git vs arks](../git-vs-arks/).

## History replay, maintenance, Reftable, and LFS

| Goal | Commands |
|------|----------|
| Worktree-free commit replay | `arks replay --onto <base> <range>` |
| Repository maintenance | `arks maintenance run`, `arks maintenance register` |
| Subtree management | `arks subtree add`, `arks subtree split`, `arks subtree pull` |
| Migrate ref backend (`files` ↔ `reftable`) | `arks refs migrate --ref-format=reftable`, `arks refs verify` |
| Native Git LFS | `arks lfs track`, `arks lfs pull`, `arks lfs push` |
| Environment check & shims | `arks doctor --fix`, `arks shim install`, `arks completion --install` |
| Built-in Agent Skills | `arks agent skills list`, `arks agent skills install --scope user`, `arks agent skills doctor` |

## Self-host, forge client, and daemon

```bash
arks serve /path/to/repos
arks pr list
arks workflow list
arks daemon --help
```

Hosting umbrella and ports: [Self-host](../self-host/) · [Ports](../ports/). Flat forge client: [Forge client](../arks-hub/). Agent skills: [Built-in Agent Skills](../agent-skills/). Readiness: [Completeness](../completion/).

## Next

[Getting started](../getting-started/) [Built-in Agent Skills](../agent-skills/) [CLI personality](../cli-personality/) [Alias `git` → `arks`](../alias-git-arks/) [Self-host](../self-host/) [Git vs arks](../git-vs-arks/) [Concurrent sessions](../concurrent-sessions/)
