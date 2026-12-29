//! What `add` stores for a file with the attribute `ident`: `$Id$` for every keyword with a text.
//! Compared with git.
//! Cite: <https://git-scm.com/docs/gitattributes> (`ident`).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const ATTRIBUTES: [&str; 4] = [
    "* ident\n",
    "* -ident\n",
    "* ident text\n",
    "* ident text eol=crlf\n",
];

fn run(program: &str, dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    out.stdout
}

fn contents() -> Vec<Vec<u8>> {
    let name = "0123456789".repeat(4);
    let mut contents: Vec<Vec<u8>> = [
        "a $Id$ b\n",
        "a $Id: x $ b\n",
        "$Id: x $ and $Id: y z $\n",
        "a $Id: x b\n",
        "a $Id: x\nb $ c\n",
        "a $Id:$ b\n",
        "a $Id: $ b\n",
        "a $Id: x\n$ b\n",
        "a $Id: x\r$ b\n",
        "a $Id: x $\r\nb\r\n",
        "\0a $Id: x $ b\n",
        "a $Id x$ b\n",
        "$Id: a$Id: b $\n",
        "a $id: x $\n",
        "$Idx: y $\n",
        "$Id: x $",
        "$Id: x",
        "$Id: x\n$Id: y $\n",
        "$Id: f,v 1.2 2020/01/01 a Exp $\n",
    ]
    .iter()
    .map(|text| text.as_bytes().to_vec())
    .collect();
    contents.push(format!("a $Id: {name} $ b\n").into_bytes());
    contents.push(format!("a $Id:{name}$ b\n").into_bytes());
    contents.push(format!("a $Id: x $ b\n{}\0\n", "x".repeat(9000)).into_bytes());
    contents.push(b"a $Id: \xff $ b\n".to_vec());
    contents.push(format!("$Id: {} $\n", "q".repeat(5000)).into_bytes());
    contents
}

#[test]
fn add_stores_the_keyword_without_its_text() {
    for attributes in ATTRIBUTES {
        let stored = ["git", ARKS].map(|program| {
            let dir = TempDir::new().unwrap();
            run("git", dir.path(), &["init", "-q"]);
            fs::write(dir.path().join(".gitattributes"), attributes).unwrap();
            let mut blobs = Vec::new();
            for (n, content) in contents().iter().enumerate() {
                let name = format!("f{n}");
                fs::write(dir.path().join(&name), content).unwrap();
                run(program, dir.path(), &["add", &name]);
                blobs.push(run(
                    "git",
                    dir.path(),
                    &["cat-file", "blob", &format!(":{name}")],
                ));
            }
            blobs
        });
        for (n, content) in contents().iter().enumerate() {
            let content = String::from_utf8_lossy(&content[..content.len().min(60)]);
            assert_eq!(stored[1][n], stored[0][n], "{attributes:?} {content:?}");
        }
    }
}
