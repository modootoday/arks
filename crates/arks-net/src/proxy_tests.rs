use super::*;

const URL: &str = "http://h.example/r.git";
const SECURE: &str = "https://h.example/r.git";

fn chosen(url: &str, cfg: &[(&str, &str)], env: &[(&str, &str)]) -> Option<String> {
    let mut set = ConfigSet::new();
    for (key, value) in cfg {
        set.push((*key).into(), Some((*value).into()), ConfigScope::Local);
    }
    let var = |key: &str| {
        let found = env.iter().find(|(k, _)| *k == key);
        found.map(|(_, v)| (*v).to_string())
    };
    let proxy = choose(&set, Some("o"), url, &var).expect("a proxy that can be read");
    proxy.map(|p| p.address())
}

#[test]
fn the_first_setting_that_is_there_decides() {
    let (a, b) = ("http://a:1", "http://b:2");
    for (url, cfg, env, want) in [
        (URL, vec![], vec![], None),
        (
            URL,
            vec![("remote.o.proxy", a), ("http.proxy", b)],
            vec![],
            Some(a),
        ),
        (
            URL,
            vec![("remote.p.proxy", b), ("http.proxy", a)],
            vec![],
            Some(a),
        ),
        (
            URL,
            vec![("remote.o.proxy", ""), ("http.proxy", b)],
            vec![("http_proxy", b)],
            None,
        ),
        (
            URL,
            vec![("http.proxy", a)],
            vec![("http_proxy", b)],
            Some(a),
        ),
        (URL, vec![("http.proxy", "")], vec![("http_proxy", b)], None),
        (
            URL,
            vec![],
            vec![("http_proxy", a), ("all_proxy", b)],
            Some(a),
        ),
        (
            URL,
            vec![],
            vec![("http_proxy", ""), ("all_proxy", b)],
            None,
        ),
        (URL, vec![], vec![("HTTP_PROXY", b)], None),
        (URL, vec![], vec![("https_proxy", b)], None),
        (URL, vec![], vec![("ALL_PROXY", a)], Some(a)),
        (
            SECURE,
            vec![],
            vec![("https_proxy", a), ("HTTPS_PROXY", b)],
            Some(a),
        ),
        (
            SECURE,
            vec![],
            vec![("HTTPS_PROXY", a), ("all_proxy", b)],
            Some(a),
        ),
        (SECURE, vec![], vec![("http_proxy", b)], None),
        (
            SECURE,
            vec![("remote.o.proxy", a)],
            vec![("https_proxy", b)],
            Some(a),
        ),
    ] {
        assert_eq!(
            chosen(url, &cfg, &env).as_deref(),
            want,
            "{url} {cfg:?} {env:?}"
        );
    }
}

#[test]
fn no_proxy_names_hosts_domains_and_ranges() {
    for (list, host, want) in [
        ("h.example", "h.example", true),
        ("H.EXAMPLE", "h.example", true),
        ("example", "h.example", true),
        (".h.example", "h.example", true),
        ("h.example.", "h.example", true),
        ("g.example, h.example", "h.example", true),
        ("g.example h.example", "h.example", true),
        ("*", "h.example", true),
        ("xample", "h.example", false),
        ("*.example", "h.example", false),
        ("ample,*", "h.example", false),
        ("h.example:80", "h.example", false),
        ("", "h.example", false),
        ("127.0.0.1", "127.0.0.1", true),
        ("10.0.0.0/8", "10.1.2.3", true),
        ("10.0.0.0/8", "11.1.2.3", false),
        ("0.0.1", "127.0.0.1", false),
        ("::1", "::1", true),
        ("fe80::/10", "fe81::2", true),
    ] {
        assert_eq!(is_named_in(list, host), want, "{list:?} {host}");
    }
}

#[test]
fn the_address_of_a_proxy_is_read() {
    let read = |value: &str| Proxy::parse(value).map(|p| p.address());
    for (value, want) in [
        ("127.0.0.1:8", "http://127.0.0.1:8"),
        ("127.0.0.1", "http://127.0.0.1:1080"),
        ("HTTP://127.0.0.1:8/x", "http://127.0.0.1:8"),
        ("foo://a:8", "http://a:8"),
        ("socks5h://a:8", "socks5h://a:8"),
        ("http://[::1]:8", "http://[::1]:8"),
        ("http://u:s@a:8", "http://u:s@a:8"),
    ] {
        assert_eq!(read(value).as_deref(), Ok(want));
    }
    for (value, why) in [
        ("http://a:x", "Port number was not a decimal number"),
        (":8", "No host part in the URL"),
    ] {
        assert!(read(value).is_err_and(|e| e.contains(why)), "{value}");
    }
    let proxy = Proxy::parse("http://u%40x:s%3a@a:8").expect("reads");
    assert_eq!(proxy.user(), Some(("u@x".into(), "s:".into())));
    assert!(!format!("{proxy:?}").contains("u%40x"));
}

struct Script {
    answers: std::io::Cursor<Vec<u8>>,
    sent: Vec<u8>,
}

impl Read for Script {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.answers.read(buf)
    }
}

impl Write for Script {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.sent.extend(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_socks5_proxy_is_asked_for_the_host() {
    let ask = |value: &str, answers: &[u8]| {
        let mut script = Script {
            answers: std::io::Cursor::new(answers.to_vec()),
            sent: Vec::new(),
        };
        let proxy = Proxy::parse(value).expect("reads");
        let result = proxy.connect_socks5(&mut script, "h.ex", 80);
        (result, script.sent)
    };
    let connected = [5, 0, 0, 1, 127, 0, 0, 1, 0, 9];
    let request = b"\x05\x01\x00\x03\x04h.ex\x00\x50";

    let (result, sent) = ask("socks5h://a:8", &[&[5, 0][..], &connected].concat());
    assert_eq!(result, Ok(()));
    assert_eq!(sent, [&[5, 1, 0][..], request].concat());

    let (result, sent) = ask(
        "socks5h://u:s@a:8",
        &[&[5, 2, 1, 0][..], &connected].concat(),
    );
    assert_eq!(result, Ok(()));
    let login = b"\x05\x02\x00\x02\x01\x01u\x01s";
    assert_eq!(sent, [&login[..], request].concat());

    let (result, _) = ask("socks5h://a:8", &[5, 0, 5, 5, 0, 1]);
    assert!(result.is_err_and(|e| e.contains("cannot connect to h.ex:80")));
}
