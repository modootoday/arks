//! Dumb HTTP client fetch/clone + WebDAV push path (additive beside smart HTTP).
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-http#_dumb_clients>
//! Fetch flow: discover refs via dumb `info/refs` body (no smart service pkt-line),
//! read `objects/info/packs`, download listed packs, fetch missing loose
//! objects by OID path, update remote-tracking refs.
//!
//! Push flow (R2/S3): when receive-pack discovery is dumb, speak WebDAV write
//! ([git-http-push](https://git-scm.com/docs/git-http-push),
//! [RFC 4918](https://datatracker.ietf.org/doc/html/rfc4918),
//! [[adr:root/20261110190000]], [[adr:root/20261110112600]]) including ref
//! `DELETE` for zero-oid updates.

use crate::advertise::{AdvertisedRef, Advertisement};
use crate::config::map_refspec;
use crate::error::RemoteError;
use crate::fetch::{FetchOptions, FetchOutcome};
use crate::push::{PushOptions, PushUpdate, objects_to_send, zero_oid};
use crate::store_refs::{specs_of, store_refs};
use crate::transport::{HttpRequest, Transport, header, require_success};
use crate::url::join_url;
use arks_object::{
    Commit, ObjectKind, RawObject, Tree, TreeMode, loose_rel_path, zlib_compress, zlib_decompress,
};
use arks_oid::Oid;
use arks_repo::{Repository, ancestor_set};
use arks_store::ObjectStore;
use std::collections::HashSet;
use std::path::PathBuf;

/// Parse dumb `info/refs` body (TAB-separated; optional peeled `^{}` lines ignored).
pub(crate) fn parse_dumb_info_refs(body: &[u8]) -> Result<Advertisement, RemoteError> {
    let text = std::str::from_utf8(body).map_err(|e| RemoteError::Protocol(e.to_string()))?;
    let mut refs = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let (oid_hex, name) = line
            .split_once('\t')
            .ok_or_else(|| RemoteError::Protocol(format!("bad dumb info/refs line: {line}")))?;
        if name.ends_with("^{}") {
            // Peeled tag lines: keep direct tag entry only for claimed subset.
            continue;
        }
        let oid = Oid::from_hex(oid_hex.trim())
            .map_err(|e| RemoteError::Protocol(format!("dumb info/refs oid: {e}")))?;
        refs.push(AdvertisedRef {
            name: name.trim().to_string(),
            oid,
        });
    }
    Ok(Advertisement {
        capabilities: Vec::new(),
        refs,
    })
}

/// True when an info/refs response looks like dumb (not smart pkt-line).
pub(crate) fn looks_like_dumb_info_refs(content_type: Option<&str>, body: &[u8]) -> bool {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("application/x-git-") {
            return false;
        }
        if lower.contains("text/plain") {
            return true;
        }
    }
    // No/odd content-type: dumb bodies are text lines, not `# service=` pkt-line.
    if body.len() >= 5 && body[4] == b'#' {
        return false;
    }
    body.contains(&b'\t')
}

pub(crate) fn fetch_dumb_with<T: Transport>(
    transport: &mut T,
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
    opts: &FetchOptions,
    ad: &Advertisement,
) -> Result<FetchOutcome, RemoteError> {
    repo.store_mut().set_pack_flush(opts.pack_flush);
    if opts.depth.is_some() {
        return Err(RemoteError::NotImplemented(
            "clone/fetch --depth is not claimed for dumb HTTP (pack-protocol deepen only)".into(),
        ));
    }
    if opts.filter.is_some() {
        return Err(RemoteError::NotImplemented(
            "clone/fetch --filter is not claimed for dumb HTTP (pack-protocol filter only)".into(),
        ));
    }

    crate::advertise::ensure_remote_object_format(repo, ad)?;
    let (head_branch, head_oid) = head_from_dumb(transport, url, ad)?;

    // Demand-fetch (`want_oids`) fetches only the requested object closure into the
    // local ODB without rewriting `refs/remotes/*` tracking refs.
    if let Some(oids) = &opts.want_oids {
        if !oids.is_empty() {
            download_packs(transport, repo, url).map_err(|e| e.for_object(url, &oids[0]))?;
            for tip in oids {
                ensure_object_closure(transport, repo, url, tip)?;
            }
        }
        return Ok(FetchOutcome {
            head_branch,
            head_oid,
            ..Default::default()
        });
    }

    let specs = specs_of(repo, remote_name, ad, opts)?;
    let first = first_wanted(repo, ad, head_oid);
    download_packs(transport, repo, url).map_err(|e| match &first {
        Some(id) => e.for_object(url, id),
        None => e,
    })?;

    // The tags that are asked for come with the branches.
    let mut wants: Vec<Oid> = Vec::new();
    for r in &ad.refs {
        let is_wanted = r.name.starts_with("refs/heads/")
            || (opts.tags == Some(true) && r.name.starts_with("refs/tags/"))
            || specs
                .iter()
                .any(|spec| map_refspec(spec, &r.name).is_some());
        if is_wanted && !wants.contains(&r.oid) {
            wants.push(r.oid);
        }
    }
    if wants.is_empty()
        && let Some(oid) = head_oid
    {
        wants.push(oid);
    }

    for tip in &wants {
        ensure_object_closure(transport, repo, url, tip)?;
    }

    let stored = store_refs(repo, ad, &specs, opts)?;
    if let Some(branch) = &head_branch
        && let Some(rest) = branch.strip_prefix("refs/heads/")
    {
        let tracking = format!("refs/remotes/{remote_name}/{rest}");
        let sym = format!("refs/remotes/{remote_name}/HEAD");
        if let Some(oid) = head_oid {
            opts.store(repo, branch, &tracking, &oid)?;
        }
        repo.refs_mut()
            .set_symbolic(&sym, &tracking)
            .map_err(|e| RemoteError::Msg(e.to_string()))?;
    }

    Ok(FetchOutcome {
        updated: stored.updated,
        kept_tags: stored.kept_tags,
        asked_tags: stored.asked_tags,
        head_branch,
        head_oid,
    })
}

