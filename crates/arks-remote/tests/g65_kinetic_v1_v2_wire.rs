#![forbid(unsafe_code)]
//! Live loopback integration tests for Gate G65 Protocol v2 `arks-kinetic-v1`
//! client negotiation (`probe_kinetic_v1_v2_http`, `kinetic_v1_command_http`,
//! `kinetic_v1_command_ssh`).
//!
//! Proves:
//! - Capability discovery of all 4 `KineticV1Features` on `arks serve`
//! - Round-trip of `DagSegments`, `Envelopes`, `FabricLookup`, and `PushOntoInfo`
//!   over HTTP/1.1, HTTP/2 `h2c` (both direct `arks_net::h2` and `UreqTransport`
//!   with `ARKS_HTTP_VERSION=2`), and IPv6 `[::1]`
//! - Strict `OD-1` / `INT-S10` non-coercion on classic bare repos (zero sidecars)
//! - Clean `Ok(None)` fallback against Protocol v1, non-Kinetic v2, and dumb HTTP peers
//! - SSH Protocol v2 negotiation (`GIT_PROTOCOL=version=2`) and clean `Ok(None)` fallback

use arks_kinetic::KineticStore;
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_protocol::{
    KineticV1Features, KineticV1Request, Packet, encode_packet, encode_text_line,
    encode_v2_capability_advertisement,
};
use arks_remote::kinetic::{kinetic_v1_command_http_with, probe_kinetic_v1_v2_with};
use arks_remote::{
    HttpRequest, HttpResponse, RemoteError, Transport, kinetic_v1_command_http,
    probe_kinetic_v1_v2_http,
};
use arks_repo::Repository;
use arks_server::{
    ServeHttpOptions, ServerError, serve_http_with_opts, spawn_loopback, spawn_loopback_with_opts,
    update_server_info,
};
use arks_store::{ObjectFormat, ObjectStore};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct LoopbackServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<(), ServerError>>>,
}

impl LoopbackServer {
    fn start(git_dir: PathBuf) -> Self {
        let (addr, stop, handle) = spawn_loopback(git_dir).expect("spawn loopback http");
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn start_with_opts(git_dir: PathBuf, opts: ServeHttpOptions) -> Self {
        let (addr, stop, handle) =
            spawn_loopback_with_opts(git_dir, opts).expect("spawn loopback http with opts");
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join().expect("join loopback server");
        }
    }
}

struct SeededBare {
    dir: TempDir,
    c2: Oid,
    change_uid: Option<String>,
}

fn seed_bare_repo(with_kinetic: bool) -> SeededBare {
    let dir = TempDir::new().expect("tempdir");
    let git = dir.path();
    std::fs::create_dir_all(git.join("objects")).expect("objects");
    std::fs::create_dir_all(git.join("refs/heads")).expect("refs/heads");
    std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(
        git.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
    )
    .expect("config");

    let mut repo = Repository::open(git).expect("open bare repo");
    let fmt = ObjectFormat::Sha1;

    let make_commit =
        |repo: &mut Repository, parent: Option<Oid>, body: &[u8], ts: i64, msg: &str| -> Oid {
            let blob = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, body.to_vec()))
                .expect("put blob");
            let tree = Tree::new(vec![TreeEntry {
                mode: TreeMode::File,
                name: "hello.txt".into(),
                oid: blob,
            }])
            .expect("tree");
            let tree_oid = repo
                .store_mut()
                .put(
                    fmt,
                    &RawObject::new(ObjectKind::Tree, tree.encode().expect("encode tree")),
                )
                .expect("put tree");
            let sig = Signature {
                name: "G65 Wire".into(),
                email: "g65-wire@example.invalid".into(),
                timestamp: ts,
                timezone: "+0000".into(),
            };
            let commit = Commit {
                tree: tree_oid,
                parents: parent.into_iter().collect(),
                author: sig.clone(),
                committer: sig,
                gpgsig: None,
                message: format!("{msg}\n"),
            };
            repo.store_mut()
                .put(
                    fmt,
                    &RawObject::new(ObjectKind::Commit, commit.encode().expect("encode commit")),
                )
                .expect("put commit")
        };

    let c1 = make_commit(&mut repo, None, b"v1 payload\n", 1_750_000_000, "initial");
    let c2 = make_commit(
        &mut repo,
        Some(c1),
        b"v2 payload\n",
        1_750_000_100,
        "second commit",
    );
    repo.refs_mut()
        .update("refs/heads/main", &c2, None)
        .expect("update main");

    let change_uid = if with_kinetic {
        let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");
        let env = kstore
            .get_or_synth_envelope(&repo, &c2)
            .expect("synth envelope");
        kstore.put_envelope(&env).expect("put envelope");
        let uid = env.change_uid.to_base32();
        let fabric_ref = format!("refs/arks/fabric/agent-g65/{uid}");
        repo.refs_mut()
            .update(&fabric_ref, &c2, None)
            .expect("write fabric ref");
        Some(uid)
    } else {
        None
    };

    SeededBare {
        dir,
        c2,
        change_uid,
    }
}

