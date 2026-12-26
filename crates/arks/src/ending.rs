//! The end of a command by a signal: the locks of the index that it has made, and what a `clone`
//! has made, go first. Then the process ends by that signal.

use arks_remote::{clear_unfinished_clones, clones_are_ending};
use std::sync::Once;

/// Watch for the signals that end a command. One that is ignored, or that somebody
/// handles already, stays as it is.
pub(crate) fn clear_on_signal() {
    static ONCE: Once = Once::new();
    ONCE.call_once(watch);
}

#[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
use libc::__errno as errno;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "android",
        target_os = "netbsd",
        target_os = "openbsd"
    ))
))]
use libc::__errno_location as errno;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
use libc::__error as errno;

#[cfg(unix)]
fn watch() {
    use std::io::Read;
    use std::os::fd::IntoRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicI32, Ordering};

    static WAKE: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_signal(signal: libc::c_int) {
        clones_are_ending();
        let byte = signal as u8;
        // SAFETY: `write` may be called in a signal handler; the descriptor stays open. The call
        // that the signal has interrupted finds its own `errno` again.
        unsafe {
            let errno = errno();
            let before = *errno;
            libc::write(WAKE.load(Ordering::SeqCst), (&raw const byte).cast(), 1);
            *errno = before;
        }
    }

    let Ok((mut woken, wake)) = UnixStream::pair() else {
        return;
    };
    let clears = std::thread::Builder::new().spawn(move || {
        let mut signal = [0u8];
        if woken.read_exact(&mut signal).is_err() {
            return;
        }
        arks_index::remove_index_locks();
        clear_unfinished_clones();
        let signal = libc::c_int::from(signal[0]);
        // SAFETY: gives the signal its default action back and sends it to this process.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::kill(libc::getpid(), signal);
        }
    });
    if clears.is_err() {
        return;
    }
    WAKE.store(wake.into_raw_fd(), Ordering::SeqCst);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        // SAFETY: the handler only stores a flag and writes one byte.
        unsafe {
            let mut now: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &mut now) != 0
                || now.sa_sigaction != libc::SIG_DFL
            {
                continue;
            }
            let mut ours: libc::sigaction = std::mem::zeroed();
            ours.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            ours.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut ours.sa_mask);
            libc::sigaction(signal, &ours, std::ptr::null_mut());
        }
    }
}

/// Ctrl-C. Windows runs the handler in a thread of its own.
#[cfg(windows)]
fn watch() {
    /// `STATUS_CONTROL_C_EXIT`, the status of a program that Ctrl-C has ended.
    const ENDED_BY_CTRL_C: u32 = 0xC000_013A;

    extern "C" fn on_signal(_signal: libc::c_int) {
        clones_are_ending();
        arks_index::remove_index_locks();
        clear_unfinished_clones();
        std::process::exit(ENDED_BY_CTRL_C as i32);
    }

    // SAFETY: registers a handler with the C runtime.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
}

#[cfg(not(any(unix, windows)))]
fn watch() {}
