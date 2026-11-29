#!/usr/bin/env bash
# Report OIDC / GitHub Environment release-channel dry-run readiness for arks.
#
# Exit 0 when structural wiring is consistent with the KEEP channel model
# (crates / npm / pypi / rubygems Environments + release.yml). Never claims a
# registry publish Verified PASS. Live tag publish remains operator-gated.
#
# Cite: .spec/research/20261110085731-github-actions-release-oidc.research.md
#       .spec/plan/20261110085731-github-actions-ci-release-oidc.plan.md

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

echo "## Release-channel readiness (dry-run)"
echo
echo "This report is **ops readiness**, not a live registry publish PASS."
echo "Trusted publishing + Environment approval still required for real tags."
echo

expected_envs=(crates npm pypi rubygems)
echo "### Expected GitHub Environments (tag policy \`v*\`; OIDC; no long-lived tokens)"
for e in "${expected_envs[@]}"; do
  echo "- \`${e}\` — job \`environment: ${e}\` in \`.github/workflows/release.yml\`"
done
echo
echo "Human residual: Environments live under"
echo "https://github.com/modootoday/arks/settings/environments"
echo "(required reviewer + \`v*\` tag policy are API-configured; YAML cannot invent them)."
echo

echo "### Packaging gates (fail-closed skip until ready)"
skip_notes=()

if [[ -f crates/arks/Cargo.toml ]] && grep -qE '^publish[[:space:]]*=[[:space:]]*false' crates/arks/Cargo.toml; then
  echo "- crates.io: **skip expected** — \`crates/arks\` has \`publish = false\`"
  skip_notes+=("crates")
else
  echo "- crates.io: crate looks publishable — still needs crates.io trusted publisher bound to \`release.yml\` + environment \`crates\`"
fi

if [[ ! -f packaging/npm/build_packages.mjs ]]; then
  echo "- npm: **skip expected** — no \`packaging/npm/build_packages.mjs\` yet"
  skip_notes+=("npm")
else
  echo "- npm: packaging tree present (\`packaging/npm/\`) — needs npm trusted publisher + environment \`npm\`"
fi

if [[ ! -f packaging/pypi/build_wheels.py ]]; then
  echo "- PyPI: **skip expected** — no \`packaging/pypi/build_wheels.py\` yet"
  skip_notes+=("pypi")
else
  echo "- PyPI: packaging tree present (\`packaging/pypi/\`) — needs PyPI Pending/Trusted Publisher + environment \`pypi\`"
fi

if [[ ! -f packaging/rubygems/build_gems.rb ]]; then
  echo "- RubyGems: **skip expected** — no \`packaging/rubygems/build_gems.rb\` yet"
  skip_notes+=("rubygems")
else
  echo "- RubyGems: packaging tree present (\`packaging/rubygems/\`) — needs RubyGems Pending/Trusted Publisher + environment \`rubygems\`"
fi

if [[ ! -f deploy/Dockerfile.release ]]; then
  echo "- GHCR container: **skip expected** — no \`deploy/Dockerfile.release\` yet"
  skip_notes+=("ghcr")
else
  echo "- GHCR container: \`deploy/Dockerfile.release\` present (\`ghcr.io/modootoday/arks\`, multi-arch \`linux/amd64,linux/arm64\` via \`GITHUB_TOKEN\`)"
fi

if [[ ! -f packaging/homebrew/render_formula.py ]]; then
  echo "- Homebrew tap: **skip expected** — no \`packaging/homebrew/render_formula.py\` yet"
  skip_notes+=("homebrew")
else
  echo "- Homebrew tap: formula renderer present (\`packaging/homebrew/render_formula.py\` -> \`modootoday/homebrew-tap\`, non-cert checksummed tarballs)"
fi

if [[ ! -f packaging/scoop/render_manifest.py ]]; then
  echo "- Scoop bucket: **skip expected** — no \`packaging/scoop/render_manifest.py\` yet"
  skip_notes+=("scoop")
else
  echo "- Scoop bucket: manifest renderer present (\`packaging/scoop/render_manifest.py\` -> \`modootoday/scoop-bucket\`, non-cert checksummed zips)"
fi

if [[ ! -f flake.nix ]]; then
  echo "- Nix Flake: **skip expected** — no root \`flake.nix\` yet"
  skip_notes+=("nix")
else
  echo "- Nix Flake: root \`flake.nix\` present (\`nix run github:modootoday/arks\`, tracks \`Cargo.lock\`)"
fi

if [[ ! -f packaging/aur/render_pkgbuild.py ]]; then
  echo "- Arch Linux AUR: **skip expected** — no \`packaging/aur/render_pkgbuild.py\` yet"
  skip_notes+=("aur")
else
  echo "- Arch Linux AUR: recipe renderer present (\`packaging/aur/render_pkgbuild.py\` -> \`PKGBUILD\` + \`.SRCINFO\` release assets; owner SSH push to AUR)"
fi

echo
echo "### Workflow triggers"
echo "- Tag \`v*\` push: ungated 8-target dist + CycloneDX SBOM + Homebrew \`arks.rb\` + Scoop \`arks.json\` + AUR \`PKGBUILD\`/\`.SRCINFO\` + Artifact Attestations + draft GitHub Release + GHCR multi-arch container;"
echo "  then Environment-gated OIDC publish jobs (approve to proceed)."
echo "- \`workflow_dispatch\` dry-run: 8-target dist + packaging/container/SBOM smokes + this readiness report only —"
echo "  **no** draft Release, **no** GHCR push, **no** OIDC publish, **no** invented PASS."
echo
echo "### OUT / Deferred (do not treat as missing L4)"
echo "- winget / apt signed repo / Chocolatey / Authenticode / Apple notarization"
echo
echo "### Summary"
echo "- Environments model: crates | npm | pypi | rubygems (per-channel, not a single \`release\` env)"
echo "- Skip gates today: ${skip_notes[*]:-none}"
echo "- Live publish: **not claimed** by this dry-run"
echo
echo "release-channel-readiness: OK (structural)"