/// Direct HTTP/2 cleartext (`h2c` prior-knowledge) transport with zero HTTP/1.1 fallback.
struct H2cOnlyTransport;

impl Transport for H2cOnlyTransport {
    fn exchange(&mut self, request: &HttpRequest) -> Result<HttpResponse, RemoteError> {
        let policy = arks_net::HttpsPolicy::default();
        let resp = arks_net::h2::h2_request_over_tcp_or_tls(
            &request.url,
            &policy,
            &request.method,
            &request.headers,
            &request.body,
        )
        .map_err(RemoteError::Http)?;
        Ok(HttpResponse {
            status: resp.status,
            headers: resp.headers,
            body: resp.body,
        })
    }
}

fn assert_all_four_kinetic_responses(
    commit_oid: &str,
    change_uid: &str,
    dag_lines: &[String],
    env_lines: &[String],
    fab_lines: &[String],
    onto_lines: &[String],
) {
    assert!(
        dag_lines.iter().any(|l| l == "kinetic_enabled=true"),
        "expected kinetic_enabled=true in DagSegments: {dag_lines:?}"
    );
    assert!(
        dag_lines.iter().any(|l| l == "commits=2"),
        "expected commits=2 in DagSegments: {dag_lines:?}"
    );
    let seg_line = dag_lines
        .iter()
        .find_map(|l| l.strip_prefix("segment="))
        .expect("expected segment= line in DagSegments");
    let seg_json: serde_json::Value =
        serde_json::from_str(seg_line).expect("valid segment JSON payload");
    assert!(seg_json.is_object(), "segment JSON must be an object");

    let env_line = env_lines
        .iter()
        .find_map(|l| l.strip_prefix("envelope="))
        .expect("expected envelope= line in Envelopes");
    let env_json: serde_json::Value =
        serde_json::from_str(env_line).expect("valid envelope JSON payload");
    assert_eq!(
        env_json.get("commit_oid").and_then(|v| v.as_str()),
        Some(commit_oid),
        "envelope commit_oid mismatch: {env_json}"
    );
    assert_eq!(
        env_json.get("change_uid").and_then(|v| v.as_str()),
        Some(change_uid),
        "envelope change_uid mismatch: {env_json}"
    );

    let draft_line = fab_lines
        .iter()
        .find_map(|l| l.strip_prefix("draft="))
        .expect("expected draft= line in FabricLookup");
    let draft_json: serde_json::Value =
        serde_json::from_str(draft_line).expect("valid draft JSON payload");
    assert_eq!(
        draft_json.get("actor").and_then(|v| v.as_str()),
        Some("agent-g65"),
        "fabric draft actor mismatch: {draft_json}"
    );
    assert_eq!(
        draft_json.get("change_uid").and_then(|v| v.as_str()),
        Some(change_uid),
        "fabric draft change_uid mismatch: {draft_json}"
    );

    assert!(
        onto_lines.iter().any(|l| l == "target_ref=refs/heads/main"),
        "expected target_ref=refs/heads/main: {onto_lines:?}"
    );
    assert!(
        onto_lines.iter().any(|l| l == &format!("tip={commit_oid}")),
        "expected tip={commit_oid}: {onto_lines:?}"
    );
    assert!(
        onto_lines
            .iter()
            .any(|l| l == "endpoint=/api/v1/kinetic/push-onto"),
        "expected push-onto endpoint: {onto_lines:?}"
    );
}

