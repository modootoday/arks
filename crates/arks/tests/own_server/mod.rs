//! Servers that a test starts, each on a port that is its own.
//!
//! A port that a test looks up and gives to a server is free for a moment in between, and
//! another program can take it. The server ends then, and a connect reaches the other program.
//! - A server that prints the address it got listens on port 0: [`Server::start`] and
//!   [`Server::address_after`].
//! - Any other gets a port from [`Server::on_free_port`], which goes on when that very process
//!   listens, and starts it again only when the port was lost.
//! - Where nothing may listen, [`ClosedPort`] holds the port.

// Each test program uses a part of this.
#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;

const ATTEMPTS: usize = 5;
const LIMIT: Duration = Duration::from_secs(60);
const PAUSE: Duration = Duration::from_millis(20);

/// A running server. It ends with this value; when that is because a test fails, what it wrote
/// to stderr is shown.
pub struct Server {
    child: Child,
    stderr: NamedTempFile,
}

impl Server {
    pub fn start(mut command: Command) -> Self {
        let stderr = NamedTempFile::new().unwrap();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr.reopen().unwrap());
        match command.spawn() {
            Ok(child) => Self { child, stderr },
            Err(why) => panic!("{command:?}: {why}"),
        }
    }

    /// Starts `command(port)`; the server and its port on 127.0.0.1.
    pub fn on_free_port(mut command: impl FnMut(u16) -> Command) -> (Self, u16) {
        for _ in 0..ATTEMPTS {
            let port = free_port();
            let mut server = Self::start(command(port));
            if listens(server.child.id(), port, || server.is_running()).unwrap() {
                return (server, port);
            }
            assert!(was_lost(port, &server.said()), "the server ended");
        }
        panic!("the server lost its port {ATTEMPTS} times");
    }

    /// The address that the server prints behind `words`.
    pub fn address_after(&mut self, words: &str) -> SocketAddr {
        let end = Instant::now() + LIMIT;
        loop {
            let is_running = self.is_running();
            let said = self.said();
            let address = said.split_once(words).and_then(|(_, rest)| {
                // Without the character behind it the address may not be whole yet.
                Some(&rest[..rest.find(['/', ';', ' ', '\n'])?])
            });
            if let Some(address) = address {
                return address.parse().unwrap();
            }
            assert!(is_running, "the server ended");
            assert!(Instant::now() < end, "no address behind {words:?}");
            thread::sleep(PAUSE);
        }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// What the server wrote to stderr until now.
    pub fn said(&self) -> String {
        let bytes = std::fs::read(self.stderr.path()).unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Ends the server; what it wrote to stderr.
    pub fn stop(mut self) -> String {
        self.end();
        self.said()
    }

    pub fn end(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.end();
        if thread::panicking() {
            eprintln!("stderr of the server:\n{}", self.said());
        }
    }
}

/// A port that is free now, for a server that binds it later.
///
/// Ports the OS hands out on its own (a bind to port 0, the source port of
/// every outgoing connect) come from its ephemeral range (Linux 32768-60999,
/// macOS and Windows 49152-65535). A port probed there and released can be
/// handed to any other process on the host before the server binds it. Probe
/// below those ranges instead, from an offset that differs per test process.
pub fn free_port() -> u16 {
    const LOW: u32 = 20_000;
    const SPAN: u32 = 12_000;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let seed = std::process::id().wrapping_mul(7_919);
    for _ in 0..SPAN {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let port = (LOW + seed.wrapping_add(n) % SPAN) as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port in {LOW}..{}", LOW + SPAN);
}

/// Whether a server that ended, or could not take `port`, lost it to another program: it says
/// so, or it says nothing and the port is taken.
pub fn was_lost(port: u16, said: &str) -> bool {
    // Windows words the reason in the language of the system.
    ["Address already in use", "(os error 10048)"]
        .iter()
        .any(|reason| said.contains(reason))
        || (said.is_empty() && TcpListener::bind(("127.0.0.1", port)).is_err())
}

/// Waits until process `pid` itself listens on `port`: `false` when it ended before, an error
/// with what was seen last when it takes too long.
/// A connect alone is not enough: it succeeds against whatever process holds the port.
pub fn listens(pid: u32, port: u16, mut is_running: impl FnMut() -> bool) -> Result<bool, String> {
    let end = Instant::now() + LIMIT;
    loop {
        if !is_running() {
            return Ok(false);
        }
        let (is_owner, seen) = owns_listener(pid, port);
        // Where the owner of a socket is not to be seen, any listener counts while the process
        // runs.
        let is_ready = is_owner
            .unwrap_or_else(|| TcpStream::connect(("127.0.0.1", port)).is_ok() && is_running());
        if is_ready {
            return Ok(true);
        }
        if Instant::now() >= end {
            return Err(format!(
                "process {pid} does not listen on port {port} after {LIMIT:?}; {seen}"
            ));
        }
        // Outside of Linux each look starts a program.
        thread::sleep(if cfg!(target_os = "linux") {
            PAUSE
        } else {
            5 * PAUSE
        });
    }
}

/// Whether process `pid` holds a listening TCP socket on `port`, `None` where that is not to be
/// seen, and what was seen.
#[cfg(target_os = "linux")]
fn owns_listener(pid: u32, port: u16) -> (Option<bool>, String) {
    let is_owner = owner_in_proc(pid, port);
    // The files of a process that is just ending are not to be seen either. It listens no more,
    // and whatever answers on the port is another program.
    let seen = match is_owner {
        Some(is_owner) => format!("a listener of its own in /proc: {is_owner}"),
        None => format!("the files of the process are not to be seen in /proc/{pid}/fd"),
    };
    (Some(is_owner == Some(true)), seen)
}

#[cfg(target_os = "linux")]
fn owner_in_proc(pid: u32, port: u16) -> Option<bool> {
    let mut sockets = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        for line in text.lines().skip(1) {
            // sl local_address rem_address st ... inode (field 9); st 0A = LISTEN.
            let f: Vec<&str> = line.split_whitespace().collect();
            let local = f
                .get(1)
                .and_then(|a| a.rsplit_once(':'))
                .and_then(|(_, p)| u16::from_str_radix(p, 16).ok());
            if local == Some(port)
                && f.get(3) == Some(&"0A")
                && let Some(inode) = f.get(9)
            {
                sockets.push(format!("socket:[{inode}]"));
            }
        }
    }
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    let mut readable = 0usize;
    let mut denied = 0usize;
    for entry in fds.filter_map(Result::ok) {
        match std::fs::read_link(entry.path()) {
            Ok(link) => {
                readable += 1;
                if sockets.iter().any(|s| link.as_os_str() == s.as_str()) {
                    return Some(true);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                denied += 1;
            }
            Err(_) => {}
        }
    }
    if readable == 0 && denied > 0 {
        return None;
    }
    Some(false)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn owns_listener(pid: u32, port: u16) -> (Option<bool>, String) {
    let mut command = Command::new("lsof");
    // Without names of hosts and ports; only this process, this port and listeners.
    command.args(["-nP", "-a", "-t", "-sTCP:LISTEN"]).args([
        "-p",
        &pid.to_string(),
        &format!("-iTCP:{port}"),
    ]);
    owner_in(command, |found, said, _| {
        match (found.trim().is_empty(), said.trim().is_empty()) {
            (false, _) => Some(true),
            // It ends with 1 and without a word when there is none.
            (true, true) => Some(false),
            (true, false) => None,
        }
    })
}

#[cfg(windows)]
fn owns_listener(pid: u32, port: u16) -> (Option<bool>, String) {
    let mut command = Command::new("netstat");
    command.args(["-ano", "-p", "tcp"]);
    let (pid, port) = (pid.to_string(), format!(":{port}"));
    owner_in(command, |found, _, is_success| {
        // Protocol, own address, other address, state, process. The state is in the language
        // of the system; a listener is the one whose other address has port 0.
        let mut listeners = found
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .filter(|f| f.len() >= 4 && f[2].ends_with(":0"))
            .peekable();
        if !is_success || listeners.peek().is_none() {
            return None;
        }
        Some(listeners.any(|f| f[1].ends_with(&port) && f.last() == Some(&pid.as_str())))
    })
}

/// Runs a program that lists sockets, once. `read` gets its two outputs and whether it
/// succeeded; `None` when they tell nothing.
#[cfg(not(target_os = "linux"))]
fn owner_in(
    mut command: Command,
    read: impl Fn(&str, &str, bool) -> Option<bool>,
) -> (Option<bool>, String) {
    match command.output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let is_owner = read(&stdout, &stderr, out.status.success());
            let seen = format!(
                "{command:?}: {}\nstdout: {stdout}\nstderr: {stderr}",
                out.status
            );
            (is_owner, seen)
        }
        Err(why) => (None, format!("{command:?}: {why}")),
    }
}

/// Whether `pid` still runs. A process that exited without being reaped (no
/// reaping init in a container) is a zombie and counts as gone.
#[cfg(target_os = "linux")]
pub fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| {
            s.rsplit_once(") ")
                .map(|(_, rest)| !rest.starts_with(['Z', 'X']))
        })
        .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// Starts `arks instaweb` with `start(port)`; the port of the server that it leaves running.
