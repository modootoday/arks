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
    let part = |part: Option<&str>| part.and_then(|p| p.parse::<i64>().ok()).unwrap_or(0);
    sign * (part(d.get(..2)) * 60 + part(d.get(2..)))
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

impl Civil {
    /// The year and the number of the week of ISO 8601: it belongs to the year that has its
    /// Thursday.
    fn iso_week(&self) -> (i64, i64) {
        let thursday = i64::from(self.yday) + 3 - i64::from((self.wd + 6) % 7);
        let leap = |y: i64| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let length = |y: i64| 365 + i64::from(leap(y));
        let (year, day) = if thursday < 0 {
            (self.y - 1, thursday + length(self.y - 1))
        } else if thursday >= length(self.y) {
            (self.y + 1, thursday - length(self.y))
        } else {
            (self.y, thursday)
        };
        (year, day / 7 + 1)
    }
}

/// The last second of the year 2^31 + 1899. The C library has no date for a later one, and
/// arks shows none as far before 1970.
pub(crate) const LAST_SECOND: i64 = 67_768_036_191_676_799;

/// Whether the C library has a date for `ts` in the zone `tz`.
pub(crate) fn has_date(ts: i64, tz: &str) -> bool {
    let shown = ts.saturating_add(tz_minutes(tz) * 60);
    (-LAST_SECOND..=LAST_SECOND).contains(&shown)
}

/// `sig` with a time that can be shown: git takes the start of 1970 in UTC for one that the C
/// library has no date for.
pub(crate) fn with_date(sig: &Signature) -> Signature {
    let mut shown = sig.clone();
    if !has_date(sig.timestamp, &sig.timezone) {
        shown.timestamp = 0;
        shown.timezone = "+0000".to_string();
    }
    shown
}

/// Unix seconds shifted by `tz` (`+HHMM`) to civil fields. A time without a date has those of
/// 1970-01-01.
pub fn civil(ts: i64, tz: &str) -> Civil {
    let t = if has_date(ts, tz) {
        ts.saturating_add(tz_minutes(tz) * 60)
    } else {
        0
    };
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

pub(crate) fn now() -> i64 {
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

/// As on Unix, from the C library that git uses too, so that `TZ` is read as it reads it. The
/// library knows the years 1970 to 3000; other times get the zone of the nearest of them.
#[cfg(windows)]
fn local_time(ts: i64) -> (i64, String) {
    unsafe extern "C" {
        fn wcsftime(to: *mut u16, size: usize, format: *const u16, tm: *const libc::tm) -> usize;
    }
    let ts = ts.clamp(0, 32_535_215_999);
    let format = [u16::from(b'%'), u16::from(b'Z'), 0];
    let mut name = [0u16; 128];
    // SAFETY: `tm` may be all zeros and all pointers are valid for the calls; `name` is not
    // filled beyond its length, which the library returns.
    let (tm, length) = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_s(&mut tm, &ts) != 0 {
            return (0, "UTC".to_string());
        }
        let length = wcsftime(name.as_mut_ptr(), name.len(), format.as_ptr(), &tm);
        (tm, length)
    };
    // The local day is that of UTC, the one before or the one after.
    let utc = civil(ts, "+0000");
    let days = match (i64::from(tm.tm_wday) - i64::from(utc.wd)).rem_euclid(7) {
        6 => -1,
        days => days,
    };
    let seconds = |h: i64, m: i64, s: i64| (h * 60 + m) * 60 + s;
    let local = seconds(tm.tm_hour.into(), tm.tm_min.into(), tm.tm_sec.into());
    let utc = seconds(utc.h.into(), utc.mi.into(), utc.s.into());
    let name = String::from_utf16_lossy(&name[..length]);
    (days * 86_400 + local - utc, name)
}

#[cfg(not(any(unix, windows)))]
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

/// `text` in the form of `strftime`(3), with the fields, flags, widths and the modifiers `E`
/// and `O` of the GNU C library in the C locale. What is no conversion stays as it is.
///
/// Cite: <https://www.gnu.org/software/libc/manual/html_node/Formatting-Calendar-Time.html>.
///
/// A time without a date is shown as the start of 1970 in UTC.
pub fn strftime(fmt: &str, ts: i64, tz: &str) -> String {
    match has_date(ts, tz) {
        true => strftime_in(fmt, ts, tz, ""),
        false => strftime_in(fmt, 0, "+0000", ""),
    }
}

/// [`strftime`] with the name of the zone, which `%Z` shows. The time has to have a date.
fn strftime_in(fmt: &str, ts: i64, tz: &str, zone_name: &str) -> String {
    let civil = civil(ts, tz);
    // For a year before 1970 or after 2099 git shows one second before 1970, without its sign.
    let seconds = match civil.y {
        1970..=2099 => ts,
        _ if zone_name.is_empty() => -1 - tz_minutes(tz) * 60,
        _ => -1,
    };
    let time = if zone_name.is_empty() {
        // The library gets no more than the parts of a time in a recorded zone: with a flag, a
        // width or a modifier, `%z` and `%Z` are those of UTC, and `%s` takes the parts for
        // local time.
        let wall = ts + tz_minutes(tz) * 60;
        Broken {
            civil,
            ts: wall - local_offset(wall - local_offset(wall)),
            tz: "+0000",
            zone_name: "GMT",
        }
    } else {
        Broken {
            civil,
            ts,
            tz,
            zone_name,
        }
    };
    write_form(fmt, |rest| match rest.as_bytes().get(1) {
        Some(b's') => ((seconds as u64).to_string(), 2),
        Some(b'z') => (tz.to_string(), 2),
        Some(b'Z') => (zone_name.to_string(), 2),
        _ => time.conversion(rest),
    })
}

/// `form` with each conversion replaced by what `conversion` says for the text that begins
/// with it, together with the length of the conversion.
fn write_form(form: &str, conversion: impl Fn(&str) -> (String, usize)) -> String {
    let mut out = String::new();
    let mut rest = form;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let (text, len) = conversion(&rest[start..]);
        out.push_str(&text);
        rest = &rest[start + len..];
    }
    out + rest
}

