//! Every expected value was measured with stock git 2.43.0 and 2.56.1 (`git rm -n`,
//! `git ls-files`). Where the two differ, 2.56.1 counts.

use super::*;

const NONE: Settings = Settings {
    literal: false,
    glob: false,
    noglob: false,
    icase: false,
};
const LITERAL: Settings = Settings {
    literal: true,
    ..NONE
};
const GLOB: Settings = Settings { glob: true, ..NONE };
const NOGLOB: Settings = Settings {
    noglob: true,
    ..NONE
};
const ICASE: Settings = Settings {
    icase: true,
    ..NONE
};

fn spec(cwd: &str, settings: Settings, args: &[&str]) -> Result<Pathspec, String> {
    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
    let place = Place {
        everything: Everything::Directory,
        cwd,
        top: "/top",
        below_top: &|p| match p.strip_prefix("/top")? {
            "" => Some(String::new()),
            rest => rest.strip_prefix('/').map(str::to_string),
        },
    };
    Pathspec::parse(&args, &place, &settings).map_err(|e| e.to_string())
}

/// `*.txt` has `text` and `kind=a,b`, `d/f` has `-text`.
fn attributes(path: &str) -> BTreeMap<String, AttrValue> {
    let mut out = BTreeMap::new();
    if path.ends_with(".txt") {
        out.insert("text".to_string(), AttrValue::Set);
        out.insert("kind".to_string(), AttrValue::Value("a,b".to_string()));
    } else if path == "d/f" {
        out.insert("text".to_string(), AttrValue::Unset);
    }
    out
}

/// The selected paths of `paths`, a list with spaces; `m` is a submodule.
fn select(cwd: &str, settings: Settings, args: &[&str], paths: &str) -> String {
    let spec = match spec(cwd, settings, args) {
        Ok(spec) => spec,
        Err(e) => return e,
    };
    let mut selection = spec.selection();
    let kind = |p: &str| {
        if p == "m" {
            Kind::Submodule
        } else {
            Kind::File
        }
    };
    let taken: Vec<&str> = paths
        .split(' ')
        .filter(|p| selection.take(p, kind(p), &attributes))
        .collect();
    taken.join(" ")
}

const FILES: &str = ".gitattributes F a.txt d/a.txt d/e/a.txt d/f dx/f f m";

fn check(cwd: &str, settings: Settings, paths: &str, cases: &[(&str, &str)]) {
    for (args, want) in cases {
        let list: Vec<&str> = args.split(' ').collect();
        let got = select(cwd, settings, &list, paths);
        assert_eq!(&got, want, "in '{cwd}' with {settings:?}: {args}");
    }
}

#[test]
fn names_and_directories() {
    check(
        "",
        NONE,
        FILES,
        &[
            ("f", "f"),
            ("d", "d/a.txt d/e/a.txt d/f"),
            ("d/", "d/a.txt d/e/a.txt d/f"),
            ("d//e/.", "d/e/a.txt"),
            ("d/../f", "f"),
            ("nodir/..", FILES),
            ("f/", ""),
            ("f/.", ""),
            ("m", "m"),
            ("m/", "m"),
            ("m/x", ""),
            (".", FILES),
            ("/top/d/f", "d/f"),
            ("/top", FILES),
        ],
    );
    check(
        "d",
        NONE,
        FILES,
        &[
            ("f", "d/f"),
            (".", "d/a.txt d/e/a.txt d/f"),
            ("../f", "f"),
            ("..", FILES),
            ("*.txt", "d/a.txt d/e/a.txt"),
            ("/top/f", "f"),
        ],
    );
}

#[test]
fn wildcards_match_the_whole_path() {
    check(
        "",
        NONE,
        FILES,
        &[
            // The case that emptied a work tree: a pattern for directories only.
            ("*/", ""),
            ("d/*/", ""),
            ("m*/", ""),
            ("*.txt", "a.txt d/a.txt d/e/a.txt"),
            ("d?", ""),
            ("d?f", "d/f"),
            ("d?/f", "dx/f"),
            ("d[/]f", "d/f"),
            ("*f", "d/f dx/f f"),
            ("m*", "m"),
            ("*a*b*c*d*e*f*g*h*i*j*", ""),
        ],
    );
}

