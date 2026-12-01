#!/usr/bin/env python3
"""Public Surface Drift & Consistency Auditor for modootoday/arks.

Checks alignment between the live main tree (Cargo.toml, scripts/, deploy/,
docs/*.md) and the public surface (README.md, docs/_data/nav/main.yml,
docs/_layouts/, docs/_includes/).

Exit code 0 when no hard errors are found; non-zero on hard surface drift.
"""
from __future__ import annotations

import argparse
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
DOCS = ROOT / "docs"
HANGUL_RE = re.compile(r"[\uAC00-\uD7A3\u1100-\u11FF\u3130-\u318F]")
# Pages intentionally omitted from main navigation
NAV_EXCLUDED = {
    "404.md",
    "index.md",
    "search.md",
    "journey-compare.md",
}


def read_text(path: pathlib.Path) -> str:
    return path.read_text(encoding="utf-8")


def parse_workspace_version() -> str:
    cargo = read_text(ROOT / "Cargo.toml")
    m = re.search(r'\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"', cargo, re.MULTILINE)
    return m.group(1) if m else "unknown"


def audit() -> tuple[list[str], list[str], dict[str, object]]:
    errors: list[str] = []
    warnings: list[str] = []
    stats: dict[str, object] = {}

    ws_version = parse_workspace_version()
    stats["workspace_version"] = ws_version

    # 1. Check all docs/*.md are linked in docs/_data/nav/main.yml
    nav_text = read_text(DOCS / "_data" / "nav" / "main.yml")
    nav_urls = set(re.findall(r"url:\s*([^\s,}]+)", nav_text))
    doc_pages = sorted(p.name for p in DOCS.glob("*.md"))
    stats["docs_page_count"] = len(doc_pages)

    orphans: list[str] = []
    for name in doc_pages:
        if name in NAV_EXCLUDED:
            continue
        slug = "/" + name[:-3] + "/"
        if slug not in nav_urls:
            orphans.append(name)
            errors.append(f"Orphaned docs page not in docs/_data/nav/main.yml: docs/{name} (expected url: {slug})")
    stats["orphaned_docs"] = orphans

    # 2. Check English-only (zero Hangul) across root public docs and docs/** text files
    hangul_hits: list[str] = []
    text_exts = {".md", ".html", ".yml", ".yaml", ".css", ".js", ".svg", ".json", ".webmanifest", ".txt"}
    root_public_docs = [ROOT / name for name in ("README.md", "CONTRIBUTING.md", "SECURITY.md") if (ROOT / name).exists()]
    scan_files = root_public_docs + [
        p for p in DOCS.rglob("*") if p.is_file() and p.suffix.lower() in text_exts and "_site" not in p.parts
    ]
    for fp in scan_files:
        if HANGUL_RE.search(read_text(fp)):
            rel = fp.relative_to(ROOT).as_posix()
            hangul_hits.append(rel)
            errors.append(f"Hangul detected in public surface file (rule 05-english-only): {rel}")
    stats["hangul_files"] = hangul_hits

    # 3. Check CSP-strict compliance in docs/_layouts/*.html and docs/_includes/*.html
    csp_hits: list[str] = []
    for sub in ("_layouts", "_includes"):
        d = DOCS / sub
        if not d.exists():
            continue
        for fp in sorted(d.glob("*.html")):
            txt = read_text(fp)
            rel = fp.relative_to(ROOT).as_posix()
            if "style=" in txt:
                csp_hits.append(f"{rel} (inline style=)")
                errors.append(f"CSP-strict violation (inline style= attribute): {rel}")
            if re.search(r"<script(?![^>]*\bsrc=)", txt, re.IGNORECASE):
                csp_hits.append(f"{rel} (inline <script>)")
                errors.append(f"CSP-strict violation (inline <script> block): {rel}")
    stats["csp_violations"] = csp_hits

    # 4. Check docs/_config.yml uses canonical arks logo & favicon (not generic 'brand')
    cfg = read_text(DOCS / "_config.yml")
    if re.search(r"^\s*logo:\s*brand\s*$", cfg, re.MULTILINE):
        errors.append("docs/_config.yml still uses generic 'logo: brand' instead of canonical arks icon")
    if re.search(r"^\s*favicon:\s*brand\s*$", cfg, re.MULTILINE):
        errors.append("docs/_config.yml still uses generic 'favicon: brand' instead of canonical arks favicon")

    cname_path = DOCS / "CNAME"
    if cname_path.exists():
        cname_host = read_text(cname_path).strip()
        if f"url: https://{cname_host}" not in cfg:
            errors.append(f"docs/_config.yml url does not match docs/CNAME ({cname_host})")
        if re.search(r'^\s*baseurl:\s*"?/arks"?\s*$', cfg, re.MULTILINE):
            errors.append("docs/_config.yml still sets baseurl: /arks while docs/CNAME is present")

    # 5. Check README.md & docs/ alignment with shipped scripts/install.* and deploy/*
    readme = read_text(ROOT / "README.md")
    getting_started = read_text(DOCS / "getting-started.md")
    self_host = read_text(DOCS / "self-host.md")

    if "https://arks.build/" not in readme:
        warnings.append("README.md does not link to the live documentation site (https://arks.build/)")

    if (ROOT / "scripts" / "install.sh").exists():
        if "install.sh" not in readme:
            warnings.append("README.md does not mention scripts/install.sh one-line installer")
        if "install.sh" not in getting_started:
            warnings.append("docs/getting-started.md does not mention scripts/install.sh one-line installer")

    if (ROOT / "deploy" / "docker-compose.yml").exists():
        if "deploy/" not in self_host and "docker-compose.yml" not in self_host:
            warnings.append("docs/self-host.md does not document shipped deploy/ ops templates")

    if (DOCS / "quickstart-migration.md").exists():
        if "quickstart-migration" not in readme:
            warnings.append("README.md does not link to docs/quickstart-migration.md")

    # 6. Check broken relative links in README.md pointing to docs/*
    for m in re.finditer(r"\]\((docs/[^)#\s]+)\)", readme):
        target = ROOT / m.group(1)
        if not target.exists():
            errors.append(f"Broken link in README.md: {m.group(1)}")

    # 7. Check broken internal relative links across all docs/*.md files
    page_stems = {p[:-3] for p in doc_pages}
    for name in doc_pages:
        txt = read_text(DOCS / name)
        for m in re.finditer(r"\]\((\.\./([a-z0-9-]+)/?|([a-z0-9-]+)/)\)", txt):
            slug = m.group(2) or m.group(3)
            if slug not in page_stems:
                errors.append(f"Broken relative link in docs/{name}: {m.group(1)}")

    # 8. Validate SVG favicons and site.webmanifest JSON + referenced icon files
    import json
    import xml.etree.ElementTree as ET

    for svg_rel in ("favicon.svg", "assets/icons/arks-favicon.svg", "assets/icons/arks-icon.svg"):
        svg_path = DOCS / svg_rel
        if not svg_path.exists():
            errors.append(f"Missing canonical brand icon: docs/{svg_rel}")
        else:
            try:
                ET.fromstring(read_text(svg_path))
            except ET.ParseError as exc:
                errors.append(f"Invalid XML in docs/{svg_rel}: {exc}")

    diagrams_dir = DOCS / "assets" / "diagrams"
    if diagrams_dir.exists():
        for diag_svg in sorted(diagrams_dir.glob("*.svg")):
            try:
                ET.fromstring(read_text(diag_svg))
            except ET.ParseError as exc:
                rel = diag_svg.relative_to(ROOT).as_posix()
                errors.append(f"Invalid XML in diagram SVG {rel}: {exc}")

    manifest_path = DOCS / "site.webmanifest"
    if manifest_path.exists():
        try:
            manifest = json.loads(read_text(manifest_path))
            for icon in manifest.get("icons", []):
                src = str(icon.get("src", ""))
                rel_src = src.removeprefix("/arks/").lstrip("/")
                if rel_src and not (DOCS / rel_src).exists():
                    errors.append(f"Missing icon referenced in docs/site.webmanifest: {src}")
        except json.JSONDecodeError as exc:
            errors.append(f"Invalid JSON in docs/site.webmanifest: {exc}")

    data_json_dir = DOCS / "assets" / "data"
    if data_json_dir.exists():
        for jpath in sorted(data_json_dir.glob("*.json")):
            try:
                json.loads(read_text(jpath))
            except json.JSONDecodeError as exc:
                rel = jpath.relative_to(ROOT).as_posix()
                errors.append(f"Invalid JSON in {rel}: {exc}")

    # 9. Check landing.html Quickstart modal stays synced with scripts/install.sh
    landing_path = DOCS / "_layouts" / "landing.html"
    if landing_path.exists() and (ROOT / "scripts" / "install.sh").exists():
        if "install.sh" not in read_text(landing_path):
            warnings.append("docs/_layouts/landing.html Quickstart modal does not reference scripts/install.sh")

    # 10. Guard all human-facing docs against internal Specfold gate & process jargon
    gate_jargon_re = re.compile(
        r"\b(?:B[1-9]\+?|G[0-7]?[0-9]|M[0-2]?[0-9]|IW-[A-Z0-9-]+|PF5|FS_final|FS[0-9]|"
        r"SoTs?|Specfold|Claimed|Parity-candidate|CEV|DoD|J-DIFF-01|J-LOCAL-01|J-SUBMODULE-01)\b"
    )
    jargon_ignore = {"M1", "M2", "M3", "M4", "B1", "B2"}
    guarded_human_docs = (
        "index.md",
        "overview.md",
        "install.md",
        "getting-started.md",
        "quickstart-migration.md",
        "concurrent-sessions.md",
        "workflows.md",
        "self-host.md",
        "ports.md",
        "daemon.md",
        "agent.md",
        "arks-hub.md",
        "limits.md",
        "contribute.md",
        "performance.md",
        "resilience.md",
        "cli-personality.md",
        "alias-git-arks.md",
        "completion.md",
        "git-vs-arks.md",
        "release.md",
        "forge-web-ui.md",
        "forge-security.md",
        "rest-api.md",
        "operations.md",
        "storage-and-lfs.md",
        "history-and-maintenance.md",
        "actions-ci.md",
        "kinetic.md",
        "kinetic-workspaces.md",
        "kinetic-forge-ui.md",
        "kinetic-swarm.md",
        "migrating-from-jj-sapling.md",
    )
    for name in guarded_human_docs:
        p = DOCS / name
        if not p.exists():
            continue
        prose = re.sub(r"https?://[^\s)]+", "", read_text(p))
        prose = re.sub(r"```.*?```", "", prose, flags=re.S)
        hits = sorted({m for m in gate_jargon_re.findall(prose) if m not in jargon_ignore})
        if hits:
            warnings.append(f"Internal Specfold jargon in human doc docs/{name}: {', '.join(hits)}")

    for root_doc in ("README.md", "CONTRIBUTING.md", "SECURITY.md"):
        rp = ROOT / root_doc
        if not rp.exists():
            continue
        prose = re.sub(r"https?://[^\s)]+", "", read_text(rp))
        prose = re.sub(r"```.*?```", "", prose, flags=re.S)
        prose = re.sub(r"\(\.spec/[^)]+\)", "", prose)
        hits = sorted({m for m in gate_jargon_re.findall(prose) if m not in jargon_ignore})
        if hits:
            warnings.append(f"Internal Specfold jargon in {root_doc}: {', '.join(hits)}")

    # 11. Check workspace version alignment in SECURITY.md and docs/release.md
    if ws_version != "unknown":
        sec_path = ROOT / "SECURITY.md"
        if sec_path.exists() and ws_version not in read_text(sec_path):
            warnings.append(f"SECURITY.md does not reference current workspace version {ws_version}")
        rel_path = DOCS / "release.md"
        if rel_path.exists() and ws_version not in read_text(rel_path):
            warnings.append(f"docs/release.md does not reference current workspace version {ws_version}")

    # 12. Verify repo-internal GitHub links in README.md and docs/*.md resolve on disk
    # and reject v2.0-only evidence links pointing at blob/main/ (or tree/main/) while Cargo.toml is 1.x
    repo_link_re = re.compile(r"https://github\.com/modootoday/arks/(?:tree|blob)/(main|v2\.0)/([^)\s\"<>#]+)")
    v2_evidence_re = re.compile(r"^\.spec/evidence/[^/]*(?:v200|v2-0)")
    broken_repo_links = 0
    for md_path in [ROOT / "README.md", *sorted(DOCS.glob("*.md"))]:
        if not md_path.exists():
            continue
        rel_md = md_path.relative_to(ROOT).as_posix()
        for m in repo_link_re.finditer(read_text(md_path)):
            branch = m.group(1)
            target_rel = m.group(2).rstrip("/")
            if not (ROOT / target_rel).exists():
                broken_repo_links += 1
                errors.append(f"Broken repo-internal GitHub link in {rel_md}: {branch}/{target_rel}")
            if branch == "main" and ws_version.startswith("1.") and v2_evidence_re.match(target_rel):
                broken_repo_links += 1
                errors.append(
                    f"v2.0-only evidence link uses '{branch}/' instead of 'v2.0/' while Cargo.toml is {ws_version} "
                    f"in {rel_md}: {target_rel}"
                )
    stats["broken_repo_links"] = broken_repo_links

    # 13. Guard against twins: source with YAML front matter (causes 404s on llms.txt)
    if re.search(r"^\s*twins:\s*source\s*$", cfg, re.MULTILINE):
        has_fm = any(read_text(DOCS / name).startswith("---\n") for name in doc_pages)
        if has_fm:
            errors.append(
                "docs/_config.yml sets 'twins: source' while docs/*.md pages contain YAML front matter "
                "(use 'twins: true' with modootoday-stubs to prevent 404s in llms.txt)"
            )

    # 14. Ensure error/redirect pages opt out of /search.json (search: false)
    for name in doc_pages:
        txt = read_text(DOCS / name)
        if not txt.startswith("---\n"):
            continue
        fm_end = txt.find("\n---\n", 4)
        fm = txt[4:fm_end] if fm_end != -1 else ""
        is_redirect = bool(re.search(r"^\s*layout:\s*(?:redirect|error)\s*$", fm, re.MULTILINE))
        if name == "404.md" or is_redirect:
            if not re.search(r"^\s*search:\s*false\s*$", fm, re.MULTILINE):
                errors.append(f"Utility page docs/{name} must declare 'search: false' in front matter")

    # 15. Validate OpenAPI 3.1 spec structure when present
    openapi_path = DOCS / "assets" / "data" / "openapi.json"
    if openapi_path.exists():
        try:
            spec = json.loads(read_text(openapi_path))
            ver = str(spec.get("openapi", ""))
            if not ver.startswith("3.1"):
                errors.append(f"docs/assets/data/openapi.json must declare OpenAPI 3.1.x (got {ver!r})")
            if not isinstance(spec.get("info"), dict) or not spec["info"].get("title"):
                errors.append("docs/assets/data/openapi.json missing required info.title")
            if not isinstance(spec.get("paths"), dict) or len(spec["paths"]) == 0:
                errors.append("docs/assets/data/openapi.json missing non-empty paths object")
        except json.JSONDecodeError as exc:
            errors.append(f"Invalid JSON in docs/assets/data/openapi.json: {exc}")

    # 16. Warn on oversized visible table cells (>260 visible chars) in human docs
    for md_path in [ROOT / "README.md", *(DOCS / n for n in guarded_human_docs if (DOCS / n).exists())]:
        if not md_path.exists():
            continue
        rel_md = md_path.relative_to(ROOT).as_posix()
        in_code = False
        for lineno, line in enumerate(read_text(md_path).splitlines(), 1):
            if line.strip().startswith("```"):
                in_code = not in_code
                continue
            if in_code or not (line.strip().startswith("|") and line.strip().endswith("|")):
                continue
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            if all(re.fullmatch(r"[:\-\s]+", c) for c in cells if c):
                continue
            for cell in cells:
                vis = re.sub(r"!\[([^\]]*)\]\([^)]+\)", r"\1", cell)
                vis = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", vis)
                vis = re.sub(r"`([^`]+)`", r"\1", vis)
                vis = re.sub(r"[*_~]", "", vis).strip()
                if len(vis) > 260:
                    warnings.append(f"Oversized table cell ({len(vis)} visible chars > 260) in {rel_md}:{lineno}")

    # 17. Reject retired versioned v2.0 layout paths and unreleased kinetic.* config keys on public surface
    retired_layout_patterns = (
        (r"\.git/arks/v2(?:/|\b)", "Retired versioned sidecar path '.git/arks/v2' (use '.git/arks/kinetic/')"),
        (r"refs/arks/v2/", "Retired versioned keep-ref 'refs/arks/v2/' (use 'refs/arks/keep/')"),
        (r"\bkmeta/", "Retired sidecar directory 'kmeta/' (use 'meta/')"),
        (r"\bintent_v2\.json\b", "Retired lease filename 'intent_v2.json' (use 'intent.json')"),
        (r"\bkinetic\.(?:commit\.change-id-trailer|hooks|snapshot\.|journal\.retain|fabric\.enabled)\b",
         "Retired unreleased 'kinetic.*' config key (use canonical 'arks.*' namespace)"),
    )
    public_scan_paths = [ROOT / "README.md"]
    for ext in ("*.md", "*.svg", "*.js", "*.html", "*.json"):
        public_scan_paths.extend(sorted(DOCS.rglob(ext)))
    for scan_path in public_scan_paths:
        if not scan_path.exists():
            continue
        rel_p = scan_path.relative_to(ROOT).as_posix()
        body = read_text(scan_path)
        for pat, msg in retired_layout_patterns:
            if re.search(pat, body):
                errors.append(f"{msg} found in {rel_p}")

    return errors, warnings, stats


