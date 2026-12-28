//! Dates as people write them: `2 days ago`, `last friday`, `june 5 at 10:30`, RFC 2822,
//! ISO 8601 and Unix times.
//!
//! A text with a whole date and a time of day names one moment, see [`exact`]; words around
//! it do not count. Any other text changes the present time step by step, see [`read`].
//! What is not known is passed over. A date without a zone is in the zone of the system.
//!
//! Cite: DATE FORMATS in <https://git-scm.com/docs/git-commit>, `<refname>@{<date>}` in
//! <https://git-scm.com/docs/gitrevisions>. What the documents leave open is as git 2.56.1
//! answers, see the table in the tests.

use super::date_spec::{Civil, LAST_SECOND, civil, has_date, local_offset, zone_text};

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const WEEKDAYS: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];
/// Words that stand for a number, which is their place here; `last` is another one for 1.
const NUMBERS: [&str; 11] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];
const UNITS: [(&str, i64); 5] = [
    ("second", 1),
    ("minute", MINUTE),
    ("hour", HOUR),
    ("day", DAY),
    ("week", 7 * DAY),
];
/// The hours east of Greenwich of every zone name that git 2.43.0 reads.
const ZONES: [(i64, &str); 23] = [
    (-12, "idl"),
    (-11, "nt"),
    (-10, "cat hst"),
    (-9, "hdt yst"),
    (-8, "pst ydt"),
    (-7, "mst pdt"),
    (-6, "cst mdt"),
    (-5, "cdt est"),
    (-4, "edt"),
    (-3, "ast"),
    (-2, "adt"),
    (-1, "wat"),
    (0, "gmt utc wet z"),
    (1, "bst cet fwt met mew"),
    (2, "ces cest eet fst mes mest"),
    (3, "ees eest"),
    (7, "was wast"),
    (8, "cct wad wadt"),
    (9, "jst"),
    (10, "eas east gst"),
    (11, "ead eadt"),
    (12, "nzs nzst nzt"),
    (13, "nzd nzdt"),
];

/// Unix times from here on are read without a mark.
const FIRST_PLAIN_TIME: u64 = 100_000_000;
/// The start of the year 2100.
const END_OF_TIMES: i64 = 4_102_444_800;
/// How far ahead a date with the month first may lie before the day is taken to be first.
const NEAR_DAYS: i64 = 10;

/// Days since 1970-01-01 in the Gregorian calendar. A day beyond its month counts on.
fn days(year: i64, month: i64, day: i64) -> i64 {
    // Years from March on have the leap day at their end.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let leap_days = year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    365 * year + leap_days + (153 * month + 2) / 5 + day - 719_469
}

/// Two digits stand for 1970 to 1999 or 2000 to 2037, and a number below 0 counts back from
/// 2000.
fn full_year(year: i64) -> Option<i64> {
    match year {
        -30..=37 => Some(year + 2000),
        70..=99 => Some(year + 1900),
        1970..=2099 => Some(year),
        _ => None,
    }
}

/// Whether `word` is `name` or its first three letters or more.
fn shortens(word: &str, name: &str) -> bool {
    word.len() >= 3 && name.starts_with(word)
}

fn zone_named(word: &str) -> Option<i64> {
    let of_name = |(_, names): &&(i64, &str)| names.split(' ').any(|name| name == word);
    ZONES.iter().find(of_name).map(|(hours, _)| hours * HOUR)
}

/// A number with the count of its digits.
#[derive(Clone, Copy)]
struct Number {
    value: i64,
    digits: usize,
}

/// The digits at the start of `text`.
fn number(text: &str) -> Option<Number> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    // Without digits, or with too many of them, this is none.
    let value = text[..digits].parse().ok()?;
    Some(Number { value, digits })
}

/// `digits` as a count of units: git keeps the low 32 bits of the number, with their sign, and
/// of a number that 64 bits do not hold those of the largest one.
fn count(digits: &str) -> i64 {
    i64::from(digits.parse().unwrap_or(u64::MAX) as i32)
}

