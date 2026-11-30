---
title: Forge Web UI
description: Single-binary server-rendered Web UI under arks serve for multi-repo browsing, PR reviews, Issues, Releases, Kanban, and agent leases
nav_order: 42
sections:
  - start
  - multirepo
  - collaboration
  - agents
  - verification
  - {c: cta, name: next}
---

# Forge Web UI

`arks serve` includes an **embedded server-rendered (SSR) Web UI** compiled directly into the single `arks` binary with zero external CDN dependencies and a strict Content Security Policy. Opt out anytime with `--no-web-ui`.

## Launch a single-repo or multi-repo forge

```bash
# Single repository:
arks serve /path/to/my-repo.git

# Multi-repository directory root (recommended for teams):
arks serve --root /srv/arks/repos
```

By default, `arks serve` coexists cleanly with Smart HTTP Git (`clone`/`fetch`/`push`), in-process SSH, Git LFS, and the REST API on the same host.

## Multi-repository dashboard and browsing

![arks serve Multi-Repo Forge Dashboard](../assets/images/forge-ui/multi-repo-dashboard.png)

- **Root dashboard (`/`):** Lists visible repositories with search and navigation headers, plus RBAC-gated `/new-repo` creation and Danger Zone repository deletion.
- **Reverse-proxy subpath support (`base_path`):** All links, forms, and assets automatically rewrite when served behind a path prefix (for example `/git`).
- **Cross-repository search (`/search`):** Search across accessible repositories while automatically excluding private repositories from unauthenticated or unauthorized users.
- **Code browser & web editor:** Browse trees, blobs, commit history, branches, tags, and diffs; edit files, create branches/tags, and commit directly from the browser.
- **GFM & live preview:** Renders GitHub Flavored Markdown with HTMX preview support.
- **Archives & feeds:** Download `.tar.gz` or `.zip` source archives, view raw commit `.patch` links, and subscribe via Atom feeds.

![arks serve Repository Code Browser](../assets/images/forge-ui/repo-code-browser.png)

## Collaboration workflows

| Feature | Capabilities |
|---------|--------------|
| **Issues** | Create, edit, delete, filter by state/label, react, and edit or delete comments |
| **Pull Requests** | Draft PR merge guard, reviewers, inline diff review comments, approve/request-changes verdicts, branch protection enforcement, 3-way or squash merge with custom commit message, edit/close/reopen, `.patch` & `.diff` views |
| **Releases** | Tag-backed releases with downloadable assets and SHA-256 checksums |
| **Projects & Wiki** | Built-in Kanban project boards and repository wiki pages |
| **Notifications** | `@mention` inbox tracking across issues and pull requests |

## Agent leases & Kinetic Graph UI (`/agents`, `/graph`, `/stacks`, `/agents/topology`)

![arks serve Agents & Leases Dashboard](../assets/images/forge-ui/agents-leases.png)

When running multi-session and Kinetic Mode workflows against a shared repository, `arks serve` (and the local `arks ui` launcher) expose four zero-Node, strict-CSP (`default-src 'self'`) operational views:

- **`/agents`:** Live view of active revision leases with an RBAC-protected **Force Unlock** action for recovering wedged sessions.
- **`/graph` (`arks ui`):** Interactive SVG/Canvas commit graph with drag-and-drop non-blocking rebase, `ChangeUid` evolution inter-diffs, and a visual `K-Journal` undo scrubber.
- **`/stacks`:** Native Stacked PR group dashboard with per-commit badges and one-click bottom-PR landing (`land-bottom`).
- **`/agents/topology`:** Real-time multi-agent workspace, intent lease, and swarm convergence topology view.

See [Stacks, `push --onto` & Kinetic UI](../kinetic-forge-ui/) for CLI pairing (`arks ui`, `arks stack submit`, `arks sl --live`).

## Verification status

The embedded SSR Web UI, multi-repo `base_path` rewriting, collaboration forms, archived repository `403` enforcement, private repository `401` hiding, and Zero-Node Kinetic Graph UI (`/graph`, `/stacks`, `/agents/topology`, local `arks ui`, DAST `0` findings, 120-request Keep-Alive soak `fd_delta=0`) are clean-room verified in Docker ([stacked PR & UI receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129175500-v200-g47-stacked-pr-and-ui-security/receipt.json)). See [Completeness](../completion/).

## Next

[Stacks, push --onto & UI](../kinetic-forge-ui/) [Forge security & auth](../forge-security/) [REST API reference](../rest-api/) [Actions & local CI](../actions-ci/) [Self-host](../self-host/) [Operations & deploy](../operations/)
