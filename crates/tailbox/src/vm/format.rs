//! Human-readable times and sizes. Pure; the time zone offset is passed in.

use tailbox_core::Timestamp;

/// "Now" and the local UTC offset, supplied by the GTK glue (the only place that knows the zone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeCtx {
    /// The current time.
    pub now: Timestamp,
    /// Local offset from UTC in seconds.
    pub utc_offset_secs: i32,
}

impl TimeCtx {
    /// A context in UTC.
    pub const fn utc(now: Timestamp) -> Self {
        Self {
            now,
            utc_offset_secs: 0,
        }
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// A civil date and time of day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Civil {
    year: i64,
    month: usize,
    day: i64,
    weekday: usize,
    hour: i64,
    minute: i64,
    /// Days since 1970-01-01 (local).
    days: i64,
}

/// Days since the epoch to (year, month 1-12, day) (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, usize, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, usize::try_from(month).unwrap_or(1) - 1, day)
}

fn civil(ts: Timestamp, offset: i32) -> Civil {
    let secs = ts.as_secs() + i64::from(offset);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Civil {
        year,
        month,
        day,
        weekday: usize::try_from((days + 4).rem_euclid(7)).unwrap_or(0),
        hour: rem / 3600,
        minute: rem % 3600 / 60,
        days,
    }
}

/// Compact time for list rows: `now`, `5 min`, `14:05`, `Yesterday`, `Mon`, `12 Mar`, `12 Mar 2024`.
///
/// ```
/// use tailbox::vm::{format::relative_time, TimeCtx};
/// use tailbox_core::Timestamp;
/// let now = Timestamp::from_secs(1_800_000_000);
/// let ctx = TimeCtx::utc(now);
/// assert_eq!(relative_time(Timestamp::from_secs(1_799_999_990), ctx), "now");
/// assert_eq!(relative_time(Timestamp::from_secs(1_799_999_700), ctx), "5 min");
/// ```
pub fn relative_time(ts: Timestamp, ctx: TimeCtx) -> String {
    let delta = ctx.now.as_secs() - ts.as_secs();
    if (0..60).contains(&delta) || delta < 0 {
        return "now".into();
    }
    if delta < 3600 {
        return format!("{} min", delta / 60);
    }
    let then = civil(ts, ctx.utc_offset_secs);
    let today = civil(ctx.now, ctx.utc_offset_secs);
    let age_days = today.days - then.days;
    match age_days {
        0 => format!("{:02}:{:02}", then.hour, then.minute),
        1 => "Yesterday".into(),
        2..=6 => WEEKDAYS[then.weekday].into(),
        _ if then.year == today.year => format!("{} {}", then.day, MONTHS[then.month]),
        _ => format!("{} {} {}", then.day, MONTHS[then.month], then.year),
    }
}

/// Full date for the reader header: `Mon, 12 Mar 2026, 14:05`.
///
/// ```
/// use tailbox::vm::format::full_date;
/// use tailbox_core::Timestamp;
/// assert_eq!(full_date(Timestamp::from_secs(0), 0), "Thu, 1 Jan 1970, 00:00");
/// ```
pub fn full_date(ts: Timestamp, utc_offset_secs: i32) -> String {
    let c = civil(ts, utc_offset_secs);
    format!(
        "{}, {} {} {}, {:02}:{:02}",
        WEEKDAYS[c.weekday], c.day, MONTHS[c.month], c.year, c.hour, c.minute
    )
}

/// Size in decimal units: `512 B`, `1.2 MB`, `18 MB`.
///
/// ```
/// use tailbox::vm::format::human_size;
/// assert_eq!(human_size(512), "512 B");
/// assert_eq!(human_size(1_240_000), "1.2 MB");
/// assert_eq!(human_size(18_400_000), "18 MB");
/// ```
pub fn human_size(bytes: usize) -> String {
    const UNITS: [&str; 4] = ["B", "kB", "MB", "GB"];
    #[allow(clippy::cast_precision_loss)] // display only
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

/// Group digits with a no-break space: `12400` becomes `12 400`.
///
/// ```
/// use tailbox::vm::format::group_digits;
/// assert_eq!(group_digits(12_400), "12\u{a0}400");
/// assert_eq!(group_digits(7), "7");
/// ```
pub fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('\u{a0}');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2027-01-14 08:00:00 UTC (a Thursday)
    const NOW: i64 = 1_799_913_600;

    fn rel(delta_secs: i64, off: i32) -> String {
        relative_time(
            Timestamp::from_secs(NOW - delta_secs),
            TimeCtx {
                now: Timestamp::from_secs(NOW),
                utc_offset_secs: off,
            },
        )
    }

    #[test]
    fn buckets() {
        assert_eq!(rel(0, 0), "now");
        assert_eq!(rel(-30, 0), "now"); // clock skew: never in the future
        assert_eq!(rel(59, 0), "now");
        assert_eq!(rel(60, 0), "1 min");
        assert_eq!(rel(59 * 60, 0), "59 min");
        assert_eq!(rel(3600, 0), "07:00");
        assert_eq!(rel(8 * 3600 - 1, 0), "00:00");
        assert_eq!(rel(8 * 3600 + 1, 0), "Yesterday");
        assert_eq!(rel(2 * 86_400, 0), "Tue");
        assert_eq!(rel(6 * 86_400, 0), "Fri");
        assert_eq!(rel(10 * 86_400, 0), "4 Jan");
        assert_eq!(rel(30 * 86_400, 0), "15 Dec 2026");
    }

    #[test]
    fn offset_shifts_the_day() {
        // 08:00 UTC is 10:00 at +2h; one hour ago is 09:00 local, still today.
        assert_eq!(rel(3600, 7200), "09:00");
        // At -9h "now" is still the previous evening, so 8h ago crosses to the day before.
        assert_eq!(rel(25 * 3600, -9 * 3600), "Yesterday");
    }

    #[test]
    fn full_date_and_leap_years() {
        assert_eq!(
            full_date(Timestamp::from_secs(0), 0),
            "Thu, 1 Jan 1970, 00:00"
        );
        // 2024-02-29 12:34 UTC
        assert_eq!(
            full_date(Timestamp::from_secs(1_709_210_040), 0),
            "Thu, 29 Feb 2024, 12:34"
        );
        assert_eq!(
            full_date(Timestamp::from_secs(-86_400), 3600),
            "Wed, 31 Dec 1969, 01:00"
        );
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1000), "1.0 kB");
        assert_eq!(human_size(52_000), "52 kB");
        assert_eq!(human_size(2_500_000_000), "2.5 GB");
        assert_eq!(human_size(5_000_000_000_000), "5000 GB");
    }

    #[test]
    fn digits() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1\u{a0}000");
        assert_eq!(group_digits(1_234_567), "1\u{a0}234\u{a0}567");
    }
}