/// Up to three numbers of which each follows the one before after the byte `between`, and
/// the length of it all.
fn numbers(text: &str, between: u8) -> (Vec<Number>, usize) {
    let mut found = Vec::new();
    let mut end = 0;
    while let Some(next) = number(&text[end..]) {
        found.push(next);
        end += next.digits;
        let more = text.as_bytes().get(end..end + 2);
        if found.len() == 3 || !more.is_some_and(|m| m[0] == between && m[1].is_ascii_digit()) {
            break;
        }
        end += 1;
    }
    (found, end)
}

/// `+0900`, `+09` or `+09:00` at the start of `text`: seconds east of Greenwich and length.
fn zone_number(text: &str) -> Option<(i64, usize)> {
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (parts, len) = numbers(&text[1..], b':');
    let (hours, minutes) = match parts[..] {
        [all] if all.digits == 4 => (all.value / 100, all.value % 100),
        [hours] if hours.digits == 2 => (hours.value, 0),
        [hours, minutes] if hours.digits == 2 && minutes.digits == 2 => {
            (hours.value, minutes.value)
        }
        _ => return None,
    };
    let known = hours < 24 && minutes < 60;
    known.then_some((sign * (hours * HOUR + minutes * MINUTE), len + 1))
}

/// Which parts of the date the text has named so far.
#[derive(Clone, Copy, Default)]
struct Named {
    year: bool,
    month: bool,
    day: bool,
}

struct Reader {
    now: Civil,
    /// The time of day at present.
    now_time: i64,
    year: i64,
    month: i64,
    day: i64,
    /// Seconds since midnight.
    time: i64,
    weekday: i64,
    /// Seconds east of Greenwich at the last moment that was fixed.
    offset: i64,
    named: Named,
    /// A number whose meaning the next word may give.
    pending: Option<Number>,
    /// Only what belongs to a whole date counts.
    exact: bool,
    clock: bool,
    half_day: bool,
    zone: Option<i64>,
    /// The parts are those of a Unix time, in UTC.
    unix: bool,
    /// The time of day is that of the day before, unless the text names a day.
    day_before: bool,
    /// Something in the text was a date.
    known: bool,
}

impl Reader {
    fn new(now: i64, exact: bool) -> Self {
        let offset = local_offset(now);
        let civil = civil(now + offset, "+0000");
        let mut reader = Self {
            now: civil,
            now_time: (now + offset).rem_euclid(DAY),
            year: 0,
            month: 0,
            day: 0,
            time: 0,
            weekday: 0,
            offset,
            named: Named::default(),
            pending: None,
            exact,
            clock: false,
            half_day: false,
            zone: None,
            unix: false,
            day_before: false,
            known: false,
        };
        reader.set(now);
        reader
    }

    /// Go to the moment `at`.
    fn set(&mut self, at: i64) {
        self.offset = local_offset(at);
        let civil = civil(at + self.offset, "+0000");
        self.year = civil.y;
        self.month = i64::from(civil.mo);
        self.day = i64::from(civil.d);
        self.time = (at + self.offset).rem_euclid(DAY);
        self.weekday = i64::from(civil.wd);
    }

    /// Seconds since 1970 on the clock of the zone.
    fn on_the_clock(&self) -> i64 {
        // A month alone is the last one of that name.
        let last_year = !self.unix && !self.named.year && self.month > i64::from(self.now.mo);
        days(self.year - i64::from(last_year), self.month, self.day) * DAY + self.time
    }

    fn moment(&self) -> i64 {
        self.on_the_clock() - self.offset
    }

    /// Go back by `seconds`, of which git keeps the low 32 bits with their sign. The date is
    /// settled then: later numbers do not change it.
    fn go_back(&mut self, seconds: i64) {
        self.set(self.moment() - i64::from(seconds as i32));
        self.settle();
    }

    /// Go to the day before if the time of day asks for it and the text named no day.
    fn settle_day(&mut self) {
        if std::mem::take(&mut self.day_before) && !self.named.day {
            self.go_back(DAY);
        }
    }

    /// `today` and `yesterday` are days of this month, or of the one that the text named.
    fn go_to_today(&mut self) {
        self.pending = None;
        self.day = i64::from(self.now.d);
        self.named.day = true;
    }

    fn settle(&mut self) {
        self.named = Named {
            year: true,
            month: true,
            day: true,
        };
    }

