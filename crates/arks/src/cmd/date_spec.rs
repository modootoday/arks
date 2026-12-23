//! `--date=<format>` and `%(…date:<format>)`: [`DateStyle`] holds a format that was read
//! once and can be shown for any number of times.
//!
//! The local time zone is that of the system on Unix. On other systems it is UTC.
//!
//! Cite: <https://git-scm.com/docs/git-log> (`--date`).

use crate::cmd::log_format::DateMode;
use crate::error::{CliError, CliResult};
use arks_object::Signature;

const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WDL: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MO: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MOL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn tz_minutes(tz: &str) -> i64 {
    let sign = if tz.starts_with('-') { -1 } else { 1 };
    let d = tz.trim_start_matches(['+', '-']);
    if d.len() != 4 {
        return 0;
    }
    let h: i64 = d[..2].parse().unwrap_or(0);
    let m: i64 = d[2..].parse().unwrap_or(0);
    sign * (h * 60 + m)
}

/// Broken-down civil time.
#[derive(Clone, Copy, Debug)]
pub struct Civil {
    pub y: i64,
    pub mo: u32,
    pub d: u32,
    pub h: u32,
    pub mi: u32,
    pub s: u32,
    pub wd: u32,
    pub yday: u32,
}

/// Unix seconds shifted by `tz` (`+HHMM`) to civil fields.
pub fn civil(ts: i64, tz: &str) -> Civil {
    let t = ts + tz_minutes(tz) * 60;
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if mo <= 2 { 1 } else { 0 };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    const CUM: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let yday = CUM[(mo - 1) as usize] + d - 1 + u32::from(leap && mo > 2);
    Civil {
        y,
        mo,
        d,
        h: (secs / 3600) as u32,
        mi: ((secs % 3600) / 60) as u32,
        s: (secs % 60) as u32,
        wd: ((days + 4).rem_euclid(7)) as u32,
        yday,
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The offset in seconds and the name (`KST`) of the local time zone at `ts`.
#[cfg(unix)]
fn local_time(ts: i64) -> (i64, String) {
    let time = ts as libc::time_t;
    // SAFETY: `tm` may be all zeros, both pointers are valid for the call, and the zone
    // name is a C string that the library keeps.
    let (offset, name) = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&time, &mut tm).is_null() || tm.tm_zone.is_null() {
            return (0, "UTC".to_string());
        }
        let name = std::ffi::CStr::from_ptr(tm.tm_zone);
        (tm.tm_gmtoff, name.to_string_lossy().into_owned())
    };
    (offset, name)
}

#[cfg(not(unix))]
fn local_time(_ts: i64) -> (i64, String) {
    (0, "UTC".to_string())
}

/// Seconds that the local time zone is ahead of UTC at `ts`.
pub(crate) fn local_offset(ts: i64) -> i64 {
    local_time(ts).0
}

/// The offset (`+0900`) and the name (`KST`) of the local time zone at `ts`.
fn local_zone(ts: i64) -> (String, String) {
    let (offset, name) = local_time(ts);
    (zone_text(offset), name)
}

/// `offset` seconds ahead of UTC as `+HHMM`.
pub(crate) fn zone_text(offset: i64) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let minutes = offset.abs() / 60;
    format!("{sign}{:02}{:02}", minutes / 60, minutes % 60)
}

