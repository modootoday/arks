use super::webhooks::{
    SsrfGuardedResolver, check_resolved_dns_ssrf, deliver_webhook_ureq_with_policy,
    deliver_webhook_ureq_with_resolver,
};
use super::*;
use crate::web_ui::store::WebhookRecord;

#[test]
fn hmac_sha256_matches_rfc_4231_test_vector_2() {
    // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
    let mac = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        mac,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
}

#[test]
fn webhook_ssrf_guard_blocks_metadata_private_and_non_http_schemes() {
    assert!(is_ssrf_blocked_url_strict(
        "http://169.254.169.254/latest/meta-data/",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://metadata.google.internal/computeMetadata/v1/",
        true
    ));
    assert!(is_ssrf_blocked_url_strict("http://10.0.0.5/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://172.16.0.1/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://192.168.1.10/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://0.1.2.3/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://[fc00::1]/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://[fe80::1]/hook", true));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::ffff:169.254.169.254]/latest",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::ffff:127.0.0.1]/hook",
        false
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::169.254.169.254]/latest",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::127.0.0.1]/hook",
        false
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[fe80::1%eth0]/hook",
        true
    ));
    assert!(is_ssrf_blocked_url_strict("http://[::1%lo]/hook", false));
    assert!(is_ssrf_blocked_url_strict("http://[::1%lo]/hook", true));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::ffff:169.254.169.254%25eth0]/latest",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[64:ff9b:1::1]/hook",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[2002:a9fe:a9fe::1]/latest",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::ffff:0:169.254.169.254]/latest",
        true
    ));
    assert!(is_ssrf_blocked_url_strict("http://[2001::1]/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://198.18.0.1/hook", true));
    assert!(!is_ssrf_blocked_url_strict("http://[::1]:8080/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://[::1]:8080/hook", false));
    assert!(is_ssrf_blocked_url_strict("file:///etc/passwd", true));
    assert!(is_ssrf_blocked_url_strict(
        "http://127.0.0.1:8080/hook",
        false
    ));
    assert!(is_ssrf_blocked_url_strict("http://localhost/hook", false));
    assert!(!is_ssrf_blocked_url_strict(
        "https://hooks.example.com/arks",
        false
    ));
}

#[test]
fn webhook_ssrf_resolver_rejects_rebinding_and_special_ips_with_403() {
    use std::net::{SocketAddr, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Direct policy checks on 0.0.0.0/8 and IPv4-compatible IPv6 addresses.
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://0.1.2.3/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            true
        ),
        403
    );
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://[::127.0.0.1]/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            false
        ),
        403
    );
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://[::169.254.169.254]/latest",
            "ping",
            "sha256=abc",
            "{}",
            false,
            true
        ),
        403
    );

    // Connect-time resolver rejection prevents DNS-rebinding TOCTOU to loopback/metadata IPs.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let hit = Arc::new(AtomicBool::new(false));
    let hit_bg = Arc::clone(&hit);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            if listener.accept().is_ok() {
                hit_bg.store(true, Ordering::SeqCst);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });

    let rebind_loopback = SsrfGuardedResolver {
        allow_private: false,
        allow_loopback: false,
        lookup: move |_: &str| -> std::io::Result<Vec<SocketAddr>> { Ok(vec![addr]) },
    };
    let status_loopback = deliver_webhook_ureq_with_resolver(
        "http://rebind.example.invalid/hook",
        "push",
        "sha256=abc",
        "{}",
        rebind_loopback,
    );
    assert_eq!(status_loopback, 403);

    let rebind_zero_net = SsrfGuardedResolver {
        allow_private: false,
        allow_loopback: true,
        lookup: |_: &str| -> std::io::Result<Vec<SocketAddr>> {
            Ok(vec!["0.1.2.3:80".parse().unwrap()])
        },
    };
    assert_eq!(
        deliver_webhook_ureq_with_resolver(
            "http://rebind.example.invalid/hook",
            "push",
            "sha256=abc",
            "{}",
            rebind_zero_net,
        ),
        403
    );

    let rebind_v6_compat = SsrfGuardedResolver {
        allow_private: false,
        allow_loopback: true,
        lookup: |_: &str| -> std::io::Result<Vec<SocketAddr>> {
            Ok(vec!["[::169.254.169.254]:80".parse().unwrap()])
        },
    };
    assert_eq!(
        deliver_webhook_ureq_with_resolver(
            "http://rebind.example.invalid/hook",
            "push",
            "sha256=abc",
            "{}",
            rebind_v6_compat,
        ),
        403
    );

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap();
    assert!(
        !hit.load(Ordering::SeqCst),
        "SSRF-guarded resolver must block connection before TCP connect"
    );
}