    /// Give the pending number the first meaning that is free: year, day, month, short year.
    fn place_pending(&mut self) {
        let Some(Number { value, digits }) = self.pending.take() else {
            return;
        };
        if digits == 4 {
            if !self.named.year && (1970..=2099).contains(&value) {
                self.year = value;
                self.named.year = true;
            }
        } else if value == 0 {
        } else if (1..=31).contains(&value) && !self.named.day {
            self.day = value;
            self.named.day = true;
        } else if (1..=12).contains(&value) && !self.named.month {
            self.month = value;
            self.named.month = true;
        } else if !self.named.year
            && !self.exact
            && (value > 0 || self.named.day && self.named.month)
            && let Some(year) = full_year(value)
        {
            self.year = year;
            self.named.year = true;
        }
    }

    fn read(&mut self, text: &str) {
        let text = text.to_ascii_lowercase();
        let mut rest = text.as_str();
        while let Some(first) = rest.chars().next() {
            let len = match first {
                '0'..='9' => self.read_digits(rest),
                'a'..='z' => self.read_letters(rest),
                '+' | '-' => match zone_number(rest) {
                    // Between a date and its time, a minus may stand before a part of the date.
                    Some((zone, len))
                        if self.exact
                            && (first == '+' || self.clock || self.unix || self.is_untouched()) =>
                    {
                        self.zone = Some(zone);
                        len
                    }
                    _ => 1,
                },
                _ => first.len_utf8(),
            };
            rest = &rest[len..];
        }
        self.place_pending();
        self.settle_day();
    }

    /// Read what starts with a digit; how long it is.
    fn read_digits(&mut self, text: &str) -> usize {
        self.known = true;
        if let Some(len) = self.read_compact(text) {
            return len;
        }
        let (parts, len) = numbers(text, b':');
        if parts.len() > 1 && self.read_clock(&parts) {
            return len;
        }
        for between in *b"-/." {
            let (parts, len) = numbers(text, between);
            if parts.len() > 1 && self.read_date(&parts, between) {
                return len;
            }
        }
        let len = text.bytes().take_while(u8::is_ascii_digit).count();
        let digits = &text[..len];
        if self.exact {
            self.read_exact_number(digits);
        } else {
            self.place_pending();
            // `002` is neither a count nor a day.
            if len < 3 || !digits.starts_with('0') {
                self.pending = Some(Number {
                    value: count(digits),
                    digits: len,
                });
            }
        }
        len
    }

    /// A number in a text with a whole date: a Unix time if nothing is known yet, a zone before
    /// or behind one or behind the year and the time, a year, or a part of the date.
    fn read_exact_number(&mut self, digits: &str) {
        self.place_pending();
        let value = digits.parse::<u64>().unwrap_or(u64::MAX);
        let is_year = !self.named.year && (1970..=2099).contains(&value);
        if value >= FIRST_PLAIN_TIME && self.is_untouched() {
            self.start_from(value as i64);
        } else if digits.len() == 4
            && !is_year
            && (self.unix || self.clock && self.named.year || self.is_untouched())
            && let Some((zone, _)) = zone_number(&format!("+{digits}"))
        {
            self.zone = Some(zone);
        } else if let Ok(value) = i64::try_from(value)
            && matches!(digits.len(), 1 | 2 | 4)
        {
            let digits = digits.len();
            self.pending = Some(Number { value, digits });
        }
    }

    /// Whether the text named no part of a date or a time so far.
    fn is_untouched(&self) -> bool {
        let Named { year, month, day } = self.named;
        !(year || month || day || self.clock || self.half_day)
    }

    /// Take the parts of the Unix time `at` in UTC. Only another year can change its date.
    fn start_from(&mut self, at: i64) {
        self.named.month = true;
        self.named.day = true;
        if !has_date(at, "+0000") {
            return;
        }
        let civil = civil(at, "+0000");
        self.year = civil.y;
        self.month = i64::from(civil.mo);
        self.day = i64::from(civil.d);
        self.time = at.rem_euclid(DAY);
        self.unix = true;
    }

