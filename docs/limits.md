---
title: Limits
description: What arks does not claim on the public product surface
nav_order: 70
schema: {faq: auto}
sections:
  - scope
  - storage
  - concurrency
  - {c: faq, name: partial}
  - perf
  - deeper
  - {c: cta, name: next}
---

# Limits

arks aims for Git-compatible CLI use with the same `.git` on disk, aimed at multi-session revision contention. These pages stay short about what is **not** claimed, so you can decide whether to try it.

## Out of product scope here

- Agent frameworks, orchestrators, and IDE products (arks is the **revision** layer those systems call)
- Embedding Tcl/Tk desktop pixel GUIs inside the CLI binary (note: `arks gui` / `citool` provide native terminal workflows and `arks gitk` provides a native 3-pane terminal TUI plus `--web` local loopback SVG graph viewer rather than Tcl/Tk windows)
- Unrelated companion tools (`scalar` and the trimmed `arks host-env` cloud-sync probe); note that native Git LFS v1 client (`arks lfs`) and `arks serve` LFS server (`/info/lfs/*`) **are** supported and clean-room verified
- Claiming WAN "secure by default" self-host without TLS/ops; see [Self-host](../self-host/) (`arks serve` umbrella; ops owns firewall/DNS/reverse-proxy TLS off localhost; in-process SSH/TLS cover their evidenced scopes only)
- Treating `arks hub serve` as the primary host, or overstating partial surfaces beyond their clean-room receipts; see [Completeness](../completion/)
- Shipping arks as a Docker-based end-user runtime; the product is the **native CLI**
- Absolute SHA-1 collision **immunity**, full cloud-sync safety on `.git`, third-party browser OAuth UX, and external registry publish timing; documented out-of-scope / advisory / owner-policy (see [Git vs arks](../git-vs-arks/))

## Storage

- In Git-compatible mode, the **object store is filesystem `.git`**.
- arks never silently replaces Git objects with a proprietary object store.

## Concurrency honesty

- Product leases and high-concurrency / shared-index paths are **not** a warranty that every multi-writer race is solved.
- Live third-party forge throughput, Checks, and merge-queue behavior are not claimed as product SLOs.
- See [Concurrent sessions](../concurrent-sessions/) for the motivation and tradeoffs.

## Partial or refused features

### Partial clone / dumb push?

`--depth` shallow clones work on pack transports (smart HTTP, SSH, `git://`). Partial-clone `--filter=blob:none`, `--filter=tree:0`, `tree:<n>`, `blob:limit`, `object:type`, `combine:`, and `sparse:oid=<hex>` (promisor + `extensions.partialClone`) are supported on pack transports; `blob:limit=*` and other unlisted filter specs fail closed. Dumb HTTP **push** uses a WebDAV write subset (`LOCK`/`MKCOL`/`PUT`/`MOVE`/`DELETE`), including empty-refspec deletes (`push :<ref>`), verified against stock Apache `mod_dav`. Smart-pack `push --force-with-lease` and `--push-option` are supported; dumb HTTP lease uses a CAS-over-DAV subset (`LOCK` + re-`GET` tip), while `--push-option` stays smart-only. Mixed sha1↔sha256 remotes fail closed (no OID rewrite).

### Commit and tag signing?

SSH create/verify for commit `gpgsig` works natively (`gpg.format=ssh`). OpenPGP and X.509 commit signing (`gpg.format=openpgp` / `x509`) plus `tag -s` / `verify-tag` are clean-room verified via spawned `gpg` / `gpgsm`; hosted forge signature verification UX is out of scope.

### Credentials?

Helper / askpass / TTY / first-party OS wallets (`wincred` / `libsecret` / `osxkeychain`) plus RFC 8628 OAuth Device Flow (`arks auth login --web`) are supported; embedded third-party browser OAuth UX is out of scope.

### Interactive / patch?

Hunk-level `add -p` (TTY or `ARKS_ADD_PATCH_ANSWERS`), `add -i` menu, `add -e`, `stash -p`, and `rebase -i` via sequence/editor fallback are supported. `clone --bundle-uri` accepts local paths and `http(s)://` with concurrent-lock and `Content-Length` checks. Checkout honors stock `filter.*.smudge` and native `filter=lfs`. `fsck` refuses OID mismatches; SHA-1 uses collision **detect+refuse** (`sha1collisiondetection`); absolute collision immunity remains out of scope; SHA-256 porcelain is supported. See [Git vs arks](../git-vs-arks/).

### Alias coverage?

Unimplemented commands fail closed (non-zero, no repo mutation). See [Alias `git` → `arks`](../alias-git-arks/).

### Aggressive ≤0.5× journeys?

All **19/19** measured clean-room journeys meet the ≤0.8× wall-clock target, and the sole Docker hardlink run reaches **19/19** at ≤0.5× (prior partial alias-overhead receipts remain archived). Absolute SHA-1 collision **immunity** remains out of scope (detect+refuse is the verified bar). See [Performance](../performance/).


### Live harnesses?

Live third-party forge harnesses skip when secrets are absent and never report synthetic passes. For maintainer dry-run and environment wiring notes, see [Forge scale harness](../forge-scale/).

## Performance wording

This site does **not** claim “faster than Git” (or leaner / higher-throughput) as marketing. Comparative clean-room measurements belong next to their receipts — see [Performance](../performance/).

## Where deeper design lives

Normative specs and verification harnesses live in the source tree under `.spec/` and `verify/`. They are maintainer material; this site stays a human product narrative.

Source: [modootoday/arks](https://github.com/modootoday/arks)

## Next

[Completeness](../completion/) [Self-host](../self-host/) [Ports](../ports/) [Git vs arks](../git-vs-arks/) [Getting started](../getting-started/) [Concurrent sessions](../concurrent-sessions/) [Contribute](../contribute/)