def render_markdown(errors: list[str], warnings: list[str], stats: dict[str, object]) -> str:
    status = "PASS" if not errors and not warnings else ("FAIL" if errors else "WARN")
    lines = [
        f"## Public Surface Drift Audit — **{status}**",
        "",
        f"- **Workspace version (`Cargo.toml`):** `{stats['workspace_version']}`",
        f"- **Docs markdown pages:** `{stats['docs_page_count']}`",
        f"- **Hard errors:** `{len(errors)}`",
        f"- **Alignment warnings:** `{len(warnings)}`",
        "",
    ]
    if errors:
        lines.append("### Hard Errors")
        for e in errors:
            lines.append(f"- ❌ {e}")
        lines.append("")
    if warnings:
        lines.append("### Alignment Warnings (Drift vs `main`)")
        for w in warnings:
            lines.append(f"- ⚠️ {w}")
        lines.append("")
    if not errors and not warnings:
        lines.append("All checked public-surface artifacts are aligned with `main`.")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description="Audit public surface alignment with main")
    parser.add_argument("--strict", action="store_true", help="Treat warnings as non-zero exit")
    parser.add_argument("--summary-file", type=str, default="", help="Write Markdown report to file")
    args = parser.parse_args()

    errors, warnings, stats = audit()
    report = render_markdown(errors, warnings, stats)
    print(report)
    if args.summary_file:
        with open(args.summary_file, "a", encoding="utf-8") as fh:
            fh.write(report)

    if errors or (args.strict and warnings):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