    /// `20231110T103000`, also with fewer parts of the time or with a space.
    fn read_compact(&mut self, text: &str) -> Option<usize> {
        let date = number(text).filter(|date| date.digits == 8)?;
        let time = number(text.get(9..)?)?;
        let between = text.as_bytes()[8];
        let is_time = match between {
            b't' => matches!(time.digits, 2 | 4 | 6),
            b' ' => time.digits == 6,
            _ => false,
        };
        let of = |place| Number {
            value: date.value / place % 100,
            digits: 2,
        };
        let year = Number {
            value: date.value / 10_000,
            digits: 4,
        };
        let read = is_time
            && self.read_date(&[year, of(100), of(1)], b'-')
            && self.read_compact_time(time);
        read.then_some(9 + time.digits)
    }

    /// `10`, `1030` or `103015`.
    fn read_compact_time(&mut self, time: Number) -> bool {
        let hhmmss = time.value * 100i64.pow(3 - time.digits as u32 / 2);
        let parts = [hhmmss / 10_000, hhmmss / 100 % 100, hhmmss % 100];
        self.read_clock(&parts.map(|value| Number { value, digits: 2 }))
    }

    fn read_clock(&mut self, parts: &[Number]) -> bool {
        let part = |i: usize| parts.get(i).map_or(0, |part| part.value);
        if part(0) > 24 || part(1) > 59 || part(2) > 60 {
            return false;
        }
        self.place_pending();
        self.time = part(0) * HOUR + part(1) * MINUTE + part(2);
        self.clock = true;
        true
    }

    /// Two or three parts of a date. The year may be first or last. With `.` the day comes
    /// before the month, else after it, unless that is no date or one too far ahead. Only a
    /// date that begins with the year, or has a time of day, may lie far ahead.
    fn read_date(&mut self, parts: &[Number], between: u8) -> bool {
        let values: Vec<i64> = parts.iter().map(|part| part.value).collect();
        // Next to a month and a day, 70 alone is not read as a year.
        let full_year = |year| full_year(year).filter(|_| year != 70);
        let last_year = |last: &[i64]| match last {
            [year, ..] => full_year(*year),
            [] => Some(self.now.y),
        };
        let (readings, near) = match values[..] {
            [year, a, b] if year > 70 => {
                ([(full_year(year), a, b), (full_year(year), b, a)], false)
            }
            [day, month, ref last @ ..] if between == b'.' => {
                let year = last_year(last);
                ([(year, month, day), (year, day, month)], !self.exact)
            }
            [month, day, ref last @ ..] => {
                let year = last_year(last);
                ([(year, month, day), (year, day, month)], !self.exact)
            }
            _ => return false,
        };
        let today = days(self.now.y, i64::from(self.now.mo), i64::from(self.now.d));
        let found = readings.into_iter().find_map(|(year, month, day)| {
            let valid = (1..=12).contains(&month) && (1..=31).contains(&day);
            let year = year.filter(|_| valid)?;
            (!near || days(year, month, day) <= today + NEAR_DAYS).then_some((year, month, day))
        });
        let Some((year, month, day)) = found else {
            return false;
        };
        self.place_pending();
        if parts.len() == 3 {
            self.year = year;
            self.named.year = true;
        }
        self.month = month;
        self.day = day;
        self.named.month = true;
        self.named.day = true;
        true
    }

    /// Read what starts with a letter; how long it is.
    fn read_letters(&mut self, text: &str) -> usize {
        let len = text.bytes().take_while(u8::is_ascii_lowercase).count();
        let (word, rest) = text.split_at(len);
        if word == "t"
            && self.named.day
            && let Some(time) = number(rest).filter(|time| matches!(time.digits, 2 | 4 | 6))
            && !rest[time.digits..].starts_with(':')
            && self.read_compact_time(time)
        {
            return len + time.digits;
        }
        // A word that a digit follows at once is none.
        if !rest.starts_with(|c: char| c.is_ascii_digit()) {
            self.read_word(word);
        }
        len
    }

    fn read_word(&mut self, word: &str) {
        let month = MONTHS.iter().position(|name| shortens(word, name));
        if let Some(month) = month {
            self.month = month as i64 + 1;
            self.named.month = true;
            self.known = true;
        } else if let "am" | "pm" = word {
            self.known = true;
            self.read_half_day(word == "pm");
        } else if let Some(zone) = zone_named(word) {
            self.zone = Some(zone);
        } else if !self.exact {
            self.read_free_word(word);
        }
    }

