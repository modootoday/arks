---
id: research:root/20261129123000
title: Git clean-room pin-advance Step 1 gap audit baseline (2.39.5 vs 2.56.1)
status: active
created: 2026-11-29T12:30:00Z
updated: 2026-11-29T12:30:00Z
tags: [research, git-pin, clean-room, gap-audit, symmetry]
verify: manual
rel:
  depends_on:
    - sot:root/clean-room-git-pin-advance
    - sot:root/cli-surface
    - sot:root/release-symmetry-precheck
    - sot:root/post-ga-maintenance-and-tech-radar
---

# Git clean-room pin-advance Step 1 gap audit baseline (2.39.5 vs 2.56.1)

Advisory Step-1 gap audit baseline executed per [[sot:root/clean-room-git-pin-advance]] ("MUST steps"
§1). This note **does NOT advance `verify/images.lock.json`** and **does NOT claim Git `2.56.1`
Verified**; the authoritative clean-room pin remains stock Git **`2.39.5`** (`1:2.39.5-0+deb12u3`
in `arks-verify-m1:0.1.0`).

## 1. Measured environment comparison (2026-11-29, tip `2473e65`)

| Dimension | Authoritative Clean-Room Pin (`verify/images.lock.json`) | Host / Runner Latest Oracle |
|-----------|----------------------------------------------------------|-----------------------------|
| Stock Git | `git version 2.39.5` (`1:2.39.5-0+deb12u3`, Debian 12 Bookworm) | `git version 2.56.1` |
| GitHub CLI (`gh`) | Optional in pin mode | `gh version 2.103.3 (2026-10-26)` |
| Rust toolchain | `rustc 1.99.1 (58cf8f9c3 2026-10-13)` | `rustc 1.99.1` (`rust-toolchain.toml`), MSRV `1.85` |
| OpenSSH | `OpenSSH_9.2p1 Debian-2+deb12u10` | Ubuntu 24.04 OpenSSH |

## 2. Measured inventory continuity (`run-symmetry-latest-inventory.sh`, `mode=latest`)

Executed `ARKS_INVENTORY_MODE=latest bash verify/scripts/run-symmetry-latest-inventory.sh` against
stock Git `2.56.1` and `gh 2.103.3`:

| Pillar | Oracle Count | Tracked in Living CSV | Untracked | Missing | Partial | Result |
|--------|--------------|-----------------------|-----------|---------|---------|--------|
| **Git CLI** (`git --list-cmds=main`) | **172** built-ins | **195** rows (`168 Verified` + `4 Synonym-wired` matching oracle) | **0** | **0** | **0** | **OK** |
| **Git Daemon** (`git daemon -h`) | Long options | `daemon-git-arks-e2e-matrix.csv` | **0** | **0** | — | **OK** |
| **GitHub CLI (`gh help`)** | Top-level groups | `hub-gh-arks-e2e-matrix.csv` | **0** | **0** (v1) | — | **OK** |

Synonyms matched: `fsck-objects`, `init-db`, `stage`, `whatchanged`.

### Post-2.39 Git commands already inventoried and Verified

Every major porcelain/ancillary command introduced across upstream Git `2.40–2.56` is already
present in `verify/matrices/cli-git-help-matrix.csv` and exercised in `arks`:

- `replay` (introduced Git 2.44) — `Verified`
- `refs` (introduced Git 2.46) — `Verified`
- `backfill` (introduced Git 2.49) — `Verified`
- `history` (introduced post-2.49) — `Verified`
- `last-modified` (introduced post-2.49) — `Verified`
- `repo` (introduced post-2.49) — `Verified`
- `diagnose` / `bugreport` / `maintenance` — `Verified`
- `scalar` — explicitly out of scope per `docs/limits.md` and absent from `git --list-cmds=main`.

## 3. Remaining deltas required before advancing `verify/images.lock.json`

While **command-level** inventory drift between `2.39.5` and `2.56.1` is already **0 untracked**,
the following work remains before Steps 2–6 of [[sot:root/clean-room-git-pin-advance]] can be
executed:

1. **Option-level flag-parity diff (`G21` corpus):** Diff the `1,852`-option pin-2.39.5 flag
   inventory against the target Git pin's man pages / `-h` output for every claimed command (notably
   new options added in Git `2.40–2.56` on `clone`, `fetch`, `diff`, `log`, `config`, `refs`,
   `replay`, `backfill`, `maintenance`, `worktree`, and reftable backend options), classifying each
   new option as **implement**, **refuse**, or **exclude**.
2. **Base image & lock refresh (Step 2):** Select a reproducible Debian/distro package pin (for
   example Debian 13 `trixie` or a pinned upstream Git tarball built in `verify/Dockerfile`),
   rebuild `arks-verify-m1`, and record the new SHA-256 digest in `verify/images.lock.json`.
3. **Matrix & clean-room re-prove (Steps 3–5):** Re-run clean-room `G14`, `G20`, `G21`, `G7`,
   `G15`, `G19`, and `v170` exhaustive CLI oracle against the new image, then author a fresh
   Specfold evidence receipt (`old pin 2.39.5 -> new pin`).
4. **Public honesty (Step 6):** Keep `README.md`, `docs/completion.md`, and `docs/performance.md`
   citing stock Git `2.39.5` until the new clean-room receipt lands.

## 4. Recommendation

Keep clean-room pin at **`2.39.5`** today (zero security impact on the `arks` product binary, which
never spawns stock `git`), monitor upstream Git and `gh` weekly via `.github/workflows/upstream-radar.yml`,
and schedule a deliberate pin advance to Debian 13 (`trixie`) / Git `2.47+` or `2.56+` once the
option-level `G21` corpus diff is prioritized for a future minor release (`1.x`).