#[test]
fn brackets_and_backslashes() {
    let paths = "a-c a[ aXc a\\b a]c abc";
    check(
        "",
        NONE,
        paths,
        &[
            ("a[]]c", "a]c"),
            ("a[]-]c", "a-c a]c"),
            ("a[b-]c", "a-c abc"),
            ("a[!b]c", "a-c aXc a]c"),
            ("a[^b]c", "a-c aXc a]c"),
            ("a[\\]]c", "a]c"),
            ("a[\\a-c]c", "abc"),
            ("a[b-a]c", "abc"),
            ("a[c-b]c", ""),
            ("a\\bc", "abc"),
            ("a\\\\b", "a\\b"),
            ("a\\b", "a\\b"),
            ("ab\\", ""),
            ("a[b", ""),
            ("a[", "a["),
            ("a[[:alpha:]]c", "aXc abc"),
            ("a[[:upper:]b]c", "aXc abc"),
            ("a[[:nope:]]c", ""),
            ("a[[:alpha:]c", ""),
        ],
    );
    // Without `:]` it is a set of characters.
    check(
        "",
        NONE,
        "a[:x ax",
        &[("a[[:x]*", "a[:x ax"), ("a[[:]:x", "a[:x")],
    );
    // One byte, not one letter.
    check("", NONE, "é", &[("?", ""), ("??", "é"), ("[é]", "")]);
}

#[test]
fn glob_magic_stops_at_a_slash() {
    check(
        "",
        NONE,
        FILES,
        &[
            (":(glob)*.txt", "a.txt"),
            (":(glob)**/*.txt", "a.txt d/a.txt d/e/a.txt"),
            (":(glob)**/a.txt", "a.txt d/a.txt d/e/a.txt"),
            (":(glob)d/**/a.txt", "d/a.txt d/e/a.txt"),
            (":(glob)d/***/a.txt", "d/a.txt d/e/a.txt"),
            (":(glob)d/**", "d/a.txt d/e/a.txt d/f"),
            (":(glob)d/*", "d/a.txt d/f"),
            (":(glob)d/**a.txt", "d/a.txt"),
            (":(glob)d?f", ""),
            (":(glob)d[/]f", ""),
            (":(glob)d", "d/a.txt d/e/a.txt d/f"),
            (":(glob)**/", ""),
        ],
    );
    check(
        "",
        GLOB,
        FILES,
        &[("*.txt", "a.txt"), (":(literal)*.txt", "")],
    );
}

#[test]
fn literal_and_noglob() {
    let paths = "*.txt :!f a.txt f";
    check(
        "",
        LITERAL,
        paths,
        &[
            ("*.txt", "*.txt"),
            (":!f", ":!f"),
            ("./f", "f"),
            (".", paths),
        ],
    );
    check(
        "",
        NOGLOB,
        paths,
        &[
            ("*.txt", "*.txt"),
            (":(glob)*.t?t", "*.txt a.txt"),
            (":!f", "*.txt :!f a.txt"),
        ],
    );
    check("", NONE, paths, &[(":(literal)*.txt", "*.txt")]);
}

#[test]
fn the_current_directory_is_compared_as_it_is() {
    let paths = "UP/LO/f UP/lo/f up/LO/f up/lo/f";
    check(
        "up/lo",
        NONE,
        paths,
        &[
            (":(icase)F", "up/lo/f"),
            (":(icase)*F", "up/lo/f"),
            (":(icase)../LO/*", "up/LO/f up/lo/f"),
            (":(icase)../../UP/lo/*", paths),
            (":(icase)/top/up/lo/*", paths),
        ],
    );
    check(
        "a*b",
        NONE,
        "a*b/f aXb/f",
        &[("*f", "a*b/f"), ("../a*b/*f", "a*b/f aXb/f")],
    );
}

