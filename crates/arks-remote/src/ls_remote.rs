//! `ls-remote` — list refs from a remote advertisement without fetching objects.
//!
//! Cite: <https://git-scm.com/docs/git-ls-remote>; push-side listing from the
//! receive-pack advertisement: <https://git-scm.com/docs/gitprotocol-pack>.

use crate::advertise::{Advertisement, content_type_is, parse_advertisement};
use crate::dumb::{looks_like_dumb_info_refs, parse_dumb_info_refs};
use crate::error::RemoteError;
use crate::git::{GitDaemonService, GitDaemonSession};
use crate::http::UreqTransport;
use crate::ssh::{SshService, SshSession};
use crate::transport::{HttpRequest, Transport, header, require_success};
use crate::url::{GitDaemonUrl, SshRemoteUrl, join_url};
use arks_oid::Oid;

const UPLOAD_AD: &str = "application/x-git-upload-pack-advertisement";
const RECEIVE_AD: &str = "application/x-git-receive-pack-advertisement";

/// One advertised ref (`name`, `oid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRef {
    pub name: String,
    pub oid: Oid,
}

/// List refs advertised by `url` (HTTP smart/dumb, SSH, `git://`, local path).
pub fn ls_remote(url: &str) -> Result<Vec<RemoteRef>, RemoteError> {
    if crate::local::is_local_remote(url) {
        let repo = crate::local::open_local_remote(url)?;
        return crate::local::local_refs(&repo);
    }
    if let Ok(ssh) = SshRemoteUrl::parse(url) {
        let mut sess = SshSession::connect(&ssh, SshService::UploadPack)?;
        return Ok(from_ad(sess.read_advertisement()?));
    }
    if let Ok(git) = GitDaemonUrl::parse(url) {
        let mut sess = GitDaemonSession::connect(&git, GitDaemonService::UploadPack)?;
        return Ok(from_ad(sess.read_advertisement()?));
    }
    ls_remote_http(url)
}

fn from_ad(ad: Advertisement) -> Vec<RemoteRef> {
    ad.refs
        .into_iter()
        .map(|r| RemoteRef {
            name: r.name,
            oid: r.oid,
        })
        .collect()
}

fn ls_remote_http(url: &str) -> Result<Vec<RemoteRef>, RemoteError> {
    Ok(advertised_http(&mut UreqTransport::new(), url, "git-upload-pack")?.0)
}

/// Refs the **receive-pack** service of `url` advertises: what a push sees
/// (local path, HTTP smart/dumb, SSH, `git://`) — [[sot:root/arks-remote]] 7e.
///
/// True beside them for a server that only hands out files: its listing can be older than a ref,
/// and [`crate::own_files_of_refs`] has the ids that count.
pub fn ls_remote_for_push(url: &str) -> Result<(Vec<RemoteRef>, bool), RemoteError> {
    if crate::local::is_local_remote(url) {
        let repo = crate::local::open_local_remote(url)?;
        return Ok((crate::local::local_refs(&repo)?, false));
    }
    if let Ok(ssh) = SshRemoteUrl::parse(url) {
        let mut sess = SshSession::connect(&ssh, SshService::ReceivePack)?;
        return Ok((from_ad(sess.read_advertisement()?), false));
    }
    if let Ok(git) = GitDaemonUrl::parse(url) {
        let mut sess = GitDaemonSession::connect(&git, GitDaemonService::ReceivePack)?;
        return Ok((from_ad(sess.read_advertisement()?), false));
    }
    advertised_http(&mut UreqTransport::new(), url, "git-receive-pack")
}

/// `GET info/refs?service=<service>`; smart or dumb body, and whether it was a dumb one.
pub(crate) fn advertised_http<T: Transport>(
    transport: &mut T,
    url: &str,
    service: &str,
) -> Result<(Vec<RemoteRef>, bool), RemoteError> {
    let accept = if service == "git-receive-pack" {
        RECEIVE_AD
    } else {
        UPLOAD_AD
    };
    let info = transport
        .exchange(&HttpRequest {
            method: "GET".into(),
            url: join_url(url, &format!("info/refs?service={service}")),
            headers: vec![("Accept".into(), accept.into())],
            body: Vec::new(),
        })
        .map_err(|e| e.for_refs(url))?;
    require_success(&info, "info/refs")?;
    let ct = header(&info.headers, "content-type");
    if looks_like_dumb_info_refs(ct, &info.body) {
        return Ok((from_ad(parse_dumb_info_refs(&info.body)?), true));
    }
    if !content_type_is(ct, &format!("{service}-advertisement")) {
        return Err(RemoteError::Protocol(format!(
            "info/refs was not a {service} advertisement"
        )));
    }
    Ok((from_ad(parse_advertisement(&info.body, service)?), false))
}

/// Refs advertised by `url` plus the `HEAD` symref target when the peer
/// advertises one (smart HTTP `symref=HEAD:<ref>` capability; other
/// transports report refs only). Used by the `remote-http` helper's `list`.
pub fn ls_remote_with_head(url: &str) -> Result<(Vec<RemoteRef>, Option<String>), RemoteError> {
    if crate::local::is_local_remote(url)
        || SshRemoteUrl::parse(url).is_ok()
        || GitDaemonUrl::parse(url).is_ok()
    {
        return Ok((ls_remote(url)?, None));
    }
    let mut transport = UreqTransport::new();
    let info = transport.exchange(&HttpRequest {
        method: "GET".into(),
        url: join_url(url, "info/refs?service=git-upload-pack"),
        headers: vec![("Accept".into(), UPLOAD_AD.into())],
        body: Vec::new(),
    })?;
    require_success(&info, "info/refs")?;
    let ct = header(&info.headers, "content-type");
    if looks_like_dumb_info_refs(ct, &info.body) {
        return Ok((from_ad(parse_dumb_info_refs(&info.body)?), None));
    }
    if !content_type_is(ct, "git-upload-pack-advertisement") {
        return Err(RemoteError::Protocol(
            "info/refs was not a git-upload-pack advertisement".into(),
        ));
    }
    let ad = parse_advertisement(&info.body, "git-upload-pack")?;
    let head = crate::advertise::symref_target(&ad.capabilities, "HEAD");
    Ok((from_ad(ad), head))
}
