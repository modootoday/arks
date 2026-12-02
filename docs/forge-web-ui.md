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
- **Design system, PWA & web standards:** Ships the unified `arks` vector mark, an embedded **Lucide SVG icon sprite** (`/assets/icons.svg`), fingerprinted static assets, **WCAG 2.2 AA** keyboard/dialog/skip-link baseline, FOUC-free light/dark theming (`theme-init.js`, `color-scheme`, `forced-colors`, print styles), gzip response compression (excluding Git/LFS/WebDAV), `HEAD`/`OPTIONS` (`Allow`) support, i18n message catalogs with `<time>`, and default-ON **Progressive Web App (PWA)** support (`/manifest.webmanifest`, `/sw.js`, `/offline`; opt out with `ARKS_WEB_PWA=false` or `[web] pwa = false`).

![arks serve Repository Code Browser](../assets/images/forge-ui/repo-code-browser.png)

## Collaboration workflows

| Feature | Capabilities |
|---------|--------------|
| **Issues** | Create, edit, delete, filter by state/label, react, and edit or delete comments |
| **Pull Requests** | Draft PR merge guard, reviewers, inline diff review comments, approve/request-changes verdicts, branch protection enforcement, 3-way or squash merge with custom commit message, edit/close/reopen, `.patch` & `.diff` views |
| **Releases** | Tag-backed releases with downloadable assets and SHA-256 checksums |
| **Projects & Wiki** | Built-in Kanban project boards and repository wiki pages |
| **Notifications** | `@mention` inbox tracking across issues and pull requests |

## Agent leases dashboard (`/agents`)

![arks serve Agents & Leases Dashboard](../assets/images/forge-ui/agents-leases.png)

When running multi-session agent workflows against a shared repository, `/agents` provides a live operational view of active revision leases with an RBAC-protected **Force Unlock** action for recovering wedged sessions.

## Verification status

The core embedded SSR Web UI, multi-repo `base_path` rewriting, collaboration forms, archived repository `403` enforcement, and private repository `401` hiding are clean-room verified in Docker (`serve_web_ui_cli` E2E suites + live stock Git 2.39.5 `push`/`clone`/`fsck`). The newer web-platform baseline additions (PWA manifest/service worker, Lucide icon sprite, fingerprinted assets, WCAG 2.2 AA static lint, and gzip compression) ship on the `v1.0`/`v2.0` release lines and are covered by cross-OS CI and live host probes (Docker clean-room receipts pending). See [Completeness](../completion/).

## Next

[Forge security & auth](../forge-security/) [REST API reference](../rest-api/) [Actions & local CI](../actions-ci/) [Self-host](../self-host/) [Operations & deploy](../operations/)
