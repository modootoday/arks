---
id: evidence:root/20261208213534
title: VL5 Docker Clean-Room Receipt — Kinetic Virtual Lanes & 2.2.0 Skills
status: active
created: 2026-12-08T21:47:56Z
updated: 2026-12-08T21:49:37Z
tags: [evidence, clean-room, vl5, kinetic, virtual-lanes, bookmark, worktree, share-cache]
rel:
  depends_on: [sot:root/arks-kinetic-virtual-lanes, plan:root/20261208090500, sot:root/product-verification-clean-room]
files:
  - {path: arks-agent.log, sha256: 03e8dd187faa620a89363b8e4a3a3ba7f5f5016e72cec4b12cecb5af375fc0ca, bytes: 3622, store: repo}
  - {path: arks-cli-e2e.log, sha256: ba4bfed1c9c55c5e4ff29ea2a723ba481c8c6d5726b668d6e6a763db0238f6a8, bytes: 3717, store: repo}
  - {path: arks-kinetic-unit.log, sha256: 3d3405d27ff10f665bbd34cb6e726ffc39461a5f3c5163eab1c07d8b8e20d954, bytes: 15178, store: repo}
  - {path: arks-lease.log, sha256: f25ddb52f7dd97d2c73ab073a51e160c3af891e7a80d48431914a8962c6db3f6, bytes: 5319, store: repo}
  - {path: g40-check.log, sha256: 28d782be87545b02b603dcc10656491270d350fd367e84306cc5408036069776, bytes: 105, store: repo}
  - {path: live-smoke.log, sha256: bc4824e30c4ed168cb5bc84643f5f6371043abdef4bc6fc9bafed1ca4e1bf23c, bytes: 2516, store: repo}
  - {path: receipt.json, sha256: e495c97d4eb76f5e340ce94975ad4dfc8139c5965909f46d04f9b4c59145b91c, bytes: 2913, store: repo}
  - {path: summary.log, sha256: 700ca13c99e4881eb71eee38ed66717db1983159004f78149d9630108e9d0556, bytes: 461, store: repo}
---

# VL5 Docker Clean-Room Receipt — Kinetic Virtual Lanes & 2.2.0 Skills

Authoritative Linux Docker clean-room verification bundle (`arks-verify-m1:0.1.0`, `git version 2.47.3`, `rustc 1.99.1`, `HEAD 5a525ba2`) for [[sot:root/arks-kinetic-virtual-lanes]] and [[plan:root/20261208090500]] Phase VL5.

- `receipt.json` — Structured machine receipt (`244/244` tests PASS, `0` `G40` violations, live Linux binary smoke PASS)
- `summary.log` — Environment and stage summary
- `arks-kinetic-unit.log` — `arks-kinetic` unit tests (`137/137` PASS)
- `arks-lease.log` — `arks-lease` unit + integration (`51/51` PASS)
- `arks-agent.log` — `arks-agent` `2.2.0` skills & 7-manifest tests (`33/33` PASS)
- `arks-cli-e2e.log` — `arks` CLI E2E suites (`23/23` PASS)
- `live-smoke.log` — Live Linux `arks` smoke (`lane`, `ARKS_LANE`, `lease --lane`, `bookmark`, `worktree`/`ws`, `--share-cache`, `git fsck`)
- `g40-check.log` — `check-v2-cleanroom-license.py` (`0` violations)
