use super::parse_color;
use super::writer::{Span, encode_value, remove_ranges, spans};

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
