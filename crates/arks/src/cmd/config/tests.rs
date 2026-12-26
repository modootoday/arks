use super::parse_color;
use super::text::{copy_section, edit_section, encode_value, replace_all, unset};
use super::types::parse_key;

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

/// Each text, and what is left of it without the values of `r.o.url`. Measured with git 2.43.0
/// and 2.56.1.
#[test]
fn a_section_goes_with_its_last_value() {
    let key = parse_key("r.o.url").unwrap();
    for (text, left) in [
        (
            "[x]\n\ty = 1\n\n[r \"o\"]\n\turl = u # c\n\n[z]\n",
            "[x]\n\ty = 1\n[z]\n",
        ),
        (
            "[x] y = 1\n\n  [r \"o\"] url = u\n\n  [z]\n",
            "[x] y = 1\n[z]\n",
        ),
        ("\n[r \"o\"]\n\turl = u\n\n[r \"o\"]\n\n\turl = v\n\n", ""),
        ("[x] y = 1 # c\n[r \"o\"]\n\turl = u\n", "[x] y = 1 # c\n"),
        ("[r \"o\"] url = u", ""),
        // A value that stays, on another line than the header.
        (
            "[r \"o\"] url = u\n\tfetch = a\n",
            "[r \"o\"]\n\tfetch = a\n",
        ),
        (
            "[r \"o\"] url = u\\\n b\n\tfetch = a\n",
            "[r \"o\"]\n\tfetch = a\n",
        ),
        ("[r \"o\"] fetch = a\n\turl = u\n", "[r \"o\"] fetch = a\n"),
        // A comment.
        ("# c\n[r \"o\"] url = u\n", "# c\n[r \"o\"]\n"),
        ("# c\n\n[r \"o\"]\n\turl = u\n", "# c\n\n[r \"o\"]\n"),
        ("[x] # c\n[r \"o\"]\n\turl = u\n", "[x] # c\n[r \"o\"]\n"),
        ("[r \"o\"] # c\n\turl = u\n[z]\n", "[r \"o\"] # c\n[z]\n"),
        ("[r \"o\"]\n\turl = u\n# c\n[z]\n", "[r \"o\"]\n# c\n[z]\n"),
    ] {
        assert_eq!(unset(text, &key, None).0, left, "{text}");
    }
}

/// Measured with git 2.43.0 and 2.56.1.
#[test]
fn a_new_value_stands_where_the_last_one_was() {
    let key = parse_key("r.o.url").unwrap();
    for (text, left) in [
        (
            "[r \"o\"] url = u\n\tx = 1\n\turl = v\n\ty = 1\n",
            "[r \"o\"]\n\tx = 1\n\turl = w\n\ty = 1\n",
        ),
        (
            "[r \"o\"]\n\turl = u\n\n[r \"o\"] url = v\n\n[z]\n",
            "[r \"o\"]\n\n[r \"o\"]\n\turl = w\n\n[z]\n",
        ),
        ("[r \"o\"] url = u ; c", "[r \"o\"]\n\turl = w\n"),
    ] {
        assert_eq!(replace_all(text, &key, "w", None), left, "{text}");
    }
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

/// Measured with git 2.43.0 and 2.56.1.
#[test]
fn a_copy_of_a_section_stands_behind_it() {
    let x = "[branch \"x\"]\n\tremote = o\n\t# in x\n\n";
    let y = x.replace("\"x\"", "\"n.New/A.b\"");
    let text = format!("# top\n{x}[a]\n\tb = c\n{x}");
    assert_eq!(
        copy_section(&text, "branch.x", "branch.n.New/A.b"),
        Some(format!("# top\n{x}{y}[a]\n\tb = c\n{x}{y}"))
    );
    assert_eq!(copy_section(&text, "branch.X", "branch.y"), None);
    let beside = "[branch \"x\"] remote = o\n\tmerge = m\n";
    assert_eq!(
        copy_section(beside, "branch.x", "branch.y"),
        Some(format!("{beside}[branch \"y\"]\n\tmerge = m\n"))
    );
}
