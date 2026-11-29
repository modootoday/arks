#!/usr/bin/env python3
"""Generate a CycloneDX 1.5 dependency and license SBOM for arks.

Enforces supply-chain invariants (zero gix crates, zero celir crates).
Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import datetime
import json
import subprocess
from pathlib import Path


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate CycloneDX 1.5 SBOM for arks")
    parser.add_argument("--out", type=Path, required=True, help="Output JSON file path")
    parser.add_argument("--version", default=None, help="Override top-level application version")
    args = parser.parse_args()

    meta = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--locked", "--format-version", "1"],
            text=True,
        )
    )

    app_version = args.version
    components = []
    for pkg in sorted(meta.get("packages", []), key=lambda p: (p["name"], p["version"])):
        name = pkg["name"]
        ver = pkg["version"]
        assert not name.startswith("gix"), f"Forbidden gix crate: {name}"
        assert "celir" not in name.lower(), f"Forbidden celir crate: {name}"
        if name == "arks" and app_version is None:
            app_version = ver
        components.append(
            {
                "type": "library",
                "name": name,
                "version": ver,
                "licenses": [{"expression": pkg.get("license") or "UNKNOWN"}],
                "purl": f"pkg:cargo/{name}@{ver}",
            }
        )

    sbom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "timestamp": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "component": {
                "type": "application",
                "name": "arks",
                "version": app_version or "unknown",
                "licenses": [{"expression": "Apache-2.0 OR MIT"}],
            },
        },
        "components": components,
    }

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")
    print(f"Generated CycloneDX 1.5 SBOM at {args.out} ({len(components)} components, 0 gix, 0 celir)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