fn head_from_dumb<T: Transport>(
    transport: &mut T,
    url: &str,
    ad: &Advertisement,
) -> Result<(Option<String>, Option<Oid>), RemoteError> {
    let head_url = join_url(url, "HEAD");
    let answer = transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: head_url,
        headers: Vec::new(),
        body: Vec::new(),
    });
    // As git: `HEAD` is unknown then, and the refs are taken all the same.
    if matches!(answer, Err(RemoteError::CutShort { .. })) {
        return Ok((None, None));
    }
    if let Ok(resp) = answer
        && resp.status == 200
        && let Ok(text) = std::str::from_utf8(&resp.body)
    {
        let text = text.trim();
        if let Some(target) = text.strip_prefix("ref: ") {
            let name = target.trim().to_string();
            let oid = ad.refs.iter().find(|r| r.name == name).map(|r| r.oid);
            return Ok((Some(name), oid));
        }
        if let Ok(oid) = Oid::from_hex(text) {
            return Ok((None, Some(oid)));
        }
    }
    if let Some(r) = ad.refs.iter().find(|r| r.name.starts_with("refs/heads/")) {
        return Ok((Some(r.name.clone()), Some(r.oid)));
    }
    Ok((None, None))
}

/// The object that a fetch needs first: the commit of `HEAD`, else that of the first ref.
fn first_wanted(repo: &Repository, ad: &Advertisement, head: Option<Oid>) -> Option<Oid> {
    let tips = || head.into_iter().chain(ad.refs.iter().map(|r| r.oid));
    tips()
        .find(|id| !repo.store().exists(id).unwrap_or(false))
        .or_else(|| tips().next())
}

fn download_packs<T: Transport>(
    transport: &mut T,
    repo: &mut Repository,
    url: &str,
) -> Result<(), RemoteError> {
    let packs_url = join_url(url, "objects/info/packs");
    let resp = match transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: packs_url,
        headers: Vec::new(),
        body: Vec::new(),
    }) {
        Ok(r) => r,
        Err(e) if e.status() == Some(404) => return Ok(()),
        Err(e) => return Err(e),
    };
    if resp.status == 404 {
        return Ok(());
    }
    require_success(&resp, "objects/info/packs")?;
    let text = std::str::from_utf8(&resp.body).map_err(|e| RemoteError::Protocol(e.to_string()))?;
    for line in text.lines() {
        let line = line.trim();
        let Some(name) = line.strip_prefix("P ") else {
            continue;
        };
        let name = name.trim();
        if !(name.starts_with("pack-") && name.ends_with(".pack")) {
            continue;
        }
        let pack_bytes = get_bytes(transport, url, &format!("objects/pack/{name}"))?;
        let idx_name = name.replacen(".pack", ".idx", 1);
        let _ = get_bytes(transport, url, &format!("objects/pack/{idx_name}"));
        let format = repo.object_format();
        repo.store_mut()
            .ingest_pack_bytes(&pack_bytes, format)
            .map_err(|e| RemoteError::Protocol(format!("dumb pack ingest: {e}")))?;
    }
    Ok(())
}

