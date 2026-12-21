---
id: evidence:root/20261221112610
title: Reflink Probe And Fallback Docker Clean-Room Receipt
status: active
created: 2026-12-21T11:28:37Z
updated: 2026-12-21T11:28:37Z
tags: [evidence, clean-room, vfs, reflink, workspace]
rel:
  depends_on: [adr:root/20261221071212, sot:root/product-verification-clean-room]
files:
  - {path: arks-bin-unit.log, sha256: 66d857a82b45cb7a3c61c30830ff6e266523b82d08b08d3e038a50346683a72c, bytes: 652, store: repo}
  - {path: arks-cli-e2e.log, sha256: 4b070173f42a8e92f8d873f3054e167b3a1730f91bb111c4bc1d3b7193e22994, bytes: 2595, store: repo}
  - {path: arks-g64-cli.log, sha256: 34ff23ff851b7c77ede9d80370d1646bf7fcdb55e6032e2ae2f3467f91d889fc, bytes: 2254, store: repo}
  - {path: arks-vfs.log, sha256: 8787afa2a6b7ee45a809bd321ea53d0eef1dff9563f00e078da8a28b60a1079f, bytes: 10706, store: repo}
  - {path: g40-check.json, sha256: 24de73d6330d35fcdffbbe3c6690e5387bebe854cffcccfea7918a15891e7e6d, bytes: 500, store: repo}
  - {path: g40-check.log, sha256: 3084118d40bbc736cfb09f6a89ae20809720780374374fa912f035e6d7e726a2, bytes: 105, store: repo}
  - {path: live-smoke.log, sha256: 9e512c4253aefcab2cb5e3612fbb05fd1fedef6055c6aa8b3b9d97c0a8bc7e4b, bytes: 7462, store: repo}
  - {path: nonroot-arks-g64-cli.log, sha256: a0e9ad3c91c4c78dd5c0fd7b4b023ff2eda51dc7ec93b598e47cae6a3049552d, bytes: 4071, store: repo}
  - {path: nonroot-arks-vfs.log, sha256: d0a848cef53e12592322f04d40061f10659bec164116cf8cd749887ae2d4d146, bytes: 4592, store: repo}
  - {path: nonroot-prepare.log, sha256: 3a130e7565e91559f41d17f7e50c5b5078dd4070ec8a9ccdf57e55a641720779, bytes: 312, store: repo}
  - {path: receipt.json, sha256: 1d0843801dffbd905251004fb6a5f3cf5e09206d467ae4b73f493e57ff49f8bc, bytes: 9321, store: repo}
  - {path: summary.log, sha256: 142808e7173191aa6c1cf8704bc72d69164c63a88c63811ffeada423ac879f28, bytes: 1352, store: repo}
---

# Reflink Probe And Fallback Docker Clean-Room Receipt

Scoped Linux Docker run (`in_docker=true`, `git version 2.47.3`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `HEAD 9fa9f835`, uid 0) for issues #1149 and #1150: **PASS**, 102 tests passed (18 re-run as uid 65534), 0 failed, 4 self-skips listed in `receipt.json`. 3 root-skipped permission checks printed their run marker as uid 65534.

Filesystems: tmp `tmpfs`, cargo_target `ext4`, workspace `ext4`, dev_shm `tmpfs`, smoke_probe_source `tmpfs`, smoke_probe_destination `tmpfs`, smoke_probe_same_device `true`, smoke_dev_shm_cross_device `exercised`.

Produced by `verify/scripts/run-v225-reflink-probe-and-fallback-cleanroom.sh`. It covers the suites named in `receipt.json` on Linux only; it does not cover the reflink Supported branch unless the smoke reports it, nor macOS or Windows.

- `arks-vfs.log`: cargo test -p arks-vfs -- --nocapture --test-threads=1 (PASS)
- `arks-g64-cli.log`: cargo test -p arks --test g64_ws_mount_and_fsmonitor_cli -- --nocapture --test-threads=1 (PASS)
- `arks-bin-unit.log`: cargo test -p arks --bin arks -- --nocapture --test-threads=1 clone_cow_helper reflink_probe_text (PASS)
- `arks-cli-e2e.log`: cargo test -p arks --test g44_ws_cli --test ws_spawn_nonempty_dir --test ws_spawn_sparse_981 --test submodule_kinetic_fidelity --test sandbox_os_confinement --test share_cache_workspace_links -- --nocapture --test-threads=1 (PASS)
- `live-smoke.log`: cargo build -p arks, then the Linux arks binary in a fresh repository: `arks ws vfs-probe --json` and text mode must agree; the default probe is a same-filesystem probe of the temp directory (its filesystem and refusal recorded); `--path /dev/shm` probes a destination on another device than the worktree and must report unsupported with EXDEV (os error 18) and no warning; no `.arks-reflink-probe-*` file may remain in the probed directories, the repository, or /dev/shm, and a directory find cannot read fails the check (PASS)
- `g40-check.log`: verify/scripts/check-v2-cleanroom-license.py (PASS)
- `nonroot-prepare.log`: mktemp -d home, cargo home (registry copied), and target for uid 65534 (PASS)
- `nonroot-arks-vfs.log`: as uid 65534 (setpriv): cargo test -p arks-vfs --test reflink_probe --test clone_precheck_equivalence -- --nocapture --test-threads=1 (PASS)
- `nonroot-arks-g64-cli.log`: as uid 65534 (setpriv): cargo test -p arks --test g64_ws_mount_and_fsmonitor_cli -- --nocapture --test-threads=1 (PASS)
