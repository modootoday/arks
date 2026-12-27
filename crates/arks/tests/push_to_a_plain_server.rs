//! Several pushes one after another to a server that only stores files (WebDAV, RFC 4918): a push
//! does not renew `info/refs` there, so the file of a ref is newer than the listing.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::{fs, thread};

use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

fn arks(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .args(["-c", "user.name=n", "-c", "user.email=n@example.invalid"])
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        );
    command.output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A server that knows nothing about git.
#[derive(Clone)]
struct Plain {
    root: PathBuf,
    /// A lock on a name without a file makes an empty file, which stays (RFC 4918, 7.3).
    lock_makes_file: bool,
    deleted: Arc<Mutex<Vec<String>>>,
}

/// Answer one request. Each lock has the same token.
fn answer(stream: impl Read + Write, server: &Plain) -> Option<()> {
    let root = &server.root;
    let mut input = BufReader::new(stream);
    let mut line = String::new();
    input.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, target) = (words.next()?.to_string(), words.next()?.to_string());
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        input.read_line(&mut line).ok()?;
        let Some((name, value)) = line.trim().split_once(':') else {
            break;
        };
        headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
    }
    let length = headers
        .get("content-length")
        .map_or(0, |n| n.parse().unwrap());
    let mut body = vec![0; length];
    input.read_exact(&mut body).ok()?;

    let below = |url: &str| {
        let path = url.split('?').next().unwrap();
        root.join(path.trim_start_matches('/'))
    };
    let file = below(&target);
    let mut reply = Vec::new();
    let status = match method.as_str() {
        "GET" if target.ends_with("/closed") => 403,
        "GET" => match fs::read(&file) {
            Ok(content) => {
                reply = content;
                200
            }
            Err(_) => 404,
        },
        "PROPFIND" => 207,
        "MKCOL" => fs::create_dir(&file).map_or(405, |()| 201),
        "PUT" if target.ends_with("/full") => 507,
        "PUT" => fs::write(&file, &body).map_or(409, |()| 201),
        "MOVE" => {
            let to = headers["destination"].split_once("://").unwrap().1;
            let to = below(to.split_once('/').unwrap().1);
            fs::rename(&file, to).map_or(409, |()| 201)
        }
        "DELETE" => {
            server.deleted.lock().unwrap().push(target.clone());
            fs::remove_file(&file).map_or(404, |()| 204)
        }
        // Without a body it would renew a lock (RFC 4918, 9.10.2), and there is none.
        "LOCK" if body.is_empty() => 412,
        "LOCK" => {
            if target.ends_with("/moving") {
                // Somebody else was faster.
                let listing = root.join("r.git/info/refs");
                let text = fs::read_to_string(&listing).unwrap();
                let lines = text.lines().map(|line| match line.split_once('\t') {
                    Some((_, name)) if target.ends_with(name) => {
                        format!("{}\t{name}\n", "2".repeat(40))
                    }
                    _ => format!("{line}\n"),
                });
                fs::write(&listing, lines.collect::<String>()).unwrap();
            }
            let mut open = fs::OpenOptions::new();
            match server.lock_makes_file {
                true => open
                    .append(true)
                    .create(true)
                    .open(&file)
                    .map_or(409, |_| 200),
                false => 200,
            }
        }
        "UNLOCK" => 204,
        _ => 501,
    };
    let head = format!(
        "HTTP/1.1 {status} Said\r\nContent-Length: {}\r\nContent-Type: text/plain\r\n\
         Lock-Token: <opaquelocktoken:one>\r\nConnection: close\r\n\r\n",
        reply.len()
    );
    let stream = input.get_mut();
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(&reply).ok()?;
    stream.flush().ok()
}

/// A certificate for 127.0.0.1, and the CA that has signed it.
fn tls() -> (Arc<rustls::ServerConfig>, String) {
    let ca_key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca = params.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let own = params.signed_by(&key, &ca, &ca_key).unwrap();

    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![own.der().clone()], key)
        .unwrap();
    (Arc::new(config), ca.pem())
}