#[test]
fn webhook_ssrf_default_blocks_loopback_and_does_not_follow_redirects() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Default policy blocks loopback (127.0.0.1 / localhost) with 403 without connecting.
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://127.0.0.1:9/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            false
        ),
        403
    );
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://localhost:9/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            false
        ),
        403
    );
    // Pre-connect DNS resolution check blocks localhost even if string check were bypassed.
    assert_eq!(
        check_resolved_dns_ssrf("http://localhost:80/hook", false, false),
        Err(403)
    );

    // Redirect non-following (.redirects(0)): 302 redirect to a forbidden second server
    // must NOT be followed!
    let target_hit = Arc::new(AtomicBool::new(false));
    let target_hit_bg = Arc::clone(&target_hit);
    let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target_addr = target_listener.local_addr().unwrap();
    target_listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let t_handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            if let Ok((mut s, _)) = target_listener.accept() {
                target_hit_bg.store(true, Ordering::SeqCst);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });

    let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let redir_addr = redir_listener.local_addr().unwrap();
    let r_handle = std::thread::spawn(move || {
        let (mut s, _) = redir_listener.accept().unwrap();
        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut req = Vec::new();
        let mut buf = [0u8; 2048];
        let mut header_end = None;
        let mut content_len = 0usize;
        loop {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    req.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdrs = String::from_utf8_lossy(&req[..pos]);
                            for line in hdrs.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if req.len() >= end + content_len {
                            break;
                        }
                    }
                }
            }
        }
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ = s.write_all(resp.as_bytes());
        let _ = s.flush();
        let _ = s.shutdown(std::net::Shutdown::Write);
    });

    let status = deliver_webhook_ureq_with_policy(
        &format!("http://{redir_addr}/hook"),
        "ping",
        "sha256=abc",
        "{}",
        false,
        true,
    );
    r_handle.join().unwrap();
    stop.store(true, Ordering::SeqCst);
    t_handle.join().unwrap();

    assert_eq!(status, 302, "redirects(0) must return 302 directly");
    assert!(
        !target_hit.load(Ordering::SeqCst),
        "webhook client MUST NOT follow HTTP redirects to another host"
    );
}

#[test]
fn handle_test_webhook_blocks_ssrf_and_records_403() {
    let tmp = tempfile::TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("objects")).unwrap();
    fs::create_dir_all(tmp.path().join("refs/heads")).unwrap();
    fs::write(tmp.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let repo = Repository::open(tmp.path()).unwrap();
    let ctx = RepoContext::from_repo(&repo, None);

    ForgeStore::update(repo.common_dir(), |s| {
        s.next_webhook_id = 2;
        s.webhooks.push(WebhookRecord {
            id: 1,
            url: "http://169.254.169.254/latest/meta-data/".into(),
            secret: "sec".into(),
            events: vec!["push".into()],
            active: true,
            created_at: 1,
        });
    })
    .unwrap();

    let resp = handle_test_webhook(&repo, &ctx, "1");
    assert_eq!(resp.status, 303);
    let st = ForgeStore::load_shared(repo.common_dir());
    assert_eq!(st.webhook_deliveries.len(), 1);
    assert_eq!(st.webhook_deliveries[0].status, 403);
}

