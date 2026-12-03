---
title: Alias git to arks
description: How to adopt arks with alias git=arks — the symmetric CLI path
nav_order: 40
sections:
  - why
  - {c: tabs, name: shell}
  - shim
  - {c: accordion, name: honesty}
  - {c: cta, name: next}
---

# Alias `git` → `arks`

arks ships a native binary named **`arks`**. The product goal is a **fully symmetric CLI** so anyone can adopt immediately: keep muscle memory, change the binary underneath. Drop-in usage is a **shell alias** or a **PATH shim**, not a renamed binary and not a container. Optional `alias gh=arks` selects the **gh** personality for forge-client muscle memory — see [CLI personality](../cli-personality/).

## Why alias matters here

Multi-session / multi-agent environments already teach people `git …`. A separate command vocabulary would block adoption. Alias (or shim) is the intended day-one path for claimed commands — while unfinished flags still fail closed.

## Shell alias

### bash / zsh

```bash
alias git=arks
```

### Git Bash (Windows)

```bash
alias git=arks.exe
```

### fish

```fish
alias git=arks
```

Familiar commands (`git status`, `git commit -m …`) then invoke arks with the same arguments after the command name.

## PATH shim (scripts)

Place an executable named `git` earlier on `PATH` that is a **hard link (preferred) or hard copy of the `arks` binary** — absolute-path `exec`, zero shell hop — or a thin wrapper that `exec`s arks with `"$@"`. Shell aliases do not apply inside many scripts and CI jobs, so a shim is the reliable non-interactive option — including agent runners that shell out to `git`.

Preferred install: hard-link `arks` as `git` on `PATH`, then invoke by **absolute path** when measuring or scripting (`/path/to/shim/git status`) so neither PATH lookup nor PATH env rewrite dominates short journeys.

> [!TIP]
> Use the alias for interactive evaluation; use a PATH shim when orchestrators or CI must call `git` without a shell profile.

## Honesty

### Coverage

The alias is for evaluation and everyday claimed commands — not a warranty that every Git subcommand and flag exists today. Unimplemented or explicitly excluded commands exit **non-zero** and must not change the repository.

### Out of the client alias story

External Tcl/Tk desktop pixel GUIs, Git LFS external daemon tooling, `scalar`, and forge **host** UX are not part of the Git client alias DoD story (though `arks gitk` ships a built-in terminal TUI + `--web` viewer, `arks gui`/`citool` ship terminal UIs, and `arks lfs` is built in). Flat forge **client** leaves (`arks pr`, …) are additive Partial surfaces — not required for `git`→`arks` DoD.

### Credentials

Credential fill includes `credential.helper`, `GIT_ASKPASS`, TTY prompts, first-party OS wallets (`wincred` / `libsecret` / `osxkeychain`), and (`v1.3.10+`) in-process interception of `!<gh|arks> auth git-credential` backed by `arks`'s native forge store (`hub-hosts.json` / `ARKS_HUB_TOKEN` / `GH_TOKEN`) plus `arks auth git-credential <get|store|erase>` without spawning `git` or `gh`; interactive browser OAuth stays out.

### AI agent priority and fallback

In automated coding sessions, configure `arks` CLI as Priority 0 (with stock `git`/`gh` strictly as explicit fallback when a command is unavailable or fails closed) alongside the 4 canonical `arks` skills in [Built-in Agent Skills](../agent-skills/#activate-in-every-session-always-on-rules).

### Separate capabilities

Optional concurrency leases and the Git **server** role are separate capabilities; ordinary client alias use does not require them — see [Concurrent sessions](../concurrent-sessions/). The published binary remains `arks`; do not publish a `git`-named crate or binary.

## Next

[Getting started](../getting-started/) [Built-in Agent Skills](../agent-skills/) [CLI personality](../cli-personality/) [Workflows](../workflows/) [Completeness](../completion/) [Limits](../limits/)