    /// `am` and `pm`, for the number before them or for the time so far.
    fn read_half_day(&mut self, afternoon: bool) {
        let hour = self.pending.take().filter(|hour| hour.value != 0);
        let time = hour.map_or(self.time, |hour| hour.value % 24 * HOUR);
        self.time = time % (12 * HOUR) + i64::from(afternoon) * 12 * HOUR;
        self.half_day |= afternoon || hour.is_some();
    }

    /// Words that count from the present or from what the text named before.
    fn read_free_word(&mut self, word: &str) {
        let of_day: Option<i64> = match word {
            "midnight" => Some(0),
            "noon" => Some(12),
            "tea" => Some(17),
            _ => None,
        };
        let number = match word {
            "last" => Some(1),
            _ => NUMBERS.iter().position(|name| *name == word),
        };
        self.known |= of_day.is_some()
            || number.is_some()
            || matches!(word, "now" | "never" | "today" | "yesterday");
        if let Some(hour) = of_day {
            self.place_pending();
            // The last one, seen from the time so far.
            self.day_before |= !self.named.day && self.time < hour * HOUR;
            self.time = hour * HOUR;
        } else if let Some(value) = number {
            // `5 last month` is five months ago.
            if self.pending.is_none_or(|pending| pending.value == 0) {
                self.pending = Some(Number {
                    value: value as i64,
                    digits: 1,
                });
            }
        } else if word == "never" {
            self.pending = None;
            self.set(0);
            self.settle();
        } else if word == "now" {
            self.pending = None;
            self.settle_day();
            self.go_back(0);
        } else if word == "today" {
            self.go_to_today();
            // Without a time of day it begins at midnight.
            if self.time == self.now_time {
                self.time = 0;
            }
            self.go_back(0);
        } else if word == "yesterday" {
            self.go_to_today();
            self.go_back(DAY);
        } else {
            self.read_unit(word);
        }
    }

    /// A unit of time or a weekday, which go back as often as the number before them says.
    fn read_unit(&mut self, word: &str) {
        let one = word.strip_suffix('s').unwrap_or(word);
        let weekday = WEEKDAYS
            .iter()
            .position(|name| shortens(word, name) || *name == one);
        let unit = UNITS.iter().find(|(name, _)| *name == one);
        let months = match one {
            "month" => Some(1),
            "year" => Some(12),
            _ => None,
        };
        if weekday.is_none() && unit.is_none() && months.is_none() {
            return;
        }
        let Some(count) = self.pending.take().map(|number| number.value) else {
            return;
        };
        if count == 0 {
        } else if let Some((_, seconds)) = unit {
            self.go_back(count * seconds);
        } else if let Some(months) = months {
            self.settle_day();
            self.go_back(0);
            let month = self.year * 12 + self.month - 1 - months * count;
            let year = month.div_euclid(12);
            self.year = if year < 1900 { self.now.y } else { year };
            self.month = month.rem_euclid(12) + 1;
        } else if let Some(weekday) = weekday {
            let since = (self.weekday - weekday as i64 - 1).rem_euclid(7) + 1;
            self.go_back((since + 7 * (count - 1)) * DAY);
        }
    }
}

/// The moment that the clock of the system's zone shows as `time`: the first one of two, and
/// for a time that is left out what it would be without the change.
fn from_the_clock(time: i64) -> i64 {
    let before = time - local_offset(time - DAY);
    let after = time - local_offset(time + DAY);
    let shows = |at: i64| at + local_offset(at) == time;
    if !shows(before) && shows(after) {
        after
    } else {
        before
    }
}

/// The zone of the system at the moment `at`, as `+HHMM`.
pub(crate) fn system_zone(at: i64) -> String {
    zone_text(local_offset(at))
}

/// `@<unix time> <zone>`, for any time.
fn marked(text: &str) -> Option<(i64, i64)> {
    let text = text.strip_prefix('@')?;
    let time = number(text)?;
    let (zone, _) = zone_number(text[time.digits..].strip_prefix(' ')?)?;
    Some((time.value, zone))
}

