use super::parse_color;
use super::text::{Span, edit_section, encode_value, remove_ranges, spans};

#[test]
fn colors_match_git_shapes() {
    assert_eq!(parse_color("red").as_deref(), Some("\x1b[31m"));
    assert_eq!(parse_color("bold red ul").as_deref(), Some("\x1b[1;4;31m"));
    assert_eq!(
        parse_color("#ff0000 blue").as_deref(),
        Some("\x1b[38;2;255;0;0;44m")
    );
    assert_eq!(parse_color("bogus"), None);
}

#[test]
fn encode_quotes_like_git() {
    assert_eq!(encode_value(" lead"), "\" lead\"");
    assert_eq!(encode_value("a\\nb;c"), "\"a\\\\nb;c\"");
    assert_eq!(encode_value("plain"), "plain");
}

#[test]
fn unset_drops_emptied_section_only() {
    let text = "[a]\n\tk = 1\n[b]\n\tk = 2\n\n[c]\n";
    let sp = spans(text);
    let idx = sp
        .iter()
        .position(|s| matches!(s, Span::Entry { canon, .. } if canon == "a.k"))
        .unwrap();
    assert_eq!(remove_ranges(text, &sp, &[idx]), "[b]\n\tk = 2\n\n[c]\n");
    let idx = sp
        .iter()
        .position(|s| matches!(s, Span::Entry { canon, .. } if canon == "b.k"))
        .unwrap();
    assert_eq!(
        remove_ranges(text, &sp, &[idx]),
        "[a]\n\tk = 1\n[b]\n\n[c]\n"
    );
}

/// Measured with git 2.43.0 and 2.56.1.
#[test]
fn a_section_is_renamed_by_its_name_as_it_is_written() {
    let renamed = |header: &str, old: &str| {
        let text = format!("{header}\n\ty = 1\n");
        edit_section(&text, old, Some("n.m"))
    };
    let plain = Some("[n \"m\"]\n\ty = 1\n".to_string());
    for (header, old) in [
        ("[remote \"o\"]", "remote.o"),
        ("[remote   \"o\"]", "remote.o"),
        ("[remote.O]", "remote.O"),
        ("[AB]", "AB"),
    ] {
        assert_eq!(renamed(header, old), plain, "{header} {old}");
    }
    for (header, old) in [
        ("[REMOTE \"o\"]", "remote.o"),
        ("[remote \"O\"]", "remote.o"),
        ("[remote.O]", "remote.o"),
        ("[AB]", "ab"),
    ] {
        assert_eq!(renamed(header, old), None, "{header} {old}");
    }
    for (header, line) in [
        ("[remote \"o\"] ; c", "; c"),
        (" [remote \"o\"]x = 1", "x = 1"),
    ] {
        let text = format!("[n \"m\"]\n\t{line}\n\ty = 1\n");
        assert_eq!(renamed(header, "remote.o"), Some(text), "{header}");
    }
}