fn ensure_object_closure<T: Transport>(
    transport: &mut T,
    repo: &mut Repository,
    url: &str,
    tip: &Oid,
) -> Result<(), RemoteError> {
    let mut frontier = vec![*tip];
    let mut seen = HashSet::new();
    while let Some(oid) = frontier.pop() {
        if !seen.insert(oid) {
            continue;
        }
        let store_error = |e: arks_store::StoreError| RemoteError::Msg(e.to_string());
        if !repo.store().is_stored(&oid).map_err(store_error)? {
            let fetched = fetch_loose(transport, repo, url, &oid);
            // The server need not have the empty tree, which is known without its object.
            if !repo.store().exists(&oid).map_err(store_error)? {
                fetched?;
            }
        }
        let obj = repo
            .store()
            .get(&oid)
            .map_err(|e| RemoteError::Msg(e.to_string()))?;
        match obj.kind {
            ObjectKind::Commit => {
                let c =
                    Commit::decode(&obj.payload).map_err(|e| RemoteError::Msg(e.to_string()))?;
                frontier.push(c.tree);
                frontier.extend(c.parents);
            }
            ObjectKind::Tree => {
                let t = Tree::decode(&obj.payload, repo.oid_kind())
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
                for e in t.entries {
                    if e.mode == TreeMode::Gitlink {
                        continue;
                    }
                    frontier.push(e.oid);
                }
            }
            ObjectKind::Tag => {
                let first = obj.payload.split(|b| *b == b'\n').next();
                let hex = first.and_then(|line| line.strip_prefix(b"object "));
                let target = hex
                    .and_then(|hex| std::str::from_utf8(hex).ok())
                    .and_then(|hex| Oid::from_hex(hex).ok())
                    .ok_or_else(|| RemoteError::Msg(format!("tag {oid} names no object")))?;
                frontier.push(target);
            }
            ObjectKind::Blob => {}
        }
    }
    Ok(())
}

fn fetch_loose<T: Transport>(
    transport: &mut T,
    repo: &mut Repository,
    url: &str,
    oid: &Oid,
) -> Result<(), RemoteError> {
    let rel: PathBuf = loose_rel_path(oid);
    let rel = rel.to_string_lossy().replace('\\', "/");
    let bytes =
        get_bytes(transport, url, &format!("objects/{rel}")).map_err(|e| e.for_object(url, oid))?;
    let plain = zlib_decompress(&bytes).map_err(|e| RemoteError::Protocol(e.to_string()))?;
    let obj =
        RawObject::decode_uncompressed(&plain).map_err(|e| RemoteError::Protocol(e.to_string()))?;
    let format = repo.object_format();
    repo.store_mut()
        .put(format, &obj)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    Ok(())
}

fn get_bytes<T: Transport>(
    transport: &mut T,
    base: &str,
    rel: &str,
) -> Result<Vec<u8>, RemoteError> {
    let url = join_url(base, rel);
    let resp = transport.exchange(&HttpRequest {
        method: "GET".into(),
        url,
        headers: Vec::new(),
        body: Vec::new(),
    })?;
    require_success(&resp, rel)?;
    Ok(resp.body)
}

