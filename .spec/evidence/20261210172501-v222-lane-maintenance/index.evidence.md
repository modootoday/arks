---
id: evidence:root/20261210172501
title: Lane Maintenance Docker Clean-Room Receipt
status: active
created: 2026-12-10T17:25:37Z
updated: 2026-12-10T17:25:37Z
tags: [evidence, clean-room, kinetic, virtual-lanes, maintenance]
rel:
  depends_on: [sot:root/arks-kinetic-virtual-lanes, sot:root/product-verification-clean-room]
files:
  - {path: arks-cli-e2e.log, sha256: 5a612a47781b401bc3eca43538728c92a887eec3df07eeed20d9659aea576065, bytes: 7390, store: repo}
  - {path: arks-kinetic-unit.log, sha256: 772f05d79ca4ff19cf58a4d90efc1196bb6feb970c1010895afefcc002c86503, bytes: 13122, store: repo}
  - {path: arks-revset.log, sha256: 4a3964bc5c9fefb42d8204594e2ca5983bbadb69de1928fba7c06a8e95277e3e, bytes: 4004, store: repo}
  - {path: g40-check.json, sha256: eef3febc8d0e6c532adf4334312c10a8ceae95c1b767d760f64025f0d638ac48, bytes: 500, store: repo}
  - {path: g40-check.log, sha256: da70af4ef56f15e09704fce93a6d1ddfdb1f17cd667df837e34a50bb2df9cd9e, bytes: 105, store: repo}
  - {path: live-smoke.log, sha256: cd3ef98dda10da072ede90924414ccdf3ea4acf71fe98c2d7ca8ad4f31abe969, bytes: 5981, store: repo}
  - {path: receipt.json, sha256: 6b26b1784fdc7741e5e649e5ce5f06e60c098f2ef6d431eb761476d96e38c696, bytes: 3562, store: repo}
  - {path: summary.log, sha256: 81bf2dd52e85c1f79783f18eb2c68c0221a4bad340a283684f3fd25701afaa2a, bytes: 827, store: repo}
---

# Lane Maintenance Docker Clean-Room Receipt

Scoped Linux Docker run (`in_docker=true`, `git version 2.47.3`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `HEAD c3cbe99e`) for issues #898-#906 and follow-ups #927-#929: **PASS**, 247 tests passed, 0 failed.

Produced by `verify/scripts/run-v222-lane-maintenance-cleanroom.sh`. It covers the suites named in `receipt.json` only; it is not a full-matrix or G40-G70 receipt.

- `arks-kinetic-unit.log`: cargo test -p arks-kinetic --lib (PASS)
- `arks-revset.log`: cargo test -p arks-revset (PASS)
- `arks-cli-e2e.log`: cargo test -p arks --test kinetic_lanes_cli --test kinetic_lanes_concurrent_and_swarm --test lane_landed_base --test lane_revset_spelling --test lane_commit_hook_restage --test swarm_integrate_skip_landed --test history_trailer_off --test lane_retire --test share_cache_workspace_links --test stash_reflog_selector --test git_index_file_env --test lane_landed_marker (PASS)
- `live-smoke.log`: Linux arks binary: disjoint lane commits, lane()/lanes() revisions, trailer off, stash selector and alternate index when present, lane base advance and retire, stock git fsck --full --strict (PASS)
- `g40-check.log`: verify/scripts/check-v2-cleanroom-license.py (PASS)
