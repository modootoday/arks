//! Gate G67 tests: pure Zero-FS / Zero-Net / Zero-Process WASM JSON entrypoints,
//! glob path matching, and clone-free trailer parsing with Markdown/HTML immunity.

use arks_lease::{
    CloneFreeTrailers, MAX_WASM_JSON_INPUT_BYTES, evaluate_lease_guard_json,
    evaluate_policy_gate_json, format_clone_free_trailers, is_valid_stable_change_id,
    is_valid_stack_id, match_glob_path, parse_clone_free_trailers, parse_clone_free_trailers_json,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[test]
fn evaluate_lease_guard_json_covers_success_neutral_failure_and_exact_keys() {
    let expected_keys: BTreeSet<&str> = [
        "conclusion",
        "overlapping_files",
        "hot_file_collisions",
        "recommended_merge_order",
        "concurrent_pr_count",
        "max_concurrent_prs_exceeded",
        "summary",
    ]
    .into_iter()
    .collect();

    // 1. Success: disjoint files on the same base branch; optional fields omitted.
    let success_req = json!({
        "target_pr": {
            "number": 101,
            "title": "feat: add alpha",
            "base": "main",
            "files": ["crates/core/src/alpha.rs"]
        },
        "open_prs": [
            {
                "number": 102,
                "title": "feat: add beta",
                "base": "main",
                "files": ["crates/core/src/beta.rs"]
            }
        ],
        "hot_files": ["Cargo.toml", "crates/**/Cargo.toml"]
    });
    let success_raw = evaluate_lease_guard_json(&success_req.to_string()).unwrap();
    let success_val: Value = serde_json::from_str(&success_raw).unwrap();
    let actual_keys: BTreeSet<&str> = success_val
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(actual_keys, expected_keys);
    assert_eq!(success_val["conclusion"], "success");
    assert_eq!(success_val["overlapping_files"], json!([]));
    assert_eq!(success_val["hot_file_collisions"], json!([]));
    assert_eq!(success_val["recommended_merge_order"], json!([101]));
    assert_eq!(success_val["concurrent_pr_count"], 2);
    assert_eq!(success_val["max_concurrent_prs_exceeded"], false);

    // 2. Neutral: overlap on non-hot file.
    let neutral_req = json!({
        "target_pr": {
            "number": 205,
            "title": "fix: shared helper",
            "base": "main",
            "files": ["crates/core/src/util.rs", "crates/core/src/extra.rs"]
        },
        "open_prs": [
            {
                "number": 201,
                "title": "fix: util tweak",
                "base": "main",
                "files": ["crates/core/src/util.rs"]
            }
        ],
        "hot_files": ["Cargo.toml"]
    });
    let neutral_raw = evaluate_lease_guard_json(&neutral_req.to_string()).unwrap();
    let neutral_val: Value = serde_json::from_str(&neutral_raw).unwrap();
    assert_eq!(neutral_val["conclusion"], "neutral");
    assert_eq!(neutral_val["hot_file_collisions"], json!([]));
    assert_eq!(
        neutral_val["overlapping_files"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        neutral_val["overlapping_files"][0]["path"],
        "crates/core/src/util.rs"
    );
    assert_eq!(
        neutral_val["overlapping_files"][0]["pr_numbers"],
        json!([201])
    );
    assert_eq!(neutral_val["overlapping_files"][0]["is_hot_file"], false);
    assert_eq!(neutral_val["recommended_merge_order"], json!([201, 205]));

    // 3. Failure: hot-file collision (default fail_on_hot_file_collision = true).
    let hot_req = json!({
        "target_pr": {
            "number": 302,
            "title": "chore: bump crate",
            "base": "main",
            "files": ["crates/arks-lease/Cargo.toml", "crates/arks-lease/src/a.rs"]
        },
        "open_prs": [
            {
                "number": 301,
                "title": "chore: adjust feature",
                "base": "main",
                "files": ["crates/arks-lease/Cargo.toml"]
            }
        ],
        "hot_files": ["crates/**/Cargo.toml"]
    });
    let hot_raw = evaluate_lease_guard_json(&hot_req.to_string()).unwrap();
    let hot_val: Value = serde_json::from_str(&hot_raw).unwrap();
    assert_eq!(hot_val["conclusion"], "failure");
    assert_eq!(
        hot_val["hot_file_collisions"],
        json!(["crates/arks-lease/Cargo.toml"])
    );
    assert_eq!(hot_val["overlapping_files"][0]["is_hot_file"], true);
    assert_eq!(hot_val["recommended_merge_order"], json!([301, 302]));

    // 4. Failure: max_concurrent_prs exceeded even with disjoint files.
    let cap_req = json!({
        "target_pr": {
            "number": 403,
            "title": "feat: third lane",
            "base": "main",
            "files": ["src/c.rs"]
        },
        "open_prs": [
            {
                "number": 401,
                "title": "feat: first lane",
                "base": "main",
                "files": ["src/a.rs"]
            },
            {
                "number": 402,
                "title": "feat: second lane",
                "base": "main",
                "files": ["src/b.rs"]
            },
            {
                "number": 404,
                "title": "feat: other branch",
                "base": "release",
                "files": ["src/d.rs"]
            }
        ],
        "hot_files": [],
        "max_concurrent_prs": 2
    });
    let cap_raw = evaluate_lease_guard_json(&cap_req.to_string()).unwrap();
    let cap_val: Value = serde_json::from_str(&cap_raw).unwrap();
    assert_eq!(cap_val["conclusion"], "failure");
    assert_eq!(cap_val["concurrent_pr_count"], 3);
    assert_eq!(cap_val["max_concurrent_prs_exceeded"], true);
    assert_eq!(cap_val["overlapping_files"], json!([]));
}

#[test]
fn evaluate_lease_guard_json_fails_closed_on_malformed_or_oversized_input() {
    assert!(evaluate_lease_guard_json("").is_err());
    assert!(evaluate_lease_guard_json("{not valid json").is_err());
    assert!(evaluate_lease_guard_json("{}").is_err());

    let oversized = " ".repeat(MAX_WASM_JSON_INPUT_BYTES + 1);
    let err = evaluate_lease_guard_json(&oversized).unwrap_err();
    assert!(err.contains("exceeds maximum allowed size"));
}

#[test]
fn evaluate_policy_gate_json_handles_defaults_custom_config_and_errors() {
    let req = json!({
        "input": {
            "pr_number": 77,
            "title": "feat(lease): add pure json entrypoint",
            "body": "Implements deterministic checks with receipt .spec/evidence/demo/receipt.json",
            "labels": ["port/main"],
            "files": ["crates/arks-lease/src/wasm_api.rs"]
        },
        "config": {
            "require_conventional_title": true,
            "max_changed_files": 5
        }
    });
    let raw = evaluate_policy_gate_json(&req.to_string()).unwrap();
    let val: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(val["conclusion"], "success");
    assert_eq!(val["violations"], json!([]));

    // Omitting `config` uses default PolicyGateConfig cleanly.
    let minimal_req = json!({
        "input": {
            "pr_number": 78,
            "title": "short",
            "body": "too short",
            "labels": [],
            "files": []
        }
    });
    let fail_raw = evaluate_policy_gate_json(&minimal_req.to_string()).unwrap();
    let fail_val: Value = serde_json::from_str(&fail_raw).unwrap();
    assert_eq!(fail_val["conclusion"], "failure");
    assert_eq!(fail_val["violations"][0]["code"], "SHORT_PR_BODY");

    assert!(evaluate_policy_gate_json("{bad").is_err());
    let oversized = "a".repeat(MAX_WASM_JSON_INPUT_BYTES + 1);
    assert!(evaluate_policy_gate_json(&oversized).is_err());
}

#[test]
fn match_glob_path_covers_exact_doublestar_single_star_dir_prefix_and_normalization() {
    assert!(match_glob_path("Cargo.toml", "Cargo.toml"));
    assert!(match_glob_path("./Cargo.toml", "Cargo.toml"));
    assert!(!match_glob_path("crates/Cargo.toml", "Cargo.toml"));

    assert!(match_glob_path("crates/Cargo.toml", "crates/**/Cargo.toml"));
    assert!(match_glob_path(
        "crates/arks-lease/Cargo.toml",
        "crates/**/Cargo.toml"
    ));
    assert!(match_glob_path(
        "crates/a/b/c/Cargo.toml",
        "crates/**/Cargo.toml"
    ));
    assert!(!match_glob_path("other/Cargo.toml", "crates/**/Cargo.toml"));

    assert!(match_glob_path("lib.rs", "*.rs"));
    assert!(!match_glob_path("src/lib.rs", "*.rs"));
    assert!(match_glob_path("src/lib.rs", "src/*.rs"));
    assert!(!match_glob_path("src/nested/lib.rs", "src/*.rs"));

    assert!(match_glob_path("docs/guide.md", "docs/"));
    assert!(match_glob_path("docs/nested/page.md", "docs/"));
    assert!(!match_glob_path("docs_extra/guide.md", "docs/"));

    assert!(match_glob_path("src/a.rs", "src/?.rs"));
    assert!(!match_glob_path("src/ab.rs", "src/?.rs"));

    // Windows backslash & leading `./` normalization.
    assert!(match_glob_path(
        r".\crates\arks-lease\Cargo.toml",
        "crates/**/Cargo.toml"
    ));
    assert!(match_glob_path(r"docs\nested\spec.md", r".\docs\"));

    // Empty inputs fail closed.
    assert!(!match_glob_path("", "*.rs"));
    assert!(!match_glob_path("src/lib.rs", ""));
}

#[test]
fn stable_change_id_and_stack_id_validators_enforce_strict_contracts() {
    // Valid `chg-[0-9a-f]{8,16}` (exact lowercase hex).
    assert!(is_valid_stable_change_id("chg-01234567"));
    assert!(is_valid_stable_change_id("chg-7f3a9c2e1b4d"));
    assert!(is_valid_stable_change_id("chg-0123456789abcdef"));

    // Valid `arks-chg-...` (4..=64 suffix chars in [A-Za-z0-9_-]).
    assert!(is_valid_stable_change_id("arks-chg-abcd"));
    assert!(is_valid_stable_change_id("arks-chg-Wave6_Lane-A_01"));
    let max_arks_id = format!("arks-chg-{}", "a".repeat(64));
    assert!(is_valid_stable_change_id(&max_arks_id));

    // Valid `I[0-9a-f]{8,64}` (exact lowercase hex).
    assert!(is_valid_stable_change_id("Ideadbeef"));
    assert!(is_valid_stable_change_id(
        "I0123456789abcdef0123456789abcdef01234567"
    ));
    let max_hex_id = format!("I{}", "f".repeat(64));
    assert!(is_valid_stable_change_id(&max_hex_id));

    // Valid legacy 26-char Crockford Base32 (uppercase and lowercase).
    assert!(is_valid_stable_change_id("01jb9x7m4p2q8r5t6v0w3y1z9c"));
    assert!(is_valid_stable_change_id("01JB9X7M4P2Q8R5T6V0W3Y1Z9C"));

    // Invalid stable change IDs.
    let invalid_change_ids = [
        "",
        "chg-",
        "chg-1234567",
        "chg-0123456789abcdef0",
        "chg-7F3A9C2E",
        "chg-zzzzzzzz",
        "CHG-7f3a9c2e",
        "chg-7f3a_9c2e",
        "chg-7f3a-9c2e",
        "arks-chg-",
        "arks-chg-ab",
        "arks-chg-abc",
        &format!("arks-chg-{}", "a".repeat(65)),
        "arks-chg-bad.char",
        "arks-chg-bad/char",
        "arks-chg-has space",
        " arks-chg-abcd",
        "arks-chg-abcd ",
        "arks-chg-abcd\n",
        "ARKS-CHG-abcd",
        "Ideadbee",
        "IDEADBEEF00",
        "IdeadbeefZ",
        &format!("I{}", "a".repeat(65)),
        "ideadbeef",
        // 26 chars containing excluded Crockford letters (i, l, o, u, I, L, O, U).
        "01jb9x7m4p2q8r5t6v0w3y1z9i",
        "01jb9x7m4p2q8r5t6v0w3y1z9l",
        "01jb9x7m4p2q8r5t6v0w3y1z9o",
        "01jb9x7m4p2q8r5t6v0w3y1z9u",
        "01JB9X7M4P2Q8R5T6V0W3Y1Z9I",
        "01JB9X7M4P2Q8R5T6V0W3Y1Z9L",
        "01JB9X7M4P2Q8R5T6V0W3Y1Z9O",
        "01JB9X7M4P2Q8R5T6V0W3Y1Z9U",
        // Wrong Crockford length (25 and 27).
        "01jb9x7m4p2q8r5t6v0w3y1z9",
        "01jb9x7m4p2q8r5t6v0w3y1z9cc",
    ];
    for bad in invalid_change_ids {
        assert!(
            !is_valid_stable_change_id(bad),
            "expected invalid stable change ID for {bad:?}"
        );
    }

    // Valid stack IDs (`[A-Za-z0-9][A-Za-z0-9._/-]{1,63}`).
    assert!(is_valid_stack_id("ab"));
    assert!(is_valid_stack_id("wave-6a/lane-a_v1.2"));
    assert!(is_valid_stack_id(&format!("s{}", "x".repeat(63))));

    // Invalid stack IDs.
    let invalid_stack_ids = [
        "",
        "a",
        &format!("s{}", "x".repeat(64)),
        "/leading/slash",
        "trailing/slash/",
        "bad..traversal",
        "nested/../escape",
        "double//slash",
        "-leading-dash",
        ".leading-dot",
        "_leading-underscore",
        "has space",
        "bad\tchar",
        "bad\x07ctrl",
        "bad:colon",
    ];
    for bad in invalid_stack_ids {
        assert!(
            !is_valid_stack_id(bad),
            "expected invalid stack ID for {bad:?}"
        );
    }
}

#[test]
fn parse_clone_free_trailers_extracts_all_formats_precedence_and_dedup() {
    let legacy_uid = "01jb9x7m4p2q8r5t6v0w3y1z9c";
    let body = format!(
        "feat(core): stacked parser update\n\n\
         Summary of changes without cloning the repository.\n\n\
         change-id: I0123456789abcdef\n\
         Arks-Change-Id: {legacy_uid}\n\
         ARKS-CHANGE-ID: arks-chg-wave6a_01\n\
         Change-Id: I0123456789abcdef\n\
         Arks-Stack: wave-6/stack-alpha\n\
         Arks-Stack-Parent: arks-chg-base_00\n\
         Arks-Stack-Position: 2/4\n"
    );

    let parsed = parse_clone_free_trailers(&body);
    assert_eq!(parsed.arks_change_id.as_deref(), Some("arks-chg-wave6a_01"));
    assert_eq!(parsed.change_id.as_deref(), Some("I0123456789abcdef"));
    assert_eq!(
        parsed.effective_change_id.as_deref(),
        Some("arks-chg-wave6a_01")
    );
    assert_eq!(parsed.arks_stack.as_deref(), Some("wave-6/stack-alpha"));
    assert_eq!(
        parsed.arks_stack_parent.as_deref(),
        Some("arks-chg-base_00")
    );
    assert_eq!(parsed.arks_stack_position, Some((2, 4)));
    assert_eq!(
        parsed.all_change_ids,
        vec![
            "I0123456789abcdef".to_string(),
            legacy_uid.to_string(),
            "arks-chg-wave6a_01".to_string(),
        ]
    );

    // Falls back to `change_id` when `arks_change_id` is absent.
    let gerrit_only = parse_clone_free_trailers("Commit body\n\nChange-Id: Ideadbeef\n");
    assert_eq!(gerrit_only.arks_change_id, None);
    assert_eq!(gerrit_only.change_id.as_deref(), Some("Ideadbeef"));
    assert_eq!(
        gerrit_only.effective_change_id.as_deref(),
        Some("Ideadbeef")
    );
    assert_eq!(gerrit_only.all_change_ids, vec!["Ideadbeef".to_string()]);

    // Legacy 26-char Crockford Base32 works directly in Arks-Change-Id.
    let legacy_only = parse_clone_free_trailers(&format!("Arks-Change-Id: {legacy_uid}\n"));
    assert_eq!(legacy_only.effective_change_id.as_deref(), Some(legacy_uid));

    // Canonical `chg-[0-9a-f]{8,16}` trailer round-trips across text, JSON, and formatting.
    let chg_id = "chg-7f3a9c2e1b4d";
    let chg_body = format!(
        "fix(lease): canonical change id\n\n\
         Arks-Change-Id: {chg_id}\n\
         Arks-Stack: wave-6/chg-stack\n\
         Arks-Stack-Parent: chg-01234567\n"
    );
    let chg_parsed = parse_clone_free_trailers(&chg_body);
    assert_eq!(chg_parsed.arks_change_id.as_deref(), Some(chg_id));
    assert_eq!(chg_parsed.effective_change_id.as_deref(), Some(chg_id));
    assert_eq!(
        chg_parsed.arks_stack_parent.as_deref(),
        Some("chg-01234567")
    );
    assert_eq!(chg_parsed.all_change_ids, vec![chg_id.to_string()]);
    let chg_json = parse_clone_free_trailers_json(&chg_body).unwrap();
    let chg_decoded: CloneFreeTrailers = serde_json::from_str(&chg_json).unwrap();
    assert_eq!(chg_decoded, chg_parsed);
    let chg_formatted =
        format_clone_free_trailers(Some(chg_id), Some("wave-6/chg-stack"), Some("chg-01234567"))
            .unwrap();
    assert_eq!(
        chg_formatted,
        "Arks-Change-Id: chg-7f3a9c2e1b4d\nArks-Stack: wave-6/chg-stack\nArks-Stack-Parent: chg-01234567"
    );

    // JSON entrypoint round-trips identically and enforces input size bound.
    let json_raw = parse_clone_free_trailers_json(&body).unwrap();
    let decoded: CloneFreeTrailers = serde_json::from_str(&json_raw).unwrap();
    assert_eq!(decoded, parsed);

    let oversized = "x".repeat(MAX_WASM_JSON_INPUT_BYTES + 1);
    assert!(parse_clone_free_trailers_json(&oversized).is_err());
}

#[test]
fn parse_clone_free_trailers_is_immune_to_fenced_blocks_quotes_html_comments_and_inline_code() {
    let false_positive_cases = [
        // 1. Triple backtick fence.
        "Example:\n```text\nArks-Change-Id: arks-chg-fake01\nChange-Id: Ideadbeef\nArks-Stack: fake-stack\n```\n",
        // 2. 4-backtick fence containing an inner 3-backtick line that must NOT close it.
        "Nested fence:\n````markdown\n```\nArks-Change-Id: arks-chg-fake02\n```\nChange-Id: I11111111\n````\n",
        // 3. Tilde fence.
        "Tilde example:\n~~~yaml\nArks-Change-Id: arks-chg-fake03\nArks-Stack: fake-tilde\n~~~\n",
        // 4. 4-tilde fence with inner 3-tilde line.
        "Nested tilde:\n~~~~\n~~~\nChange-Id: I22222222\n~~~~\n",
        // 5. Indented 3-space fence.
        "Indented fence:\n   ```txt\nArks-Change-Id: arks-chg-fake05\n   ```\n",
        // 6. Unclosed fence running to EOF.
        "Unclosed fence:\n```\nArks-Change-Id: arks-chg-fake06\nChange-Id: I33333333\nArks-Stack: fake-eof\n",
        // 7. 4-space indented code block.
        "Indented code:\n\n    Arks-Change-Id: arks-chg-fake07\n    Change-Id: I44444444\n    Arks-Stack: fake-indent\n",
        // 8. Tab-indented and mixed space+tab indented code lines.
        "Tab code:\n\tArks-Change-Id: arks-chg-fake08\n  \tChange-Id: I55555555\n",
        // 9. Blockquotes (including leading spaces and nested quotes).
        "> Arks-Change-Id: arks-chg-fake09\n> Change-Id: I66666666\n  > > Arks-Stack: fake-quote\n",
        // 10. Single-line and multi-line HTML comments.
        "<!-- Arks-Change-Id: arks-chg-fake10 -->\n<!--\nChange-Id: I77777777\nArks-Stack: fake-html\n-->\n",
        // 11. Unclosed HTML comment running to EOF.
        "<!-- hidden template\nArks-Change-Id: arks-chg-fake11\nChange-Id: I88888888\n",
        // 12. Inline backticks and backtick-wrapped values.
        "`Change-Id: Ideadbeef`\n`Arks-Change-Id: arks-chg-fake12`\nChange-Id: `Ideadbeef`\n```Change-Id: Ideadbeef```\n",
        // 13. Trailing commentary on trailer line.
        "Arks-Change-Id: arks-chg-fake13 (example only)\nChange-Id: Ideadbeef # trailing note\nArks-Stack: fake-stack extra\n",
        // 14. Invalid IDs and invalid stack positions.
        "Arks-Change-Id: arks-chg-ab\nChange-Id: IDEADBEEF00\nArks-Stack: bad..stack\nArks-Stack-Position: 0/3\nArks-Stack-Position: 4/3\n",
        // 15. Closing fence with trailing non-whitespace text must NOT close the fence.
        "```text\n``` end\nArks-Change-Id: chg-deadbeef\n```\n",
        // 16. 5-backtick fence containing a 4-backtick line.
        "`````\n````\nArks-Change-Id: chg-deadbeef\n`````\n",
        // 17. Tilde fence with backticks in info string (valid fence per CommonMark §4.5).
        "~~~rust `inline`\nArks-Change-Id: chg-deadbeef\n~~~\n",
        // 18. Multi-comment line leaving the second HTML comment open.
        "<!-- a --><!-- b\nArks-Change-Id: chg-deadbeef\n",
        // 19. CRLF fenced block.
        "```text\r\nArks-Change-Id: chg-deadbeef\r\n```\r\n",
    ];

    for (idx, sample) in false_positive_cases.iter().enumerate() {
        let parsed = parse_clone_free_trailers(sample);
        assert_eq!(
            parsed,
            CloneFreeTrailers::default(),
            "case #{idx} produced a false positive: {parsed:?} for input:\n{sample}"
        );
    }
}

#[test]
fn parse_clone_free_trailers_extracts_real_trailers_surrounding_ignored_blocks() {
    let mixed = "\
Title: mixed markdown document

Note: literal `<!--` inside inline code must not swallow later trailers.

```html
<!-- unclosed html comment inside a code fence must not leak out
Arks-Change-Id: arks-chg-ignored_in_fence
```

<!--
```
unclosed fence inside html comment must not leak out
Change-Id: I99999999
-->

> Change-Id: I88888888

    Arks-Stack: ignored-indented-stack

   Arks-Change-Id: arks-chg-real_001   
Arks-Stack: wave-6/real-stack
Arks-Stack-Parent: main
Arks-Stack-Position: 1/3
";

    let parsed = parse_clone_free_trailers(mixed);
    assert_eq!(parsed.arks_change_id.as_deref(), Some("arks-chg-real_001"));
    assert_eq!(parsed.change_id, None);
    assert_eq!(
        parsed.effective_change_id.as_deref(),
        Some("arks-chg-real_001")
    );
    assert_eq!(parsed.arks_stack.as_deref(), Some("wave-6/real-stack"));
    assert_eq!(parsed.arks_stack_parent.as_deref(), Some("main"));
    assert_eq!(parsed.arks_stack_position, Some((1, 3)));
    assert_eq!(parsed.all_change_ids, vec!["arks-chg-real_001".to_string()]);

    // Backtick line whose info string contains a backtick is NOT an opening fence (CommonMark §4.5).
    let non_fence = parse_clone_free_trailers("```foo`bar\nArks-Change-Id: chg-7f3a9c2e1b4d\n");
    assert_eq!(
        non_fence.effective_change_id.as_deref(),
        Some("chg-7f3a9c2e1b4d")
    );

    // Degenerate self-closing HTML comments (`<!-->` / `<!--->`) must not swallow following trailers.
    let degen_html = parse_clone_free_trailers("<!-->\n<!--->\nArks-Change-Id: chg-7f3a9c2e1b4d\n");
    assert_eq!(
        degen_html.effective_change_id.as_deref(),
        Some("chg-7f3a9c2e1b4d")
    );

    // CRLF trailer lines strip `\r` cleanly.
    let crlf_trailer =
        parse_clone_free_trailers("Commit summary\r\n\r\nArks-Change-Id: chg-7f3a9c2e1b4d\r\n");
    assert_eq!(
        crlf_trailer.effective_change_id.as_deref(),
        Some("chg-7f3a9c2e1b4d")
    );
}

#[test]
fn format_clone_free_trailers_validates_and_roundtrips() {
    let formatted = format_clone_free_trailers(
        Some("arks-chg-roundtrip1"),
        Some("wave-6/lane-a"),
        Some("arks-chg-parent01"),
    )
    .unwrap();
    assert_eq!(
        formatted,
        "Arks-Change-Id: arks-chg-roundtrip1\nArks-Stack: wave-6/lane-a\nArks-Stack-Parent: arks-chg-parent01"
    );

    let reparsed = parse_clone_free_trailers(&formatted);
    assert_eq!(
        reparsed.effective_change_id.as_deref(),
        Some("arks-chg-roundtrip1")
    );
    assert_eq!(reparsed.arks_stack.as_deref(), Some("wave-6/lane-a"));
    assert_eq!(
        reparsed.arks_stack_parent.as_deref(),
        Some("arks-chg-parent01")
    );

    assert_eq!(format_clone_free_trailers(None, None, None).unwrap(), "");

    // Invalid inputs fail closed.
    assert!(format_clone_free_trailers(Some("arks-chg-ab"), None, None).is_err());
    assert!(format_clone_free_trailers(Some("IDEADBEEF00"), None, None).is_err());
    assert!(format_clone_free_trailers(None, Some("bad..stack"), None).is_err());
    assert!(format_clone_free_trailers(None, None, Some("../escape")).is_err());
}

#[test]
fn match_glob_path_fails_closed_on_root_dot_empty_and_unifies_semantics() {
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

    // Leading `/`, `./`, `\` and redundant `/` / `.` segments normalize consistently.
    assert!(match_glob_path("/Cargo.toml", "Cargo.toml"));
    assert!(match_glob_path("Cargo.toml", "/Cargo.toml"));
    assert!(match_glob_path("///./src/./lib.rs", "/src/*.rs"));
    assert!(match_glob_path("src//lib.rs", "src/lib.rs"));
    assert!(match_glob_path("docs/guide.md", "/docs/"));
    assert!(match_glob_path("/docs/guide.md", "docs"));

    // Bare directory prefixes match subtrees identically to `arks-revset`.
    assert!(match_glob_path("docs/guide.md", "docs"));
    assert!(match_glob_path("docs/sub/page.md", "docs"));
    assert!(!match_glob_path("docs_extra/guide.md", "docs"));

    // Glob directory prefixes with trailing `/` or `\`.
    assert!(match_glob_path("crates/arks/src/lib.rs", "crates/*/src/"));
    assert!(match_glob_path(
        "crates/arks/src/nested/mod.rs",
        "crates/*/src/"
    ));
    assert!(!match_glob_path("crates/arks/tests/t.rs", "crates/*/src/"));
    assert!(match_glob_path("crates/arks/src/lib.rs", r"crates\*\src\"));

    // Inline `**` and UTF-8 `?` match identically to `arks-revset`.
    assert!(match_glob_path("src/a/b/c.rs", "src/**.rs"));
    assert!(match_glob_path("src/a/b.rs", "**/src/**.rs"));
    assert!(match_glob_path("pkg/src/a/b.rs", "**/src/**.rs"));
    assert!(!match_glob_path("xsrc/a/b.rs", "**/src/**.rs"));
    assert!(match_glob_path("src/caf\u{00e9}.rs", "src/caf?.rs"));
    assert!(!match_glob_path("src/caf/a.rs", "src/caf?.rs"));
}

#[test]
fn evaluate_lease_guard_normalizes_dot_slash_leading_slash_and_backslashes() {
    let req = json!({
        "target_pr": {
            "number": 602,
            "title": "fix(lease): normalize paths",
            "base": "main",
            "files": [
                "./crates\\arks-lease\\Cargo.toml",
                "/src/util.rs",
                "///src/./extra.rs",
                "/"
            ]
        },
        "open_prs": [
            {
                "number": 601,
                "title": "chore: touch crate manifest",
                "base": "main",
                "files": [
                    "crates/arks-lease/Cargo.toml",
                    ".\\src\\util.rs",
                    "/"
                ]
            }
        ],
        "hot_files": ["crates/**/Cargo.toml"]
    });

    let raw = evaluate_lease_guard_json(&req.to_string()).unwrap();
    let val: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(val["conclusion"], "failure");
    assert_eq!(
        val["hot_file_collisions"],
        json!(["crates/arks-lease/Cargo.toml"])
    );
    let overlaps = val["overlapping_files"].as_array().unwrap();
    assert_eq!(overlaps.len(), 2);
    assert_eq!(overlaps[0]["path"], "crates/arks-lease/Cargo.toml");
    assert_eq!(overlaps[0]["pr_numbers"], json!([601]));
    assert_eq!(overlaps[0]["is_hot_file"], true);
    assert_eq!(overlaps[1]["path"], "src/util.rs");
    assert_eq!(overlaps[1]["pr_numbers"], json!([601]));
    assert_eq!(overlaps[1]["is_hot_file"], false);
    assert_eq!(val["recommended_merge_order"], json!([601, 602]));

    // Non-hot normalized overlap yields clean path and neutral conclusion.
    let neutral_req = json!({
        "target_pr": {
            "number": 610,
            "title": "refactor: shared helper",
            "base": "main",
            "files": ["./src/shared.rs"]
        },
        "open_prs": [
            {
                "number": 609,
                "title": "fix: shared helper edge case",
                "base": "main",
                "files": ["/src\\shared.rs"]
            }
        ],
        "hot_files": ["Cargo.toml"]
    });
    let neutral_raw = evaluate_lease_guard_json(&neutral_req.to_string()).unwrap();
    let neutral_val: Value = serde_json::from_str(&neutral_raw).unwrap();
    assert_eq!(neutral_val["conclusion"], "neutral");
    assert_eq!(neutral_val["hot_file_collisions"], json!([]));
    assert_eq!(
        neutral_val["overlapping_files"].as_array().unwrap().len(),
        1
    );
    assert_eq!(neutral_val["overlapping_files"][0]["path"], "src/shared.rs");
    assert_eq!(
        neutral_val["overlapping_files"][0]["pr_numbers"],
        json!([609])
    );
}