/// Dumb HTTP push via WebDAV (git-http-push subset).
///
/// `info_body` is the dumb `info/refs` entity already returned for receive-pack
/// discovery (smart→dumb fallback; no second GET required).
///
/// Zero `new_oid` updates are remote ref deletes (S3 / WebDAV `DELETE`).
///
/// The refs that were refused, with the reason; the others are written.
pub(crate) fn push_dumb_with<T: Transport>(
    transport: &mut T,
    repo: &Repository,
    url: &str,
    updates: &[PushUpdate],
    info_body: &[u8],
    opts: &PushOptions,
) -> Result<Vec<(String, String)>, RemoteError> {
    let mut ad = parse_dumb_info_refs(info_body)?;
    crate::advertise::ensure_remote_object_format(repo, &ad)?;
    // Optional PROPFIND — arks server always supports exclusive write locks.
    let _ = transport.exchange(&HttpRequest {
        method: "PROPFIND".into(),
        url: join_url(url, ""),
        headers: vec![("Depth".into(), "0".into())],
        body: Vec::new(),
    });

    let head_target = remote_head_symref(transport, url)?;

    if opts.seen.is_none() {
        let names: Vec<String> = updates.iter().map(|u| u.refname.clone()).collect();
        for (name, oid) in own_files(transport, url, &names)? {
            ad.refs.retain(|r| r.name != name);
            ad.refs.push(AdvertisedRef { name, oid });
        }
    }
    let mut tips = Vec::new();
    let mut bases = Vec::new();
    // (old, new, refname)
    let mut planned: Vec<(Oid, Oid, String)> = Vec::new();
    let mut deletes: Vec<(String, Oid)> = Vec::new();
    for update in updates {
        let old = opts.old_id(&ad, &update.refname);
        if let Some(expect) = update.expected_old {
            // Fail closed early when the advertised tip already moved.
            if old != expect {
                return Err(RemoteError::Rejected(format!(
                    "force-with-lease failed for {}: expected {}, remote has {}",
                    update.refname,
                    expect.to_hex(),
                    old.to_hex()
                )));
            }
        }
        if update.new_oid.as_bytes().iter().all(|b| *b == 0) {
            if old.as_bytes().iter().all(|b| *b == 0) {
                continue;
            }
            if head_target.as_deref() == Some(update.refname.as_str()) {
                return Err(RemoteError::Rejected(format!(
                    "cannot delete remote HEAD target {}",
                    update.refname
                )));
            }
            deletes.push((update.refname.clone(), old));
            continue;
        }
        if old == update.new_oid {
            continue;
        }
        if !old.as_bytes().iter().all(|b| *b == 0) {
            // A caller that has looked before (`seen`) has decided on a value that is no
            // fast-forward, and so has a lease. Without either, only a fast-forward goes.
            if update.expected_old.is_none() && opts.seen.is_none() {
                let anc = ancestor_set(repo, update.new_oid)
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
                if !anc.contains(&old) {
                    return Err(RemoteError::Rejected(format!(
                        "{} non-fast-forward",
                        update.refname
                    )));
                }
            }
            if repo.store().exists(&old).unwrap_or(false) {
                bases.push(old);
            }
        }
        tips.push(update.new_oid);
        planned.push((old, update.new_oid, update.refname.clone()));
    }
    if planned.is_empty() && deletes.is_empty() {
        return Ok(Vec::new());
    }

    let needed = objects_to_send(repo, &tips, &bases)?;
    for obj in &needed {
        let oid = obj
            .oid(repo.object_format())
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        upload_loose(transport, url, &oid, obj)?;
    }

    // Each ref is refused for itself, and those behind it are still sent.
    let mut refused = Vec::new();
    let mut written = false;
    for plan in &planned {
        let end = dav_put_ref(transport, url, plan);
        note(end, &plan.2, &mut written, &mut refused)?;
    }
    for (refname, old) in &deletes {
        let end = dav_delete_ref(transport, url, refname, old);
        note(end, refname, &mut written, &mut refused)?;
    }
    Ok(refused)
}

/// Take down how the push of one ref ended. An error of the connection ends the whole push only
/// while no ref has been written.
fn note(
    end: Result<(), RemoteError>,
    refname: &str,
    written: &mut bool,
    refused: &mut Vec<(String, String)>,
) -> Result<(), RemoteError> {
    match end {
        Ok(()) => *written = true,
        Err(RemoteError::Rejected(why)) => refused.push((refname.into(), why)),
        Err(e) if *written => refused.push((refname.into(), e.to_string())),
        Err(e) => return Err(e),
    }
    Ok(())
}

/// Write one ref with its lock held, unless it has moved.
fn dav_put_ref<T: Transport>(
    transport: &mut T,
    url: &str,
    (old, new, refname): &(Oid, Oid, String),
) -> Result<(), RemoteError> {
    let lock = dav_lock_unmoved(transport, url, refname, old)?;
    let body = format!("{}\n", new.to_hex()).into_bytes();
    let mut headers = lock.headers();
    headers.push(("Content-Type".into(), "text/plain".into()));
    let put = transport.exchange(&HttpRequest {
        method: "PUT".into(),
        url: join_url(url, refname),
        headers,
        body,
    });
    if let Err(e) = put.and_then(|put| require_success(&put, &format!("PUT {refname}"))) {
        lock.give_up(transport, url, refname);
        return Err(e);
    }
    // The ref is written, whatever becomes of the lock.
    let _ = dav_unlock(transport, url, refname, &lock.token);
    Ok(())
}

fn remote_head_symref<T: Transport>(
    transport: &mut T,
    base: &str,
) -> Result<Option<String>, RemoteError> {
    let resp = match transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: join_url(base, "HEAD"),
        headers: Vec::new(),
        body: Vec::new(),
    }) {
        Ok(r) => r,
        Err(e) if e.status() == Some(404) => return Ok(None),
        Err(e) => return Err(e),
    };
    if !(200..300).contains(&resp.status) {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&resp.body);
    let line = text.lines().next().unwrap_or("").trim();
    if let Some(rest) = line.strip_prefix("ref: ") {
        return Ok(Some(rest.trim().to_string()));
    }
    Ok(None)
}

fn dav_delete_ref<T: Transport>(
    transport: &mut T,
    base: &str,
    refname: &str,
    old: &Oid,
) -> Result<(), RemoteError> {
    let lock = dav_lock_unmoved(transport, base, refname, old)?;
    // Only the listing names a ref when its file is one that the lock has made.
    let end = match lock.made_file(transport, base, refname) {
        Ok(true) => Err(RemoteError::Rejected(NO_FILE.into())),
        Ok(false) => lock.delete(transport, base, refname),
        Err(e) => Err(e),
    };
    if let Err(e) = end {
        lock.give_up(transport, base, refname);
        return Err(e);
    }
    // Lock file may already be gone with the ref; UNLOCK best-effort.
    let _ = dav_unlock(transport, base, refname, &lock.token);
    Ok(())
}

