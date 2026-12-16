//! UTC calendar arithmetic on Unix seconds, for backup names and retention periods.

const DAY: i64 = 86_400;

/// The days since 1970-01-01 of a proleptic Gregorian date. `day` and `month` may overflow,
/// as Go's `time.Date` allows, so `(2026, 2, 31)` is March 3.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let (year, month) = (year + (month - 1).div_euclid(12), (month - 1).rem_euclid(12) + 1);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;

    era * 146_097 + day_of_era - 719_468
}

/// The date of a day since 1970-01-01, as `(year, month, day)`.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);

    (year, month, day)
}

/// Formats Unix seconds as `YYYY-MM-DD-HH-MM-SS` in UTC.
pub(crate) fn format_name(seconds: i64) -> String {
    let (year, month, day) = civil_from_days(seconds.div_euclid(DAY));
    let time = seconds.rem_euclid(DAY);

    format!(
        "{year:04}-{month:02}-{day:02}-{:02}-{:02}-{:02}",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

/// Formats Unix seconds as `YYYY-MM-DD HH:MM:SS UTC`.
pub(crate) fn format_human(seconds: i64) -> String {
    let name = format_name(seconds);

    format!(
        "{} {}:{}:{} UTC",
        &name[..10],
        &name[11..13],
        &name[14..16],
        &name[17..19]
    )
}

/// Parses `YYYY-MM-DD-HH-MM-SS` as Unix seconds in UTC.
pub(crate) fn parse_name(name: &str) -> Option<i64> {
    let parts: Vec<&str> = name.split('-').collect();
    let lengths = [4, 2, 2, 2, 2, 2];
    if parts.len() != 6
        || parts
            .iter()
            .zip(lengths)
            .any(|(part, length)| part.len() != length || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let numbers: Vec<i64> = parts.iter().filter_map(|part| part.parse().ok()).collect();
    let [year, month, day, hour, minute, second] = numbers[..] else {
        return None;
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    Some(days_from_civil(year, month, day) * DAY + hour * 3600 + minute * 60 + second)
}

/// Unix seconds moved by whole calendar months in UTC, normalizing like Go's `AddDate`.
pub(crate) fn add_months(seconds: i64, months: i64) -> i64 {
    let (year, month, day) = civil_from_days(seconds.div_euclid(DAY));

    days_from_civil(year, month + months, day) * DAY + seconds.rem_euclid(DAY)
}

/// The day, ISO week, and month keys of Unix seconds in UTC.
pub(crate) fn day_key(seconds: i64) -> String {
    format_name(seconds)[..10].to_owned()
}

/// The ISO week of Unix seconds in UTC, as `YYYY-WW`.
pub(crate) fn week_key(seconds: i64) -> String {
    let days = seconds.div_euclid(DAY);
    // 1970-01-01 was a Thursday, so this is 0 on Mondays.
    let weekday = (days + 3).rem_euclid(7);
    let thursday = days - weekday + 3;
    let (year, _, _) = civil_from_days(thursday);
    let week = (thursday - days_from_civil(year, 1, 1)) / 7 + 1;

    format!("{year}-{week:02}")
}

/// The month of Unix seconds in UTC, as `YYYY-MM`.
pub(crate) fn month_key(seconds: i64) -> String {
    format_name(seconds)[..7].to_owned()
}

/// Seconds in a day.
pub(crate) const fn days(n: i64) -> i64 {
    n * DAY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_names() {
        let seconds = 1_797_333_000; // 2026-12-15 11:10:00 UTC
        assert_eq!(format_name(seconds), "2026-12-15-11-10-00");
        assert_eq!(parse_name("2026-12-15-11-10-00"), Some(seconds));
        assert_eq!(parse_name("2026-13-15-11-10-00"), None);
        assert_eq!(format_name(0), "1970-01-01-00-00-00");
        assert_eq!(format_human(0), "1970-01-01 00:00:00 UTC");
    }

    #[test]
    fn computes_calendar_keys() {
        let dec_9 = parse_name("2026-12-09-01-00-00").unwrap_or_default();
        assert_eq!(week_key(dec_9), "2026-50");
        assert_eq!(
            week_key(parse_name("2027-01-01-00-00-00").unwrap_or_default()),
            "2026-53"
        );
        assert_eq!(month_key(dec_9), "2026-12");
        assert_eq!(day_key(dec_9), "2026-12-09");
        assert_eq!(format_name(add_months(dec_9, -1)), "2026-11-09-01-00-00");
        assert_eq!(
            format_name(add_months(parse_name("2026-03-31-00-00-00").unwrap_or_default(), -1)),
            "2026-03-03-00-00-00"
        );
    }
}