struct Case {
    _tmp: tempfile::TempDir,
    server: PathBuf,
    own: PathBuf,
    deleted: Arc<Mutex<Vec<String>>>,
}

impl Case {
    /// `main` stands on the server, in a file of its own or packed, and is in the listing.
    fn new(packed: bool) -> Self {
        Self::with(packed, true)
    }

    fn with(packed: bool, lock_makes_file: bool) -> Self {
        Self::over(None, packed, lock_makes_file)
    }

    fn over(tls: Option<Arc<rustls::ServerConfig>>, packed: bool, lock_makes_file: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (server, own) = (tmp.path().join("srv"), tmp.path().join("own"));
        ok(tmp.path(), &["init", "-q", "-b", "main", "own"]);
        ok(&own, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ok(tmp.path(), &["clone", "-q", "--bare", "own", "srv/r.git"]);
        let bare = server.join("r.git");
        ok(&bare, &["pack-refs", "--all"]);
        if !packed {
            let one = ok(&own, &["rev-parse", "HEAD"]);
            fs::create_dir_all(bare.join("refs/heads")).unwrap();
            fs::write(bare.join("refs/heads/main"), format!("{one}\n")).unwrap();
        }
        ok(&bare, &["update-server-info"]);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let scheme = if tls.is_some() { "https" } else { "http" };
        let url = format!("{scheme}://{}/r.git", listener.local_addr().unwrap());
        let plain = Plain {
            root: server.clone(),
            lock_makes_file,
            deleted: Arc::default(),
        };
        let deleted = plain.deleted.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                match &tls {
                    None => answer(stream, &plain),
                    Some(tls) => {
                        let tls = rustls::ServerConnection::new(tls.clone()).unwrap();
                        answer(rustls::StreamOwned::new(tls, stream), &plain)
                    }
                };
            }
        });
        ok(&own, &["remote", "add", "origin", &url]);
        Self {
            _tmp: tmp,
            server: bare,
            own,
            deleted,
        }
    }

    /// Another packed branch on the server, at the commit of `main`.
    fn pack(&self, branch: &str) {
        let packed = self.server.join("packed-refs");
        let main = ok(&self.own, &["rev-parse", "main"]);
        let text = fs::read_to_string(&packed).unwrap();
        fs::write(&packed, format!("{text}{main} refs/heads/{branch}\n")).unwrap();
        ok(&self.server, &["update-server-info"]);
    }

    fn commit(&self, args: &[&str]) -> String {
        let all = [&["commit", "-q", "--allow-empty"], args].concat();
        ok(&self.own, &all);
        ok(&self.own, &["rev-parse", "HEAD"])
    }

    fn push(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = arks(&self.own, &[&["push", "origin"], args].concat());
        let said = String::from_utf8(out.stderr).unwrap();
        (out.status.code(), said)
    }

    /// Every file with refs on the server.
    fn refs(&self) -> Vec<Option<String>> {
        let read = |name: &str| fs::read_to_string(self.server.join(name)).ok();
        let loose = ["main", "side", "other"].map(|b| read(&format!("refs/heads/{b}")));
        [loose.to_vec(), vec![read("packed-refs")]].concat()
    }

    fn has(&self, branch: &str) -> Option<String> {
        let text = fs::read_to_string(self.server.join("refs/heads").join(branch)).ok()?;
        Some(text.trim().to_string())
    }
}

#[test]
fn a_push_knows_what_the_push_before_it_has_written() {
    for packed in [false, true] {
        let case = Case::new(packed);
        case.commit(&["-m", "two"]);
        assert_eq!(case.push(&["main"]).0, Some(0));
        let amended = case.commit(&["--amend", "-m", "three"]);

        let (code, said) = case.push(&["main"]);
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("(non-fast-forward)"), "{said}");
        let (code, said) = case.push(&["--force", "main"]);
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(case.has("main").as_ref(), Some(&amended));

        let next = case.commit(&["--amend", "-m", "four"]);
        let (code, said) = case.push(&[&format!("--force-with-lease=main:{amended}"), "main"]);
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(case.has("main"), Some(next));
    }
}

