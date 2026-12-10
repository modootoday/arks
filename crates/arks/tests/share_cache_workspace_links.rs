//! End-to-end CLI test for `arks ws spawn --share-cache` in a package-manager
//! workspace: workspace-package links stay per workspace (#903).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Cache Tester")
        .env("GIT_AUTHOR_EMAIL", "cache@example.com")
        .env("GIT_COMMITTER_NAME", "Cache Tester")
        .env("GIT_COMMITTER_EMAIL", "cache@example.com")
        .env("ARKS_ACTOR", "cache-tester");
    if !envs.iter().any(|(k, _)| *k == "ARKS_PERSONALITY") {
        cmd.env("ARKS_PERSONALITY", "arks");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):
stdout: {}
stderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn symlink_dir_for_test(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }
}

#[test]
fn issue_903_share_cache_keeps_workspace_package_links_per_workspace() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(root.join("packages/lib")).unwrap();

    assert_ok(&run_arks(&root, &["init", "-b", "main"], &[]), "init");
    fs::write(
        root.join("packages/lib/index.js"),
        "lib-v1
",
    )
    .unwrap();
    fs::write(
        root.join(".gitignore"),
        "node_modules/
",
    )
    .unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"], &[]), "commit");

    // A package-manager workspace layout: a third-party package, a scoped and an
    // unscoped workspace-package link, and a link internal to `node_modules`.
    fs::create_dir_all(root.join("node_modules/@x")).unwrap();
    fs::create_dir_all(root.join("node_modules/ext")).unwrap();
    fs::write(
        root.join("node_modules/ext/index.js"),
        "ext
",
    )
    .unwrap();
    if !symlink_dir_for_test(
        &Path::new("..").join("..").join("packages").join("lib"),
        &root.join("node_modules/@x/lib"),
    ) {
        // Windows without symlink privilege: nothing to exercise.
        return;
    }
    assert!(symlink_dir_for_test(
        &Path::new("..").join("packages").join("lib"),
        &root.join("node_modules/plain"),
    ));
    assert!(symlink_dir_for_test(
        Path::new("ext"),
        &root.join("node_modules/alias"),
    ));

    assert_ok(&run_arks(&root, &["kinetic", "enable"], &[]), "enable");
    let spawned: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["ws", "spawn", "w1", "--cow", "--share-cache", "--json"],
            &[],
        ),
        "ws spawn --share-cache",
    ))
    .unwrap();
    let ws = std::path::PathBuf::from(
        spawned["git_worktree_path"]
            .as_str()
            .or_else(|| spawned["root_path"].as_str())
            .expect("workspace path in spawn output"),
    );
    assert!(ws.join("packages/lib/index.js").is_file());

    // `node_modules` is a real directory whose third-party entries come from the cache.
    let nm = ws.join("node_modules");
    assert!(
        fs::symlink_metadata(&nm).unwrap().file_type().is_dir(),
        "node_modules must be a real directory when workspace links exist"
    );
    assert_eq!(
        fs::read_to_string(nm.join("ext/index.js")).unwrap(),
        "ext
"
    );
    assert_eq!(
        fs::read_to_string(nm.join("alias/index.js")).unwrap(),
        "ext
",
        "links internal to node_modules must survive seeding"
    );
    let cache_ext = fs::canonicalize(nm.join("ext")).unwrap();
    assert!(
        cache_ext.starts_with(fs::canonicalize(root.join(".git/arks/cache")).unwrap()),
        "third-party packages stay shared: {}",
        cache_ext.display()
    );

    // Workspace packages resolve to the workspace's own checkout, not the primary one.
    let ws_lib = fs::canonicalize(ws.join("packages/lib")).unwrap();
    assert_eq!(fs::canonicalize(nm.join("@x/lib")).unwrap(), ws_lib);
    assert_eq!(fs::canonicalize(nm.join("plain")).unwrap(), ws_lib);
    fs::write(
        ws.join("packages/lib/index.js"),
        "lib-ws-edit
",
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(nm.join("@x/lib/index.js")).unwrap(),
        "lib-ws-edit
"
    );
    assert_eq!(
        fs::read_to_string(root.join("packages/lib/index.js")).unwrap(),
        "lib-v1
"
    );

    // The bound directory never shows up as workspace content.
    let st = assert_ok(
        &run_arks(
            &ws,
            &["status", "--porcelain"],
            &[("ARKS_PERSONALITY", "git")],
        ),
        "status in workspace",
    );
    assert!(!st.contains("node_modules"), "unexpected status: {st}");

    // Removing the workspace leaves the primary checkout and the shared cache intact.
    assert_ok(
        &run_arks(&root, &["ws", "remove", "w1", "--force"], &[]),
        "ws remove",
    );
    assert!(!ws.exists());
    assert_eq!(
        fs::read_to_string(root.join("node_modules/ext/index.js")).unwrap(),
        "ext
"
    );
    assert_eq!(
        fs::read_to_string(root.join("packages/lib/index.js")).unwrap(),
        "lib-v1
"
    );
    assert!(cache_ext.join("index.js").is_file());
}
