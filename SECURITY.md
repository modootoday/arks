# Security Policy

## Reporting a Vulnerability

Please report security vulnerabilities **privately** via GitHub Security Advisories for this repository:

https://github.com/modootoday/arks/security/advisories/new

Do **not** open a public issue for security reports.

When reporting, include enough detail to reproduce the issue. Do **not** include secrets, credentials, private keys, tokens, or unredacted private evidence beyond what is strictly needed to demonstrate the vulnerability.

## Supported Versions

Security fixes are coordinated across all active release lines and tracked via weekly multi-branch OSV.dev audits and automated cross-line backporting:

| Release Line | Branch | Status | Support Scope |
|--------------|--------|--------|---------------|
| `2.x` (current `v2.2.3`, starting at `v2.0.0`) | `v2.0` | Active GA Release Line | Security fixes, bug fixes, and `2.x` feature releases |
| `1.x` (starting at `v1.0.0`, latest `1.3.x`) | `v1.0` | Active GA LTS Maintenance (Feature-Frozen) | Security fixes, bug fixes, and `1.x` stability hardening (planned EOL: `2027-11-30`) |
| Control Plane & Docs | `main` | Active Default Branch | Kept OSV CVE-0 alongside active release lines |
| `0.x` (pre-1.0) | — | End of Life | Superseded by `1.x` / `2.x` |

## Coordinated Multi-Line Remediation

- Confirmed vulnerabilities affecting shared crates or dependencies are developed in a private advisory fork when embargoed and remediated across **every** affected active release line before coordinated patch releases are tagged.
- Public bug and security fixes declare explicit cross-branch propagation intent (`port/all-active`, `port/<line>`, or documented `port/none` waiver) so fixes landed on one line are automatically ported to all other affected lines.