#[test]
fn icase_in_wildcards() {
    check(
        "",
        ICASE,
        "aB ab",
        &[
            ("A*", "aB ab"),
            ("[A]b", ""),
            ("[a]B", "aB ab"),
            ("[A-B]B", "aB ab"),
            ("[[:upper:]]b", "aB ab"),
            ("a[!B]", "aB ab"),
            ("a[!b]", ""),
            ("A\\B", ""),
            ("A\\b", "aB ab"),
        ],
    );
    check("", ICASE, "É é", &[("é", "é")]);
}

#[test]
fn signs_after_the_colon() {
    check(
        "d",
        NONE,
        FILES,
        &[
            (":/f", "f"),
            (":(top)f", "f"),
            (":/:f", "f"),
            (":/", FILES),
            (":/.", ""),
            (":(top)d//f", ""),
            (":", "d/a.txt d/e/a.txt d/f"),
            ("f :", "d/a.txt d/e/a.txt d/f"),
            (":f", "d/f"),
            (":*.txt", "d/a.txt d/e/a.txt"),
            (":()f", "d/f"),
            (":(,top,)f", "f"),
        ],
    );
}

#[test]
fn exclusions() {
    check(
        "",
        NONE,
        FILES,
        &[
            ("d :!d/e", "d/a.txt d/f"),
            (":^d/e d", "d/a.txt d/f"),
            ("d :(exclude)*.txt", "d/f"),
            ("d :!d", ""),
            ("m/ :!m", ""),
            (":!d :!*f :!.git* :!m", "F a.txt"),
            (":!", ""),
            // A name after `top` is taken as it is, so these exclude nothing.
            (". :(top,exclude)./d", FILES),
            (". :(top,exclude)d//f", FILES),
        ],
    );
    // Only exclusions: from what is in the current directory.
    check(
        "d",
        NONE,
        FILES,
        &[
            (":!f", "d/a.txt d/e/a.txt"),
            (":/!f", "d/a.txt d/e/a.txt d/f"),
        ],
    );
}

#[test]
fn attribute_requirements() {
    check(
        "",
        NONE,
        FILES,
        &[
            (":(attr:text)", "a.txt d/a.txt d/e/a.txt"),
            (":(attr:-text)d", "d/f"),
            (":(attr:!text)*f", "dx/f f"),
            (":(attr:kind=a\\,b)d", "d/a.txt d/e/a.txt"),
            (":(attr:kind=a)", ""),
            (":(attr:kind)", ""),
            (":(attr)f", "f"),
            ("d :(exclude,attr:text)", "d/f"),
        ],
    );
    assert_eq!(
        select("", NONE, &[":(attr:text kind=a\\,b)d/a.txt"], FILES),
        "d/a.txt"
    );
}

#[test]
fn a_name_ends_the_search_of_an_argument_without_wildcards() {
    let paths = "s!r s*r sar sbr";
    check(
        "",
        NONE,
        paths,
        &[
            // As git 2.56.1. Git 2.43.0 stops at the file `s*r` in the first and in the
            // last two, for an exclusion too.
            ("s*r", paths),
            (":(literal)s*r", "s*r"),
            ("s*r :(exclude,literal)s*r", "s!r sar sbr"),
            (". :!s*r", ""),
        ],
    );
    let cases = [
        ("f", "F"),
        ("F", "F"),
        ("[f]", "F f"),
        ("f*", "F f"),
        // The name counts also where an exclusion takes it away.
        ("f :(exclude)F", ""),
        (". :!f", "f g"),
        (". :!f*", "g"),
    ];
    check("", ICASE, "F f g", &cases);
}

#[test]
fn prefix_magic() {
    let paths = "UP/f up/f";
    check(
        "",
        NONE,
        paths,
        &[
            (":(prefix:0)up/f", "up/f"),
            (":(prefix:3)up/*", "up/f"),
            (":(icase,prefix:3)up/F", "up/f"),
            (":(prefix:0)./up/f", ""),
        ],
    );
}