fn upload_loose<T: Transport>(
    transport: &mut T,
    base: &str,
    oid: &Oid,
    obj: &RawObject,
) -> Result<(), RemoteError> {
    let rel = loose_rel_path(oid);
    let rel = rel.to_string_lossy().replace('\\', "/");
    let obj_rel = format!("objects/{rel}");
    // Skip upload when the peer already has the object.
    // Cleartext transport maps non-2xx to Err — treat HTTP 404 as missing.
    match transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: join_url(base, &obj_rel),
        headers: Vec::new(),
        body: Vec::new(),
    }) {
        Ok(resp) if resp.status == 200 => return Ok(()),
        Ok(_) => {}
        Err(e) if e.status() == Some(404) => {}
        Err(e) => return Err(e),
    }
    let fanout = &oid.to_hex()[..2];
    match transport.exchange(&HttpRequest {
        method: "MKCOL".into(),
        url: join_url(base, &format!("objects/{fanout}")),
        headers: Vec::new(),
        body: Vec::new(),
    }) {
        // 201 created; 405 exists — both OK for git-http-push-class clients.
        Ok(_) => {}
        Err(e) if matches!(e.status(), Some(405 | 409)) => {}
        Err(e) => return Err(e),
    }
    let compressed = zlib_compress(&obj.encode_uncompressed())
        .map_err(|e| RemoteError::Protocol(e.to_string()))?;
    // PUT to a temp name then MOVE (git-http-push race-safety pattern).
    let tmp_rel = format!("{obj_rel}_arks_tmp");
    let put = transport.exchange(&HttpRequest {
        method: "PUT".into(),
        url: join_url(base, &tmp_rel),
        headers: vec![(
            "Content-Type".into(),
            "application/x-git-loose-object".into(),
        )],
        body: compressed,
    })?;
    if !(200..300).contains(&put.status) {
        return Err(RemoteError::Http(format!(
            "PUT {tmp_rel} -> HTTP {}",
            put.status
        )));
    }
    let dest = join_url(base, &obj_rel);
    let mv = transport.exchange(&HttpRequest {
        method: "MOVE".into(),
        url: join_url(base, &tmp_rel),
        headers: vec![("Destination".into(), dest)],
        body: Vec::new(),
    })?;
    if !(200..300).contains(&mv.status) {
        return Err(RemoteError::Http(format!(
            "MOVE {tmp_rel} -> HTTP {}",
            mv.status
        )));
    }
    Ok(())
}

/// Why a ref is not deleted that the listing names and that has no file; git's words.
const NO_FILE: &str = "cannot remove";

/// The lock of one ref.
struct DavLock {
    token: String,
    /// The ref had no file before the lock.
    without_file: bool,
}

impl DavLock {
    fn headers(&self) -> Vec<(String, String)> {
        let token = &self.token;
        vec![
            ("If".into(), format!("(<{token}>)")),
            ("Lock-Token".into(), format!("<{token}>")),
        ]
    }

    /// Did the lock make an empty file (RFC 4918, 7.3)? It hides a packed ref of the same name.
    fn made_file<T: Transport>(
        &self,
        transport: &mut T,
        base: &str,
        refname: &str,
    ) -> Result<bool, RemoteError> {
        Ok(self.without_file
            && get_if_there(transport, base, refname)?.is_some_and(|content| content.is_empty()))
    }

    fn delete<T: Transport>(
        &self,
        transport: &mut T,
        base: &str,
        refname: &str,
    ) -> Result<(), RemoteError> {
        let del = transport.exchange(&HttpRequest {
            method: "DELETE".into(),
            url: join_url(base, refname),
            headers: self.headers(),
            body: Vec::new(),
        });
        match del {
            Ok(del) if del.status == 404 => Err(RemoteError::Rejected(NO_FILE.into())),
            Err(e) if e.status() == Some(404) => Err(RemoteError::Rejected(NO_FILE.into())),
            del => require_success(&del?, &format!("DELETE {refname}")),
        }
    }

    /// Unlock a ref for which nothing was written, and leave the server as it was before the
    /// lock. The error that led here is the one to tell.
    fn give_up<T: Transport>(self, transport: &mut T, base: &str, refname: &str) {
        if self.made_file(transport, base, refname).unwrap_or(false) {
            let _ = self.delete(transport, base, refname);
        }
        let _ = dav_unlock(transport, base, refname, &self.token);
    }
}

