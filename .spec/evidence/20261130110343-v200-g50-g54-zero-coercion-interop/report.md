# `v2.0` Zero-Coercion Cross-Mode Interop, Canonical Layout & Portable History Clean-Room Report (`G50–G54`)

- **Branch / Base Commit:** `v2.0` @ `c40d0b6` (`main` & `v1.0` strictly untouched)
- **Primary Venue (`G50–G54`, `G40–G48`, `U1–U8`):** Docker `arks-verify-m1:0.1.0` (`in_docker: true`, stock `git version 2.39.5`, `rustc 1.99.1`)
- **Benchmark Venue (`K1–K6`):** Docker `arks-stress:latest` (`in_docker: true`, `--cpus=2 --memory=768m`, stock `git version 2.43.0`)
- **Verdict:** **PASS (`396/396` Cargo clean-room tests, `6/6` `K1–K6` suites, `72/72` CLI help cases, `0` G40 IP/license violations, `0` production `.unwrap()`/`todo!()`, `0` Hangul)**

## 1. Clean-Room Verification Summary

| Gate / Suite | Scope Verified in Docker | Observed Result | Verdict |
|---|---|---|---|
| **G40** | Clean-room IP, `Apache-2.0 OR MIT`, 0 GPL/`gix`/CELIR/spawns | `161` packages, `21` ws members, `443` Rust files, `0` violations | **PASS** |
| **Prod Hygiene + VFS** | Zero production `.unwrap()`/`expect()`/`todo!()`/Hangul across `v2.0` + `--features vfs` | `0` hits, `--features vfs` clean | **PASS** |
| **G50 (`M-1`)** | Colocated `HEAD`+`.git/index` sync, `reconcile_external_git` (incl. `refs/notes/arks/*` skip), modal Git guards, conflict fence, submodules/hooks/worktrees/GC/`--at-op` | `g50_g54_local_zero_coercion_interop` (`7/7`) | **PASS** |
| **G51 (`M-2`)** | `refs/arks/*` wire isolation (`ls-remote` HTTP/SSH/daemon/dumb + `receive-pack` reject), `RefUpdateGate` concurrency + `packed-refs` delete, bare OD-1, `--root`/`--basic-auth`/CSRF, `.arks/`↔`.github/` symmetry, `arks-hub fork()` single-root `arks/` exclusion | `g51_g53_server_and_mixed_team_interop` (`5/5`), `arks-server` (`169+4`), `arks-hub` (`90`), `serve_web_ui_cli` (`27/27`) | **PASS** |
| **G52 (`M-3`)** | Plain stock bare Git remote (`clone --profile`, `push --mirror` 0 `refs/arks/*`), mock GitHub/GitLab stacked PR + `<!-- arks:meta -->` & `arks.history.githubPrMeta = off`, fresh `git clone` + `arks history sync` round-trip | `g51_g53` + `g50_g54` + `git 2.39.5` shell oracle | **PASS** |
| **G53 (`M-4`)** | Mixed-team stock `git` teammate squash-merge & review commit + Kinetic `stack sync` (`arks.history.trailer = never` patch-ID + `refs/notes/arks/meta` matching) | `g53_mixed_team_kinetic_dev_and_stock_git_teammate_squash_sync` | **PASS** |
| **G54 (`M-5`)** | Lossless `Git -> Kinetic -> Git -> Kinetic` off-ramp (`arks kinetic disable --purge`), canonical `.git/arks/kinetic/` & `refs/arks/keep/`, `refs/notes/arks/meta` + `notes.rewriteRef` across stock `git commit --amend`, `git fsck --full --strict`, `git gc --prune=now`, `push --mirror` | `g54_*` (`3/3`) + direct `git 2.39.5` shell oracle (`orig_uid=2f6m9yr00gpfrjff1yn4wmxavw`) | **PASS** |
| **G41–G48 & Lease** | Full `arks-kinetic` (`32` unit + `G41`/`G42`/`G44`/`G45`), `arks-lease` (`20` unit + `G26`/`G34`), `G43` (`3`), `G44` (`1`), `G46` (`2`), `G47` (`1`), `G48` (`1`), `onboarding_cli` (`6`) | `100%` PASS (`0` failed, `0` ignored) | **PASS** |
| **U1–U8 CLI UX** | Option C umbrella + `arks history`, `arks help --json` (`128` cmds), `72/72` help cases, OD-1 read-only safety (`0` mutations), `0` leaked governance tokens, personality isolation (`git` rejects Kinetic `history status|export`, preserves v1.x `history reword`; `gh` rejects `history`) | `cli_ux_governance` (`7/7`) + `verify-v2-cli-ux-docker.py` (`1.8s`, `0` errors) | **PASS** |
| **K1–K6 Benchmark** | Cgroup-isolated Docker Kinetic benchmark (`2` CPUs, `768 MiB`) | `6/6` PASS (`sl` p50 `6.13ms`, `revset` p50 `5.08ms`, `undo` p50 `27.65ms`, 100 Tier 1A ws `0` contamination, `32/32` `push --onto` `0` rejects, `256/256` UI Keep-Alive `96/96` CSP p50 `0.57ms` p99 `1.98ms` `fd_delta=0`, `24/24` swarm `1,959.97ms`, peak RSS `24.18 MiB`, `git fsck` OK) | **PASS** |

## 2. Direct Stock `git 2.39.5` Shell Oracle Transcript Highlights

1. `arks kinetic enable` initialized `.git/arks/kinetic/` (with `.git/arks/v2/` absent) and configured `notes.rewriteRef = refs/notes/arks/*`, `notes.rewrite.amend = true`, and `notes.rewrite.rebase = true`.
2. With `arks.history.trailer = never`, `arks draft` + `arks amend` mirrored metadata to `refs/notes/arks/meta`, directly readable by stock `git notes --ref=arks/meta show HEAD` and `git log --notes=arks/meta` (`change_uid = 2f6m9yr00gpfrjff1yn4wmxavw`).
3. Pure stock `git commit --amend -m "stock git amended feature"` automatically carried the exact `ChangeUid` forward via `notes.rewriteRef`.
4. Pushing `feat-branch` + `arks history sync origin` to a plain bare remote, followed by a fresh stock `git clone` and `arks history sync origin --fetch-only`, reconstructed the exact original `ChangeUid` (`2f6m9yr00gpfrjff1yn4wmxavw`).
5. `arks kinetic disable --purge` removed `.git/arks/kinetic/`, `.git/arks/leases/intent.json`, and all `refs/arks/keep/*`; stock `git fsck --full --strict`, `git gc --prune=now`, and `arks push --mirror` all passed with `0` leaked `refs/arks/*` refs.

## 3. Honesty Notes

- Verified exclusively on dedicated integration branch `v2.0`; `main` and `v1.0` remain strictly frozen on `v1.3.0` GA pending Level A2 owner promotion and release tagging.
- Container runners lack `/dev/fuse` kernel mount capability (`dev_fuse_kernel_mount_available: false`); `--features vfs` compilation and pure-Rust FUSE v7 dispatch remain verified cleanly.