/// What a larger width in a format counts as.
const MAX_WIDTH: usize = 10_000_000;

/// How one conversion is to be written.
#[derive(Clone, Copy, Default)]
struct Look {
    /// `_`, `-` or `0`: fill with spaces, not at all, or with zeros.
    fill: Option<char>,
    upper: bool,
    /// `#`: the other case than usual.
    swap: bool,
    width: usize,
}

impl Look {
    /// `text` filled up to the width on its left.
    fn text(self, text: &str) -> String {
        let text = if self.upper {
            text.to_uppercase()
        } else {
            text.to_string()
        };
        let fill = if self.fill == Some('0') { '0' } else { ' ' };
        self.filled(text, fill, 0)
    }

    /// `value` in at least `digits` digits; `fill` is put before it when no flag says else.
    fn number(self, value: i64, digits: usize, fill: char) -> String {
        let fill = match self.fill {
            Some('_' | '-') => ' ',
            Some('0') => '0',
            _ => fill,
        };
        self.filled(value.to_string(), fill, digits)
    }

    fn filled(self, text: String, fill: char, least: usize) -> String {
        let least = if self.fill == Some('-') { 0 } else { least };
        let missing = self.width.max(least).saturating_sub(text.chars().count());
        fill.to_string().repeat(missing) + &text
    }
}

/// A time in its parts.
struct Broken<'a> {
    civil: Civil,
    ts: i64,
    tz: &'a str,
    zone_name: &'a str,
}