fn seed_repo_with_files(files: &[(&str, &str)]) -> (tempfile::TempDir, Repository) {
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::{ObjectFormat, ObjectStore as _};
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct DirNode {
        files: BTreeMap<String, Vec<u8>>,
        dirs: BTreeMap<String, DirNode>,
    }

    fn insert_path(node: &mut DirNode, parts: &[&str], bytes: Vec<u8>) {
        if parts.len() == 1 {
            node.files.insert(parts[0].to_string(), bytes);
        } else {
            let child = node.dirs.entry(parts[0].to_string()).or_default();
            insert_path(child, &parts[1..], bytes);
        }
    }

    fn write_tree(repo: &mut Repository, node: &DirNode) -> arks_oid::Oid {
        let mut entries = Vec::new();
        for (name, bytes) in &node.files {
            let oid = repo
                .store_mut()
                .put(
                    ObjectFormat::Sha1,
                    &RawObject::new(ObjectKind::Blob, bytes.clone()),
                )
                .unwrap();
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: name.clone(),
                oid,
            });
        }
        for (name, sub) in &node.dirs {
            let sub_oid = write_tree(repo, sub);
            entries.push(TreeEntry {
                mode: TreeMode::Tree,
                name: name.clone(),
                oid: sub_oid,
            });
        }
        let tree = Tree::new(entries).unwrap();
        repo.store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap()
    }

    let tmp = tempfile::TempDir::new().unwrap();
    let git = tmp.path();
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir_all(git.join("refs/heads")).unwrap();
    fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
    )
    .unwrap();
    let mut repo = Repository::open(git).unwrap();
    let mut root = DirNode::default();
    for (path, content) in files {
        let parts: Vec<&str> = path.split('/').collect();
        insert_path(&mut root, &parts, content.as_bytes().to_vec());
    }
    let tree_oid = write_tree(&mut repo, &root);
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.invalid".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: Vec::new(),
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "seed symmetric repo\n".into(),
    };
    let commit_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .unwrap();
    (tmp, repo)
}

