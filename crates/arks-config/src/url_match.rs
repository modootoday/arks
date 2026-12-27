//! Which `http.<url>.*` entry counts for an address: the best match, and of equal ones the last
//! ([git-config](https://git-scm.com/docs/git-config#Documentation/git-config.txt-httplturlgt)).

use crate::ConfigSet;

/// The parts of an address that a pattern is compared with.
pub struct UrlParts {
    scheme: String,
    user: Option<String>,
    host: String,
    port: Option<String>,
    path: String,
}

impl UrlParts {
    pub fn parse(u: &str) -> Option<Self> {
        let (scheme, rest) = u.split_once("://")?;
        let (auth, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (user, hostport) = match auth.rsplit_once('@') {
            Some((u, h)) => (Some(u.split(':').next().unwrap_or(u).to_string()), h),
            None => (None, auth),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p.to_string())),
            _ => (hostport, None),
        };
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" => Some("80"),
            "https" => Some("443"),
            _ => None,
        };
        let port = port.filter(|p| Some(p.as_str()) != default_port);
        Some(Self {
            scheme,
            user,
            host: host.to_ascii_lowercase(),
            port,
            path: path.to_string(),
        })
    }

    /// (path length, user match) score when `self` (a config pattern) matches `t`.
    pub fn matches(&self, t: &UrlParts) -> Option<(usize, usize)> {
        if self.scheme != t.scheme || self.port != t.port {
            return None;
        }
        let ph: Vec<&str> = self.host.split('.').collect();
        let th: Vec<&str> = t.host.split('.').collect();
        if ph.len() != th.len() || ph.iter().zip(&th).any(|(p, h)| *p != "*" && p != h) {
            return None;
        }
        if let Some(u) = &self.user
            && t.user.as_deref() != Some(u.as_str())
        {
            return None;
        }
        let pp = self.path.trim_end_matches('/');
        let tp = t.path.as_str();
        let ok = pp.is_empty()
            || tp == pp
            || (tp.starts_with(pp) && tp.as_bytes().get(pp.len()) == Some(&b'/'));
        if !ok {
            return None;
        }
        Some((pp.len() + 1, usize::from(self.user.is_some())))
    }
}

impl ConfigSet {
    /// The value of `<section>.<name>` for `url`: that of the best `<section>.<url>.<name>`, or the
    /// one without an address when none matches.
    pub fn get_for_url(&self, section: &str, name: &str, url: &str) -> Option<String> {
        let target = UrlParts::parse(url);
        let mut best: Option<((usize, usize), &Option<String>)> = None;
        for entry in self.entries() {
            let rest = entry.key.strip_prefix(section);
            let Some(rest) = rest.and_then(|r| r.strip_prefix('.')) else {
                continue;
            };
            let score = if rest == name {
                Some((0, 0))
            } else {
                let pattern = rest.strip_suffix(name).and_then(|r| r.strip_suffix('.'));
                let pattern = pattern.and_then(UrlParts::parse);
                pattern.zip(target.as_ref()).and_then(|(p, t)| p.matches(t))
            };
            if let Some(score) = score
                && best.is_none_or(|(so_far, _)| score >= so_far)
            {
                best = Some((score, &entry.value));
            }
        }
        best.map(|(_, value)| value.clone().unwrap_or_else(|| "true".into()))
    }
}

#[cfg(test)]
mod tests {
    use crate::{ConfigScope, ConfigSet};

    fn proxy(entries: &[(&str, &str)]) -> Option<String> {
        let mut cfg = ConfigSet::new();
        for (key, value) in entries {
            cfg.push((*key).into(), Some((*value).into()), ConfigScope::Local);
        }
        cfg.get_for_url("http", "proxy", "http://site.example/r.git")
    }

    #[test]
    fn the_longest_address_counts_and_then_the_last_entry() {
        let exact = "http.http://site.example.proxy";
        let longer = "http.http://site.example/r.git.proxy";
        for (entries, want) in [
            (vec![("http.proxy", "a")], Some("a")),
            (vec![(exact, "u"), ("http.proxy", "a")], Some("u")),
            (vec![(longer, "l"), (exact, "u")], Some("l")),
            (vec![(exact, "u"), (exact, "v")], Some("v")),
            (
                vec![(exact, "u"), ("http.http://*.example.proxy", "s")],
                Some("s"),
            ),
            (vec![("http.proxy", "a"), (exact, "")], Some("")),
            (vec![("http.http://site.example:80.proxy", "p")], Some("p")),
            (vec![("http.http://site.example:81.proxy", "p")], None),
            (vec![("http.https://site.example.proxy", "p")], None),
            (vec![("http.http://u@site.example/.proxy", "p")], None),
            (vec![("http.site.example.proxy", "p")], None),
            (vec![("http.http://site.example/r.proxy", "p")], None),
        ] {
            assert_eq!(proxy(&entries).as_deref(), want, "{entries:?}");
        }
    }
}
