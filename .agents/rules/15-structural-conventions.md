# Structural conventions (always-on)

Owning SoT: `.spec/sot/structural-conventions.sot.md`.
Crate rings / proposed names: `.spec/sot/crate-architecture.sot.md`.
Product naming: `.spec/sot/product-naming.sot.md`.

## Must follow

1. **SRP** — one bounded responsibility per crate/primary module; split only for dependency direction, lib/bin target, or consumer isolation.
2. **Modularization** — inner→outer; pure logic separate from I/O; facades before backends; composition roots wire, they do not re-own domain logic.
3. **No flat listing** — do not dump unrelated crates, modules, or docs at one level without a parent grouping/ownership reason.
4. **Naming** — `arks` / `arks-<context>` kebab-case; no `git` substring in short names; Rust snake_case / PascalCase / SCREAMING_SNAKE_CASE per ecosystem norms.
5. **Context-based directories** — group by domain context; keep Specfold (`.spec/`), public docs (`docs/`), and future Cargo crate members in distinct roles.
6. **Anti-fragmentation** — no micro-crate or forwarding-only module per helper; one owning implementation per responsibility.
7. **Language-standard layouts** — prefer ecosystem norms. For Rust: Cargo workspace with conventional crates members first; unit beside code; single-crate integration under each crate’s Cargo integration-test directory; crate-owned fixture bytes under a context-specific fixture directory when needed (not a root flat dump). Product clean-room stays under grouped `verify/scripts/`, `verify/matrices/`, `verify/gates/`, `verify/fixtures/` — not a flat gate/matrix catalog at `verify/` root. Git / Specfold / public docs / `.agents/` are orthogonal overlays, not alien Rust trees. Research: `.spec/research/20261110095355-verify-fixtures-rust-layout.research.md`.
8. **Single owner** — search for the owner of a responsibility before writing a helper; callers state the intent, the owner holds the rules; a new owner deletes the copies it replaces.
9. **Symmetry of 1.x and 2.x** — full symmetry is the goal: shared code has the same path, module boundary, function names and text on both lines; the better text wins, so read the history of the lines before replacing them; change it as a pair of pull requests, 2.x first (fixes needed on both lines in either order); 2.x-only code lives in its own modules and grows only there; 1.x behaviour and its published API come before symmetry. ADR: `.spec/adr/20261222050535-single-owner-structure-and-symmetry-between-release-lines.adr.md`.
10. **Symmetry by item** — functions and types climb in steps: same file, name, signature, body; one kind of step per pull request, never down. Push a difference into a small function with the same name and signature on both lines. ADR: `.spec/adr/20261222061017-symmetry-by-item.adr.md`.
11. **Refactoring keeps behaviour** — moves and changed calls in separate commits, one concern per pull request.

## Cite (do not fork)

- `C:\workspaces\humanymous\.spec\sot\crate-architecture.sot.md`
- `C:\workspaces\humanymous\.spec\sot\rust-migration.sot.md` (Structure and naming)
- `C:\workspaces\humanymous\.spec\sot\structural-development.sot.md`
- `C:\workspaces\humanymous\.agents\rules\10-rust-conventions.md`

If a layout or split seems required but conflicts with rings/bottom-up/naming: **stop and ask** (rule `40-ambiguity-ask`).
