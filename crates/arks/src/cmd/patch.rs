//! Mail helpers shared by `am`: RFC 2822 dates.

/// RFC 2822 `[Wed, ]15 Nov 2023 05:13:20 +0000` → (unix seconds, `+hhmm`).
pub(crate) fn parse_rfc2822_date(v: &str) -> Option<(i64, String)> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let v = v.split_once(", ").map(|(_, r)| r).unwrap_or(v);
    let mut it = v.split_whitespace();
    let day: u32 = it.next()?.parse().ok()?;
    let mon_name = it.next()?;
    let mon = MONTHS.iter().position(|m| *m == mon_name)? + 1;
    let year: i64 = it.next()?.parse().ok()?;
    let time = it.next()?;
    let tz = it.next()?;
    crate::cmd::shared::parse_git_date(&format!("{year:04}-{mon:02}-{day:02} {time} {tz}"))
}