fn run_all_four_over_http(url: &str, commit_oid: &str, change_uid: &str) {
    let feats = probe_kinetic_v1_v2_http(url)
        .expect("probe_kinetic_v1_v2_http")
        .expect("arks serve must advertise arks-kinetic-v1");
    assert_eq!(feats, KineticV1Features::all());

    let dag_lines = kinetic_v1_command_http(
        url,
        &KineticV1Request::DagSegments {
            max_segments: Some(8),
        },
    )
    .expect("DagSegments http")
    .expect("DagSegments supported");

    let env_lines = kinetic_v1_command_http(
        url,
        &KineticV1Request::Envelopes {
            commit_oids: vec![commit_oid.to_string()],
        },
    )
    .expect("Envelopes http")
    .expect("Envelopes supported");

    let fab_lines = kinetic_v1_command_http(
        url,
        &KineticV1Request::FabricLookup {
            change_uid: "*".into(),
            actor: Some("agent-g65".into()),
        },
    )
    .expect("FabricLookup http")
    .expect("FabricLookup supported");

    let onto_lines = kinetic_v1_command_http(
        url,
        &KineticV1Request::PushOntoInfo {
            target_ref: "refs/heads/main".into(),
        },
    )
    .expect("PushOntoInfo http")
    .expect("PushOntoInfo supported");

    assert_all_four_kinetic_responses(
        commit_oid,
        change_uid,
        &dag_lines,
        &env_lines,
        &fab_lines,
        &onto_lines,
    );
}

fn run_all_four_with_transport<T: Transport>(
    transport: &mut T,
    url: &str,
    commit_oid: &str,
    change_uid: &str,
) {
    let feats = probe_kinetic_v1_v2_with(transport, url)
        .expect("probe_kinetic_v1_v2_with")
        .expect("arks serve must advertise arks-kinetic-v1");
    assert_eq!(feats, KineticV1Features::all());

    let dag_lines = kinetic_v1_command_http_with(
        transport,
        url,
        &KineticV1Request::DagSegments {
            max_segments: Some(8),
        },
    )
    .expect("DagSegments with transport")
    .expect("DagSegments supported");

    let env_lines = kinetic_v1_command_http_with(
        transport,
        url,
        &KineticV1Request::Envelopes {
            commit_oids: vec![commit_oid.to_string()],
        },
    )
    .expect("Envelopes with transport")
    .expect("Envelopes supported");

    let fab_lines = kinetic_v1_command_http_with(
        transport,
        url,
        &KineticV1Request::FabricLookup {
            change_uid: "*".into(),
            actor: Some("agent-g65".into()),
        },
    )
    .expect("FabricLookup with transport")
    .expect("FabricLookup supported");

    let onto_lines = kinetic_v1_command_http_with(
        transport,
        url,
        &KineticV1Request::PushOntoInfo {
            target_ref: "refs/heads/main".into(),
        },
    )
    .expect("PushOntoInfo with transport")
    .expect("PushOntoInfo supported");

    assert_all_four_kinetic_responses(
        commit_oid,
        change_uid,
        &dag_lines,
        &env_lines,
        &fab_lines,
        &onto_lines,
    );
}

#[test]
fn probe_and_all_four_kinetic_v1_commands_over_http1() {
    let seeded = seed_bare_repo(true);
    let server = LoopbackServer::start(seeded.dir.path().to_path_buf());
    let uid = seeded.change_uid.as_deref().expect("kinetic uid");
    run_all_four_over_http(&server.url(), &seeded.c2.to_hex(), uid);
}

