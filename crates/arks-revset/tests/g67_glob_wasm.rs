//! Gate G67 tests: pure Zero-FS / Zero-Net / Zero-Process `arks_revset::match_glob_path`
//! verified under both default features and `--no-default-features --features wasm`.

use arks_revset::match_glob_path;

#[test]
fn match_glob_path_supports_doublestar_star_question_and_dir_prefixes() {
    // Exact path and plain directory prefixes.
    assert!(match_glob_path("Cargo.toml", "Cargo.toml"));
    assert!(!match_glob_path("crates/Cargo.toml", "Cargo.toml"));
    assert!(match_glob_path("docs/guide.md", "docs/"));
    assert!(match_glob_path("docs/sub/page.md", "docs/"));
    assert!(match_glob_path("docs/guide.md", "docs"));
    assert!(!match_glob_path("docs_extra/guide.md", "docs/"));
    assert!(!match_glob_path("docs_extra/guide.md", "docs"));

    // Glob directory prefix with trailing `/`.
    assert!(match_glob_path("crates/arks/src/lib.rs", "crates/*/src/"));
    assert!(match_glob_path(
        "crates/arks/src/nested/mod.rs",
        "crates/*/src/"
    ));
    assert!(!match_glob_path("crates/arks/tests/t.rs", "crates/*/src/"));

    // `**` multi-segment wildcards.
    assert!(match_glob_path("crates/Cargo.toml", "crates/**/Cargo.toml"));
    assert!(match_glob_path(
        "crates/arks-revset/Cargo.toml",
        "crates/**/Cargo.toml"
    ));
    assert!(match_glob_path(
        "crates/a/b/c/Cargo.toml",
        "crates/**/Cargo.toml"
    ));
    assert!(!match_glob_path("other/Cargo.toml", "crates/**/Cargo.toml"));

    assert!(match_glob_path("Cargo.lock", "**/*.lock"));
    assert!(match_glob_path("nested/dir/Cargo.lock", "**/*.lock"));
    assert!(match_glob_path("src/a/b/c.rs", "src/**.rs"));
    assert!(match_glob_path("src/a/b.rs", "**/src/**.rs"));
    assert!(match_glob_path("pkg/src/a/b.rs", "**/src/**.rs"));
    assert!(!match_glob_path("xsrc/a/b.rs", "**/src/**.rs"));

    // Single-segment `*` does not cross `/`.
    assert!(match_glob_path("lib.rs", "*.rs"));
    assert!(!match_glob_path("src/lib.rs", "*.rs"));
    assert!(match_glob_path("src/lib.rs", "src/*.rs"));
    assert!(!match_glob_path("src/sub/lib.rs", "src/*.rs"));

    // `?` matches exactly one non-`/` Unicode scalar value.
    assert!(match_glob_path("src/a.rs", "src/?.rs"));
    assert!(!match_glob_path("src/ab.rs", "src/?.rs"));
    assert!(match_glob_path("src/café.rs", "src/caf?.rs"));
    assert!(!match_glob_path("src/caf/a.rs", "src/caf?.rs"));
}

#[test]
fn match_glob_path_normalizes_windows_backslashes_and_dot_slash() {
    assert!(match_glob_path(
        r"crates\arks-revset\src\fileset.rs",
        "crates/**/src/*.rs"
    ));
    assert!(match_glob_path(
        r".\crates\arks-revset\Cargo.toml",
        r".\crates\**\Cargo.toml"
    ));
    assert!(match_glob_path(r"docs\api\v1.md", r"docs\"));
    assert!(match_glob_path("././src/lib.rs", "./src/*.rs"));
    assert!(!match_glob_path(r"src\sub\lib.rs", r"src\*.rs"));
}

#[test]
fn match_glob_path_fails_closed_on_empty_or_root_slash_inputs() {
    let fail_closed_patterns = [
        "", "/", "///", ".", "./", "./.", "/./", ".///", r"\", r".\", r"\\",
    ];
    for pat in fail_closed_patterns {
        for path in ["src/lib.rs", "Cargo.toml", "/", ".", ""] {
            assert!(
                !match_glob_path(path, pat),
                "pattern {pat:?} must fail closed for path {path:?}"
            );
        }
    }

    let fail_closed_paths = ["", "/", "///", ".", "./", "./.", "/./", r"\", r".\"];
    for path in fail_closed_paths {
        for pat in ["**", "**/*", "*.rs", "src/**", "docs", "/", "."] {
            assert!(
                !match_glob_path(path, pat),
                "path {path:?} must fail closed for pattern {pat:?}"
            );
        }
    }
}

#[test]
fn match_glob_path_normalizes_leading_slashes_and_redundant_segments() {
    assert!(match_glob_path("/Cargo.toml", "Cargo.toml"));
    assert!(match_glob_path("Cargo.toml", "/Cargo.toml"));
    assert!(match_glob_path("///./src/./lib.rs", "/src/*.rs"));
    assert!(match_glob_path("src//lib.rs", "src/lib.rs"));
    assert!(match_glob_path("docs/guide.md", "/docs/"));
    assert!(match_glob_path("/docs/guide.md", "docs"));
    assert!(match_glob_path("crates/arks/src/lib.rs", r"crates\*\src\"));
    assert!(match_glob_path(".env.local", "**/.env*"));
    assert!(match_glob_path("apps/web/.env", "**/.env*"));
}
