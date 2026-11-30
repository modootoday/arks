# Contributing

Thank you for considering a contribution to **arks** (**arks for Git**).

Human-facing guidance lives on the documentation site:

- [Contribute](docs/contribute.md): bug reports, documentation updates, and maintainer paths
- [Getting started](docs/getting-started.md): installation, native build, and first commands
- [Release channels](docs/release.md): OIDC environments, tag dry-run, and draft releases
- [Forge scale harness](docs/forge-scale.md): secrets-gated live smoke dry-run vs receipt-only runs
- [Git vs arks](docs/git-vs-arks.md): feature comparison and verification status
- [Limits](docs/limits.md): explicit scope boundaries and non-goals

## Target Branches

- **`main`** — public documentation (`docs/`, `README.md`, `CONTRIBUTING.md`), [`https://arks.build/`](https://arks.build/), and shared control-plane workflows. Docs-only PRs use CI fast-pass without Rust rebuilds; do not duplicate public-site edits onto `v1.0` or `v2.0`.
- **`v1.0`** — `1.x` GA LTS maintenance line (feature-frozen: security fixes, bug fixes, and `1.x` stability hardening; planned EOL `2027-11-30`).
- **`v2.0`** — active next-major (`2.x`) development line.

Bug, security, and crate/dependency fix PRs declare cross-branch propagation intent with a `port/*` label (`port/all-active`, `port/<line>`, or `port/none` with a `Port-Waiver:` explanation).

For maintainer and agent governance, start at [`AGENTS.md`](AGENTS.md). Keep issues, pull requests, and committed documentation in English. Keep secrets out of the repository tree. Clean-room Docker runs prove verified claims; never fabricate passing results for secrets-gated live checks.

For security reports and coordinated multi-line remediation, see [`SECURITY.md`](SECURITY.md).