#[test]
fn symmetric_repo_files_enforce_arks_over_github_over_root_precedence() {
    // 1. All three tiers present: `.arks/` strictly wins over `.github/` and root.
    let (_t1, repo_all) = seed_repo_with_files(&[
        (".arks/PULL_REQUEST_TEMPLATE.md", "arks pr tpl"),
        (".github/PULL_REQUEST_TEMPLATE.md", "github pr tpl"),
        ("PULL_REQUEST_TEMPLATE.md", "root pr tpl"),
        (".arks/PULL_REQUEST_TEMPLATE/release.md", "arks release pr"),
        (
            ".github/PULL_REQUEST_TEMPLATE/release.md",
            "github release pr",
        ),
        (
            ".github/PULL_REQUEST_TEMPLATE/hotfix.md",
            "github hotfix pr",
        ),
        (".arks/ISSUE_TEMPLATE/bug.md", "arks bug"),
        (".github/ISSUE_TEMPLATE/bug.md", "github bug"),
        (".github/ISSUE_TEMPLATE/feature.yml", "github feature yml"),
        (".arks/ISSUE_TEMPLATE/config.yml", "arks issue config"),
        (".github/ISSUE_TEMPLATE/config.yml", "github issue config"),
        (".arks/CODEOWNERS", "* @arks-team"),
        (".github/CODEOWNERS", "* @github-team"),
        ("CODEOWNERS", "* @root-team"),
        (".arks/SECURITY.md", "arks security"),
        (".github/SECURITY.md", "github security"),
        ("SECURITY.md", "root security"),
        (".arks/CONTRIBUTING.md", "arks contributing"),
        (".github/CONTRIBUTING.md", "github contributing"),
        ("CONTRIBUTING.md", "root contributing"),
        (
            ".arks/FUNDING.yml",
            "custom: [https://arks.example.invalid]",
        ),
        (".github/FUNDING.yml", "github: [octocat]"),
        ("FUNDING.yml", "custom: [https://root.example.invalid]"),
        (".arks/actions/setup/action.yaml", "name: arks-setup"),
        (".github/actions/setup/action.yml", "name: github-setup"),
        (".github/actions/lint/action.yml", "name: github-lint"),
    ]);

    assert_eq!(
        resolve_symmetric_repo_file(&repo_all, "PULL_REQUEST_TEMPLATE.md"),
        Some((
            ".arks/PULL_REQUEST_TEMPLATE.md".into(),
            "arks pr tpl".into()
        ))
    );
    assert_eq!(
        resolve_pull_request_template(&repo_all, "main"),
        Some((
            ".arks/PULL_REQUEST_TEMPLATE.md".into(),
            "arks pr tpl".into()
        ))
    );
    let pr_templates = list_pull_request_templates(&repo_all, "main");
    assert_eq!(
        pr_templates,
        vec![
            (
                ".arks/PULL_REQUEST_TEMPLATE.md".into(),
                "arks pr tpl".into()
            ),
            (
                ".github/PULL_REQUEST_TEMPLATE/hotfix.md".into(),
                "github hotfix pr".into()
            ),
            (
                ".arks/PULL_REQUEST_TEMPLATE/release.md".into(),
                "arks release pr".into()
            ),
        ]
    );

    let issue_templates = list_issue_templates(&repo_all, "main");
    assert_eq!(
        issue_templates,
        vec![
            (".arks/ISSUE_TEMPLATE/bug.md".into(), "arks bug".into()),
            (
                ".arks/ISSUE_TEMPLATE/config.yml".into(),
                "arks issue config".into()
            ),
            (
                ".github/ISSUE_TEMPLATE/feature.yml".into(),
                "github feature yml".into()
            ),
        ]
    );
    assert_eq!(
        list_symmetric_repo_dir(&repo_all, "ISSUE_TEMPLATE"),
        issue_templates
    );

    assert_eq!(
        resolve_codeowners(&repo_all),
        Some((".arks/CODEOWNERS".into(), "* @arks-team".into()))
    );
    assert_eq!(
        resolve_security_policy(&repo_all),
        Some((".arks/SECURITY.md".into(), "arks security".into()))
    );
    assert_eq!(
        resolve_contributing_guide(&repo_all),
        Some((".arks/CONTRIBUTING.md".into(), "arks contributing".into()))
    );
    assert_eq!(
        resolve_funding_config(&repo_all),
        Some((
            ".arks/FUNDING.yml".into(),
            "custom: [https://arks.example.invalid]".into()
        ))
    );
    assert_eq!(
        resolve_local_composite_action(&repo_all, "setup"),
        Some((
            ".arks/actions/setup/action.yaml".into(),
            "name: arks-setup".into()
        ))
    );
    assert_eq!(
        resolve_local_composite_action(&repo_all, "lint"),
        Some((
            ".github/actions/lint/action.yml".into(),
            "name: github-lint".into()
        ))
    );
    assert_eq!(
        super::super::actions::resolve_local_action(&repo_all, "main", "./.github/actions/setup"),
        Some((
            ".arks/actions/setup/action.yaml".into(),
            "name: arks-setup".into()
        ))
    );

    // 2. `.github/` strictly wins over root when `.arks/` is absent.
    let (_t2, repo_gh) = seed_repo_with_files(&[
        (".github/PULL_REQUEST_TEMPLATE/default.md", "gh dir pr tpl"),
        (".github/CODEOWNERS", "* @gh-owners"),
        ("CODEOWNERS", "* @root-owners"),
        (".github/SECURITY.md", "gh security"),
        ("SECURITY.md", "root security"),
        (".github/CONTRIBUTING.md", "gh contributing"),
        ("CONTRIBUTING.md", "root contributing"),
        (".github/FUNDING.yml", "github: [ghuser]"),
        ("FUNDING.yml", "custom: [https://root.example.invalid]"),
        (".github/actions/build/action.yml", "name: gh-build"),
        ("actions/build/action.yml", "name: root-build"),
    ]);
    assert_eq!(
        resolve_pull_request_template(&repo_gh, "main"),
        Some((
            ".github/PULL_REQUEST_TEMPLATE/default.md".into(),
            "gh dir pr tpl".into()
        ))
    );
    assert_eq!(
        resolve_codeowners(&repo_gh),
        Some((".github/CODEOWNERS".into(), "* @gh-owners".into()))
    );
    assert_eq!(
        resolve_security_policy(&repo_gh),
        Some((".github/SECURITY.md".into(), "gh security".into()))
    );
    assert_eq!(
        resolve_contributing_guide(&repo_gh),
        Some((".github/CONTRIBUTING.md".into(), "gh contributing".into()))
    );
    assert_eq!(
        resolve_funding_config(&repo_gh),
        Some((".github/FUNDING.yml".into(), "github: [ghuser]".into()))
    );
    assert_eq!(
        resolve_local_composite_action(&repo_gh, "build"),
        Some((
            ".github/actions/build/action.yml".into(),
            "name: gh-build".into()
        ))
    );

    // 3. Repository root fallback when both `.arks/` and `.github/` are absent.
    let (_t3, repo_root) = seed_repo_with_files(&[
        ("PULL_REQUEST_TEMPLATE.md", "root pr"),
        ("CODEOWNERS", "* @root"),
        ("SECURITY.md", "root sec"),
        ("CONTRIBUTING.md", "root contrib"),
        ("FUNDING.yml", "custom: [https://root.example.invalid]"),
        ("actions/deploy/action.yml", "name: root-deploy"),
    ]);
    assert_eq!(
        resolve_pull_request_template(&repo_root, "main"),
        Some(("PULL_REQUEST_TEMPLATE.md".into(), "root pr".into()))
    );
    assert_eq!(
        resolve_codeowners(&repo_root),
        Some(("CODEOWNERS".into(), "* @root".into()))
    );
    assert_eq!(
        resolve_security_policy(&repo_root),
        Some(("SECURITY.md".into(), "root sec".into()))
    );
    assert_eq!(
        resolve_contributing_guide(&repo_root),
        Some(("CONTRIBUTING.md".into(), "root contrib".into()))
    );
    assert_eq!(
        resolve_funding_config(&repo_root),
        Some((
            "FUNDING.yml".into(),
            "custom: [https://root.example.invalid]".into()
        ))
    );
    assert_eq!(
        resolve_local_composite_action(&repo_root, "deploy"),
        Some((
            "actions/deploy/action.yml".into(),
            "name: root-deploy".into()
        ))
    );

    // Path traversal and leading-slash absolute inputs are rejected cleanly.
    assert_eq!(normalize_symmetric_rel("/CODEOWNERS"), None);
    assert_eq!(normalize_symmetric_rel(" /CODEOWNERS"), None);
    assert_eq!(resolve_symmetric_repo_file(&repo_all, "/CODEOWNERS"), None);
    assert_eq!(resolve_symmetric_repo_file(&repo_all, "../secret"), None);
    assert!(list_symmetric_repo_dir(&repo_all, "/ISSUE_TEMPLATE").is_empty());
    assert!(list_symmetric_repo_dir(&repo_all, "../escape").is_empty());
}

