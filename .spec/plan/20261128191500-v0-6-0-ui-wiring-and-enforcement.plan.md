---
id: plan:root/20261128191500
title: v0.6.0 UI wiring, archived enforcement, unified REST writes, and CLI color parity plan (D1–D6)
status: archived
created: 2026-11-28T19:15:00Z
updated: 2026-11-28T19:15:00Z
tags: [plan, v0-6-0, ui-wiring, enforcement, cli-color]
rel:
  governed_by:
    - sot:root/v0-6-0-ui-wiring-and-enforcement
---

# v0.6.0 Delivery Plan (Round 1, Epics D1–D6)

| Wave | Branch | Epics | Items Covered | Verification |
|------|--------|-------|---------------|--------------|
| **Wave 0** | `agy/docs/v060-ui-wiring-and-enforcement-sot` | Spec-First | SoT + Plan | `Public surface` + `History` CI |
| **Wave 1** | `agy/server/v060-ui-wiring-and-enforcement` | D1–D5 | #1–#14 | `arks-server` unit + `serve_web_ui_cli` + `onboarding_cli` + 3-OS CI |
| **Wave 2** | `agy/verify/v060-cleanroom` | D6 | Docker clean-room gate & receipt | `arks-verify-m1:0.1.0` PASS receipt + SoT promotion + `docs/completion.md` |