/// The moment that `text` names with a whole date and a time of day, or as a Unix time, and
/// its zone as `+HHMM`: the one in the text, or that of the system.
pub(crate) fn exact(text: &str) -> Option<(i64, String)> {
    if let Some((at, zone)) = marked(text.trim()) {
        return Some((at, zone_text(zone)));
    }
    let mut reader = Reader::new(0, true);
    reader.now = Reader::new(now(), true).now;
    reader.read(text);
    let Named { year, month, day } = reader.named;
    let at = if reader.unix {
        // Git knows no year before 1970 or after 2099.
        Some(reader.on_the_clock()).filter(|at| (0..END_OF_TIMES).contains(at))?
    } else if year && month && day && reader.clock {
        let time = reader.on_the_clock();
        match reader.zone {
            Some(zone) => time - zone,
            None => from_the_clock(time),
        }
    } else {
        return None;
    };
    let zone = reader.zone.unwrap_or_else(|| local_offset(at));
    Some((at, zone_text(zone)))
}

/// The moment that `text` means, seen from `now`, its zone, and whether anything in it was a
/// date.
fn read_at(text: &str, now: i64) -> (i64, String, bool) {
    if let Some((at, zone)) = exact(text) {
        return (at, zone, true);
    }
    let mut reader = Reader::new(now, false);
    reader.read(text);
    let at = reader.moment();
    (at, system_zone(at), reader.known)
}

/// The moment that `text` means. A text that means nothing is the present, as in git.
pub(crate) fn read(text: &str) -> i64 {
    read_at(text, now()).0
}

/// Whether `text` means a time before the present. A text that means nothing does not.
pub(crate) fn is_past(text: &str) -> bool {
    let now = now();
    read_at(text, now).0 < now
}

/// The moment that `text` means and its zone as `+HHMM`, or `None` when nothing in it is a
/// date.
pub(crate) fn read_known(text: &str) -> Option<(i64, String)> {
    let (at, zone, known) = read_at(text, now());
    known.then_some((at, zone))
}

/// The moment and the zone for `commit --date`, or the text that git calls invalid. A date in
/// words has to be a Unix time that [`exact`] reads, so `never` and dates before March 1973
/// are refused.
pub(crate) fn author_date(text: &str) -> Result<(i64, String), String> {
    if let Some(date) = exact(text) {
        return Ok(date);
    }
    let (at, zone) = read_known(text).ok_or(text)?;
    let unix = format!("@{}", at as u64);
    match exact(&unix) {
        Some(_) => Ok((at, zone)),
        None => Err(unix),
    }
}

