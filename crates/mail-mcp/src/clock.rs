//! `get_current_date`, with no calendar database.
//!
//! The Zero version formatted the server's local clock. LucinaMail runs on the
//! user's desktop, so the tool reports UTC and lets the caller ask for a whole
//! hour offset. The conversion is pure arithmetic on unix seconds: no chrono in
//! the public API, no time-zone database, no invented endpoint.

use mail_core::{MailError, MailResult};

/// How far from UTC a caller may ask to be.
pub const MAX_OFFSET_HOURS: i32 = 14;

/// A moment, spelled for a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Today {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// `HH:MM:SS`.
    pub time: String,
    /// Date and time in one line, the shape Zero used.
    pub datetime: String,
    /// Full weekday name.
    pub weekday: String,
    /// Offset that was applied, in hours. Zero is UTC.
    pub offset_hours: i32,
}

impl Today {
    /// UTC at `unix_seconds`.
    pub fn utc(unix_seconds: i64) -> Today {
        civil(unix_seconds, 0)
    }

    /// `unix_seconds` shifted by `offset_hours`.
    ///
    /// An offset outside `-12..=14` is refused rather than silently clamped,
    /// because a wrong date is worse than an error.
    pub fn with_offset(unix_seconds: i64, offset_hours: i32) -> MailResult<Today> {
        if !(-12..=MAX_OFFSET_HOURS).contains(&offset_hours) {
            return Err(MailError::Permanent(format!(
                "timezone offset out of range: {offset_hours}"
            )));
        }
        Ok(civil(unix_seconds, offset_hours))
    }
}

fn civil(unix_seconds: i64, offset_hours: i32) -> Today {
    let seconds = unix_seconds + i64::from(offset_hours) * 3600;
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (rest / 3_600, (rest % 3_600) / 60, rest % 60);
    let (year, month, day) = civil_from_days(days);
    let date = format!("{year:04}-{month:02}-{day:02}");
    let time = format!("{hour:02}:{minute:02}:{second:02}");
    Today {
        datetime: format!("{date} {time}"),
        weekday: weekday_name(days).to_string(),
        date,
        time,
        offset_hours,
    }
}

/// Days since the epoch to a proleptic Gregorian date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 { shifted } else { shifted - 146_096 } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shift = (day_of_year * 5 + 2) / 153;
    let day = (day_of_year - (153 * shift + 2) / 5 + 1) as u32;
    let month = (if shift < 10 { shift + 3 } else { shift - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// 1970-01-01 was a Thursday.
fn weekday_name(days: i64) -> &'static str {
    const NAMES: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    NAMES[days.rem_euclid(7) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_seconds_become_a_utc_date_and_weekday() {
        // 2026-12-03T17:20:31Z is a Thursday.
        let today = Today::utc(1_796_318_431);
        assert_eq!(today.date, "2026-12-03");
        assert_eq!(today.time, "17:20:31");
        assert_eq!(today.datetime, "2026-12-03 17:20:31");
        assert_eq!(today.weekday, "Thursday");
        assert_eq!(today.offset_hours, 0);
    }

    #[test]
    fn an_offset_moves_the_clock_and_can_cross_the_day_or_year_line() {
        let epoch = Today::utc(0);
        assert_eq!(epoch.datetime, "1970-01-01 00:00:00");
        assert_eq!(epoch.weekday, "Thursday");
        let before = Today::with_offset(0, -12).unwrap();
        assert_eq!(before.date, "1969-12-31");
        let after = Today::with_offset(1_767_311_999, 14).unwrap(); // 2026-01-01 23:59:59Z
        assert_eq!(after.datetime, "2026-01-02 13:59:59");
    }

    #[test]
    fn leap_day_and_a_negative_epoch_survive_the_arithmetic() {
        assert_eq!(Today::utc(1_709_207_999).date, "2024-02-29");
        assert_eq!(Today::utc(-86_400).date, "1969-12-31");
        assert_eq!(Today::utc(-86_400).weekday, "Wednesday");
    }

    #[test]
    fn an_impossible_offset_is_refused_not_clamped() {
        for offset in [-13, 15, 5_000] {
            let err = Today::with_offset(0, offset).unwrap_err();
            assert!(
                matches!(&err, MailError::Permanent(text) if text.contains("out of range")),
                "{offset}: {err}"
            );
        }
        assert!(Today::with_offset(0, -12).is_ok());
        assert!(Today::with_offset(0, MAX_OFFSET_HOURS).is_ok());
    }
}