#[test]
fn kinetic_v1_commands_over_http2_h2c_direct_and_ureq_env() {
    // Child execution path invoked with `ARKS_HTTP_VERSION=2` (avoids unsafe env mutation).
    if let Ok(target_url) = std::env::var("ARKS_G65_H2C_CHILD_URL") {
        let commit_oid = std::env::var("ARKS_G65_H2C_CHILD_OID").expect("child oid env");
        let change_uid = std::env::var("ARKS_G65_H2C_CHILD_UID").expect("child uid env");
        run_all_four_over_http(&target_url, &commit_oid, &change_uid);
        return;
    }

    let seeded = seed_bare_repo(true);
    let server = LoopbackServer::start(seeded.dir.path().to_path_buf());
    let url = server.url();
    let commit_hex = seeded.c2.to_hex();
    let uid = seeded.change_uid.as_deref().expect("kinetic uid");

    // 1. Direct guaranteed-HTTP/2 h2c framing with zero HTTP/1.1 fallback.
    let mut h2_transport = H2cOnlyTransport;
    run_all_four_with_transport(&mut h2_transport, &url, &commit_hex, uid);

    // 2. End-to-end UreqTransport with ARKS_HTTP_VERSION=2 enabled via subprocess env.
    let exe = std::env::current_exe().expect("current test binary path");
    let out = Command::new(exe)
        .args([
            "--exact",
            "kinetic_v1_commands_over_http2_h2c_direct_and_ureq_env",
            "--nocapture",
        ])
        .env("ARKS_HTTP_VERSION", "2")
        .env("ARKS_G65_H2C_CHILD_URL", &url)
        .env("ARKS_G65_H2C_CHILD_OID", &commit_hex)
        .env("ARKS_G65_H2C_CHILD_UID", uid)
        .output()
        .expect("spawn h2c child test");
    assert!(
        out.status.success(),
        "h2c UreqTransport child failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Serves `dir` on a port of `::1` that is its own: the address, the flag that stops it and its
/// thread.
///
/// Another program can take a free port before the server binds it. Then, and only then, the
/// server is started again. Only a server that has its port empties `rebind_desired`, and the
/// address there is the one it has.
fn serve_on_ipv6(
    dir: &std::path::Path,
) -> (
    SocketAddr,
    Arc<AtomicBool>,
    thread::JoinHandle<Result<(), ServerError>>,
) {
    for _ in 0..5 {
        let probe = TcpListener::bind("[::1]:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let slot = Arc::new(std::sync::Mutex::new(Some(address)));
        let opts = ServeHttpOptions {
            rebind_desired: Some(slot.clone()),
            ..ServeHttpOptions::default()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, stop2) = (dir.to_path_buf(), stop.clone());
        let handle = thread::spawn(move || serve_http_with_opts(dir, address, stop2, opts));
        let end = Instant::now() + Duration::from_secs(5);
        while slot.lock().unwrap().is_some() && !handle.is_finished() {
            assert!(
                Instant::now() < end,
                "the server on {address} does not listen"
            );
            thread::sleep(Duration::from_millis(10));
        }
        if slot.lock().unwrap().is_none() {
            return (address, stop, handle);
        }
        let why = handle.join().unwrap().unwrap_err().to_string();
        // Windows words the reason in the language of the system.
        let is_lost = why.contains("Address already in use") || why.contains("(os error 10048)");
        assert!(is_lost, "{why}");
    }
    panic!("the server lost its port 5 times");
}

#[test]
fn kinetic_v1_commands_over_ipv6_loopback_http1_and_h2c() {
    if let Err(e) = TcpListener::bind("[::1]:0") {
        eprintln!("skipping IPv6 [::1] Kinetic v2 wire test (host lacks IPv6 loopback: {e})");
        return;
    }

    let seeded = seed_bare_repo(true);
    let (bound, stop, handle) = serve_on_ipv6(seeded.dir.path());

    let ipv6_url = format!("http://[::1]:{}", bound.port());
    let commit_hex = seeded.c2.to_hex();
    let uid = seeded.change_uid.as_deref().expect("kinetic uid");

    // HTTP/1.1 over IPv6 [::1] via UreqTransport.
    run_all_four_over_http(&ipv6_url, &commit_hex, uid);

    // HTTP/2 h2c over IPv6 [::1] via direct H2cOnlyTransport.
    let mut h2_transport = H2cOnlyTransport;
    run_all_four_with_transport(&mut h2_transport, &ipv6_url, &commit_hex, uid);

    stop.store(true, Ordering::SeqCst);
    handle
        .join()
        .expect("join ipv6 server")
        .expect("ipv6 server exit ok");
}

#[test]
fn classic_bare_repo_non_coercion_od1_int_s10() {
    let seeded = seed_bare_repo(false);
    let arks_dir = seeded.dir.path().join("arks");
    let kinetic_dir = arks_dir.join("kinetic");
    assert!(!arks_dir.exists(), "classic repo must start without arks/");

    let server = LoopbackServer::start_with_opts(
        seeded.dir.path().to_path_buf(),
        ServeHttpOptions::default(),
    );
    let url = server.url();

    let feats = probe_kinetic_v1_v2_http(&url)
        .expect("probe classic repo")
        .expect("arks serve advertises arks-kinetic-v1");
    assert_eq!(feats, KineticV1Features::all());

    let dag_lines = kinetic_v1_command_http(
        &url,
        &KineticV1Request::DagSegments {
            max_segments: Some(4),
        },
    )
    .expect("DagSegments classic")
    .expect("DagSegments response");
    assert!(
        dag_lines.iter().any(|l| l == "kinetic_enabled=false"),
        "expected kinetic_enabled=false on classic repo: {dag_lines:?}"
    );

    let env_lines = kinetic_v1_command_http(
        &url,
        &KineticV1Request::Envelopes {
            commit_oids: vec![seeded.c2.to_hex()],
        },
    )
    .expect("Envelopes classic")
    .expect("Envelopes response");
    assert!(env_lines.iter().any(|l| l == "kinetic_enabled=false"));
    assert!(env_lines.iter().any(|l| l == "envelopes=[]"));

    let fab_lines = kinetic_v1_command_http(
        &url,
        &KineticV1Request::FabricLookup {
            change_uid: "*".into(),
            actor: None,
        },
    )
    .expect("FabricLookup classic")
    .expect("FabricLookup response");
    assert!(fab_lines.iter().any(|l| l == "kinetic_enabled=false"));
    assert!(fab_lines.iter().any(|l| l == "drafts=[]"));

    let onto_lines = kinetic_v1_command_http(
        &url,
        &KineticV1Request::PushOntoInfo {
            target_ref: "refs/heads/main".into(),
        },
    )
    .expect("PushOntoInfo classic")
    .expect("PushOntoInfo response");
    assert!(
        onto_lines
            .iter()
            .any(|l| l == &format!("tip={}", seeded.c2.to_hex()))
    );

    assert!(
        !kinetic_dir.exists(),
        "OD-1/INT-S10 violation: arks-kinetic-v1 query created .git/arks/kinetic/ sidecar!"
    );
    assert!(
        !arks_dir.exists(),
        "OD-1/INT-S10 violation: arks-kinetic-v1 query created .git/arks/ directory!"
    );
}

fn spawn_mock_info_refs_server(
    content_type: &'static str,
    body: Vec<u8>,
) -> (String, Arc<AtomicUsize>, Arc<AtomicBool>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock peer");
    let addr = listener.local_addr().expect("mock local_addr");
    listener
        .set_nonblocking(true)
        .expect("nonblocking mock listener");
    let post_count = Arc::new(AtomicUsize::new(0));
    let post_count_bg = post_count.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();

    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut req_buf = [0u8; 4096];
                    let n = stream.read(&mut req_buf).unwrap_or(0);
                    let req_head = String::from_utf8_lossy(&req_buf[..n]);
                    if req_head.starts_with("POST ") {
                        post_count_bg.fetch_add(1, Ordering::SeqCst);
                        let resp =
                            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp);
                        continue;
                    }
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}"), post_count, stop, handle)
}

#[test]
fn v1_only_non_kinetic_v2_and_dumb_http_peers_return_ok_none() {
    // 1. Mock Protocol v1-only HTTP peer.
    let mut v1_body = encode_text_line("# service=git-upload-pack").expect("service pkt");
    v1_body.extend(encode_packet(&Packet::Flush).expect("flush"));
    v1_body.extend(
        encode_text_line(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa HEAD\0multi_ack thin-pack side-band-64k",
        )
        .expect("v1 ref pkt"),
    );
    v1_body.extend(encode_packet(&Packet::Flush).expect("flush"));

    let (v1_url, v1_posts, v1_stop, v1_handle) =
        spawn_mock_info_refs_server("application/x-git-upload-pack-advertisement", v1_body);
    assert_eq!(
        probe_kinetic_v1_v2_http(&v1_url).expect("probe v1 peer"),
        None
    );
    assert_eq!(
        kinetic_v1_command_http(
            &v1_url,
            &KineticV1Request::DagSegments {
                max_segments: Some(4),
            },
        )
        .expect("command against v1 peer"),
        None
    );
    assert_eq!(
        v1_posts.load(Ordering::SeqCst),
        0,
        "must never POST git-upload-pack to a v1-only peer"
    );
    v1_stop.store(true, Ordering::SeqCst);
    v1_handle.join().expect("join v1 mock");

    // 2. Mock Protocol v2 peer omitting `arks-kinetic-v1`.
    let mut v2_no_kinetic = encode_text_line("# service=git-upload-pack").expect("service pkt");
    v2_no_kinetic.extend(encode_packet(&Packet::Flush).expect("flush"));
    v2_no_kinetic.extend(
        encode_v2_capability_advertisement(&[
            "ls-refs",
            "fetch=shallow filter",
            "object-info",
            "agent=git/2.47.3",
        ])
        .expect("v2 ad"),
    );
    let (v2_url, v2_posts, v2_stop, v2_handle) =
        spawn_mock_info_refs_server("application/x-git-upload-pack-advertisement", v2_no_kinetic);
    assert_eq!(
        probe_kinetic_v1_v2_http(&v2_url).expect("probe non-kinetic v2 peer"),
        None
    );
    assert_eq!(
        kinetic_v1_command_http(
            &v2_url,
            &KineticV1Request::PushOntoInfo {
                target_ref: "refs/heads/main".into(),
            },
        )
        .expect("command against non-kinetic v2 peer"),
        None
    );
    assert_eq!(
        v2_posts.load(Ordering::SeqCst),
        0,
        "must never POST git-upload-pack when arks-kinetic-v1 is not advertised"
    );
    v2_stop.store(true, Ordering::SeqCst);
    v2_handle.join().expect("join non-kinetic v2 mock");

    // 3. Dumb-only HTTP server via `spawn_loopback_with_opts`.
    let seeded = seed_bare_repo(false);
    let repo = Repository::open(seeded.dir.path()).expect("open bare repo");
    update_server_info(&repo).expect("update_server_info for dumb HTTP");
    let dumb_server = LoopbackServer::start_with_opts(
        seeded.dir.path().to_path_buf(),
        ServeHttpOptions {
            dumb_only: true,
            ..Default::default()
        },
    );
    assert_eq!(
        probe_kinetic_v1_v2_http(&dumb_server.url()).expect("probe dumb peer"),
        None
    );
    assert_eq!(
        kinetic_v1_command_http(
            &dumb_server.url(),
            &KineticV1Request::DagSegments {
                max_segments: Some(4),
            },
        )
        .expect("command against dumb peer"),
        None
    );
}

#[cfg(unix)]
#[test]
fn kinetic_v1_command_ssh_v2_negotiation_and_v1_fallback() {
    use arks_protocol::{KINETIC_V1_CAPABILITY, encode_kinetic_v1_response};
    use arks_remote::kinetic_v1_command_ssh;
    use std::os::unix::fs::PermissionsExt;

    if let Ok(mode) = std::env::var("ARKS_G65_SSH_CHILD_MODE") {
        let req = KineticV1Request::PushOntoInfo {
            target_ref: "refs/heads/main".into(),
        };
        let res = kinetic_v1_command_ssh("ssh://git@127.0.0.1:2222/repo.git", &req)
            .expect("kinetic_v1_command_ssh");
        match mode.as_str() {
            "v2-kinetic" => {
                let lines = res.expect("expected Some(lines) for v2 kinetic ssh peer");
                assert_eq!(
                    lines,
                    vec![
                        "target_ref=refs/heads/main".to_string(),
                        "tip=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                        "endpoint=/api/v1/kinetic/push-onto".to_string(),
                    ]
                );
            }
            "v1-only" | "v2-no-kinetic" => {
                assert_eq!(res, None, "expected Ok(None) for mode={mode}");
            }
            other => panic!("unexpected child mode: {other}"),
        }
        return;
    }

    let tmp = TempDir::new().expect("ssh mock tempdir");
    let exe = std::env::current_exe().expect("current test exe");

    let run_ssh_case = |mode: &str, ad_bytes: &[u8], resp_bytes: Option<&[u8]>| {
        let case_dir = tmp.path().join(mode);
        std::fs::create_dir_all(&case_dir).expect("mkdir case");
        let ad_path = case_dir.join("ad.pkt");
        let req_path = case_dir.join("req.pkt");
        let proto_path = case_dir.join("proto.txt");
        let script_path = case_dir.join("mock_ssh.sh");
        std::fs::write(&ad_path, ad_bytes).expect("write ad");

        let resp_snippet = if let Some(resp) = resp_bytes {
            let resp_path = case_dir.join("resp.pkt");
            std::fs::write(&resp_path, resp).expect("write resp");
            format!("cat \"{}\"\n", resp_path.display())
        } else {
            String::new()
        };

        let script = format!(
            "#!/bin/sh\nset -eu\nprintf '%s' \"${{GIT_PROTOCOL:-}}\" > \"{}\"\ncat \"{}\"\ncat > \"{}\"\n{}",
            proto_path.display(),
            ad_path.display(),
            req_path.display(),
            resp_snippet
        );
        std::fs::write(&script_path, script).expect("write mock ssh script");
        let mut perms = std::fs::metadata(&script_path)
            .expect("script metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).expect("chmod mock ssh script");

        let out = Command::new(&exe)
            .args([
                "--exact",
                "kinetic_v1_command_ssh_v2_negotiation_and_v1_fallback",
                "--nocapture",
            ])
            .env("ARKS_G65_SSH_CHILD_MODE", mode)
            .env("ARKS_SSH_COMMAND", script_path.to_str().expect("utf8 path"))
            .env_remove("GIT_SSH_COMMAND")
            .output()
            .expect("spawn ssh child test");
        assert!(
            out.status.success(),
            "ssh child case `{mode}` failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let proto = std::fs::read_to_string(&proto_path).expect("read captured GIT_PROTOCOL");
        assert_eq!(
            proto, "version=2",
            "case `{mode}` must pass GIT_PROTOCOL=version=2"
        );
        std::fs::read(&req_path).expect("read captured req")
    };

    // 1. Protocol v2 SSH peer advertising `arks-kinetic-v1`.
    let v2_ad = encode_v2_capability_advertisement(&[
        "ls-refs",
        "fetch=shallow",
        KINETIC_V1_CAPABILITY,
        "agent=arks/2.0.0",
    ])
    .expect("encode v2 kinetic ad");
    let v2_resp = encode_kinetic_v1_response(&[
        "target_ref=refs/heads/main".into(),
        "tip=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        "endpoint=/api/v1/kinetic/push-onto".into(),
    ])
    .expect("encode kinetic resp");
    let captured_v2 = run_ssh_case("v2-kinetic", &v2_ad, Some(&v2_resp));
    let captured_text = String::from_utf8_lossy(&captured_v2);
    assert!(captured_text.contains("command=arks-kinetic-v1"));
    assert!(captured_text.contains("op=push-onto-info"));
    assert!(captured_text.ends_with("00000000"));

    // 2. Protocol v1-only SSH peer -> clean `Ok(None)` and flush sent.
    let mut v1_ad =
        encode_text_line("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa HEAD\0multi_ack side-band-64k")
            .expect("encode v1 ad");
    v1_ad.extend(encode_packet(&Packet::Flush).expect("flush"));
    let captured_v1 = run_ssh_case("v1-only", &v1_ad, None);
    assert_eq!(captured_v1, b"0000");

    // 3. Protocol v2 SSH peer without `arks-kinetic-v1` -> clean `Ok(None)` and flush sent.
    let v2_plain_ad =
        encode_v2_capability_advertisement(&["ls-refs", "fetch=shallow", "agent=git/2.47.3"])
            .expect("encode plain v2 ad");
    let captured_plain = run_ssh_case("v2-no-kinetic", &v2_plain_ad, None);
    assert_eq!(captured_plain, b"0000");
}
