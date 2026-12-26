//! The time of day. The unit has no clock that survives a power cut, so the host sends its own, and
//! the panel only counts on from there.

use std::time::Instant;

use media_protocol::HostClock;

const MINUTES_PER_DAY: i64 = 24 * 60;
const WEEKDAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];
const MONTHS: [&str; 12] = [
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

pub(crate) struct Clock {
    local_ms: i64,
    at: Instant,
}

impl Clock {
    pub(crate) fn new(host: HostClock, at: Instant) -> Self {
        Self {
            local_ms: host
                .unix_ms
                .saturating_add(i64::from(host.utc_offset_s) * 1000),
            at,
        }
    }

    /// Minutes since midnight of 1 January 1970, both in the host's local time.
    pub(crate) fn minute(&self, now: Instant) -> i64 {
        let elapsed = now.saturating_duration_since(self.at).as_millis();
        self.local_ms
            .saturating_add(i64::try_from(elapsed).unwrap_or(i64::MAX))
            .div_euclid(60_000)
    }
}

pub(crate) fn time_text(minute: i64, twelve_hours: bool) -> String {
    let of_day = minute.rem_euclid(MINUTES_PER_DAY);
    let (hour, minute) = (of_day / 60, of_day % 60);
    if twelve_hours {
        let half = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
    } else {
        format!("{hour:02}:{minute:02}")
    }
}

pub(crate) fn date_text(minute: i64) -> String {
    let days = minute.div_euclid(MINUTES_PER_DAY);
    let weekday = WEEKDAYS[days.rem_euclid(7) as usize];
    // Howard Hinnant's `civil_from_days`, which counts years from March so that the leap day is
    // the last one, in eras of 400 years.
    let shifted = days + 719_468;
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = MONTHS[((month_from_march + 2) % 12) as usize];
    format!("{weekday}, {day} {month}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_times_match_the_calendar() {
        // Checked against `date -u -d @SECONDS`.
        for (unix_s, time, date) in [
            (0, "00:00", "Thursday, 1 January"),
            (951_782_340, "23:59", "Monday, 28 February"),
            (951_825_600, "12:00", "Tuesday, 29 February"),
            (1_798_213_500, "15:45", "Friday, 25 December"),
            (4_107_542_400, "00:00", "Monday, 1 March"),
        ] {
            let minute = unix_s / 60;
            assert_eq!(
                (
                    time_text(minute, false).as_str(),
                    date_text(minute).as_str()
                ),
                (time, date)
            );
        }
        assert_eq!(time_text(0, true), "12:00 AM");
        assert_eq!(time_text(12 * 60 + 5, true), "12:05 PM");
        assert_eq!(time_text(23 * 60, true), "11:00 PM");
    }

    // The offset can move the local date to the other side of midnight, and time passes.
    #[test]
    fn local_time_counts_on_from_the_host() {
        let start = Instant::now();
        let clock = Clock::new(
            HostClock {
                unix_ms: 1_798_241_390_000,
                utc_offset_s: 3 * 3600,
            },
            start,
        );
        let minute = clock.minute(start);
        assert_eq!(date_text(minute), "Saturday, 26 December");
        assert_eq!(time_text(minute, false), "02:29");
        let later = clock.minute(start + std::time::Duration::from_secs(10));
        assert_eq!(time_text(later, false), "02:30");
    }
}