/// Lock a ref that still has the id `old`.
fn dav_lock_unmoved<T: Transport>(
    transport: &mut T,
    base: &str,
    refname: &str,
    old: &Oid,
) -> Result<DavLock, RemoteError> {
    let without_file = get_if_there(transport, base, refname)?.is_none();
    let token = dav_lock(transport, base, refname)?;
    let lock = DavLock {
        token,
        without_file,
    };
    let still = tip_under_lock(transport, base, refname).and_then(|now| match now == *old {
        true => Ok(()),
        false => Err(RemoteError::Rejected(format!(
            "is at {} but expected {}",
            now.to_hex(),
            old.to_hex()
        ))),
    });
    if let Err(e) = still {
        lock.give_up(transport, base, refname);
        return Err(e);
    }
    Ok(lock)
}

/// The ids of those of `names` that have a file of their own on a plain server. The file is
/// right where the listing is old: a push of ours writes the one and not the other. A ref
/// without a file can be a packed one, and the listing speaks for it.
pub fn own_files_of_refs(url: &str, names: &[String]) -> Result<Vec<(String, Oid)>, RemoteError> {
    own_files(&mut crate::http::UreqTransport::new(), url, names)
}

fn own_files<T: Transport>(
    transport: &mut T,
    url: &str,
    names: &[String],
) -> Result<Vec<(String, Oid)>, RemoteError> {
    let mut found = Vec::new();
    for name in names {
        if let Some(id) = dav_get_ref_oid(transport, url, name)? {
            found.push((name.clone(), id));
        }
    }
    Ok(found)
}

/// The branch that the `HEAD` of a plain server names, when it has no file there. git deletes no
/// ref then.
pub fn head_branch_without_file(url: &str) -> Result<Option<String>, RemoteError> {
    let mut transport = crate::http::UreqTransport::new();
    let Some(head) = remote_head_symref(&mut transport, url)? else {
        return Ok(None);
    };
    if dav_get_ref_oid(&mut transport, url, &head)?.is_some() {
        return Ok(None);
    }
    Ok(Some(head))
}

/// The id that the ref has now, zero when there is none; to be asked with its lock held. A
/// packed ref has no file of its own, so then a fresh listing speaks for it. A plain server does
/// not keep the listing fresh: a ref that was deleted since is still in it and counts as there.
fn tip_under_lock<T: Transport>(
    transport: &mut T,
    base: &str,
    refname: &str,
) -> Result<Oid, RemoteError> {
    if let Some(now) = dav_get_ref_oid(transport, base, refname)? {
        return Ok(now);
    }
    let listing = transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: join_url(base, "info/refs"),
        headers: Vec::new(),
        body: Vec::new(),
    })?;
    require_success(&listing, "info/refs")?;
    let listed = parse_dumb_info_refs(&listing.body)?;
    let entry = listed.refs.iter().find(|r| r.name == refname);
    Ok(entry.map_or_else(zero_oid, |r| r.oid))
}

/// The content of a file on the server, `None` when it is not there.
fn get_if_there<T: Transport>(
    transport: &mut T,
    base: &str,
    rel: &str,
) -> Result<Option<Vec<u8>>, RemoteError> {
    let resp = match transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: join_url(base, rel),
        headers: Vec::new(),
        body: Vec::new(),
    }) {
        Ok(r) => r,
        // UreqTransport maps non-2xx to Err; treat missing tip as None.
        Err(e) if e.status() == Some(404) => return Ok(None),
        Err(e) => return Err(e),
    };
    if resp.status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&resp.status) {
        return Err(RemoteError::Http(format!(
            "GET {rel} -> HTTP {}",
            resp.status
        )));
    }
    Ok(Some(resp.body))
}

/// Read current tip OID for a ref under dumb HTTP (for CAS-over-DAV lease).
fn dav_get_ref_oid<T: Transport>(
    transport: &mut T,
    base: &str,
    rel: &str,
) -> Result<Option<Oid>, RemoteError> {
    let Some(body) = get_if_there(transport, base, rel)? else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&body)
        .map_err(|e| RemoteError::Protocol(format!("ref body utf-8: {e}")))?;
    let hex = text.split_whitespace().next().unwrap_or("");
    if hex.is_empty() {
        return Ok(None);
    }
    let oid = Oid::from_hex(hex).map_err(|e| RemoteError::Protocol(format!("ref oid: {e}")))?;
    Ok(Some(oid))
}

