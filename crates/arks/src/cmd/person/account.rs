//! The account and the host that a person is made up of.

use crate::cmd::mail::plain_io;
use std::sync::OnceLock;

const MAIL_NAME: &str = "/etc/mailname";

#[derive(Clone)]
pub(super) struct Account {
    pub(super) login: String,
    /// The first field of the comment on the account, `None` without an account.
    comment: Option<String>,
}

impl Account {
    /// The account that this process runs under.
    pub(super) fn own() -> Self {
        static OWN: OnceLock<Account> = OnceLock::new();
        OWN.get_or_init(host::account).clone()
    }

    pub(super) fn full_name(&self) -> String {
        full_name(&self.login, self.comment.as_deref())
    }

    /// `login@host`, with the mail name of the host if it has one.
    pub(super) fn address(&self) -> String {
        static HOST: OnceLock<String> = OnceLock::new();
        let host = HOST.get_or_init(|| mail_name().unwrap_or_else(mail_host));
        format!("{}@{host}", self.login)
    }
}

/// `&` stands for the login with a capital letter. An empty comment gives the login.
fn full_name(login: &str, comment: Option<&str>) -> String {
    let Some(comment) = comment else {
        return "Unknown".into();
    };
    let field = comment.split(',').next().unwrap_or_default();
    if field.is_empty() {
        return login.to_string();
    }
    let mut capital = login.to_string();
    if let Some(first) = capital.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    field.replace('&', &capital)
}

/// The name of the host, with a domain if one is known.
fn mail_host() -> String {
    let host = host::name();
    if host.contains('.') {
        return host;
    }
    host::canonical_name(&host)
        .filter(|name| name.contains('.'))
        .unwrap_or_else(|| format!("{host}.(none)"))
}

/// The first line of `/etc/mailname`; without a line the file does not count.
fn mail_name() -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let bytes = match std::fs::read(MAIL_NAME) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            eprintln!("warning: unable to access '{MAIL_NAME}': {}", plain_io(&e));
            return None;
        }
    };
    let line = bytes.split(|b| *b == b'\n').next()?;
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(line).into_owned())
}

#[cfg(unix)]
mod host {
    use super::Account;
    use std::ffi::{CStr, CString};

    /// The text at `text`, `None` for a null pointer.
    ///
    /// # Safety
    /// `text` is null or a C string.
    unsafe fn read(text: *const libc::c_char) -> Option<String> {
        // SAFETY: not null, and a C string as the caller says.
        (!text.is_null()).then(|| {
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        })
    }

    /// The account that this process runs under.
    pub(super) fn account() -> Account {
        // SAFETY: the entry stays until the next call, and its texts are C strings. This is
        // the one place that asks for an account, and it is asked once.
        let found = unsafe {
            libc::getpwuid(libc::getuid())
                .as_ref()
                .map(|entry| (read(entry.pw_name), read(entry.pw_gecos)))
        };
        let (login, comment) = found.unwrap_or_default();
        Account {
            comment: login.is_some().then(|| comment.unwrap_or_default()),
            login: login.unwrap_or_else(|| "unknown".into()),
        }
    }

    pub(super) fn name() -> String {
        let mut name = [0u8; 1025];
        // SAFETY: the buffer is one byte longer than the length that is given.
        let failed = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) } != 0;
        let end = name.iter().position(|b| *b == 0).unwrap_or(0);
        match failed {
            true => "(none)".into(),
            false => String::from_utf8_lossy(&name[..end]).into_owned(),
        }
    }

    /// The name that the resolver has for the host.
    pub(super) fn canonical_name(host: &str) -> Option<String> {
        let host = CString::new(host).ok()?;
        // SAFETY: all fields may be zero; the list is freed after its first name is copied.
        unsafe {
            let mut hints: libc::addrinfo = std::mem::zeroed();
            hints.ai_flags = libc::AI_CANONNAME;
            let mut list = std::ptr::null_mut();
            if libc::getaddrinfo(host.as_ptr(), std::ptr::null(), &hints, &mut list) != 0 {
                return None;
            }
            let name = list.as_ref().and_then(|first| read(first.ai_canonname));
            libc::freeaddrinfo(list);
            name
        }
    }
}

#[cfg(not(unix))]
mod host {
    use super::Account;

    /// The account that this process runs under, as the system names it.
    pub(super) fn account() -> Account {
        let login = std::env::var("USERNAME")
            .ok()
            .filter(|name| !name.is_empty());
        Account {
            comment: login.is_some().then(String::new),
            login: login.unwrap_or_else(|| "unknown".into()),
        }
    }

    pub(super) fn name() -> String {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "(none)".into())
    }

    pub(super) fn canonical_name(_host: &str) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::full_name;

    #[test]
    fn the_full_name_is_the_first_field_of_the_comment() {
        for (login, comment, want) in [
            ("sam", Some("Sam Example,,,"), "Sam Example"),
            ("sam", Some("& Example"), "Sam Example"),
            ("1sam", Some("& x"), "1sam x"),
            ("sam", Some(""), "sam"),
            ("sam", Some(",room"), "sam"),
            ("unknown", None, "Unknown"),
        ] {
            assert_eq!(full_name(login, comment), want, "{login} {comment:?}");
        }
    }
}