fn plural(n: i64, one: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// How long before `now` the time `ts` is, in git's words (`3 days ago`).
///
/// Every unit is counted from the one below it, rounded to the nearest: 5,370 seconds are
/// 90 minutes and therefore `2 hours ago`. Under five years a year has months with it.
/// Cite: <https://git-scm.com/docs/git-log> (`--date=relative`); the limits are those that
/// git 2.43.0 shows for ages from 0 seconds to 68 years.
pub fn relative(ts: i64, now: i64) -> String {
    let nearest = |amount: i64, size: i64| amount / size + i64::from(amount % size * 2 >= size);
    let mut age = now.saturating_sub(ts);
    if age < 0 {
        return "in the future".to_string();
    }
    // Unit, its size in the unit before it, and the count from which the next one is used.
    for (unit, size, end) in [
        ("second", 1, 90),
        ("minute", 60, 90),
        ("hour", 60, 36),
        ("day", 24, 14),
    ] {
        age = nearest(age, size);
        if age < end {
            return format!("{} ago", plural(age, unit));
        }
    }
    let days = age;
    let text = match days {
        ..70 => plural(nearest(days, 7), "week"),
        70..365 => plural(nearest(days, 30), "month"),
        365..1825 => {
            let years = days / 365;
            match nearest(days % 365 * 12, 365) {
                0 => plural(years, "year"),
                12 => plural(years + 1, "year"),
                months => format!("{}, {}", plural(years, "year"), plural(months, "month")),
            }
        }
        // From 182 days on, the rest of a year counts as a whole one.
        _ => plural(days / 365 + i64::from(days % 365 >= 182), "year"),
    };
    format!("{text} ago")
}

/// `--date=human`: the more of the date is left out, the closer it is to `now`.
///
/// The day in the zone of `sig` is compared with the local day `now`. The same day gives a
/// relative date and up to four days before it, in the same month, the weekday and the
/// time, with the zone if that is not the local one of `now`; a date shown in `local` time
/// has none. The rest of the year has no year, and other years have no time.
fn human(sig: &Signature, now: i64, local: bool) -> String {
    let then = civil(sig.timestamp, &sig.timezone);
    let zone_now = local_zone(now).0;
    let today = civil(now, &zone_now);
    let weekday = WD[then.wd as usize];
    let month = MO[(then.mo - 1) as usize];
    let time = format!("{:02}:{:02}", then.h, then.mi);
    if then.y != today.y {
        return format!("{month} {} {}", then.d, then.y);
    }
    match i64::from(today.d) - i64::from(then.d) {
        0 if then.mo == today.mo => relative(sig.timestamp, now),
        1..5 if then.mo == today.mo => {
            let zone = if local || sig.timezone == zone_now {
                ""
            } else {
                &sig.timezone
            };
            format!("{weekday} {time} {zone}").trim_end().to_string()
        }
        _ => format!("{weekday} {month} {} {time}", then.d),
    }
}

/// strftime subset used by `format:`.
pub fn strftime(fmt: &str, ts: i64, tz: &str) -> String {
    strftime_in(fmt, ts, tz, "")
}

/// [`strftime`] with the name of the zone, which `%Z` shows.
fn strftime_in(fmt: &str, ts: i64, tz: &str, zone_name: &str) -> String {
    let c = civil(ts, tz);
    let mut out = String::new();
    let mut it = fmt.chars().peekable();
    while let Some(ch) = it.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(k) = it.next() else {
            out.push('%');
            break;
        };
        let h12 = if c.h.is_multiple_of(12) { 12 } else { c.h % 12 };
        match k {
            '%' => out.push('%'),
            'a' => out.push_str(WD[c.wd as usize]),
            'A' => out.push_str(WDL[c.wd as usize]),
            'b' | 'h' => out.push_str(MO[(c.mo - 1) as usize]),
            'B' => out.push_str(MOL[(c.mo - 1) as usize]),
            'c' => out.push_str(&format!(
                "{} {} {:>2} {:02}:{:02}:{:02} {}",
                WD[c.wd as usize],
                MO[(c.mo - 1) as usize],
                c.d,
                c.h,
                c.mi,
                c.s,
                c.y
            )),
            'C' => out.push_str(&format!("{:02}", c.y / 100)),
            'd' => out.push_str(&format!("{:02}", c.d)),
            'D' => out.push_str(&format!("{:02}/{:02}/{:02}", c.mo, c.d, c.y % 100)),
            'e' => out.push_str(&format!("{:>2}", c.d)),
            'F' => out.push_str(&format!("{:04}-{:02}-{:02}", c.y, c.mo, c.d)),
            'H' => out.push_str(&format!("{:02}", c.h)),
            'I' => out.push_str(&format!("{:02}", h12)),
            'j' => out.push_str(&format!("{:03}", c.yday + 1)),
            'k' => out.push_str(&format!("{:>2}", c.h)),
            'l' => out.push_str(&format!("{:>2}", h12)),
            'm' => out.push_str(&format!("{:02}", c.mo)),
            'M' => out.push_str(&format!("{:02}", c.mi)),
            'n' => out.push('\n'),
            'p' => out.push_str(if c.h < 12 { "AM" } else { "PM" }),
            'P' => out.push_str(if c.h < 12 { "am" } else { "pm" }),
            'r' => out.push_str(&format!(
                "{:02}:{:02}:{:02} {}",
                h12,
                c.mi,
                c.s,
                if c.h < 12 { "AM" } else { "PM" }
            )),
            'R' => out.push_str(&format!("{:02}:{:02}", c.h, c.mi)),
            's' => out.push_str(&ts.to_string()),
            'S' => out.push_str(&format!("{:02}", c.s)),
            't' => out.push('\t'),
            'T' => out.push_str(&format!("{:02}:{:02}:{:02}", c.h, c.mi, c.s)),
            'u' => out.push_str(&(if c.wd == 0 { 7 } else { c.wd }).to_string()),
            'w' => out.push_str(&c.wd.to_string()),
            'x' => out.push_str(&format!("{:02}/{:02}/{:02}", c.mo, c.d, c.y % 100)),
            'X' => out.push_str(&format!("{:02}:{:02}:{:02}", c.h, c.mi, c.s)),
            'y' => out.push_str(&format!("{:02}", c.y % 100)),
            'Y' => out.push_str(&c.y.to_string()),
            'z' => out.push_str(tz),
            'Z' => out.push_str(zone_name),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

/// A date format that has been read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateStyle {
    shape: Shape,
    /// Show the time in the local zone, not in the recorded one.
    local: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Shape {
    Fixed(DateMode),
    Relative,
    Human,
    Strftime(String),
}

impl Default for DateStyle {
    fn default() -> Self {
        Self::fixed(DateMode::Default)
    }
}

impl DateStyle {
    pub fn fixed(mode: DateMode) -> Self {
        Self {
            shape: Shape::Fixed(mode),
            local: false,
        }
    }

    /// Read the value of `--date` or `log.date`. `auto:<format>` is `<format>` on a
    /// terminal and the default everywhere else.
    pub fn parse(spec: &str) -> CliResult<Self> {
        if let Some(rest) = spec.strip_prefix("auto:") {
            return if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                Self::parse(rest)
            } else {
                Ok(Self::default())
            };
        }
        for (prefix, local) in [("format:", false), ("format-local:", true)] {
            if let Some(text) = spec.strip_prefix(prefix) {
                let shape = Shape::Strftime(text.to_string());
                return Ok(Self { shape, local });
            }
        }
        let (name, local) = match spec.strip_suffix("-local") {
            Some(name) => (name, true),
            None if spec == "local" => ("default", true),
            None => (spec, false),
        };
        let shape = match name {
            "relative" => Shape::Relative,
            "human" => Shape::Human,
            "format" => {
                return Err(CliError::fatal(format!(
                    "date format missing colon separator: {spec}"
                )));
            }
            _ => match DateMode::parse(name) {
                Ok(mode) => Shape::Fixed(mode),
                Err(_) => return Err(CliError::fatal(format!("unknown date format {spec}"))),
            },
        };
        Ok(Self { shape, local })
    }

    pub fn format(&self, sig: &Signature) -> String {
        self.format_at(sig, now())
    }

    fn format_at(&self, sig: &Signature, now: i64) -> String {
        let mut shown = sig.clone();
        let mut zone_name = String::new();
        if self.local {
            (shown.timezone, zone_name) = local_zone(sig.timestamp);
        }
        match &self.shape {
            Shape::Relative => relative(sig.timestamp, now),
            Shape::Human => human(&shown, now, self.local),
            Shape::Strftime(text) => strftime_in(text, sig.timestamp, &shown.timezone, &zone_name),
            Shape::Fixed(mode) => {
                let text = mode.format(&shown);
                match text.rsplit_once(' ') {
                    // The local default form has no zone.
                    Some((text, _)) if self.local && *mode == DateMode::Default => text.to_string(),
                    _ => text,
                }
            }
        }
    }
}

/// `sig`'s time in the format `spec`; an empty one is the default.
pub fn format(spec: &str, sig: &Signature) -> CliResult<String> {
    let spec = if spec.is_empty() { "default" } else { spec };
    Ok(DateStyle::parse(spec)?.format(sig))
}

/// Whether `spec` names a date format git accepts.
pub fn valid(spec: &str) -> bool {
    spec.is_empty() || DateStyle::parse(spec).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    #[test]
    fn human_leaves_out_what_is_near() {
        // Now is Tue 2026-12-22 00:40 UTC; the words are those of git 2.43.0.
        let now = 1_797_900_000;
        let human = DateStyle::parse("human-local").unwrap();
        let shown = |ago: i64| human.format_at(&sig(now - ago), now);
        let zone = local_zone(now).0;
        if zone == "+0000" {
            assert_eq!(shown(1500), "25 minutes ago");
            assert_eq!(shown(5 * 3600), "Mon 19:40");
            assert_eq!(shown(4 * DAY), "Fri 00:40");
            assert_eq!(shown(5 * DAY), "Thu Dec 17 00:40");
            assert_eq!(shown(-3 * DAY), "Fri Dec 25 00:40");
            assert_eq!(shown(700 * DAY), "Jan 21 2025");
        }
        let mut far = sig(now - 4 * DAY);
        far.timezone = if zone == "+1300" { "+1200" } else { "+1300" }.into();
        let far = DateStyle::parse("human").unwrap().format_at(&far, now);
        assert!(far.ends_with(" +1300") || far.ends_with(" +1200"), "{far}");
        // The local zone of a date can be another one than that of now.
        let summer = Signature {
            timezone: "+1300".into(),
            ..sig(now - 3 * DAY)
        };
        assert_eq!(super::human(&summer, now, true), "Sat 13:40");
    }

    #[test]
    fn formats_that_are_read() {
        for spec in [
            "relative",
            "human",
            "iso-local",
            "local",
            "unix-local",
            "format:",
            "auto:x",
        ] {
            assert!(DateStyle::parse(spec).is_ok(), "{spec}");
        }
        for spec in [
            "",
            "normal",
            "ISO",
            "rel",
            "local-local",
            "format",
            "format-local",
        ] {
            assert!(DateStyle::parse(spec).is_err(), "{spec}");
        }
    }

    fn sig(ts: i64) -> Signature {
        Signature {
            name: "n".into(),
            email: "e".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        }
    }

    #[test]
    fn relative_wording() {
        // Ages on both sides of every limit, and git 2.43.0's words for them.
        for (age, words) in [
            (-1, "in the future"),
            (0, "0 seconds ago"),
            (1, "1 second ago"),
            (89, "89 seconds ago"),
            (90, "2 minutes ago"),
            (149, "2 minutes ago"),
            (150, "3 minutes ago"),
            (3600, "60 minutes ago"),
            (5369, "89 minutes ago"),
            (5370, "2 hours ago"),
            (127_769, "35 hours ago"),
            (127_770, "2 days ago"),
            (13 * DAY, "13 days ago"),
            (14 * DAY, "2 weeks ago"),
            (18 * DAY, "3 weeks ago"),
            (69 * DAY, "10 weeks ago"),
            (70 * DAY, "2 months ago"),
            (75 * DAY, "3 months ago"),
            (364 * DAY, "12 months ago"),
            (365 * DAY, "1 year ago"),
            (380 * DAY, "1 year ago"),
            (381 * DAY, "1 year, 1 month ago"),
            (411 * DAY, "1 year, 2 months ago"),
            (715 * DAY, "2 years ago"),
            (746 * DAY, "2 years, 1 month ago"),
            (1809 * DAY, "4 years, 11 months ago"),
            (1810 * DAY, "5 years ago"),
            (2006 * DAY, "5 years ago"),
            (2007 * DAY, "6 years ago"),
        ] {
            assert_eq!(relative(2_000_000_000 - age, 2_000_000_000), words, "{age}");
        }
    }

    #[test]
    fn shapes() {
        let s = sig(1_700_025_200);
        assert_eq!(format("format:%Y-%m %H", &s).unwrap(), "2023-11 05");
        // The local form is the default one in the local zone, without the zone.
        let mut here = s.clone();
        here.timezone = local_zone(s.timestamp).0;
        let full = format("default", &here).unwrap();
        let local = format("local", &s).unwrap();
        assert_eq!(full, format!("{local} {}", here.timezone));
        assert_eq!(format("short", &s).unwrap(), "2023-11-15");
        assert!(format("bogus", &s).is_err());
        assert!(valid("iso-local"));
    }
}