fn dav_lock<T: Transport>(transport: &mut T, base: &str, rel: &str) -> Result<String, RemoteError> {
    let resp = transport.exchange(&HttpRequest {
        method: "LOCK".into(),
        url: join_url(base, rel),
        headers: vec![
            ("Content-Type".into(), "application/xml".into()),
            ("Depth".into(), "0".into()),
            ("Timeout".into(), "Second-600".into()),
        ],
        body: br#"<?xml version="1.0" encoding="utf-8"?>
<D:lockinfo xmlns:D="DAV:">
  <D:lockscope><D:exclusive/></D:lockscope>
  <D:locktype><D:write/></D:locktype>
</D:lockinfo>
"#
        .to_vec(),
    })?;
    if !(200..300).contains(&resp.status) {
        return Err(RemoteError::Http(format!(
            "LOCK {rel} -> HTTP {}",
            resp.status
        )));
    }
    if let Some(tok) = header(&resp.headers, "lock-token") {
        return Ok(tok
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_string());
    }
    // Parse locktoken href from body as fallback.
    let text = String::from_utf8_lossy(&resp.body);
    if let Some(idx) = text.find("opaquelocktoken:") {
        let rest = &text[idx..];
        let end = rest
            .find(|c: char| c == '<' || c == '>' || c.is_whitespace())
            .unwrap_or(rest.len());
        return Ok(rest[..end].to_string());
    }
    Err(RemoteError::Protocol(format!(
        "LOCK {rel} response missing lock token"
    )))
}

/// The WebDAV lock of `info/refs`. `http-push` holds it while it works, so it needs a server that
/// has such locks (<https://git-scm.com/docs/git-http-push>).
pub struct ListingLock {
    transport: crate::http::UreqTransport,
    url: String,
    token: Option<String>,
}

impl ListingLock {
    /// Without a listing there is nothing to lock. `None` when the server gives no lock.
    pub fn take(url: &str) -> Result<Option<Self>, RemoteError> {
        let mut transport = crate::http::UreqTransport::new();
        let token = match get_if_there(&mut transport, url, "info/refs")? {
            Some(_) if !has_directory(&mut transport, url, "info/") => return Ok(None),
            Some(_) => match dav_lock(&mut transport, url, "info/refs") {
                Ok(token) => Some(token),
                Err(_) => return Ok(None),
            },
            None => None,
        };
        Ok(Some(Self {
            transport,
            url: url.to_string(),
            token,
        }))
    }

    /// The push has its result already, whatever becomes of the lock.
    pub fn release(mut self) {
        if let Some(token) = &self.token {
            let _ = dav_unlock(&mut self.transport, &self.url, "info/refs", token);
        }
    }
}

/// `MKCOL` answers 405 for a directory that is there (RFC 4918, 9.3.1). As git, ask before a lock.
fn has_directory<T: Transport>(transport: &mut T, base: &str, rel: &str) -> bool {
    let made = transport.exchange(&HttpRequest {
        method: "MKCOL".into(),
        url: join_url(base, rel),
        headers: Vec::new(),
        body: Vec::new(),
    });
    match made {
        Ok(resp) => resp.status == 405 || (200..300).contains(&resp.status),
        Err(e) => e.status() == Some(405),
    }
}

