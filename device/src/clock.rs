// SPDX-License-Identifier: GPL-3.0-or-later

//! Local date and time from the OS.

use std::fmt;

/// Local date and time at one-second resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
}

impl LocalTime {
    pub fn now() -> Self {
        now()
    }

    /// Returns the date, e.g. `2026-12-30`.
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Formats as `2026-12-30 14:05:09`.
impl fmt::Display for LocalTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {:02}:{:02}:{:02}",
            self.date(),
            self.hour,
            self.minute,
            self.second
        )
    }
}

#[cfg(target_os = "linux")]
fn now() -> LocalTime {
    // SAFETY: `time` allows a null pointer.
    let time = unsafe { libc::time(std::ptr::null_mut()) };
    // SAFETY: Every field in `tm` is an integer or a pointer, so an all-zero representation is
    // valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: Both pointers are valid. `localtime_r` only fails if the year overflows `c_int`, in
    // which case `tm` remains zeroed.
    unsafe { libc::localtime_r(&time, &mut tm) };
    LocalTime {
        year: (tm.tm_year + 1900) as u16,
        month: (tm.tm_mon + 1) as u8,
        day: tm.tm_mday as u8,
        hour: tm.tm_hour as u8,
        minute: tm.tm_min as u8,
        second: tm.tm_sec as u8,
    }
}

#[cfg(windows)]
fn now() -> LocalTime {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    let mut time = SYSTEMTIME::default();
    // SAFETY: `time` is valid to write to.
    unsafe { GetLocalTime(&mut time) };
    LocalTime {
        year: time.wYear,
        month: time.wMonth as u8,
        day: time.wDay as u8,
        hour: time.wHour as u8,
        minute: time.wMinute as u8,
        second: time.wSecond as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn formats_the_date_and_time() {
        let time = LocalTime {
            year: 2026,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
        };
        assert_eq!(time.date(), "2026-01-02");
        assert_eq!(time.to_string(), "2026-01-02 03:04:05");
    }

    /// Compares local time against UTC to catch field-mapping bugs (like 0-based months); time zone
    /// offsets range from -12 to +14 hours.
    #[test]
    fn matches_utc_within_a_time_zone_offset() {
        let utc = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let local = seconds_since_epoch(LocalTime::now());
        let offset = local - utc;
        assert!(
            (-12 * 3600 - 60..=14 * 3600 + 60).contains(&offset),
            "offset {offset} s"
        );
    }

    /// Converts `time` to seconds since 1970-01-01 00:00:00, treating it as UTC.
    fn seconds_since_epoch(time: LocalTime) -> i64 {
        // Converts a civil date to a day count using Howard Hinnant's `days_from_civil` algorithm.
        let (month, day) = (i64::from(time.month), i64::from(time.day));
        let year = i64::from(time.year) - i64::from(month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era * 146_097 + day_of_era - 719_468;
        days * 86_400
            + i64::from(time.hour) * 3600
            + i64::from(time.minute) * 60
            + i64::from(time.second)
    }
}
