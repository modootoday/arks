---
name: stacked-pr
description: "Decompose multi-layer engineering work into small stacked pull requests using arks, chain branch bases (--base), declare Depends on #PR links, restack cleanly after upstream merges, and accelerate stacks with ChangeUid-tracked arks bookmark and arks lane commit/push on v2.x. Use when implementing multi-file features, refactors, or stacked PR workflows on v1.x or v2.x arks."
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v1,v2"
---

# Stacked PR Workflow with `arks`

Replace flat fan-out PRs off `main` and monolithic 1,000-line PRs with small, reviewable **stacked PRs** where each layer builds directly on its parent branch.

## 1. Decompose Work Into 2-4 Reviewable Layers

Split non-trivial changes bottom-up before writing code:

1. **Layer 1 (`base: main`):** Spec, schema/migrations, domain types, and pure unit tests (`feat/<topic>-01-model`).
2. **Layer 2 (`base: feat/<topic>-01-model`):** Core engine, API routes, or CLI plumbing (`feat/<topic>-02-core`).
3. **Layer 3 (`base: feat/<topic>-02-core`):** UI, integration tests, and user docs (`feat/<topic>-03-ui`).

Keep each PR focused on a single concern (`<= 300-400` net lines whenever practical).

## 2. Create and Push Stacked Branches (`arks v1.x` & `v2.x`)

```sh
# Layer 1 off main
arks fetch origin
arks checkout -b feat/auth-01-model origin/main
# ... commit Layer 1 ...
arks push -u origin feat/auth-01-model
arks pr create --base main --head feat/auth-01-model \
  --title "feat(auth): add session token model" \
  --body "Layer 1 of auth stack."

# Layer 2 stacked directly on Layer 1
arks checkout -b feat/auth-02-api feat/auth-01-model
# ... commit Layer 2 ...
arks push -u origin feat/auth-02-api
arks pr create --base feat/auth-01-model --head feat/auth-02-api \
  --title "feat(auth): add OAuth callback endpoint" \
  --body "Depends on #101\n\nLayer 2 of auth stack."
```

Rules:
- Always set `--base <parent-branch>` so diffs show only the current layer's delta.
- Always include `Depends on #<parent-pr>` in the PR description so both human reviewers and automated topology tools recognize the stack even when a PR targets `main`.
- Never force-push `main` or shared base branches; use `arks push --force-with-lease` on your own feature branches only.
- Note: `arks hub pr ...` is an equivalent alias for `arks pr ...`.

## 3. Restack After Updating or Merging an Upstream Layer

### When Layer 1 receives review edits (still open)
```sh
arks checkout feat/auth-02-api
arks rebase feat/auth-01-model
arks push --force-with-lease origin feat/auth-02-api
```

### When Layer 1 merges into `main`
```sh
arks fetch origin
arks checkout feat/auth-02-api
arks rebase --onto origin/main feat/auth-01-model feat/auth-02-api
arks push --force-with-lease origin feat/auth-02-api
# Retarget PR #102 base to main via your forge CLI or web UI
```

## 4. Optional `arks v2.x` Kinetic Acceleration (`bookmark` + `lane`)

When running `arks` 2.x (`arks --version` reports `2.x`) on a Kinetic-enabled repo (`arks kinetic enable`):
- **Draft & restack without branch juggling:** `arks sl`, `arks draft -m "..."`, `arks amend --to <change-uid>`, `arks absorb`.
- **`ChangeUid`-tracked bookmarks (`arks bookmark`):**
  ```sh
  arks bookmark create feat/auth-01-model -r @
  arks bookmark track feat/auth-01-model@origin
  arks bookmark list --json
  ```
  Bookmarks track `ChangeUid` automatically across `arks amend`, `arks absorb`, `arks split`, `arks fold`, `arks lane commit`, and `arks stack sync`, while staying bidirectionally synced with `refs/heads/<name>`. If an external `git` update creates divergence (`RefState::Conflicted`), resolve explicitly via `arks bookmark move <name> --to <rev>` (pass `--allow-backwards` when moving non-fast-forward) or manage names with `arks bookmark rename` / `arks bookmark delete`.
- **Single-directory lane stacks (`arks lane`):** Isolate per-feature changes in one working directory and ship each lane independently:
  ```sh
  arks lane create auth-layer --intent "Session token model"
  arks lane assign crates/auth/model.rs --lane auth-layer
  arks lane commit auth-layer -m "feat(auth): add session token model"
  arks lane push auth-layer --onto main
  ```
- **One-command stack PR sync & portable notes:** Sync an entire linear stack into linked forge PRs via `arks stack submit --trunk main` and `arks stack sync --trunk main`, land disjoint trunk updates with `arks push origin --onto main`, and keep `Arks-Change-Id` trailers + `refs/notes/arks/meta` intact (`arks history status --json`).
