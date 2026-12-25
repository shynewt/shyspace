//! Cloudflare's own clock, so a wrong one on this device can't stretch how
//! long a code works.

use crate::search::days_from_civil;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Seconds since 1970 in an HTTP `Date`, like `Fri, 25 Dec 2026 10:39:20 GMT`.
pub(super) fn http_date(text: &str) -> Option<i64> {
    let words: Vec<&str> = text.split(' ').collect();
    let [_, day, month, year, time, "GMT"] = words.as_slice() else {
        return None;
    };
    let month = MONTHS.iter().position(|name| name == month)? + 1;
    let days = days_from_civil(number(year, 9999)?, i64::try_from(month).ok()?, number(day, 31)?);
    let mut parts = time.split(':');
    let (hour, minute, second) = (parts.next()?, parts.next()?, parts.next()?);
    Some(days * 86_400 + number(hour, 23)? * 3600 + number(minute, 59)? * 60 + number(second, 60)?)
}

fn number(text: &str, limit: i64) -> Option<i64> {
    text.parse().ok().filter(|number| (0..=limit).contains(number))
}

/// `seconds` since 1970 as Cloudflare's API writes dates, like `2026-12-25T11:39:20Z`.
pub(super) fn api_date(seconds: i64) -> String {
    let (days, second) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days since 0000-03-01, so a leap day is the last of its year.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_and_write_as_cloudflare_does() {
        for (seconds, http, api) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT", "1970-01-01T00:00:00Z"),
            (
                951_782_400,
                "Tue, 29 Feb 2000 00:00:00 GMT",
                "2000-02-29T00:00:00Z",
            ),
            (
                1_798_199_999,
                "Fri, 25 Dec 2026 11:59:59 GMT",
                "2026-12-25T11:59:59Z",
            ),
            (
                1_798_761_600,
                "Fri, 01 Jan 2027 00:00:00 GMT",
                "2027-01-01T00:00:00Z",
            ),
        ] {
            assert_eq!(http_date(http), Some(seconds));
            assert_eq!(api_date(seconds), api);
        }
    }

    #[test]
    fn a_date_that_isnt_one_is_refused() {
        for wrong in [
            "",
            "now",
            "Fri, 25 Dec 2026 25:00:00 GMT",
            "Fri, 99 Dec 2026 10:00:00 GMT",
            "Fri, 25 Dec 2026 10:00:00 CET",
        ] {
            assert_eq!(http_date(wrong), None, "{wrong}");
        }
    }
}
