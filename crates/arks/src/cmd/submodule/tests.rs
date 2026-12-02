use super::context::{cfg_remove_section, cfg_set, cfg_unset, resolve_relative_url};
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
