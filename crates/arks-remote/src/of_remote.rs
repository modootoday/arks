//! The remote that a command talks to, as far as its name counts for the way there: the setting
//! `remote.<name>.proxy`. The transports take the name when they are made, on the same thread.

use crate::error::RemoteError;
use crate::url::basic_header;
use arks_net::proxy::{Proxy, proxy_of_remote};
use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Clone, Default)]
struct OfRemote {
    name: Option<String>,
    /// The `-c` of a clone: the repository that will hold them has no configuration yet.
    settings: Option<Vec<(String, Option<String>)>>,
}

thread_local! {
    static CURRENT: RefCell<OfRemote> = RefCell::default();
}

/// Holds as long as the name counts.
#[must_use]
pub struct RemoteName(OfRemote);

impl Drop for RemoteName {
    fn drop(&mut self) {
        CURRENT.replace(std::mem::take(&mut self.0));
    }
}

/// `name` is the remote, or the address that stands in its place on the command line.
pub fn talk_to_remote(name: &str) -> RemoteName {
    RemoteName(CURRENT.replace(OfRemote {
        name: Some(name.to_string()),
        settings: None,
    }))
}

/// The same for a clone, which does not read the repository that it is started in.
pub fn talk_to_new_remote(name: &str, settings: &[String]) -> RemoteName {
    let split = |s: &String| match s.split_once('=') {
        Some((key, value)) => (key.to_string(), Some(value.to_string())),
        None => (s.clone(), None),
    };
    RemoteName(CURRENT.replace(OfRemote {
        name: Some(name.to_string()),
        settings: Some(settings.iter().map(split).collect()),
    }))
}

/// The proxies of one transport.
pub(crate) struct Proxies {
    remote: OfRemote,
    /// By the address without its query.
    found: HashMap<String, Option<Proxy>>,
    /// A proxy has asked for the user: from now on it is told at once.
    asked_for_user: bool,
}

impl Proxies {
    pub fn new() -> Self {
        Self {
            remote: CURRENT.with_borrow(Clone::clone),
            found: HashMap::new(),
            asked_for_user: false,
        }
    }

    pub fn of(&mut self, url: &str) -> Result<Option<Proxy>, RemoteError> {
        let place = url.split(['?', '#']).next().unwrap_or(url);
        if let Some(found) = self.found.get(place) {
            return Ok(found.clone());
        }
        let (name, settings) = (&self.remote.name, &self.remote.settings);
        let proxy = proxy_of_remote(name.as_deref(), settings.as_deref(), url);
        let proxy = proxy.map_err(RemoteError::Http)?;
        self.found.insert(place.to_string(), proxy.clone());
        Ok(proxy)
    }

    /// One exchange through `proxy`. `send` gets the header for the proxy, when there is one: the
    /// user is named only to a proxy that asks for it.
    pub fn exchange<T>(
        &mut self,
        proxy: &Proxy,
        mut send: impl FnMut(Option<String>) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        let login = proxy.user().map(|(n, w)| basic_header(&format!("{n}:{w}")));
        if self.asked_for_user {
            return send(login);
        }
        match send(None) {
            Err(RemoteError::Http(why)) if why.starts_with("HTTP 407") && login.is_some() => {
                self.asked_for_user = true;
                send(login)
            }
            result => result,
        }
    }
}