fn dav_unlock<T: Transport>(
    transport: &mut T,
    base: &str,
    rel: &str,
    token: &str,
) -> Result<(), RemoteError> {
    let resp = transport.exchange(&HttpRequest {
        method: "UNLOCK".into(),
        url: join_url(base, rel),
        headers: vec![("Lock-Token".into(), format!("<{token}>"))],
        body: Vec::new(),
    })?;
    if !(200..300).contains(&resp.status) {
        return Err(RemoteError::Http(format!(
            "UNLOCK {rel} -> HTTP {}",
            resp.status
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::fetch_with;
    use crate::mock::MemoryPeer;
    use crate::transport::HttpResponse;
    use std::path::Path;
    use tempfile::TempDir;

    fn init_empty_repo(root: &Path) -> Repository {
        let git = root.join(".git");
        std::fs::create_dir_all(git.join("objects")).unwrap();
        std::fs::create_dir_all(git.join("refs").join("heads")).unwrap();
        std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .unwrap();
        Repository::open(&git).unwrap()
    }

    #[test]
    fn parse_dumb_refs_tab_separated() {
        let body = b"\
95dcfa3633004da0049d3d0fa03f80589cbcaf31\trefs/heads/maint\n\
d049f6c27a2244e12041955e262a404c7faba355\trefs/heads/master\n\
2cb58b79488a98d2721cea644875a8dd0026b115\trefs/tags/v1.0\n\
a3c2e2402b99163d1d59756e5f207ae21cccba4c\trefs/tags/v1.0^{}\n";
        let ad = parse_dumb_info_refs(body).unwrap();
        assert_eq!(ad.refs.len(), 3);
        assert_eq!(ad.refs[1].name, "refs/heads/master");
        assert!(looks_like_dumb_info_refs(Some("text/plain"), body));
        assert!(!looks_like_dumb_info_refs(
            Some("application/x-git-upload-pack-advertisement"),
            body
        ));
    }

    #[test]
    fn dumb_fetch_want_oids_fetches_exact_closure_without_overwriting_tracking_refs() {
        let mut peer = MemoryPeer::new();
        peer.prefer_dumb = true;
        // Seed notes ref first, then main branch so HEAD points to refs/heads/main.
        let notes_oid = peer
            .seed_file(
                "refs/notes/arks/meta",
                "note-entry",
                b"{\"schema\":1}\n",
                "portable note",
            )
            .unwrap();
        let main_oid = peer
            .seed_file("refs/heads/main", "README.md", b"main branch\n", "main")
            .unwrap();
        assert_ne!(notes_oid, main_oid);

        // Case 1: Existing tracking ref must NOT be overwritten during want_oids demand fetch.
        let tmp = TempDir::new().unwrap();
        let mut repo = init_empty_repo(tmp.path());
        let prior_tracking = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
        repo.refs_mut()
            .update("refs/remotes/origin/main", &prior_tracking, None)
            .unwrap();

        let outcome = fetch_with(
            &mut peer,
            &mut repo,
            "http://memory.test/repo.git",
            "origin",
            &FetchOptions {
                want_oids: Some(vec![notes_oid]),
                ..FetchOptions::default()
            },
        )
        .unwrap();

        assert!(
            outcome.updated.is_empty(),
            "want_oids demand fetch must not report ref updates"
        );
        // Full closure (commit -> tree -> blob) of notes_oid is present in local ODB.
        let notes_obj = repo.get_object(&notes_oid).unwrap();
        assert_eq!(notes_obj.kind, ObjectKind::Commit);
        let notes_commit = Commit::decode(&notes_obj.payload).unwrap();
        let tree_obj = repo.get_object(&notes_commit.tree).unwrap();
        assert_eq!(tree_obj.kind, ObjectKind::Tree);
        let tree = Tree::decode(&tree_obj.payload, repo.oid_kind()).unwrap();
        assert_eq!(tree.entries.len(), 1);
        let blob_obj = repo.get_object(&tree.entries[0].oid).unwrap();
        assert_eq!(blob_obj.payload, b"{\"schema\":1}\n");

        // Unrequested branch commit must NOT be fetched and existing tracking ref stays intact.
        assert!(!repo.store().exists(&main_oid).unwrap());
        assert_eq!(
            repo.refs().resolve("refs/remotes/origin/main").unwrap(),
            prior_tracking
        );
        assert!(repo.refs().read("refs/remotes/origin/HEAD").is_err());

        // Case 2: Empty want_oids returns cleanly without creating tracking refs.
        let tmp2 = TempDir::new().unwrap();
        let mut repo2 = init_empty_repo(tmp2.path());
        let empty_outcome = fetch_with(
            &mut peer,
            &mut repo2,
            "http://memory.test/repo.git",
            "origin",
            &FetchOptions {
                want_oids: Some(Vec::new()),
                ..FetchOptions::default()
            },
        )
        .unwrap();
        assert!(empty_outcome.updated.is_empty());
        assert!(repo2.refs().resolve("refs/remotes/origin/main").is_err());
        assert!(repo2.refs().read("refs/remotes/origin/HEAD").is_err());
    }

    /// A server that has the files below a directory.
    struct Files(std::path::PathBuf);

    impl Transport for Files {
        fn exchange(&mut self, request: &HttpRequest) -> Result<HttpResponse, RemoteError> {
            let path = request.url.strip_prefix("http://memory.test/").unwrap();
            let file = std::fs::read(self.0.join(path));
            Ok(HttpResponse {
                status: if file.is_ok() { 200 } else { 404 },
                headers: Vec::new(),
                body: file.unwrap_or_default(),
            })
        }
    }

    #[test]
    fn the_empty_tree_comes_along_when_the_server_has_it() {
        for has_tree in [true, false] {
            let (there, here) = (TempDir::new().unwrap(), TempDir::new().unwrap());
            let mut server = init_empty_repo(there.path());
            let mut repo = init_empty_repo(here.path());
            let format = repo.object_format();
            let tree = RawObject::new(ObjectKind::Tree, Vec::new());
            if has_tree {
                server.store_mut().put(format, &tree).unwrap();
            }
            let tree = tree.oid(format).unwrap();
            let who = "n <n@example.invalid> 1700000000 +0000";
            let commit = format!("tree {tree}\nauthor {who}\ncommitter {who}\n\nc\n");
            let commit = RawObject::new(ObjectKind::Commit, commit.into_bytes());
            let tip = server.store_mut().put(format, &commit).unwrap();

            let mut files = Files(there.path().join(".git"));
            ensure_object_closure(&mut files, &mut repo, "http://memory.test", &tip).unwrap();
            assert!(repo.store().is_stored(&tip).unwrap());
            assert_eq!(repo.store().is_stored(&tree).unwrap(), has_tree);
        }
    }
}
