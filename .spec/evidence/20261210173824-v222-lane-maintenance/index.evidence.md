---
id: evidence:root/20261210173824
title: Lane Maintenance Docker Clean-Room Receipt
status: active
created: 2026-12-10T17:39:03Z
updated: 2026-12-10T17:39:03Z
tags: [evidence, clean-room, kinetic, virtual-lanes, maintenance]
rel:
  depends_on: [sot:root/arks-kinetic-virtual-lanes, sot:root/product-verification-clean-room]
files:
  - {path: arks-cli-e2e.log, sha256: 503227beb94ee9ec47a3fc3adfc34a746061f0717d90d69695329369b755f238, bytes: 8442, store: repo}
  - {path: arks-kinetic-unit.log, sha256: 3276556fb28ed41780b96ad49f2d9581bc139caba094ac683d513abdcd10484a, bytes: 13122, store: repo}
  - {path: arks-revset.log, sha256: 8694d549ceb43f33b686ef60bb01256a4450d5a003831292a181b5562d186652, bytes: 4004, store: repo}
  - {path: g40-check.json, sha256: f7f08a849df6178cfbcb9ac4c948f6d3cde061e4650f1c945c404fb0404ac0ca, bytes: 500, store: repo}
  - {path: g40-check.log, sha256: 32f026c66a29a3897bd9b8aa6955b1dfb626870c44343071e3cb0982c0d6e82e, bytes: 105, store: repo}
  - {path: live-smoke.log, sha256: 51ac9462f18add3312bb592ceb6fb4f03f634272f8d99da28f146e8544caf4c1, bytes: 5981, store: repo}
  - {path: receipt.json, sha256: 133cb56e113d6f1a436e94fb12db20bc9f88624b0d98a81d9c574440f7370bff, bytes: 3661, store: repo}
  - {path: summary.log, sha256: 20ae156551a492990cb3b99b8f45ab1ea1e59f50085724417398bc7f58b20b23, bytes: 868, store: repo}
---

# Lane Maintenance Docker Clean-Room Receipt

Scoped Linux Docker run (`in_docker=true`, `git version 2.47.3`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `HEAD d0a00710`) for issues #898-#908 and #927-#929: **PASS**, 259 tests passed, 0 failed.

Produced by `verify/scripts/run-v222-lane-maintenance-cleanroom.sh`. It covers the suites named in `receipt.json` only; it is not a full-matrix or G40-G70 receipt.

- `arks-kinetic-unit.log`: cargo test -p arks-kinetic --lib (PASS)
- `arks-revset.log`: cargo test -p arks-revset (PASS)
- `arks-cli-e2e.log`: cargo test -p arks --test kinetic_lanes_cli --test kinetic_lanes_concurrent_and_swarm --test lane_landed_base --test lane_revset_spelling --test lane_commit_hook_restage --test swarm_integrate_skip_landed --test history_trailer_off --test lane_retire --test share_cache_workspace_links --test stash_reflog_selector --test git_index_file_env --test lane_landed_marker --test lane_stale_state --test lane_keeps_user_staging (PASS)
- `live-smoke.log`: Linux arks binary: disjoint lane commits, lane()/lanes() revisions, trailer off, stash selector and alternate index when present, lane base advance and retire, stock git fsck --full --strict (PASS)
- `g40-check.log`: verify/scripts/check-v2-cleanroom-license.py (PASS)
