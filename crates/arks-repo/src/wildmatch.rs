//! Glob patterns of gitignore(5) and gitattributes(5).

/// wildmatch with `WM_PATHNAME` semantics.
pub fn wildmatch(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    while pi < p.len() {
        match p[pi] {
            b'*' => {
                let double = p.get(pi + 1) == Some(&b'*');
                if double {
                    let at_start = pi == 0 || p[pi - 1] == b'/';
                    let after = pi + 2;
                    if at_start && after == p.len() {
                        return true;
                    }
                    if at_start && p.get(after) == Some(&b'/') {
                        // `**/` matches zero or more leading directories.
                        let rest = &p[after + 1..];
                        if wildmatch(rest, &t[ti..]) {
                            return true;
                        }
                        let mut k = ti;
                        while k < t.len() {
                            if t[k] == b'/' && wildmatch(rest, &t[k + 1..]) {
                                return true;
                            }
                            k += 1;
                        }
                        return false;
                    }
                    // Other `**` placements match anything, including `/`.
                    let rest = &p[after..];
                    return (ti..=t.len()).any(|k| wildmatch(rest, &t[k..]));
                }
                let rest = &p[pi + 1..];
                let mut k = ti;
                loop {
                    if wildmatch(rest, &t[k..]) {
                        return true;
                    }
                    if k >= t.len() || t[k] == b'/' {
                        return false;
                    }
                    k += 1;
                }
            }
            b'?' => {
                if ti >= t.len() || t[ti] == b'/' {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
            b'[' => {
                if ti >= t.len() || t[ti] == b'/' {
                    return false;
                }
                let c = t[ti];
                let mut j = pi + 1;
                let neg = matches!(p.get(j), Some(b'!') | Some(b'^'));
                if neg {
                    j += 1;
                }
                let mut hit = false;
                let mut first = true;
                while j < p.len() && (first || p[j] != b']') {
                    first = false;
                    let mut lo = p[j];
                    if lo == b'\\' && j + 1 < p.len() {
                        j += 1;
                        lo = p[j];
                    }
                    if j + 2 < p.len() && p[j + 1] == b'-' && p[j + 2] != b']' {
                        if (lo..=p[j + 2]).contains(&c) {
                            hit = true;
                        }
                        j += 3;
                    } else {
                        if lo == c {
                            hit = true;
                        }
                        j += 1;
                    }
                }
                if j >= p.len() || hit == neg {
                    return false;
                }
                pi = j + 1;
                ti += 1;
            }
            b'\\' if pi + 1 < p.len() => {
                if ti >= t.len() || t[ti] != p[pi + 1] {
                    return false;
                }
                pi += 2;
                ti += 1;
            }
            c => {
                if ti >= t.len() || t[ti] != c {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
        }
    }
    ti == t.len()
}
