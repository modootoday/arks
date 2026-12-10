//! CLI end-to-end tests for `arks ws spawn|exec|list|remove|scan` and `arks clone --profile`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "WS Tester")
        .env("GIT_AUTHOR_EMAIL", "ws@example.com")
        .env("GIT_COMMITTER_NAME", "WS Tester")
        .env("GIT_COMMITTER_EMAIL", "ws@example.com")
        .env("ARKS_ACTOR", "ws-tester")
        .output()
        .expect("spawn arks")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn g44_cli_ws_in_memory_cow_profile_and_clone_profile() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    ok(&run_arks(root, &["init", "-b", "main"]), "init");
    fs::create_dir_all(root.join(".arks/profiles")).unwrap();
    fs::create_dir_all(root.join("svc/api")).unwrap();
    fs::create_dir_all(root.join("svc/web")).unwrap();
    fs::write(
        root.join(".arks/profiles/api.toml"),
        "include = [\"svc/api\", \"README.md\"]\n",
    )
    .unwrap();
    fs::write(root.join("README.md"), "# Mono\n").unwrap();
    fs::write(root.join("svc/api/main.rs"), "fn api() {}\n").unwrap();
    fs::write(root.join("svc/web/app.js"), "console.log('web');\n").unwrap();
    ok(&run_arks(root, &["add", "."]), "add");
    ok(&run_arks(root, &["commit", "-m", "seed repo"]), "commit");

    // 1. Spawn Tier 1A in-memory workspace (enables Kinetic automatically per OD-1!).
    let sp = ok(
        &run_arks(root, &["ws", "spawn", "bot-1", "--in-memory", "--json"]),
        "ws spawn in-memory",
    );
    let sp_v: serde_json::Value = serde_json::from_str(&sp).unwrap();
    assert_eq!(sp_v["tier"], "in-memory");
    assert_eq!(sp_v["files_materialized"], 0);

    // Read, write, diff, commit purely in memory!
    let rd = ok(
        &run_arks(root, &["ws", "exec", "bot-1", "--read", "svc/api/main.rs"]),
        "ws read",
    );
    assert_eq!(rd, "fn api() {}\n");
    ok(
        &run_arks(
            root,
            &[
                "ws",
                "exec",
                "bot-1",
                "--write",
                "svc/api/main.rs",
                "--content",
                "fn api_v2() {}\n",
                "--commit",
                "-m",
                "bot-1 edit",
                "--json",
            ],
        ),
        "ws write+commit",
    );
    let rd2 = ok(
        &run_arks(root, &["ws", "exec", "bot-1", "--read", "svc/api/main.rs"]),
        "ws read after commit",
    );
    assert_eq!(rd2, "fn api_v2() {}\n");
    // Main working tree file MUST be completely untouched!
    assert_eq!(
        fs::read_to_string(root.join("svc/api/main.rs")).unwrap(),
        "fn api() {}\n"
    );

    // 2. Spawn Tier 1B CoW workspace bound to `.arks/profiles/api.toml`!
    let cow_dir = TempDir::new().unwrap();
    let cow_target = cow_dir.path().join("api-wt");
    let cow_out = ok(
        &run_arks(
            root,
            &[
                "ws",
                "spawn",
                "bot-cow",
                "--cow",
                "--profile",
                "api",
                "--dir",
                cow_target.to_str().unwrap(),
                "--json",
            ],
        ),
        "ws spawn cow",
    );
    let cow_v: serde_json::Value = serde_json::from_str(&cow_out).unwrap();
    assert_eq!(cow_v["files_materialized"], 2);
    assert!(cow_target.join("svc/api/main.rs").is_file());
    assert!(!cow_target.join("svc/web/app.js").exists());

    // 3. `arks ws scan` using Merkle `dirstate-v2`!
    fs::write(cow_target.join("svc/api/extra.rs"), "fn extra() {}\n").unwrap();
    let scan_out = ok(
        &run_arks(
            root,
            &["ws", "scan", "bot-cow", "--dirty", "svc/api", "--json"],
        ),
        "ws scan",
    );
    let scan_v: serde_json::Value = serde_json::from_str(&scan_out).unwrap();
    assert_eq!(scan_v["dirs_inspected"], 1);
    assert_eq!(scan_v["added"], serde_json::json!(["svc/api/extra.rs"]));

    // 4. `arks clone --profile api`!
    let clone_parent = TempDir::new().unwrap();
    let cloned = clone_parent.path().join("cloned-api");
    ok(
        &run_arks(
            clone_parent.path(),
            &[
                "clone",
                "--profile",
                "api",
                root.to_str().unwrap(),
                cloned.to_str().unwrap(),
            ],
        ),
        "clone --profile api",
    );
    assert!(cloned.join("svc/api/main.rs").is_file());
    assert!(cloned.join("README.md").is_file());
    assert!(!cloned.join("svc/web/app.js").exists());

    // 5. `ws list` and `ws remove` clean up completely!
    let listed = ok(&run_arks(root, &["ws", "list", "--json"]), "ws list");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&listed)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    ok(
        &run_arks(root, &["ws", "remove", "bot-1"]),
        "ws remove bot-1",
    );
    ok(
        &run_arks(root, &["ws", "remove", "bot-cow", "--force"]),
        "ws remove bot-cow",
    );
    assert!(!cow_target.exists());
}
