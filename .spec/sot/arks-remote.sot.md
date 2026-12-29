---
id: sot:root/arks-remote
title: arks-remote unit
status: active
created: 2026-11-08T11:05:00Z
updated: 2026-11-25T00:00:00Z
tags: [m6, m16, unit, remote, client, smart-http, dumb-http, webdav, ssh, git-daemon, ring-6, phase-h, local-clone, g9, g035-shallow-depth, shallow, r1, r2, r3, filter, promisor, s1, s3, o2, tree-0]
verify: manual
rel:
  governs: [crates/arks-remote]
  depends_on:
    - sot:root/credential-helper-askpass
    - sot:root/program-roadmap
    - plan:root/20261108090651
    - sot:root/remote-host-compatibility-surface
    - sot:root/cli-surface
    - sot:root/git-compat-surface
    - sot:root/crate-architecture
    - sot:root/arks-protocol
    - sot:root/arks-pack
    - sot:root/arks-repo
    - sot:root/arks-refs
    - sot:root/arks-store
    - sot:root/arks-object
    - sot:root/interop-test-matrix
    - sot:root/product-verification-clean-room
    - sot:root/storage-celir-boundary
    - sot:root/clean-room-journey-compare
    - research:root/20261108071916
    - research:root/20261108073228
    - adr:root/20261108083507
    - adr:root/20261110190000
    - adr:root/20261110105547
    - adr:root/20261110112600
    - adr:root/20261110210000
    - research:root/20261110105436
    - research:root/20261110205403
    - evidence:root/20261108104837
  evidence: [evidence:root/20261108112000, evidence:root/20261110180000, evidence:root/20261110190000, evidence:root/20261110105855, evidence:root/20261110112600]
---

# arks-remote unit

