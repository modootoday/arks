//! A remote with `http://` is asked through the proxy that `remote.<name>.proxy`, `http.proxy` or
//! `http_proxy` names. The host of the remote does not exist: without the proxy nothing answers.
//!
//! Git behaviour: git-config(1), `http.proxy` and `remote.<name>.proxy`, and git 2.43.0 and 2.56.1
//! with the same steps.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const VARIABLES: [&str; 8] = [
    "http_proxy",
    "HTTP_PROXY",
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
];

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in VARIABLES {
        c.env_remove(name);
    }
    c.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com");
    c
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = command(dir, args).output().expect("spawn arks");
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A server for `up`, and a proxy that hands every request to it and tells whom it was meant for.
struct Fixture {
    tmp: TempDir,
    _server: Server,
    proxy: String,
    asked: Receiver<String>,
}

const URL: &str = "http://nowhere.invalid/";
/// Nothing answers there either, and at once.
const CLOSED: &str = "http://127.0.0.1:1/";

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        ok(dir, &["init", "-q", "-b", "main", "up"]);
        let up = dir.join("up");
        ok(&up, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let free_port = TcpListener::bind("127.0.0.1:0").unwrap();
        let listen = free_port.local_addr().unwrap().to_string();
        drop(free_port);
        let server = command(dir, &["serve-http", "--listen", &listen, "up"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let server = Server(server.unwrap());
        let deadline = Instant::now() + Duration::from_secs(20);
        while TcpStream::connect(&listen).is_err() {
            assert!(Instant::now() < deadline, "serve-http did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = proxy.local_addr().unwrap().to_string();
        let (tell, asked) = channel();
        std::thread::spawn(move || {
            for client in proxy.incoming().flatten() {
                let _ = hand_on(client, &listen, &tell);
            }
        });
        Self {
            _server: server,
            proxy: address,
            asked,
            tmp,
        }
    }

    fn with_remote(&self, url: &str) -> PathBuf {
        let dir = self.tmp.path();
        ok(dir, &["init", "-q", "-b", "main", "c"]);
        let repo = dir.join("c");
        ok(&repo, &["remote", "add", "origin", url]);
        repo
    }

    /// The hosts that the proxy was asked for since the last time, each once.
    fn hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = self.asked.try_iter().collect();
        hosts.dedup();
        hosts
    }
}

/// One request, `<method> http://<host>/<path>`, goes to `server`; a `CONNECT` is refused.
fn hand_on(client: TcpStream, server: &str, tell: &Sender<String>) -> std::io::Result<()> {
    let mut from = BufReader::new(client.try_clone()?);
    let mut to = client;
    let mut line = String::new();
    from.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or("").to_string();
    let target = words.next().unwrap_or("").to_string();
    let mut head = String::new();
    let mut length = 0;
    loop {
        let mut header = String::new();
        from.read_line(&mut header)?;
        if header.trim().is_empty() {
            head.push_str("Connection: close\r\n\r\n");
            break;
        }
        let name = header.to_ascii_lowercase();
        if let Some(value) = name.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if !name.starts_with("connection:") {
            head.push_str(&header);
        }
    }
    let Some((host, path)) = target
        .strip_prefix("http://")
        .and_then(|t| t.split_once('/'))
    else {
        let _ = tell.send(format!("{method} {target}"));
        return to.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
    };
    let _ = tell.send(host.to_string());
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    let mut server = TcpStream::connect(server)?;
    server.write_all(format!("{method} /{path} HTTP/1.1\r\n{head}").as_bytes())?;
    server.write_all(&body)?;
    std::io::copy(&mut server, &mut to)?;
    Ok(())
}

const HOST: &str = "nowhere.invalid";

#[test]
fn clone_fetch_push_and_ls_remote_ask_the_proxy() {
    let f = Fixture::new();
    let setting = format!("http.proxy=http://{}", f.proxy);
    ok(f.tmp.path(), &["-c", &setting, "clone", "-q", URL, "c"]);
    assert_eq!(f.hosts(), [HOST]);
    let own = format!("remote.origin.proxy={}", f.proxy);
    ok(f.tmp.path(), &["clone", "-q", "-c", &own, URL, "d"]);
    assert_eq!(f.hosts(), [HOST]);

    let c = f.tmp.path().join("c");
    ok(&c, &["config", "remote.origin.proxy", &f.proxy]);
    for args in [
        &["ls-remote", "origin"][..],
        &["fetch", "-q"],
        &["push", "-q", "origin", "main:new"],
        &["pull", "-q", "origin", "main"],
        &["remote", "show", "origin"],
        &["remote", "update"],
    ] {
        ok(&c, args);
        assert_eq!(f.hosts(), [HOST], "{args:?}");
    }
    let new = ok(&f.tmp.path().join("up"), &["rev-parse", "new"]);
    assert_eq!(new, ok(&c, &["rev-parse", "main"]));
}

#[test]
fn the_setting_of_the_remote_goes_first_and_the_variables_last() {
    let f = Fixture::new();
    let c = f.with_remote(URL);
    let (proxy, closed) = (f.proxy.as_str(), "127.0.0.1:1");
    let list = |config: &[(&str, &str)], env: &[(&str, &str)], remote: &str| -> Output {
        let mut args = Vec::new();
        let settings: Vec<String> = config.iter().map(|(k, v)| format!("{k}={v}")).collect();
        for setting in &settings {
            args.extend(["-c", setting.as_str()]);
        }
        args.extend(["ls-remote", remote]);
        let mut c = command(&c, &args);
        c.envs(env.iter().copied()).output().expect("spawn arks")
    };
    let of_url = "http.http://nowhere.invalid.proxy";
    let own = "remote.origin.proxy";
    for (config, env) in [
        (vec![("http.proxy", proxy)], vec![]),
        (vec![(of_url, proxy), ("http.proxy", closed)], vec![]),
        (vec![(own, proxy), (of_url, closed)], vec![]),
        (vec![("http.proxy", proxy)], vec![("http_proxy", closed)]),
        (vec![], vec![("http_proxy", proxy), ("all_proxy", closed)]),
        (vec![], vec![("all_proxy", proxy)]),
        (
            vec![],
            vec![("http_proxy", proxy), ("no_proxy", "a.invalid")],
        ),
    ] {
        let out = list(&config, &env, "origin");
        assert!(out.status.success(), "{config:?} {env:?}: {out:?}");
        assert_eq!(f.hosts(), [HOST], "{config:?} {env:?}");
    }
    ok(&c, &["remote", "set-url", "origin", CLOSED]);
    let named = ("http_proxy", proxy);
    for (config, env, remote) in [
        (vec![(own, ""), ("http.proxy", proxy)], vec![], "origin"),
        (vec![("http.proxy", "")], vec![named], "origin"),
        (vec![(own, proxy)], vec![], CLOSED),
        (
            vec![(own, proxy)],
            vec![("no_proxy", "127.0.0.1")],
            "origin",
        ),
        (vec![], vec![named, ("no_proxy", "*")], "origin"),
        (vec![], vec![("https_proxy", proxy)], "origin"),
    ] {
        let out = list(&config, &env, remote);
        assert_eq!(out.status.code(), Some(128), "{config:?} {env:?}: {out:?}");
        assert!(f.hosts().is_empty(), "{config:?} {env:?}");
    }
}

#[test]
#[cfg_attr(windows, ignore = "the names of variables have no case there")]
fn http_proxy_in_capitals_does_not_count() {
    let f = Fixture::new();
    let c = f.with_remote(CLOSED);
    let mut c = command(&c, &["ls-remote", "origin"]);
    let out = c.env("HTTP_PROXY", &f.proxy).output().expect("spawn arks");
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    assert!(f.hosts().is_empty());
}

#[test]
fn an_https_remote_asks_its_own_proxy() {
    let f = Fixture::new();
    let c = f.with_remote(URL);
    ok(
        &c,
        &["remote", "set-url", "origin", "https://nowhere.invalid/"],
    );
    ok(&c, &["config", "http.proxy", "127.0.0.1:1"]);
    ok(&c, &["config", "remote.origin.proxy", &f.proxy]);
    let out = command(&c, &["ls-remote", "origin"]).output().unwrap();
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    assert_eq!(f.hosts(), ["CONNECT nowhere.invalid:443"]);
}