#[test]
fn download_release_asset_resolves_canonical_and_legacy_paths() {
    let (_tmp, repo) = seed_repo_with_files(&[("README.md", "hi\n")]);
    let common = repo.common_dir();

    // 1. Legacy v1.x `arks-forge/releases/4/pkg.tar.gz` fallback when canonical absent.
    let legacy_path = common
        .join("arks-forge")
        .join("releases")
        .join("4")
        .join("pkg.tar.gz");
    fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    fs::write(&legacy_path, b"legacy-tarball").unwrap();
    let resp_legacy = handle_download_asset(&repo, "4", "pkg.tar.gz");
    assert_eq!(resp_legacy.status, 200);
    assert_eq!(resp_legacy.body, b"legacy-tarball");

    // 2. Canonical `arks/forge/releases/4/pkg.tar.gz` takes precedence once present.
    let canonical_path = crate::web_ui::store::forge_dir(common)
        .join("releases")
        .join("4")
        .join("pkg.tar.gz");
    fs::create_dir_all(canonical_path.parent().unwrap()).unwrap();
    fs::write(&canonical_path, b"canonical-tarball").unwrap();
    let resp_canon = handle_download_asset(&repo, "4", "pkg.tar.gz");
    assert_eq!(resp_canon.status, 200);
    assert_eq!(resp_canon.body, b"canonical-tarball");
}
