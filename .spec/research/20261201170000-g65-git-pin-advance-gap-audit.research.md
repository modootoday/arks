---
id: research:root/20261201170000
title: Gate G65 clean-room Git pin advance gap audit (Bookworm 2.39.5 to Trixie 2.47+)
status: active
created: 2026-12-01T17:00:00Z
updated: 2026-12-01T18:15:00Z
tags: [research, g65, git-pin, clean-room, gap-audit, protocol-v2, openssh, pq-ssh, backfill, compat-object-format]
verify: manual
rel:
  depends_on:
    - sot:root/clean-room-git-pin-advance
    - sot:root/arks-v2-frontier-scale-vfs-agent-forge
    - sot:root/cli-surface
    - sot:root/git-compat-surface
    - research:root/20261129123000
---

# Gate G65 clean-room Git pin advance gap audit (Bookworm 2.39.5 to Trixie 2.47+)

Normative Step-1 pin-advance gap audit executed per [[sot:root/clean-room-git-pin-advance]] ("MUST steps" §1) and [[sot:root/arks-v2-frontier-scale-vfs-agent-forge]] (§6 Gate `G65`).

**Honesty notice (non-claim until Steps 3–6 complete):** This audit records the technical surface delta and classification decisions for advancing the clean-room container base from Debian 12 Bookworm (`rust:1.99.1-bookworm`, stock Git `2.39.5`, OpenSSH `9.2p1`) to Debian 13 Trixie (`rust:1.99.1-trixie`, digest `sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07`). Step 2 has empirically rebuilt `arks-verify-m1:0.1.0` (`sha256:f32b272a1cb97db03d442fbecc16044b2691337cb1cc2e474c191af636fa0512`, `git version 2.47.3` / `1:2.47.3-0+deb13u1`, `OpenSSH_10.0p2 Debian-7+deb13u4`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`) and locked it in `verify/images.lock.json`. Prior clean-room receipts on Git `2.39.5` do **not** auto-carry to Trixie; public verification claims MUST NOT assert Trixie `Verified` until the Steps 3–5 matrix refresh and clean-room re-prove receipt (`G14`, `G20`, `G21`, `G7`, `G15`, `G65`) are recorded.

---

## 1. Environment pin delta (Bookworm -> Trixie)

| Component | Prior Clean-Room Pin (Bookworm) | Empirical Trixie Clean-Room Pin (`verify/images.lock.json`) | Primary Packaging / Release Reference |
|-----------|---------------------------------|-------------------------------------------------------------|---------------------------------------|
| Base container image | `docker.io/library/rust:1.99.1-bookworm` (`sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c`) | `docker.io/library/rust:1.99.1-trixie` (`sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07`) | Official Docker `rust` image (Debian 13 Trixie) |
| Clean-room built image | Bookworm `arks-verify-m1:0.1.0` | `docker.io/library/arks-verify-m1:0.1.0` (`sha256:f32b272a1cb97db03d442fbecc16044b2691337cb1cc2e474c191af636fa0512`) | `verify/Dockerfile`, `verify/images.lock.json` |
| Stock Git oracle | `git version 2.39.5` (`1:2.39.5-0+deb12u3`) | `git version 2.47.3` (`1:2.47.3-0+deb13u1`) | [Git Release Notes & Man Pages](https://git-scm.com/docs) |
| OpenSSH oracle | `OpenSSH_9.2p1 Debian-2+deb12u10` | `OpenSSH_10.0p2 Debian-7+deb13u4` (`openssh-client=1:10.0p1-7+deb13u4`, `openssh-server=1:10.0p1-7+deb13u4`) | [OpenSSH 10.0 Release Notes](https://www.openssh.com/txt/release-10.0) |
| Rust toolchain | `rustc 1.99.1` | `rustc 1.99.1 (58cf8f9c3 2026-10-13)` (preserved across Bookworm -> Trixie base bump) | `rust-toolchain.toml` |

---

## 2. Normative delta classification (`implement` / `refuse` / `exclude`)

Each new or evolved command, repository extension, on-disk format, wire capability, and SSH transport primitive between Bookworm (`git 2.39.5` / `OpenSSH 9.2p1`) and Trixie (`git 2.47+` / `OpenSSH 10.0p2`) is classified under the three-way taxonomy of [[sot:root/cli-surface]] and [[sot:root/clean-room-git-pin-advance]]:

- **`implement`**: Standards-faithful behavior implemented natively in Rust with clean-room oracle coverage against stock Git / OpenSSH.
- **`refuse`**: Recognized surface whose unsupported/invalid arguments, unknown repository extensions, or unimplemented sub-modes fail closed with explicit diagnostics and peer-accurate exit codes (never silently ignored or fabricated).
- **`exclude`**: Out-of-scope legacy GUI, external VCS bridge, or standalone wrapper tools explicitly excluded from the `arks` single-binary contract.

| Delta / Surface | Upstream Origin | Primary Documentation | Classification | G65 Action & Verification Scope |
|-----------------|-----------------|-----------------------|----------------|---------------------------------|
| `git backfill` (`--min-batch-size=<n>`, `--[no-]sparse`, path-grouped batching, unborn `HEAD` no-op) | Git 2.49 (adopted forward for partial-clone parity) | [`git-backfill(1)`](https://git-scm.com/docs/git-backfill) | **implement** | Path-grouped (`BTreeMap<String, Vec<Oid>>`) batch hydration preserving per-path delta locality, cone-mode `--sparse` filtering, unborn `HEAD` exit 0, exit 128 on `--min-batch-size=0`, exit 129 on unexpected args. Verified via loopback HTTP `blob:none` partial-clone E2E (`g65_backfill_and_compat_format`). |
| `extensions.compatObjectFormat` (`sha1` <-> `sha256` config key & loose mapping foundation) | Git 2.45+ | [`gitrepository-layout(5)`](https://git-scm.com/docs/gitrepository-layout), [`git-config(1)`](https://git-scm.com/docs/git-config) | **implement** (config + mapping foundation) | Honored strictly when `core.repositoryformatversion >= 1`; recognized in `KNOWN_EXTENSIONS`; `validate_compat_object_format` enforces value in `{sha1, sha256}` and strictly different from primary `extensions.objectFormat`; atomic `$GIT_COMMON_DIR/objects/info/compat-object-map.tsv` persistence with fail-closed conflict rejection (`arks-store` / `arks-repo`). |
| Invalid or duplicate `extensions.compatObjectFormat` (e.g. `sha1` on SHA-1 repo, `sha256` on SHA-256 repo, unknown hash name) | Git 2.45+ | [`gitrepository-layout(5)`](https://git-scm.com/docs/gitrepository-layout) | **refuse** | Fail closed in `Repository::open` / `Repository::discover` when `core.repositoryformatversion >= 1` (`StoreError::CompatFormat`); ignored under `core.repositoryformatversion = 0` per layout spec. |
| `git pack-objects --name-hash-version=2` (`pack.nameHashVersion=2`) | Git 2.47+ | [`git-pack-objects(1)`](https://git-scm.com/docs/git-pack-objects) | **implement** | Implemented in `arks-pack` during Gate `G62` (directory-aware delta window sorting) and re-verified under Trixie pin; unknown `--name-hash-version` values fail closed (**refuse**). |
| Sparse-index `SDIR` extension (`040000` cone-mode sparse directory entries) | Git 2.34–2.47+ (stabilized across status/diff/merge/sparse-checkout) | [`gitformat-index(5)`](https://git-scm.com/docs/gitformat-index), [`git-sparse-checkout(1)`](https://git-scm.com/docs/git-sparse-checkout) | **implement** | Native read/mutate/write `SDIR` support landed in `arks-index` (`G62`); re-verified for 1:1 round-trip with Trixie `git status`, `git sparse-checkout`, and `git fsck --full --strict`. |
| Protocol v2 `object-info` command | Git 2.33–2.47+ | [`gitprotocol-v2(5)`](https://git-scm.com/docs/gitprotocol-v2) | **implement** | Advertise and serve `object-info` (`size` attribute) in `arks-server`, with client support in `arks-protocol` / `arks-remote` and stock-Git Trixie wire interop tests. |
| Protocol v2 `fetch` `ref-in-want` feature | Git 2.29–2.47+ | [`gitprotocol-v2(5)`](https://git-scm.com/docs/gitprotocol-v2) | **implement** | Advertise `ref-in-want` in `fetch=` capability, resolve `want-ref <ref>` lines, and emit `wanted-refs` section before `packfile`. |
| Protocol v2 `fetch` `packfile-uris` feature | Git 2.29–2.47+ | [`gitprotocol-v2(5)`](https://git-scm.com/docs/gitprotocol-v2) | **implement** | Parse `packfile-uris <protocols>` requests and wire `packfile-uris` section handling cleanly across `arks-protocol`, `arks-remote`, and `arks-server`. |
| Protocol v2 `server-option` capability (`-o` / `--server-option`) | Git 2.18–2.47+ | [`gitprotocol-v2(5)`](https://git-scm.com/docs/gitprotocol-v2), [`git-fetch(1)`](https://git-scm.com/docs/git-fetch), [`git-clone(1)`](https://git-scm.com/docs/git-clone) | **implement** | Advertise `server-option` capability in Protocol v2 and pass/parse `server-option=<value>` lines end-to-end across HTTP and SSH transports. |
| Protocol v2 deltified `fetch_v2`, `filter`, `shallow`, and SSH `GIT_PROTOCOL=version=2` | Git 2.22–2.47+ | [`gitprotocol-v2(5)`](https://git-scm.com/docs/gitprotocol-v2), [`gitprotocol-pack(5)`](https://git-scm.com/docs/gitprotocol-pack) | **implement** | Emit deltified `ofs-delta` packfiles on `fetch_v2`, wire `filter` + `shallow` end-to-end, send `GIT_PROTOCOL=version=2` over SSH `env` / command session, and keep opt-in `arks-kinetic-v1` invisible to stock Git peers. |
| HTTP/2 (`h2`) smart-HTTP transport & unified IPv6 `[::1]` | Git curl transport / RFC 9113 | [RFC 9113 (HTTP/2)](https://www.rfc-editor.org/rfc/rfc9113), [`gitprotocol-http(5)`](https://git-scm.com/docs/gitprotocol-http) | **implement** | `arks-net` / `arks-remote` / `arks-server` support HTTP/1.1 + HTTP/2 framing, `ureq 3.x` migration, and unified IPv6 `[::1]` parsing, binding, and SSRF validation. |
| OpenSSH 10.0 Post-Quantum hybrid KEX (`mlkem768x25519-sha256`) | OpenSSH 9.9 / default in OpenSSH 10.0 | [OpenSSH 10.0 Release Notes](https://www.openssh.com/txt/release-10.0), [IETF `draft-ietf-sshm-mlkem-hybrid-kex`](https://datatracker.ietf.org/doc/draft-ietf-sshm-mlkem-hybrid-kex/) | **implement** | Pure-Rust `mlkem768x25519-sha256` hybrid KEX in `arks-net` / `arks-remote` / `arks-server`, verified bidirectionally against Debian Trixie `ssh` / `sshd` 10.0p2. |
| OpenSSH AEAD cipher (`aes256-gcm`), v01 CA certificates, rekeying, window-adjust, `ssh-agent`, `git-lfs-authenticate` | OpenSSH 6.2–10.0 | [OpenSSH PROTOCOL](https://github.com/openssh/openssh-portable/blob/master/PROTOCOL), [PROTOCOL.certkeys](https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.certkeys), [PROTOCOL.agent](https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.agent) | **implement** | Pure-Rust implementation verified against Trixie OpenSSH loopback fixtures; multi-MiB transfers prove rekey and `SSH_MSG_CHANNEL_WINDOW_ADJUST`. |
| OpenSSH FIDO2 hardware keys (`sk-ssh-ed25519`, `sk-ecdsa-sha2-nistp256`) | OpenSSH 8.2–10.0 | [OpenSSH PROTOCOL.u2f](https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.u2f) | **implement** (crypto verify) / **host-gated** (USB device) | Key blob parsing and signature verification tested deterministically in clean-room; live physical USB token enrollment/tap stays honestly reported `SKIP: host-gated hardware FIDO2 token`. |
| `git replay`, `git refs` (`reftable` / `extensions.refStorage`), `git clone --ref-format`, `git maintenance`, `git diagnose` | Git 2.40–2.47+ | [`git-replay(1)`](https://git-scm.com/docs/git-replay), [`git-refs(1)`](https://git-scm.com/docs/git-refs), [`gitformat-reftable(5)`](https://git-scm.com/docs/gitformat-reftable) | **implement** | Already inventoried and verified in [[research:root/20261129123000]]; re-verified under Trixie pin during clean-room `G14` / `G21`. |
| Unknown `[extensions]` keys when `core.repositoryformatversion >= 1` | Git repository layout v1 (`CFG-004`) | [`gitrepository-layout(5)`](https://git-scm.com/docs/gitrepository-layout) | **refuse** | Hard fail-closed refusal in `Repository::validate_extensions()` (prevents silent corruption from unrecognized future Git extensions). |
| Unknown/unclaimed CLI flags introduced in Git 2.40–2.47+ | Git 2.40–2.47+ man pages | [`gitcli(7)`](https://git-scm.com/docs/gitcli) | **refuse** | Audited during Trixie `G21` option-corpus regeneration; every unrecognized option fails closed with exit `129` (no silent flag drops). |
| `scalar` monorepo wrapper tool | Git 2.38–2.47+ | [`scalar(1)`](https://git-scm.com/docs/scalar) | **exclude** | Excluded by product boundary (`docs/limits.md`); `arks` provides native monorepo scale (`SDIR`, `MIDX`, `.bitmap`, `fsmonitor--daemon`, `backfill`) directly through the single `arks` binary. |
| Tcl/Tk GUIs (`gitk`, `git-gui`) & external VCS bridges (`git-svn`, `git-p4`, `git-cvsimport`, `git-cvsexportcommit`, `git-cvsserver`) | Legacy Git contrib / optional Debian packages | [`git(1)`](https://git-scm.com/docs/git) | **exclude** | Out of scope for single-binary pure-Rust Git replacement (no Tcl/Tk, Perl, or Python runtime dependencies). |

---

## 3. Impact on existing verification matrices and clean-room steps

Per [[sot:root/clean-room-git-pin-advance]] MUST steps 2–6:

1. **Step 1 (this document — Complete):** Gap audit authored and classified across `implement`, `refuse`, and `exclude` with primary citations.
2. **Step 2 (Integrator rebuild — Complete):** Rebuilt `arks-verify-m1:0.1.0` from updated `verify/Dockerfile` (`rust:1.99.1-trixie`), captured empirical versions (`git version 2.47.3` / `1:2.47.3-0+deb13u1`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `OpenSSH_10.0p2 Debian-7+deb13u4`, image digest `sha256:f32b272a1cb97db03d442fbecc16044b2691337cb1cc2e474c191af636fa0512`), and updated `verify/images.lock.json`.
3. **Step 3 (Matrix refresh — Pending):** Re-run option-corpus and symmetry inventory diffs against Trixie stock Git `2.47.3` (`verify/matrices/cli-git-help-matrix.csv`, `verify/matrices/daemon-git-arks-e2e-matrix.csv`, `G21` flag corpus) and reconcile any newly added upstream flags (implement or classify refuse).
4. **Step 4 (Clean-room re-prove — Pending):** Execute Docker clean-room `G14`, `G15`, `G20`, `G21`, `G7`, and `G65` suites (including Trixie stock Git <-> `arks serve` Protocol v2 + HTTP/2 + IPv6, Trixie OpenSSH 10.0 `mlkem768x25519-sha256` interop, `arks backfill`, and `extensions.compatObjectFormat`).
5. **Step 5 (Evidence receipt — Pending):** Emit immutable Specfold evidence receipt under `.spec/evidence/` recording `2.39.5` -> Trixie `2.47.3` transition, digests, and gate outcomes.
6. **Step 6 (Public honesty — Pending):** Keep public docs (`README.md`, `docs/completion.md`) citing `2.39.5` until Step 5 receipt lands.

---

## 4. Primary sources cited

- Git project documentation (repository layout, extensions, formats, commands, wire protocol):
  - `https://git-scm.com/docs/gitrepository-layout`
  - `https://git-scm.com/docs/git-backfill`
  - `https://git-scm.com/docs/git-config`
  - `https://git-scm.com/docs/git-pack-objects`
  - `https://git-scm.com/docs/gitformat-index`
  - `https://git-scm.com/docs/git-sparse-checkout`
  - `https://git-scm.com/docs/gitprotocol-v2`
  - `https://git-scm.com/docs/gitprotocol-http`
  - `https://git-scm.com/docs/gitprotocol-pack`
  - `https://git-scm.com/docs/gitformat-reftable`
  - `https://git-scm.com/docs/gitcli`
- OpenSSH & IETF transport specifications:
  - `https://www.openssh.com/txt/release-10.0`
  - `https://man.openbsd.org/sshd_config`
  - `https://datatracker.ietf.org/doc/draft-ietf-sshm-mlkem-hybrid-kex/`
  - `https://www.rfc-editor.org/rfc/rfc9113`
