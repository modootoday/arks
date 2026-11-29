---
title: Performance
description: Clean-room git vs arks timings — parallelism evidence, not slogans
nav_order: 60
sections:
  - read
  - bars
  - {c: chart, name: medians, type: bar, data: m18-journey-ms}
  - {c: chart, name: ratios, type: bar, horizontal: true, data: m18-ratios}
  - {c: chart, name: hardlink-ratios, type: bar, horizontal: true, data: m19-hardlink-ratios}
  - summary
  - docker
  - {c: cta, name: next}
---

# Performance

Side-by-side timings for stock **Git** vs **arks** come from Docker **clean-room verification** used by maintainers. Prefer reading them as **wall-clock evidence on shared journeys** that matter under parallel / multi-session load — not as a product brochure slogan, and **not** how end users run arks.

You run the **native** `arks` CLI on your machine. Docker is the verification venue only.

> [!WARNING]
> This page does **not** advertise a blanket “faster than Git” claim. Cite the receipt when you quote a number. Host laptop timings are advisory only — they are not product-verified. Absolute milliseconds change when seeds grow; **ratios** are the honest compare.

## How to read these numbers

- **Motive link:** Faster single journeys do not by themselves prove contention relief; they are receipts that the native engine stays competitive on the allow-list while concurrency work proceeds elsewhere ([Concurrent sessions](../concurrent-sessions/)).
- **Venue:** pinned clean-room image; in-image stock Git **2.39.5** vs release-profile `arks`.
- **Aggregation:** median wall-clock over 3 iterations (`median_p95`).
- **Ratio:** `arks_median / git_median`. Values below `1.0` mean arks used less wall-clock on that fixture.
- **Bars:** ≤ **0.8×** on every shared journey remains the broad measured bar (**19/19**). ≤ **0.5×** is the stricter bar — historical **8/8** on tip `79fc9bf`; tip after PATH/`exec` alias optimization ([alias PATH/`exec` receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g7-g19-alias-path-exec)) is **partial** (18 journeys ≤0.5× including REVERT **0.4943**, plus `aggressive_na` ALIAS **0.5489**; all **19/19** stay ≤0.8×). Prior revert-unblock receipt ([revert unblock](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111015154-pf5-revert-first-g19-unblock), ALIAS **0.5546** / REVERT **0.5000**) remains archival.

Carrying receipts:

- [Alias PATH/`exec` clean-room receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g007-smart-http-client-g019-comparative-performance-alias-path-exec) — current stricter ≤0.5× status
- [Full clean-room matrix tip `54c9dc2`](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110224814-full-cleanroom-matrix) — full matrix re-evaluation
- [Clean-room remeasure tip `79fc9bf` (historical 8/8)](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g019-comparative-performance-remeasure-pf5-8of8) — charts below
- [Prior carrying tip `875359e`](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110131600-g019-comparative-performance-remeasure-875359e-pf5-8of8)
- [Historical progressive ≤0.5× set](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261109143000-m18-pf4-3-g019-comparative-performance-exit)
- [Full shared-journey baseline (19/19 ≤0.8×)](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261109090000-m17-exit-g019-comparative-performance-measured-19)
- [Alias amortization notes (historical 7/8)](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111001400-fw-pf5-na-amortization-g019-comparative-performance-7of8)
- Journey catalog notes: [verify/matrices/matrix-journey.md](https://github.com/modootoday/arks/blob/main/verify/matrices/matrix-journey.md)

## Claim bars (honesty)

| Target | Result | Evidence |
|--------|--------|----------|
| Full shared-journey suite ≤0.8× | **19/19** measured, N/A-free on latest clean-room run | [alias PATH/`exec` receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g007-smart-http-client-g019-comparative-performance-alias-path-exec) · [historical 8/8 `79fc9bf`](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g019-comparative-performance-remeasure-pf5-8of8) |
| Stricter ≤0.5× bar | Historical **8/8** at `79fc9bf`; tip **partial** (18 ≤0.5× including REVERT **0.4943**, plus ALIAS `aggressive_na` **0.5489**) | [alias PATH/`exec` receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g007-smart-http-client-g019-comparative-performance-alias-path-exec) · [prior unblock](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111015154-pf5-revert-first-g019-comparative-performance-unblock) · [historical 8/8](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g019-comparative-performance-remeasure-pf5-8of8) |

## Median wall-clock (ms)

*Docker clean-room measurement — median ms (Git vs arks). Source: `.spec/evidence/20261110142500-g019-comparative-performance-remeasure-pf5-8of8/`. Prefer ratios across receipts.*

## Ratio (arks / Git)

*Lower ratio = less wall-clock for arks on that clean-room fixture. Charts track tip `79fc9bf`; carrying Clone HTTP ratio is **0.1579** ([historical 8/8 receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g19-remeasure-pf5-8of8)).*

## Sole-Docker hardlink ratio (19/19 ≤0.5×)

*Latest sole-Docker hardlink clean-room run (`9d764d78`, [hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19)): all **19/19** journeys stay at or below 0.5× median wall-clock (`ALIAS` 0.4926, `REVERT` 0.4227).*

## Summary

On tip `79fc9bf`, all 19 shared journeys stay ≤0.5× (historical **8/8**). Absolute ms are not comparable across seed/receipt generations without reading the receipt. Clone HTTP runs through product `arks serve-http` with pack reuse.

> [!NOTE]
> Charts track the latest clean-room timing receipt on disk. When another comparative run lands under `.spec/evidence/`, update `_data/charts/` and this page together — do not invent timings.

## Docker is for verification

| Audience | How arks runs |
|----------|----------------|
| **End users / developers trying the product** | Native `arks` binary (`cargo build -p arks --release` or an installed binary on `PATH`) |
| **Maintainers proving claims** | Docker clean-room compose services (`g016-journey-compare` journey compare, `g019-comparative-performance` comparative timing, and related gates) |

If a page ever sounded like “run arks in Docker,” that was verification framing, not the product runtime.

## Next

[Concurrent sessions](../concurrent-sessions/) [Limits](../limits/) [Getting started](../getting-started/)