Version **0.5.8**. Unit SoT for Ring 6 Git **remote client** (`crates/arks-remote`) under [[plan:root/20261108090651]] / roadmap Phase **H** (**M6**) + additive **G9/G35** shallow + dumb HTTP fetch/clone fallback + **`git://` client (R1)** + **dumb HTTP push (R2)** + **partial-clone `blob:none` + `tree:0` (R3 / S1 / O2)** + **dumb HTTP push deletes (S3)**. Wire bytes cite [gitprotocol-http](https://git-scm.com/docs/gitprotocol-http), [gitprotocol-pack](https://git-scm.com/docs/gitprotocol-pack), [gitprotocol-common](https://git-scm.com/docs/gitprotocol-common), [gitprotocol-capabilities](https://git-scm.com/docs/gitprotocol-capabilities) (`shallow` / `deepen` / `filter` / `delete-refs`), [partial-clone](https://git-scm.com/docs/partial-clone), [git-daemon](https://git-scm.com/docs/git-daemon), [git-http-push](https://git-scm.com/docs/git-http-push), [RFC 4918](https://datatracker.ietf.org/doc/html/rfc4918); catalog [[research:root/20261108071916]] + [[research:root/20261108071917]]. Host verify-peer policy: [[sot:root/remote-host-compatibility-surface]]. Historical ladder: [[research:root/20261110095142]]. Symmetry ladder: [[research:root/20261110105436]]. Optional ladder: [[research:root/20261110205403]]. Unlock R2: [[adr:root/20261110190000]]. Unlock R3: [[adr:root/20261110105547]]. Unlock S3 deletes: [[adr:root/20261110112600]]. Unlock O2 `tree:0`: [[adr:root/20261110210000]].

**Entry:** M5 exit proven — [[evidence:root/20261108104837]]. **Not production** — production is **M9**.

## Rule

### Role

1. **Generic client.** Speak claimed smart HTTP so **any** peer offering the claimed services interoperate for clone/fetch/push. GitHub-class hosts are the **representative verify peer**, not an exclusive remote type.
2. **Surface (A) only.** No forge REST/GraphQL / Apps / Checks (scope B).
3. **Client only.** No upload-pack/receive-pack **server** product path (that is **M11** / `arks-server`).
4. **Inward deps only.** MAY depend on `arks-protocol`, `arks-pack`, Rings 0–4 (`arks-hash`/`arks-oid`/`arks-object`/`arks-store`/`arks-refs`/`arks-repo` / index as needed). MUST NOT depend on `arks` CLI types, `arks-server`, CELIR, or lease L1+ runtime. **Zero `gix`**.

### Claimed transport subset (M6 + additive local)

| Transport | Claim | Notes |
|-----------|-------|-------|
| Smart HTTP (`info/refs` + service POST) over `http://` and `https://` | **Required** | Same request/response shapes; TLS for `https://` |
| Local filesystem **path** and same-host `file://` (absolute; empty host or `localhost`) | **Required (v0.2.0 additive; v0.3.0 pack-aware; v0.4.0 hardlink-prefer)** | **Clone composition only** via local object-directory **hardlink-or-copy** (prefer hardlink when the filesystem allows — git-clone(1) local default; fall back to byte copy); packs kept in place and read through pack-aware [[sot:root/arks-store]]. Cite [git-clone(1)](https://git-scm.com/docs/git-clone) local / `file://` forms; [[research:root/20261108071916]] file-transport note. **Not** `--shared` alternates; **not** piped upload-pack over `file://`. Does **not** unlock G8 |
| SSH (`git@` / `ssh://`) | **Required (M16 Sy-4)** — OpenSSH `ssh` helper speaking upload-pack/receive-pack pkt-line (no product-path `git`) | [[sot:root/cli-flag-parity-complete]]; auth via agent / key files (OpenSSH defaults); askpass / credential-helper N/A |
| Dumb HTTP fetch/clone | **Claimed (additive)** | Fall back when smart `info/refs` returns dumb body ([gitprotocol-http](https://git-scm.com/docs/gitprotocol-http#_dumb_clients)); packs via `objects/info/packs` + loose OID GETs; `--depth` refused on dumb |
| Dumb HTTP push | **Claimed (additive; R2 + S3 deletes + O4 Apache DAV)** | When receive-pack discovery is dumb, WebDAV write ([git-http-push](https://git-scm.com/docs/git-http-push), [RFC 4918](https://datatracker.ietf.org/doc/html/rfc4918)): PROPFIND/LOCK/MKCOL/PUT/MOVE/DELETE/UNLOCK, over `http://` and `https://` alike, with the body of each request; FF-only; zero-oid / `:<ref>` deletes; refuse deleting remote HEAD target; host wire vs `arks serve-http --dumb-only` [[evidence:root/20261110190000]] + [[evidence:root/20261110112600]]; stock Apache `mod_dav` twin **G41 PASS** [[evidence:root/20261110211400]] |
| `git://` | **Claimed (additive; R1)** | TCP pack-protocol client to git-daemon peers ([git-daemon](https://git-scm.com/docs/git-daemon), [gitprotocol-pack](https://git-scm.com/docs/gitprotocol-pack)); clone/fetch (`git-upload-pack`) + push (`git-receive-pack` when peer enables receive); default port **9418**; host wire roundtrip vs `arks daemon` |

### Operations (MUST for claimed subset)

5. **Remote config.** Read/write `[remote "<name>"]` `url` and `fetch` refspec lines in `.git/config` as Git documents for the claimed subset (add / list / remove).
6. **Fetch / clone path (HTTP).** `GET …/info/refs?service=git-upload-pack` then `POST …/git-upload-pack`; parse v1 advertisement; send want/have/done; demux side-band when negotiated; decode pack via `arks-pack`; **ingest as pack+idx** (prefer over exploding every object to loose); update remote-tracking refs per fetch refspec.
6a. **Fetch / clone path (SSH).** OpenSSH `ssh`, or the program that `GIT_SSH_COMMAND`, `ARKS_SSH_COMMAND` or `GIT_SSH` names (the first one that is set), runs peer `git-upload-pack '<path>'`; speak gitprotocol-pack v1 advertisement + want/have/done over the duplex; demux side-band when negotiated; ingest pack+idx; update tracking refs. Cite [[research:root/20261108071916]] SSH/pack note.
6a-1. **Arguments of the program for ssh.** `GIT_SSH` is one program and is started without a shell. `GIT_SSH_VARIANT` states the arguments: `ssh` (`-p` for the port), `plink` and `putty` (`-P`), `tortoiseplink` (`-batch` and `-P`), `simple` (host and command only; a port in the address is refused), `auto` (as without the variable). Without it the name of the program decides, and a program with another name is started once with `-G <host>`: a good end means `ssh`, any other `simple`. Such a program gets the host as it stands in the address. Cite: [git](https://git-scm.com/docs/git#_environment_variables), [git-config `ssh.variant`](https://git-scm.com/docs/git-config#Documentation/git-config.txt-sshvariant).
6a-2. **What ssh says.** The program for ssh has the standard error and the terminal of the command. When the other side ends before its first line, the command ends with `Could not read from remote repository.` and 128, `pull` with 1. A connection on which nothing is asked for ends with a flush-pkt, and the command waits until the program for ssh has ended, but not for a program that it left behind. Cite: [gitprotocol-pack](https://git-scm.com/docs/gitprotocol-pack#_packfile_negotiation); the endings are measured with git 2.43.0 and 2.56.1.
6b. **Fetch / clone path (`git://`).** TCP connect to `host:port` (default **9418**); send initial service pkt-line `git-upload-pack /path\0host=…\0`; then same pack-protocol negotiation/ingest as SSH. Cite [git-daemon](https://git-scm.com/docs/git-daemon) + [[research:root/20261108071916]].
6c. **Fetch / clone path (dumb HTTP).** A server without `objects/info/packs` (404) has no packs to offer: the client MUST go on with the loose objects, as git does. A fetch of single objects MUST take along all that they reach, the object of an annotated tag included, and MUST NOT write a ref.
7. **Push path (HTTP).** `GET …/info/refs?service=git-receive-pack` then `POST …/git-receive-pack`; send update commands + pack; parse `report-status` / `report-status-v2` as advertised for the claimed subset. When the advertisement is dumb (non-`application/x-git-*`), fall back to **dumb HTTP push** (rule 7c).
7c. **Push path (dumb HTTP / WebDAV).** LOCK target ref; MKCOL object fanout; PUT zlib loose objects (temp name + MOVE); PUT ref `oid LF`; UNLOCK; refuse non-fast-forward unless `--force-with-lease` lease matches. Zero `new_oid` / CLI `:<ref>`: LOCK + `DELETE` + UNLOCK; MUST refuse deleting the remote HEAD symref target. **`--force-with-lease` (CAS-over-DAV subset):** when `expected_old` is set, fail closed if the advertised tip ≠ expect; under exclusive LOCK re-GET the tip and refuse if it moved before PUT; lease match MAY allow non-fast-forward (same honesty as smart-pack O4). `--push-option` remains smart-pack only. Cite [[adr:root/20261110190000]] + [[adr:root/20261110112600]] + [[adr:root/20261111031600]].
7a. **Push path (SSH).** Same pack-protocol push dialog over OpenSSH running peer `git-receive-pack '<path>'`.
7b. **Push path (`git://`).** Same receive-pack dialog after service request `git-receive-pack /path\0host=…\0`; peer MUST enable receive-pack (arks: `--enable=receive-pack`). Half-close write after the push body so the peer can finish `report-status`.
7d. **Push result per ref (v0.5.8).** A smart push (HTTP, SSH, `git://`) MUST return the receive-pack outcome **per ref** to the caller: each `ok <ref>` / `ng <ref> <reason>` line of `report-status` ([gitprotocol-pack](https://git-scm.com/docs/gitprotocol-pack) report-status) maps to an accepted or a remote-rejected result carrying the peer's reason verbatim; refs whose advertised tip already equals the new value are reported up to date without a command. Only a failed `unpack` line, a report with no ref lines, or a transport/protocol error fails the whole push. Some `ng` lines MUST NOT fail the refs the peer accepted: the CLI renders git-push's per-ref status table and exit status ([git-push OUTPUT](https://git-scm.com/docs/git-push#_output)) and updates remote-tracking refs only for accepted refs. The legacy all-or-nothing entry points MAY remain as wrappers that fail when any ref is rejected.
7e. **Push-side ref listing (v0.5.8).** The client MUST expose the **receive-pack** advertisement's refs (`info/refs?service=git-receive-pack` on HTTP, smart or dumb; the receive-pack service on SSH / `git://`) so the CLI can DWIM short push destinations, including `:<name>` deletions, against the remote's refs as [git-push](https://git-scm.com/docs/git-push) `<refspec>` describes (`refs/heads/<name>` / `refs/tags/<name>` matched on the remote side), and classify each update (new, fast-forward, forced, up to date, client-side rejected) before sending. The old id of each command MUST be the one that this decision was made on, on every transport and also when the push asks the peer again, so that a ref that moved in between is refused ([gitprotocol-pack](https://git-scm.com/docs/gitprotocol-pack) `old-id`); `--force` changes nothing about that. A push into a repository by path compares the same id with the lock of the ref held, and a dumb push with the WebDAV lock of the ref held. The listing of a plain server can be older than a ref, because the server does not write it. So on a dumb server the push MUST ask for the own file of each ref that it names; that id is the one that it decides on, and the listing speaks only for a ref without a file. When a file cannot be read for another reason than that it is not there, the push MUST end before anything is written. [RFC 4918](https://www.rfc-editor.org/rfc/rfc4918#section-7.3) 7.3 lets a lock on a name without a file make an empty file, and an empty file hides a packed ref. So a push that writes nothing under its lock MUST take such a file away before it unlocks; it MUST NOT delete a file that was there before the lock or that has content. A deletion over WebDAV removes the own file of a ref, as `git push` does; a ref that is also in `packed-refs` has its packed id again. A ref without a file of its own MUST be refused, and the other refs are still sent. When the branch that the server's `HEAD` names has no file, a push that would delete the file of another ref MUST end before anything is written, as `git push` does. With `--dry-run` only this last rule counts. [git-send-pack](https://git-scm.com/docs/git-send-pack) decides on each ref as `push` does, on every transport; with `--dry-run` it MUST send nothing, and an option that arks cannot carry out over a network MUST be refused. `http-push` ([git-http-push](https://git-scm.com/docs/git-http-push)) sends one ref to the ref of the same name, when that is new or a fast-forward, with the same old id. It holds the WebDAV lock of `info/refs` meanwhile, and a server that does not give this lock MUST be left as it is, with exit 1. Every other form (`--dry-run`, `-d`, `-D`, `--all`, `--force`, several refs, no ref, `HEAD`, `<src>:<dst>`) MUST end with an error before anything is sent.
8. **Clone composition (HTTP).** Init repo layout + fetch + baseline checkout of HEAD tree into the work tree (and index) for the claimed non-bare case.
8a. **Clone composition (local path / `file://`).** Resolve path; discover source `$GIT_DIR`; init dest layout; hardlink-or-copy `objects/` from source (prefer hardlink; packs kept; pack-aware store); copy heads/tags + set `HEAD` / `origin` tracking; baseline checkout. Refuse non-local `file://` hosts and non-path schemes outside this table.
8b. **Clone composition (SSH).** Init + SSH fetch + baseline checkout (same as HTTP composition after objects arrive).
8c. **Clone composition (`git://`).** Init + `git://` fetch + baseline checkout (same as HTTP composition after objects arrive).
8d. **`--bundle-uri` (FS5 / NET-006 + G3).** Client MAY seed objects after clone from a **local** bundle file or an **`http(s)://`** GET ([[adr:root/20261110214000]]). HTTP download MUST use an exclusive cache lock (concurrent clones sharing the URI refuse), MUST refuse empty/truncated bodies when `Content-Length` mismatches, then unbundle. Server protocol-v2 **`bundle-uri` advertise + command** is Claimed on `arks-server` ([[plan:root/20261111024440]] G3); CDN/scale SLOs remain separate.
8e. **Checkout smudge (FS6).** Worktree materialize MUST honor configured `filter.<name>.smudge` and MUST in-process resolve Git LFS pointer blobs from `$GIT_DIR/lfs/objects/…` when present (size-checked). Network LFS transfer remains external `git-lfs` / helper.
8f. **Where a relative path starts.** The relative path of a local remote, from the configuration, from `url.<base>.insteadOf` or from the command line, starts at the top of the work tree when the command is started inside the work tree, whatever the subdirectory. It starts at the current directory when the command is started elsewhere: in a bare repository, in the git directory, or with `--git-dir` / `GIT_DIR` and no work tree named. Clone (8a) always takes the current directory. An absolute path and a `file://` URL are not changed. [git-fetch](https://git-scm.com/docs/git-fetch#_git_urls) names local paths but not their start; the rule is what Git 2.43.0 and 2.56.1 do, which agree. `submodule update` clones a relative address from the top of the work tree, too. `submodule add` takes an absolute address, one with a colon, or one that begins with `./` or `../`, the latter only at the top of the work tree ([git-submodule](https://git-scm.com/docs/git-submodule): relative to the default remote of the superproject); it refuses every other with 128 and records nothing.
9. **Capability honesty.** Prefer protocol v1 for M6 product claim (v2 MAY be parsed later). Never advertise unimplemented caps on the client want line beyond the negotiated subset. Unknown optional peer caps MAY be ignored.
10. **Auth.** HTTPS: optional credentials via URL userinfo; `ARKS_REMOTE_USERNAME`/`ARKS_REMOTE_PASSWORD`; configured `credential.helper` (including first-party `wincred` / `libsecret` / `osxkeychain`); `GIT_ASKPASS`/`core.askPass`/`SSH_ASKPASS`; and TTY terminal prompt when `GIT_TERMINAL_PROMPT`≠`0` — [[sot:root/credential-helper-askpass]]. No forge OAuth UX. SSH: OpenSSH agent / key files / `GIT_SSH_COMMAND`. Secrets MUST NOT enter the tree or fixtures. Recorded/local peers MAY need no auth.
11. **Pull.** Incomplete `pull` (fetch+merge without Pa merge) MUST refuse non-zero without mutating remote state. SSH URLs are claimed under Sy-4 (not refuse).

### Claimed shallow subset (G9 / clean-room **G35**; v0.4.0)

12. **`--depth N` only.** Client MAY request positive commit depth on smart HTTP, SSH, and `git://` clone/fetch when the peer advertises the `shallow` capability ([gitprotocol-capabilities](https://git-scm.com/docs/gitprotocol-capabilities) `shallow`; [git-clone `--depth`](https://git-scm.com/docs/git-clone#Documentation/git-clone.txt---depthltdepthgt)). Wire: request `shallow` on the first want line; send `deepen N`; parse server `shallow` / `unshallow` lines; write `$GIT_DIR/shallow` (gitrepository-layout). Existing local shallow OIDs MUST be re-sent as client `shallow` lines on later fetches.
13. **Capability honesty.** MUST NOT request `shallow` / `deepen` / `filter` unless implemented and peer-advertised. Depth against a peer that does not advertise `shallow` MUST refuse. Local path / `file://` clone MUST refuse `--depth` (no pack-protocol deepen on the claimed local object-dir path).
14. **Depth non-claims (remain out).** `deepen-since` / `deepen-not` / `deepen-relative`, `--unshallow`, server-side shallow product. Clean-room proof for depth: [[sot:root/interop-test-matrix]] **G9** via compose **G35** (`verify/matrices/matrix-g035-shallow-depth.md`).

14a. **Push from a shallow repository.** Object enumeration for push packs MUST treat every commit listed in `$GIT_DIR/shallow` as parentless ([gitrepository-layout](https://git-scm.com/docs/gitrepository-layout) `shallow`; [git-clone `--depth`](https://git-scm.com/docs/git-clone#Documentation/git-clone.txt---depthltdepthgt) notes pushes from shallow clones), so absent parents beyond the boundary never fail a push. Any other missing object still fails closed. Found by [[sot:root/cloud-agent-dropin]] (hosted agent sessions start from shallow clones).

### Claimed partial-clone subset (R3 / symmetry **S1** / optional **O2**; v0.5.5)

15. **`--filter` claimed subset (FS4 + G6 + sparse:oid).** Client MAY request `blob:none`, `tree:0`, `tree:<depth>`, `blob:limit=<n>[k|m|g]`, `object:type=(blob|tree|commit|tag)`, `sparse:oid=<hex>` (40- or 64-char OID of a sparse-checkout blob), or `combine:` of already-Claimed children joined by `+` on smart HTTP, SSH, and `git://` clone/fetch when the peer advertises `filter` ([partial-clone](https://git-scm.com/docs/partial-clone); [gitprotocol-pack](https://git-scm.com/docs/gitprotocol-pack) `filter-request`; [git-clone `--filter`](https://git-scm.com/docs/git-clone#Documentation/git-clone.txt---filterltfilter-specgt); [git-rev-list `--filter`](https://git-scm.com/docs/git-rev-list#Documentation/git-rev-list.txt---filterltfilter-specgt)). Wire: request `filter` on the first want line; send `filter <spec>` before flush. Blob-ish names beyond raw hex, `blob:limit=*`, and other unlisted filter-specs MUST refuse fail-closed.
16. **Promisor + extension.** After a successful filtered pack ingest, MUST set `core.repositoryformatversion=1` and `extensions.partialClone=<remote-name>`, and MUST mark the pack with a sibling `.promisor` file. Demand-fetch packs that backfill missing objects for checkout MUST also be marked promisor.
17. **Checkout backfill.** Clone composition MUST demand-fetch missing objects required for HEAD materialization from the promisor remote (`blob:none`: missing blobs; `tree:0`: missing nested trees **and** blobs; `sparse:oid`: missing objects required for HEAD materialization after the filtered pack) before completing worktree materialization (user-visible parity with stock `git clone --filter=<claimed-spec>`). Historical objects outside the HEAD tree MAY remain absent.
18. **Partial-clone non-claims.** `blob:limit=*`, sparse:oid blob-ish beyond hex OID, unknown combine children, multi-`--filter`, multi-promisor ordering product, local/`file://` `--filter`, server-side filter as a sole server product. Unlock `blob:none`: [[adr:root/20261110105547]]. Unlock `tree:0`: [[adr:root/20261110210000]]. G6 Claimed: `object:type` + `combine:` of Claimed children ([[plan:root/20261111024440]]). Unlock `sparse:oid=<hex>`: [[adr:root/20261111031600]].

### Out of scope (M6)

- Git server role / `arks-server` (**M11**).
- Forge product APIs (B).
- CELIR; lease L1+ runtime (**M10**).
- Filter-specs beyond the claimed subset in rule 15.
- Calling M6 **production**.
- Permanent `gix`; product-path `git` subprocess (stock Git allowed only as clean-room oracle / local peer fixture).
- `--shared` / alternates local clone; piped `file://` upload-pack clone (may amend later). Hardlink-prefer for object files is claimed (v0.4.0).
- Redefining **M9** / **M10** / **M11**.

## Why

Wave H unlocks remotes before porcelain waves. A Ring 6 client over proven pkt-line/pack libraries keeps wire semantics standards-first and unlocks clean-room **G7** without waiting for M11 server or forge APIs. Symmetry **S1** closes the honest-N/A filter/promisor gap without inventing non-Git wire.

## Verification

1. Host (advisory): `CARGO_BUILD_JOBS=2 cargo test -p arks-remote` and Wave H CLI tests via `-p arks`.
2. Clean-room **G7** `remote-recorded` (+ G1–G6 regression) per `verify/matrices/matrix-m006-clean-room-smart-http-client.md` — authoritative. **G8** default **Refuse-closed** without opt-in secrets ([[adr:root/20261110151000]]); live only when `ARKS_G8_LIVE=1` + token + URL. Host green alone is not product-verified.
3. Clean-room **G35** (`verify/matrices/matrix-g035-shallow-depth.md`, compose `g035-shallow-depth`) for the claimed `--depth` shallow subset (**G9** semantics). Host green alone is not product-verified.
4. Residual **R3** / symmetry **S1** / optional **O2**: host wire (or clean-room twin) MUST prove `clone --filter=blob:none` and `clone --filter=tree:0` vs stock peer with `filter` advertised → `extensions.partialClone` + `.promisor` + HEAD worktree; Claimed only with evidence. Unclaimed filter-specs MUST still refuse. Symmetry e2e expansion is **S6** / G39-class.
5. `spec check` clean for this SoT.
6. Workspace `cargo metadata`: `arks-remote` depends inward only; zero `gix`/gitoxide; zero `celir` edges.
