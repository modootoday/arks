---
title: Arks Daemon
description: git-daemon symmetry peer on the single arks binary — distinct from Arks Serve
nav_order: 44
sections:
  - what
  - vs
  - honesty
  - {c: cta, name: next}
---

# Arks Daemon (`arks daemon`)

**Arks Daemon** (`arks daemon`) is the **`git-daemon` peer** on the **same** published `arks` binary. It serves the native **`git://`** transport (default listen **9418** on loopback-friendly binds).

It is **not** the self-hosted forge. For HTTP/SSH/TLS/forge API hosting, use [**Arks Serve**](../self-host/).

## What it is

- Single release: still just **`arks`** (internal library may exist; no separate `arks-daemon` product binary)
- Flag and behavior symmetry vs stock `git-daemon` is a verified clean-room pillar (pillar 2)
- Must not spawn `git` or `gh` on product paths
- Typically weak or no auth / no SSL — prefer **Arks Serve** when auth matters

```bash
arks daemon --help
arks daemon --listen=127.0.0.1 --port=9418 --base-path=/srv/git --export-all
arks daemon --inetd --base-path=/srv/git          # from inetd / systemd socket
arks daemon --detach --pid-file=/run/arks-daemon.pid --user=git --base-path=/srv/git
```

Options and their spelling are the ones of `git daemon` (`--opt=<value>`; the first
non-option word starts the directory list). One deliberate difference: without
`--listen`, `arks daemon` binds `127.0.0.1` instead of every interface; pass
`--listen=0.0.0.0` to expose it like `git daemon` does.

## Versus Arks Serve

| | **Arks Daemon** (`arks daemon`) | **Arks Serve** (`arks serve`) |
|--|---------------------------------|-------------------------------|
| Peer | `git-daemon` | Self-hosted arks forge |
| Transports | `git://` | HTTP (+ SSH + TLS + forge API modules) |
| Auth story | Weak / usually none | HTTP Basic + ops/in-process TLS; SSH keys (clean-room verified where evidenced) |
| Required for `git` alias? | No | No |

## Honesty

Daemon flag inventory: every `git daemon` option is implemented with git semantics — `--inetd`, `--detach`, `--pid-file`, `--user`/`--group`, `--syslog` / `--log-destination`, `--base-path-relaxed`, `--user-path`, `--interpolated-path`, `--allow-override`/`--forbid-override` with per-repository `daemon.<service>`, `--access-hook`, `--[no-]informative-errors` (host-tested for parity against stock `git daemon`). `service:upload-archive` supports byte-identical ustar output via `git archive --remote` (path-filter / non-ustar remain partial). Windows: `--syslog` / `--detach` / `--user` / `--group` are refused (no `/dev/log`, `fork` or `setuid`).

Additional clean-room receipts:

| Item | Status | Notes |
|------|--------|-------|
| Archive format parity (`upload-archive`) | **Verified** | Docker `cmp -s` vs stock `git-daemon` **2.39.5** ([archive parity receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111091600-claimed-daemon-archive)) |
| Syslog facility/priority | **Verified** | Docker collector `PRI=30` (`LOG_DAEMON` + `LOG_INFO`); Windows Event Log ≠ POSIX syslog (N/A) |
| Classic double-fork | **Out of scope** | Peer detach is single-fork + `setsid`; `arks daemon --detach` does the same |

**Daemon flag parity is distinct from full forge hosting.** Do not treat `git://` daemon completeness as a substitute for full self-hosted forge readiness (use [Arks Serve](../self-host/) for authenticated HTTP/SSH/TLS and forge APIs).

Maintainer specifications: [daemon product intent](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-daemon-product-intent.sot.md), [daemon command matrix](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-daemon-git-command-matrix.sot.md), and [residual gates](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-claimed-residual-gates.sot.md).

## Next

[Self-host](../self-host/) [Ports](../ports/) [Completeness](../completion/) [Limits](../limits/)