/// What `rev-parse` makes of `--since`, `--after`, `--until` and `--before`: the option with
/// a Unix time. Cite: <https://git-scm.com/docs/git-rev-parse>.
pub(crate) fn age_limit(option: &str) -> Option<String> {
    let (name, text) = option.split_once('=')?;
    let limit = match name {
        "--since" | "--after" => "--max-age",
        "--until" | "--before" => "--min-age",
        _ => return None,
    };
    // Git shows a time before 1970 without its sign.
    Some(format!("{limit}={}", read(text) as u64))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().min(LAST_SECOND as u64) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2023-11-15 12:45:30, a Wednesday.
    const NOW: i64 = 1_700_052_330;

    /// What git 2.56.1 answers in UTC at [`NOW`]; without a time it is that of `NOW`.
    const TABLE: &str = "\
now => 2023-11-15
yesterday => 2023-11-14
noon => 2023-11-15 12:00:00
midnight => 2023-11-15 00:00:00
tea => 2023-11-14 17:00:00
never => 1970-01-01 00:00:00
10:30 => 2023-11-15 10:30:00
10:30:15 => 2023-11-15 10:30:15
10am => 2023-11-15 10:00:00
10 am => 2023-11-15 10:00:00
12am => 2023-11-15 00:00:00
12pm => 2023-11-15 12:00:00
0am => 2023-11-15 00:45:30
10:30 pm => 2023-11-15 22:30:00
noon yesterday => 2023-11-14 12:00:00
yesterday noon => 2023-11-14 12:00:00
yesterday 10:30 => 2023-11-14 10:30:00
last friday => 2023-11-10
friday => 2023-11-15
last wednesday => 2023-11-08
2 fridays ago => 2023-11-03
last week => 2023-11-08
last month => 2023-10-15
last year => 2022-11-15
2 days ago => 2023-11-13
2.days.ago => 2023-11-13
two days ago => 2023-11-13
ten years ago => 2013-11-15
1 day 2 hours ago => 2023-11-14 10:45:30
2 years 3 months ago => 2021-08-15
5 last month => 2023-06-15
10 1 month ago => 2023-10-10
3 foo days ago => 2023-11-12
5 => 2023-11-05
31 => 2023-12-01
32 => 2032-11-15
2015 => 2015-11-15
june => 2023-06-15
december => 2022-12-15
june 5 => 2023-06-05
5 june => 2023-06-05
june 5th 2020 => 2020-06-05
june 5 last year => 2018-06-15
jun 5 at 10:30 => 2023-06-05 10:30:00
june5 => 2023-11-05
5june => 2023-06-05
2023-11-10 => 2023-11-10
2023-11-10 10:30 => 2023-11-10 10:30:00
2023-11-10 10:30 +0900 => 2023-11-10 01:30:00
2023-11-10 noon => 2023-11-10 12:00:00
10.11.2023 => 2023-11-10
11/10/2023 => 2023-11-10
10/11/2023 => 2023-10-11
25/12/2022 => 2022-12-25
12/25/22 => 2022-12-25
11/25 => 2023-11-25
11/26 => 2026-11-11
12/1 => 2023-01-12
5/12 => 2023-05-12
5.12 => 2023-05-12
1.2.3 => 2003-02-01
23-1-1 => 2001-01-23
99-11-10 => 1999-11-10
2023-13-01 => 2023-01-13
2023-02-30 => 2023-03-02
20231110 => 2023-11-15
20231110T103000 => 2023-11-10 10:30:00
1500000000 => 2017-07-14 02:40:00
1500000000 noon => 2017-07-14 02:40:00
99999999 => 2023-11-15
june 5 10:30 +0900 => 2023-06-05 10:30:00
june 5 2020 10:30 EST => 2020-06-05 15:30:00
2023-06-05 10:30 yesterday => 2023-06-05 10:30:00
june last friday => 2023-06-10
noon tea => 2023-11-14 17:00:00
2020 yesterday => 2023-11-14
yesterday 2020 => 2023-11-14
june 5 yesterday => 2023-06-14
last year december => 2022-12-15
december last year => 2021-12-15
today => 2023-11-15 00:00:00
tea yesterday => 2023-11-14 17:00:00
tea today => 2023-11-15 17:00:00
10:30 today => 2023-11-15 10:30:00
today last month => 2023-10-15 00:00:00
june today => 2023-06-15 00:00:00
june 5 today => 2023-06-15 00:00:00
never yesterday => 1970-01-14 00:00:00
today 2 hours ago => 2023-11-14 22:00:00
2 days ago tea => 2023-11-13 17:00:00
tea 2 days ago => 2023-11-13 17:00:00
tea 3 hours ago => 2023-11-15 14:00:00
tea now => 2023-11-14 17:00:00
now tea => 2023-11-15 17:00:00
tea last month => 2023-10-14 17:00:00
last month tea => 2023-10-15 17:00:00
tea last thursday => 2023-11-09 17:00:00
june 5 tea => 2023-06-05 17:00:00
tea june => 2023-06-14 17:00:00
tea 5 => 2023-11-05 17:00:00
tea 2023-11-10 => 2023-11-10 17:00:00
tea tea yesterday => 2023-11-14 17:00:00
yesterday yesterday => 2023-11-14
5 today => 2023-11-15 00:00:00
today 3 => 2023-11-15 00:00:00
today 2020 => 2023-11-15 00:00:00
december today => 2022-12-15 00:00:00
december yesterday => 2022-12-14
never today 3 fridays ago => 1969-12-26 00:00:00
today last friday => 2023-11-10 00:00:00
2020 today => 2023-11-15 00:00:00
10:30 today 3 => 2023-11-15 10:30:00";

    #[test]
    fn answers_are_those_of_git() {
        if local_offset(NOW) != 0 || local_offset(0) != 0 {
            return;
        }
        for line in TABLE.lines() {
            let (text, expected) = line.split_once(" => ").unwrap();
            let shown = civil(read_at(text, NOW).0, "+0000");
            let time = format!("{:02}:{:02}:{:02}", shown.h, shown.mi, shown.s);
            let date = format!("{}-{:02}-{:02}", shown.y, shown.mo, shown.d);
            let shown = format!("{date} {time}");
            assert_eq!(shown.trim_end_matches(" 12:45:30"), expected, "{text}");
        }
    }

    #[test]
    fn a_count_has_32_bits() {
        if local_offset(NOW) != 0 {
            return;
        }
        for (text, expected) in [
            ("4102444800 seconds ago", NOW + 192_522_496),
            ("4294967297 days ago", NOW - DAY),
            ("4294967298 days ago", NOW - 2 * DAY),
            ("9223372036854775807 days ago", NOW + DAY),
            ("9223372036854775808 days ago", NOW),
            ("99999999999999999999 days ago", NOW + DAY),
            ("@9223372036854775808", NOW),
            ("4294967297 noon", NOW - 45_930 - 14 * DAY + 12 * HOUR),
            // 180,000,000,000 seconds are 3,906,340,864 and those are -388,626,432.
            ("50000000 hours ago", NOW + 388_626_432),
        ] {
            assert_eq!(read_at(text, NOW).0, expected, "{text}");
        }
    }

    #[test]
    fn no_number_is_too_large() {
        let numbers = [
            "4102444800",
            "2147483647",
            "9223372036854775807",
            "9223372036854775808",
            "99999999999999999999",
        ];
        let units = UNITS.map(|(name, _)| name);
        let others = [
            "month",
            "year",
            "am",
            "pm",
            "noon",
            "last month",
            "",
            "-1-1",
        ];
        for number in numbers {
            for unit in units.iter().chain(&WEEKDAYS).chain(&others) {
                for now in [0, LAST_SECOND] {
                    for text in [
                        format!("{number} {unit} ago"),
                        format!("{number}{unit}"),
                        format!("{number} {unit} {number} {unit}s ago"),
                        format!("@{number} {unit}"),
                    ] {
                        read_at(&text, now);
                    }
                }
            }
            for text in [
                format!("@{number} +0000"),
                format!("@{number} -2359"),
                format!("2020-01-01 10:30 {number}"),
                format!("{number}:{number}"),
            ] {
                read_at(&text, NOW);
            }
        }
    }

    #[test]
    fn a_whole_date_has_a_zone() {
        for (text, at, zone) in [
            ("2023-11-10 10:30 +0900", 1_699_579_800, "+0900"),
            ("2023-11-10T10:30:00.5+01:00", 1_699_608_600, "+0100"),
            ("Fri, 10 Nov 2023 10:30:00 GMT", 1_699_612_200, "+0000"),
            ("10 nov 2023 10:30 EDT", 1_699_626_600, "-0400"),
            ("1500000000 +0900", 1_500_000_000, "+0900"),
            ("@5 +0100", 5, "+0100"),
            ("@0 +0000", 0, "+0000"),
        ] {
            assert_eq!(exact(text), Some((at, zone.to_string())), "{text}");
        }
        for text in [
            "",
            "now",
            "5",
            "@5",
            "99999999",
            "99999999 +0000",
            "4102444800",
            "10:30",
            "2023-11-10",
            "2023-11-10 noon",
            "10 nov 23 10:30",
            "2023-11-10 25:00",
        ] {
            assert_eq!(exact(text), None, "{text}");
        }
    }

    #[test]
    fn a_text_without_a_date_is_told_apart() {
        for text in ["", "bogus", "day", "a day", "todays", "monday", "utc"] {
            assert_eq!(read_known(text), None, "{text}");
        }
        for text in [
            "1 day",
            "last monday",
            "foo 5",
            "june",
            "pm",
            "yesterday foo",
        ] {
            assert!(read_known(text).is_some(), "{text}");
        }
    }

    #[test]
    fn every_date_counts_from_the_same_day() {
        let mut expected = 0;
        for year in 1970..1973 {
            for month in 1..=12 {
                assert_eq!(days(year, month, 1), expected, "{year}-{month}");
                let civil = civil(expected * DAY, "+0000");
                assert_eq!((civil.y, i64::from(civil.mo), civil.d), (year, month, 1));
                expected += match month {
                    2 if year == 1972 => 29,
                    2 => 28,
                    4 | 6 | 9 | 11 => 30,
                    _ => 31,
                };
            }
        }
    }
}
