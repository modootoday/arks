use super::context::{
    cfg_remove_section, cfg_set, cfg_unset, parse_submodule_section, quote_value,
    resolve_relative_url, section_name, unquote,
};
use super::lifecycle::relative_path;
use std::path::Path;

#[test]
fn relative_urls_resolve_against_base() {
    assert_eq!(resolve_relative_url("/a/b/super", "../lib"), "/a/b/lib");
    assert_eq!(
        resolve_relative_url("/a/b/super/", "./lib"),
        "/a/b/super/lib"
    );
    assert_eq!(resolve_relative_url("/a/b/super", "../../x"), "/a/x");
}

#[test]
fn config_set_and_unset_round_trip() {
    let t = cfg_set("", "submodule.lib", "path", "lib");
    let t = cfg_set(&t, "submodule.lib", "url", "../lib");
    assert_eq!(t, "[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib\n");
    let t = cfg_set(&t, "submodule.lib", "url", "../other");
    assert!(t.contains("url = ../other") && !t.contains("../lib\n"));
    let t = cfg_unset(&t, "submodule.lib", "url").expect("was set");
    assert_eq!(t, "[submodule \"lib\"]\n\tpath = lib\n");
    assert!(cfg_unset(&t, "submodule.lib", "branch").is_none());
    assert_eq!(cfg_remove_section(&t, "submodule.lib"), "");
}

#[test]
fn relative_paths_between_dirs() {
    assert_eq!(
        relative_path(Path::new("/r/.git/modules/lib"), Path::new("/r/lib")),
        "../../../lib"
    );
    assert_eq!(
        relative_path(Path::new("/r/lib"), Path::new("/r/.git/modules/lib")),
        "../.git/modules/lib"
    );
}

#[test]
fn windows_backslash_values_and_section_names_round_trip_through_config_parser() {
    let win_url = r"C:\Work\tester\repos\sub-src";
    let weird_url = r#"C:\Work\test #1\sub "quoted""#;
    let t = cfg_set("", r#"submodule.libs\sub"#, "path", "libs/sub");
    let t = cfg_set(&t, r#"submodule.libs\sub"#, "url", win_url);
    let t = cfg_set(&t, r#"submodule.libs\sub"#, "active", "true");
    let parsed = arks_config::parse_config_text(&t).expect("config must parse cleanly");
    let has_url = parsed
        .iter()
        .any(|e| e.key == r#"submodule.libs\sub.url"# && e.value.as_deref() == Some(win_url));
    assert!(has_url);

    let encoded = quote_value(weird_url);
    assert_eq!(unquote(&encoded), weird_url);
    let t2 = cfg_set("", "submodule.weird", "url", weird_url);
    let parsed2 = arks_config::parse_config_text(&t2).expect("quoted config must parse");
    assert_eq!(
        parsed2
            .iter()
            .find(|e| e.key == "submodule.weird.url")
            .and_then(|e| e.value.as_deref()),
        Some(weird_url)
    );
    assert_eq!(
        parse_submodule_section(&section_name(r#"submodule.libs\sub"#)).as_deref(),
        Some(r#"libs\sub"#)
    );
}