#[cfg(unix)]
pub fn instaweb(git_dir: &std::path::Path, start: impl Fn(u16)) -> u16 {
    let read = |name: &str| std::fs::read_to_string(git_dir.join(name)).unwrap();
    for _ in 0..ATTEMPTS {
        let port = free_port();
        start(port);
        let pid = read("pid").trim().parse().unwrap();
        let is_ready = listens(pid, port, || alive(pid));
        let said = read("gitweb/instaweb.log");
        if is_ready.unwrap_or_else(|why| panic!("{why}, stderr: {said}")) {
            return port;
        }
        assert!(was_lost(port, &said), "the server ended, stderr: {said}");
        // The next start would send a signal to the process that is gone.
        std::fs::remove_file(git_dir.join("pid")).unwrap();
    }
    panic!("the server lost its port {ATTEMPTS} times");
}

/// A port where nothing listens and that no other program can take, as long as this value.
///
/// On Linux a connect can get the very port that it goes to as its own, when that port is among
/// those that the system hands out, and then it reaches itself. So the port is one of
/// [`free_port`], with a socket that is bound and does not listen.
#[cfg(target_os = "linux")]
pub struct ClosedPort {
    port: u16,
    _held: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl ClosedPort {
    pub fn new() -> Self {
        for _ in 0..ATTEMPTS {
            let port = free_port();
            if let Some(held) = bound(port) {
                return Self { port, _held: held };
            }
        }
        panic!("lost the port {ATTEMPTS} times");
    }

    pub fn address(&self) -> SocketAddr {
        ([127, 0, 0, 1], self.port).into()
    }
}

/// A socket on `port` that does not listen, `None` when the port is taken.
#[cfg(target_os = "linux")]
fn bound(port: u16) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: the call takes no pointers.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    // SAFETY: the descriptor is new and belongs to nothing else.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: all zeros is a value of this structure.
    let mut address: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    address.sin_family = libc::AF_INET as libc::sa_family_t;
    address.sin_port = port.to_be();
    address.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
    let size = std::mem::size_of_val(&address) as libc::socklen_t;
    // SAFETY: the address lives during the call, and `size` is its size.
    let status = unsafe { libc::bind(socket.as_raw_fd(), (&raw const address).cast(), size) };
    (status == 0).then_some(socket)
}

/// A port where nothing listens and that no other program can take: it is one end of a
/// connection that stays open as long as this value.
#[cfg(not(target_os = "linux"))]
pub struct ClosedPort {
    near: TcpStream,
    _far: TcpStream,
}

#[cfg(not(target_os = "linux"))]
impl ClosedPort {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (far, _) = listener.accept().unwrap();
        Self { near, _far: far }
    }

    pub fn address(&self) -> SocketAddr {
        self.near.local_addr().unwrap()
    }
}