#[test]
fn what_each_argument_found() {
    let spec = spec("", NONE, &["d", "d?f", "nope", ":!d/a.txt", "q*", "q*/*"]).unwrap();
    let mut selection = spec.selection();
    let paths = "d/a.txt d/f q*/z qa";
    let taken = paths
        .split(' ')
        .filter(|p| selection.take(p, Kind::File, &attributes));
    assert_eq!(taken.collect::<Vec<_>>(), ["d/f", "q*/z", "qa"]);
    let outcomes: Vec<_> = selection.outcomes().collect();
    let want = [
        ("d", Some(Found::Below)),
        ("d?f", Some(Found::Wildcard)),
        ("nope", None),
        ("q*", Some(Found::Wildcard)),
        ("q*/*", Some(Found::Wildcard)),
    ];
    assert_eq!(outcomes, want);
}

#[test]
fn an_exclusion_is_named_only_when_nothing_is_found() {
    let named = |args: &[&str]| {
        let spec = spec("", NONE, args).unwrap();
        let mut selection = spec.selection();
        for path in FILES.split(' ') {
            selection.take(path, Kind::File, &attributes);
        }
        let nothing = selection
            .outcomes()
            .filter(|(_, o)| o.is_none())
            .map(|(arg, _)| arg.to_string());
        nothing.collect::<Vec<_>>()
    };
    assert_eq!(named(&["f", ":!nope"]), [""; 0]);
    assert_eq!(named(&["f", ":!nope", "nope"]), ["nope"]);
    assert_eq!(named(&[":!f", "nope"]), [":!f", "nope"]);
}

/// Only without regard to case can an argument be both.
#[test]
fn a_name_counts_more_than_a_directory() {
    let spec = spec("", ICASE, &["ab"]).unwrap();
    let mut selection = spec.selection();
    assert!(selection.take("aB/f", Kind::File, &attributes));
    assert!(selection.take("ab", Kind::File, &attributes));
    assert_eq!(selection.outcomes().next(), Some(("ab", Some(Found::Name))));
}

#[test]
fn refusals() {
    let cases = [
        ("../f", "../f: '../f' is outside repository at '/top'"),
        (
            ":(icase)/x",
            ":(icase)/x: '/x' is outside repository at '/top'",
        ),
        (":(foo)f", "Invalid pathspec magic 'foo' in ':(foo)f'"),
        (":(TOP)f", "Invalid pathspec magic 'TOP' in ':(TOP)f'"),
        (
            ":(top",
            "Missing ')' at the end of pathspec magic in ':(top'",
        ),
        (":%f", "Unimplemented pathspec magic '%' in ':%f'"),
        (
            ":(literal,glob)f",
            ":(literal,glob)f: 'literal' and 'glob' are incompatible",
        ),
        (":(attr:)f", "attr spec must not be empty"),
        (
            ":(attr:a,attr:b)f",
            "Only one 'attr:' specification is allowed.",
        ),
        (
            ":(attr:a,b)f",
            "Invalid pathspec magic 'b' in ':(attr:a,b)f'",
        ),
        (":(attr:-a=b)f", "invalid attribute name a=b"),
        (":(attr:a=b=c)f", "cannot use '=' for value matching"),
        (
            ":(prefix:x)f",
            "invalid parameter for pathspec magic 'prefix'",
        ),
        (
            "",
            "empty string is not a valid pathspec. please use . instead if you meant to match all paths",
        ),
    ];
    for (arg, want) in cases {
        assert_eq!(select("", NONE, &["f", arg], FILES), want);
    }
    let both = Settings {
        glob: true,
        ..NOGLOB
    };
    assert_eq!(
        select("", both, &["f"], FILES),
        "global 'glob' and 'noglob' pathspec settings are incompatible"
    );
    let literal = Settings {
        icase: true,
        ..LITERAL
    };
    assert_eq!(
        select("", literal, &["f"], FILES),
        "global 'literal' pathspec setting is incompatible with all other global pathspec settings"
    );
}
