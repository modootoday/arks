//! Names that do not fit in a tar header, and what a zip says of a file.
//!
//! Cite: <https://git-scm.com/docs/git-archive> and
//! <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/pax.html> (extended headers). The
//! names of the headers were measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn arks(dir: &Path, args: &[&str]) -> Vec<u8> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    out.stdout
}

/// A commit with one file for every name, made without the files of a work tree.
fn repository(names: &[String]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    arks(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("f"), "0\n").unwrap();
    let blob = String::from_utf8(arks(dir.path(), &["hash-object", "-w", "f"])).unwrap();
    for name in names {
        let entry = format!("100644,{},{name}", blob.trim());
        arks(
            dir.path(),
            &["update-index", "--add", "--cacheinfo", &entry],
        );
    }
    arks(dir.path(), &["commit", "-qm", "1"]);
    dir
}

/// The headers of a tar: the type, the prefix and the name, and the content.
fn members(tar: &[u8]) -> Vec<(char, String, String, String)> {
    let text = |bytes: &[u8]| {
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        String::from_utf8(bytes[..end].to_vec()).unwrap()
    };
    let (mut at, mut found) = (0, Vec::new());
    while tar[at] != 0 {
        let head = &tar[at..at + 512];
        let size = usize::from_str_radix(text(&head[124..136]).trim(), 8).unwrap();
        let content = text(&tar[at + 512..at + 512 + size]);
        found.push((
            head[156] as char,
            text(&head[345..500]),
            text(&head[..100]),
            content,
        ));
        at += 512 + size.div_ceil(512) * 512;
    }
    found
}

#[test]
fn a_long_name_gets_an_extended_header() {
    let (fits, file) = ("d".repeat(100), "f".repeat(101));
    let split = format!("{}/{}", "e".repeat(150), "g".repeat(90));
    let dir = repository(&[fits.clone(), split.clone(), file.clone()]);
    let blob = "573541ac9702dd3969c9bc859d2b91ec1f7e6e56";
    let content = "0\n".to_string();
    let all = members(&arks(dir.path(), &["archive", "--format=tar", "HEAD"]));
    // Without the directory, whose name with its `/` does not fit either.
    let files = all.into_iter().filter(|m| !"g5".contains(m.0));
    let files: Vec<_> = files.filter(|m| !m.3.ends_with("e/\n")).collect();
    let (prefix, name) = split.split_once('/').unwrap();
    let record = format!("111 path={file}\n");
    assert_eq!(
        files,
        [
            ('0', String::new(), fits, content.clone()),
            ('0', prefix.into(), name.into(), content.clone()),
            ('x', String::new(), format!("{blob}.paxheader"), record),
            ('0', String::new(), format!("{blob}.data"), content),
        ]
    );
}

#[test]
fn a_zip_marks_a_name_that_is_not_ascii() {
    let dir = repository(&["a".to_string(), "\u{e9}".to_string()]);
    let zip = arks(dir.path(), &["archive", "--format=zip", "HEAD"]);
    let central = zip
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"PK\x01\x02");
    let flags: Vec<u16> = central
        .map(|(at, _)| u16::from_le_bytes([zip[at + 8], zip[at + 9]]) & 0x800)
        .collect();
    assert_eq!(flags, [0, 0x800]);
}

/// The prefix field has 155 bytes. git leaves the last one free.
#[test]
fn a_directory_of_155_letters_gets_an_extended_header() {
    for (length, extended) in [(153, false), (154, false), (155, true), (156, true)] {
        let name = format!("{}/{}", "d".repeat(length), "f".repeat(60));
        let dir = repository(std::slice::from_ref(&name));
        let all = members(&arks(dir.path(), &["archive", "--format=tar", "HEAD"]));
        // The last member is the file, the one before it can be its extended header.
        let (typeflag, _, _, content) = &all[all.len() - 2];
        let record = format!("{} path={name}\n", name.len() + 10);
        let found = *typeflag == 'x' && *content == record;
        assert_eq!(found, extended, "{length}");
        let prefix = if extended { "" } else { &name[..length] };
        assert_eq!(all.last().unwrap().1, prefix, "{length}");
    }
}