#[test]
fn a_branch_that_was_just_pushed_can_be_deleted() {
    let case = Case::new(false);
    let two = case.commit(&["-m", "two"]);
    assert_eq!(case.push(&["main:side"]).0, Some(0));
    assert_eq!(case.has("side"), Some(two));
    let (code, said) = case.push(&[":side"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(case.has("side"), None);
}

#[test]
fn a_refusal_under_the_lock_leaves_the_server_as_it_was() {
    for lock_makes_file in [true, false] {
        let case = Case::with(true, lock_makes_file);
        case.pack("full");
        case.pack("moving");
        let one = ok(&case.own, &["rev-parse", "main"]);
        case.commit(&["-m", "two"]);
        // `full` cannot be written, and `moving` gets another id when it is locked.
        for (branch, expected) in [("full", "507"), ("moving", "is at 2222")] {
            let (code, said) = case.push(&[&format!("main:{branch}")]);
            assert_eq!(code, Some(1), "{branch}: {said}");
            assert!(said.contains(expected), "{branch}: {said}");
            assert_eq!(case.has(branch), None, "{branch}");
            let name = format!("refs/heads/{branch}");
            assert_eq!(ok(&case.server, &["rev-parse", &name]), one, "{branch}");
        }
        fs::create_dir_all(case.server.join("refs/tags")).unwrap();
        let (code, said) = case.push(&["main:refs/tags/full"]);
        assert_eq!(code, Some(1), "{said}");
        assert!(!case.server.join("refs/tags/full").exists());
        // The only files that are deleted are those that a lock has made.
        let deleted = case.deleted.lock().unwrap().len();
        assert_eq!(deleted, if lock_makes_file { 3 } else { 0 });
    }
}

#[test]
fn a_file_with_content_stays_when_it_cannot_be_written() {
    let case = Case::new(false);
    let one = case.has("main").unwrap();
    fs::write(case.server.join("refs/heads/full"), format!("{one}\n")).unwrap();
    case.commit(&["-m", "two"]);
    let (code, said) = case.push(&["main:full"]);
    assert_eq!(code, Some(1), "{said}");
    assert_eq!(case.has("full"), Some(one));
    assert!(case.deleted.lock().unwrap().is_empty());
}

// The three tests below state what git 2.43.0 and 2.56.1 do.

#[test]
fn a_branch_without_a_file_is_not_deleted() {
    for lock_makes_file in [true, false] {
        let case = Case::with(false, lock_makes_file);
        case.pack("side");
        ok(&case.own, &["fetch", "-q", "origin"]);
        let tracking = ["rev-parse", "refs/remotes/origin/side"];
        let one = ok(&case.own, &tracking);
        let before = case.refs();
        for args in [&[":side"][..], &["--prune", "refs/heads/s*:refs/heads/s*"]] {
            let (code, said) = case.push(args);
            assert_eq!(code, Some(1), "{args:?}: {said}");
            assert!(said.contains("side (cannot remove)"), "{args:?}: {said}");
            assert_eq!(case.refs(), before, "{args:?}");
            assert_eq!(ok(&case.own, &tracking), one, "{args:?}");
        }
        let (code, said) = case.push(&["--dry-run", ":side"]);
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(case.refs(), before);

        // The other refs of the push go through.
        assert_eq!(case.push(&["main:other"]).0, Some(0));
        let (code, said) = case.push(&["--delete", "side", "other"]);
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("[deleted]"), "{said}");
        assert_eq!(case.refs(), before);

        // The file goes, and the packed id counts again.
        case.commit(&["-m", "two"]);
        assert_eq!(case.push(&["main:side"]).0, Some(0));
        assert_eq!(case.push(&[":side"]).0, Some(0));
        assert_eq!(case.refs(), before);
    }
}

#[test]
fn nothing_is_deleted_when_the_branch_of_head_has_no_file() {
    let case = Case::new(true);
    assert_eq!(case.push(&["main:side"]).0, Some(0));
    case.commit(&["-m", "two"]);
    let before = case.refs();
    for args in [&[":side"][..], &["--dry-run", ":side"], &[":side", "main"]] {
        let (code, said) = case.push(args);
        assert_eq!(code, Some(1), "{args:?}: {said}");
        assert!(said.contains("refs/heads/main"), "{args:?}: {said}");
        assert_eq!(case.refs(), before, "{args:?}");
    }
    assert!(case.deleted.lock().unwrap().is_empty());

    // The same when no such branch is there at all.
    let case = Case::new(false);
    assert_eq!(case.push(&["main:side"]).0, Some(0));
    fs::write(case.server.join("HEAD"), "ref: refs/heads/none\n").unwrap();
    let before = case.refs();
    let (code, said) = case.push(&[":side"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("refs/heads/none"), "{said}");
    assert_eq!(case.refs(), before);
    assert!(case.deleted.lock().unwrap().is_empty());
}

#[test]
fn a_branch_that_only_the_listing_names_is_not_deleted_again() {
    for lock_makes_file in [true, false] {
        let case = Case::with(false, lock_makes_file);
        assert_eq!(case.push(&["main:side"]).0, Some(0));
        ok(&case.server, &["update-server-info"]);
        assert_eq!(case.push(&[":side"]).0, Some(0));
        let (code, said) = case.push(&[":side"]);
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("side (cannot remove)"), "{said}");
        assert_eq!(case.has("side"), None);
    }
}

#[test]
fn a_ref_that_cannot_be_read_ends_the_push_before_it_writes() {
    let case = Case::new(false);
    let one = case.has("main");
    case.commit(&["-m", "two"]);
    let (code, said) = case.push(&["main", "main:closed"]);
    assert!(code.is_some_and(|code| code != 0), "{said}");
    assert!(said.contains("403"), "{said}");
    assert_eq!(case.has("main"), one);
    assert_eq!(case.has("closed"), None);
}

/// git 2.56.1 and 2.43.0 end with 0, and with 254 for a branch that is no fast-forward.
#[test]
fn http_push_sends_a_new_branch_and_a_fast_forward_only() {
    let case = Case::new(false);
    let url = ok(&case.own, &["remote", "get-url", "origin"]);
    let push = |name: &str| arks(&case.own, &["http-push", &url, name]).status.code();
    let two = case.commit(&["-m", "two"]);
    ok(&case.own, &["branch", "side"]);
    for name in ["main", "refs/heads/side", "main"] {
        assert_eq!(push(name), Some(0), "{name}");
    }
    assert_eq!(case.has("main").as_ref(), Some(&two));
    assert_eq!(case.has("side").as_ref(), Some(&two));

    case.commit(&["--amend", "-m", "three"]);
    assert_eq!(push("main"), Some(254));
    assert_eq!(case.has("main"), Some(two));
}

#[test]
fn a_push_over_https_writes_and_deletes_as_over_http() {
    let (config, ca) = tls();
    let case = Case::over(Some(config), false, true);
    let file = case.own.join("ca.pem");
    fs::write(&file, ca).unwrap();
    ok(
        &case.own,
        &["config", "http.sslCAInfo", file.to_str().unwrap()],
    );
    let url = ok(&case.own, &["remote", "get-url", "origin"]);
    let one = case.has("main");

    let two = case.commit(&["-m", "two"]);
    let (code, said) = case.push(&["main:side"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(case.has("side").as_ref(), Some(&two));
    let (code, said) = case.push(&[":side"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(case.has("side"), None);

    assert_eq!(case.has("main"), one);
    let out = arks(&case.own, &["http-push", &url, "main"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(case.has("main"), Some(two));
}