impl Broken<'_> {
    /// What the conversion at the begin of `text` shows, and how long it is.
    fn conversion(&self, text: &str) -> (String, usize) {
        let mut look = Look::default();
        let mut chars = text.char_indices().skip(1).peekable();
        while let Some((_, flag)) = chars.next_if(|(_, c)| "_-0^#".contains(*c)) {
            match flag {
                '^' => look.upper = true,
                '#' => look.swap = true,
                _ => look.fill = Some(flag),
            }
        }
        while let Some((_, digit)) = chars.next_if(|(_, c)| c.is_ascii_digit()) {
            let digit = digit.to_digit(10).unwrap_or(0) as usize;
            look.width = (look.width * 10 + digit).min(MAX_WIDTH);
        }
        let modifier = chars.next_if(|(_, c)| matches!(c, 'E' | 'O'));
        let Some((at, kind)) = chars.next() else {
            return (text.to_string(), text.len());
        };
        let end = at + kind.len_utf8();
        let allowed = match modifier {
            None => true,
            Some((_, 'E')) => "cCnpPrRstTuxXyYzZ%".contains(kind),
            Some(_) => !"aAcDFxXY".contains(kind),
        };
        let shown = self.field(kind, look).filter(|_| allowed);
        let as_it_is = || look.text(&text[..end]);
        (shown.unwrap_or_else(as_it_is), end)
    }

    /// The field `kind`, or `None` if there is no such one.
    fn field(&self, kind: char, look: Look) -> Option<String> {
        let c = &self.civil;
        let plain = |form: &str| write_form(form, |rest| self.conversion(rest));
        let hour = i64::from(if c.h.is_multiple_of(12) { 12 } else { c.h % 12 });
        let half = if c.h < 12 { "AM" } else { "PM" };
        let named = |name: &str| {
            let upper = look.upper || look.swap;
            Look { upper, ..look }.text(name)
        };
        let small = |name: &str| {
            let upper = false;
            Look { upper, ..look }.text(&name.to_lowercase())
        };
        let two = |value: u32| look.number(i64::from(value), 2, '0');
        let spaced = |value: i64| look.number(value, 2, ' ');
        let (week_year, week) = c.iso_week();
        Some(match kind {
            '%' => look.text("%"),
            'n' => look.text("\n"),
            't' => look.text("\t"),
            'a' => named(WD[c.wd as usize]),
            'A' => named(WDL[c.wd as usize]),
            'b' | 'h' => named(MO[(c.mo - 1) as usize]),
            'B' => named(MOL[(c.mo - 1) as usize]),
            'c' => look.text(&plain("%a %b %e %H:%M:%S %Y")),
            'D' | 'x' => look.text(&plain("%m/%d/%y")),
            'F' => look.text(&plain("%Y-%m-%d")),
            'R' => look.text(&plain("%H:%M")),
            'r' => look.text(&plain("%I:%M:%S %p")),
            'T' | 'X' => look.text(&plain("%H:%M:%S")),
            'p' if look.swap => small(half),
            'p' => look.text(half),
            'P' => small(half),
            'C' => look.number(c.y.div_euclid(100), 2, '0'),
            'd' => two(c.d),
            'e' => spaced(i64::from(c.d)),
            'g' => look.number(week_year.rem_euclid(100), 2, '0'),
            'G' => look.number(week_year, 1, '0'),
            'H' => two(c.h),
            'I' => look.number(hour, 2, '0'),
            'j' => look.number(i64::from(c.yday) + 1, 3, '0'),
            'k' => spaced(i64::from(c.h)),
            'l' => spaced(hour),
            'm' => two(c.mo),
            'M' => two(c.mi),
            's' => look.number(self.ts, 1, ' '),
            'S' => two(c.s),
            'u' => look.number(i64::from((c.wd + 6) % 7 + 1), 1, '0'),
            'U' => two((c.yday + 7 - c.wd) / 7),
            'V' => look.number(week, 2, '0'),
            'w' => look.number(i64::from(c.wd), 1, '0'),
            'W' => two((c.yday + 7 - (c.wd + 6) % 7) / 7),
            'y' => look.number(c.y.rem_euclid(100), 2, '0'),
            'Y' => look.number(c.y, 1, '0'),
            'z' => {
                let sign = if self.tz.starts_with('-') { "-" } else { "+" };
                let hhmm = self.tz[1..].parse().unwrap_or(0);
                look.text(sign) + &look.number(hhmm, 4, '0')
            }
            'Z' if look.swap => small(self.zone_name),
            'Z' => look.text(self.zone_name),
            _ => return None,
        })
    }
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
            Shape::Human => human(&with_date(&shown), now, self.local),
            Shape::Strftime(text) => {
                let shown = with_date(&shown);
                strftime_in(text, shown.timestamp, &shown.timezone, &zone_name)
            }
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
    fn formats_are_those_of_the_c_library() {
        // Sunday 2017-01-01 is in the last ISO week of 2016. The texts are those of git 2.43.0.
        let shown = |form: &str| strftime(form, 1_483_228_800, "+0000");
        assert_eq!(shown("%G-W%V-%u %g %U %W %w"), "2016-W52-7 16 01 00 0");
        assert_eq!(
            shown("%-d|%_d|%5d|%_5d|%05e|%e"),
            "1| 1|00001|    1|00001| 1"
        );
        assert_eq!(
            shown("%^a|%#B|%#p|%^P|%6b|%06b"),
            "SUN|JANUARY|am|am|   Jan|000Jan"
        );
        assert_eq!(
            shown("%-Y %_5Y %C %^c"),
            "2017  2017 20 SUN JAN  1 00:00:00 2017"
        );
        assert_eq!(shown("%Ey %EY %Od %OH"), "17 2017 01 00");
        assert_eq!(shown("%Ed|%OY|%E|%O|%q|%5q|%"), "%Ed|%OY|%E|%O|%q|  %5q|%");
        assert_eq!(shown("%z|%Z|%_z|%5Z"), "+0000||+   0|  GMT");
        // Monday 2018-12-31 is in the first ISO week of 2019.
        assert_eq!(strftime("%G-W%V-%u", 1_546_214_400, "+0000"), "2019-W01-1");
    }

    #[test]
    fn a_width_has_an_end() {
        let shown = |form: &str| strftime(form, 1_483_228_800, "+0000").len();
        assert_eq!(shown("%5000Y"), 5000);
        assert_eq!(shown("%99999999999999999999Y"), MAX_WIDTH);
    }

    #[test]
    fn every_number_can_be_formatted() {
        let shown = |at: i64, zone: &str| strftime("%Y-%m-%d %H:%M %z", at, zone);
        for at in [i64::MAX, i64::MIN, 2 * LAST_SECOND, -2 * LAST_SECOND] {
            for zone in ["+0000", "+1400", "-1200"] {
                assert_eq!(shown(at, zone), "1970-01-01 00:00 +0000", "{at} {zone}");
            }
        }
        assert_eq!(shown(LAST_SECOND + 1, "+0000"), "1970-01-01 00:00 +0000");
    }

    #[test]
    fn a_time_without_a_date_is_shown_as_the_first_one() {
        let shown = |at: i64, zone: &str, spec: &str| {
            let timezone = zone.to_string();
            let sig = Signature {
                timezone,
                ..sig(at)
            };
            DateStyle::parse(spec).unwrap().format(&sig)
        };
        for at in [i64::MAX, LAST_SECOND + 1] {
            for (spec, text) in [
                ("iso", "1970-01-01 00:00:00 +0000"),
                ("iso-strict", "1970-01-01T00:00:00+00:00"),
                ("rfc", "Thu, 1 Jan 1970 00:00:00 +0000"),
                ("short", "1970-01-01"),
                ("default", "Thu Jan 1 00:00:00 1970 +0000"),
                ("local", "Thu Jan 1 00:00:00 1970"),
                ("human", "Jan 1 1970"),
                ("relative", "in the future"),
                ("format:%F %T %z %s", "1970-01-01 00:00:00 +0000 0"),
            ] {
                assert_eq!(shown(at, "+0000", spec), text, "{at} {spec}");
            }
            assert_eq!(shown(at, "+0000", "raw"), format!("{at} +0000"));
        }
        for at in [i64::MAX, i64::MIN, 0] {
            for zone in ["+2359", "-2359", "+9999", "-9999"] {
                for spec in [
                    "iso",
                    "rfc",
                    "human",
                    "human-local",
                    "local",
                    "format:%c%G%s",
                ] {
                    shown(at, zone, spec);
                }
            }
        }
        // The seconds of a year after 2099.
        assert_eq!(shown(4_102_444_799, "-0900", "format:%s"), "4102444799");
        assert_eq!(
            shown(4_102_444_799, "+0900", "format:%s"),
            "18446744073709519215"
        );
    }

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
