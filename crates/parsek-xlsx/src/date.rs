//! Calendar dates and their Excel serial-number encoding.
//!
//! `SpreadsheetML` has no date type: a date is a number (days since an epoch)
//! displayed through a date number format. Two epochs exist:
//!
//! * the **1900 date system** (the default), where serial 1 is 1900-01-01 and
//!   serial 60 is the non-existent 1900-02-29 that Lotus 1-2-3 introduced and
//!   Excel kept for compatibility, so every serial from 61 on is one larger
//!   than the true day count;
//! * the **1904 date system** (`<workbookPr date1904="1"/>`, historically used
//!   by Excel for Mac), where serial 0 is 1904-01-01.
//!
//! [`Date`] is a validated proleptic Gregorian date; the conversions below are
//! exact for whole days and treat the time-of-day fraction as irrelevant.

use std::fmt;
use std::str::FromStr;

/// Largest serial Excel accepts as a date: 9999-12-31 in the 1900 system.
const MAX_SERIAL_1900: i64 = 2_958_465;

/// A validated calendar date in the proleptic Gregorian calendar, with a year
/// in `1..=9999` (the range Excel can display).
///
/// Formats as ISO-8601 (`2026-03-14`) and parses from the same form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

impl Date {
    /// Creates a date, returning `None` unless `year` is in `1..=9999` and
    /// `month`/`day` name an existing day of that year.
    pub fn new(year: i32, month: u32, day: u32) -> Option<Date> {
        let year = u16::try_from(year).ok().filter(|y| (1..=9999).contains(y))?;
        let month = u8::try_from(month).ok().filter(|m| (1..=12).contains(m))?;
        let day = u8::try_from(day).ok()?;
        if day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Date { year, month, day })
    }

    /// The year, `1..=9999`.
    pub fn year(self) -> i32 {
        i32::from(self.year)
    }

    /// The month, `1..=12`.
    pub fn month(self) -> u32 {
        u32::from(self.month)
    }

    /// The day of the month, `1..=31`.
    pub fn day(self) -> u32 {
        u32::from(self.day)
    }

    /// The Excel serial number of this date in the given date system
    /// (`date1904 == false` selects the default 1900 system).
    ///
    /// Returns `None` for dates before the system's epoch (1900-01-01 or
    /// 1904-01-01), which Excel cannot represent as dates.
    pub fn to_excel_serial(self, date1904: bool) -> Option<u32> {
        let days = self.days_since_unix_epoch();
        let serial = if date1904 {
            days - DAYS_1904_01_01
        } else if days >= DAYS_1900_03_01 {
            // Account for the phantom 1900-02-29 (serial 60).
            days - DAYS_1899_12_30
        } else {
            days - DAYS_1899_12_31
        };
        let minimum = i64::from(!date1904);
        if serial < minimum {
            return None;
        }
        u32::try_from(serial).ok()
    }

    /// The date an Excel serial number denotes in the given date system; any
    /// time-of-day fraction is discarded.
    ///
    /// Returns `None` for non-finite or out-of-range serials and for the
    /// 1900 system's phantom serial 60 (1900-02-29) and serial 0
    /// ("1900-01-00"), which have no calendar date.
    pub fn from_excel_serial(serial: f64, date1904: bool) -> Option<Date> {
        if !serial.is_finite() {
            return None;
        }
        let whole = serial.floor();
        let max = if date1904 { MAX_SERIAL_1900 - 1462 } else { MAX_SERIAL_1900 };
        #[allow(clippy::cast_precision_loss, reason = "the bounds are small integers")]
        if whole < 0.0 || whole > max as f64 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, reason = "range checked above")]
        let whole = whole as i64;
        let days = if date1904 {
            whole + DAYS_1904_01_01
        } else {
            match whole {
                0 | 60 => return None,
                1..=59 => whole + DAYS_1899_12_31,
                _ => whole + DAYS_1899_12_30,
            }
        };
        Some(Date::from_days_since_unix_epoch(days))
    }

    /// Days since 1970-01-01 (negative before), after Howard Hinnant's
    /// `days_from_civil`.
    fn days_since_unix_epoch(self) -> i64 {
        let month = i64::from(self.month);
        let year = i64::from(self.year) - i64::from(month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let shifted_month = (month + 9) % 12;
        let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(self.day) - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }

    /// Inverse of [`Date::days_since_unix_epoch`]; only called with day
    /// counts inside the supported year range.
    fn from_days_since_unix_epoch(days: i64) -> Date {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let day_of_era = z - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let shifted_month = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
        let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "in range")]
        Date { year: year as u16, month: month as u8, day: day as u8 }
    }
}

/// `Date { 1899-12-30 }.days_since_unix_epoch()` and friends, precomputed.
const DAYS_1899_12_30: i64 = -25_569;
const DAYS_1899_12_31: i64 = -25_568;
const DAYS_1900_03_01: i64 = -25_508;
const DAYS_1904_01_01: i64 = -24_107;

fn is_leap(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Error returned when parsing a [`Date`] from a string that is not a valid
/// ISO-8601 calendar date (`YYYY-MM-DD`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseDateError;

impl fmt::Display for ParseDateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected a valid date in the form YYYY-MM-DD")
    }
}

impl std::error::Error for ParseDateError {}

impl FromStr for Date {
    type Err = ParseDateError;

    /// Parses exactly `YYYY-MM-DD` (four-digit year, two-digit month and day).
    fn from_str(s: &str) -> Result<Date, ParseDateError> {
        let bytes = s.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return Err(ParseDateError);
        }
        let number = |range: std::ops::Range<usize>| -> Result<u32, ParseDateError> {
            let part = &s[range];
            if part.bytes().all(|b| b.is_ascii_digit()) {
                part.parse().map_err(|_| ParseDateError)
            } else {
                Err(ParseDateError)
            }
        };
        let year = i32::try_from(number(0..4)?).map_err(|_| ParseDateError)?;
        Date::new(year, number(5..7)?, number(8..10)?).ok_or(ParseDateError)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn d(y: i32, m: u32, day: u32) -> Date {
        Date::new(y, m, day).unwrap()
    }

    #[test]
    fn validation() {
        assert!(Date::new(2024, 2, 29).is_some());
        assert!(Date::new(2023, 2, 29).is_none());
        assert!(Date::new(1900, 2, 29).is_none());
        assert!(Date::new(2000, 2, 29).is_some());
        assert!(Date::new(0, 1, 1).is_none());
        assert!(Date::new(10_000, 1, 1).is_none());
        assert!(Date::new(2024, 13, 1).is_none());
        assert!(Date::new(2024, 4, 31).is_none());
        assert!(Date::new(2024, 1, 0).is_none());
        assert_eq!(d(2026, 3, 4).to_string(), "2026-03-04");
    }

    #[test]
    fn epoch_constants_are_consistent() {
        assert_eq!(d(1970, 1, 1).days_since_unix_epoch(), 0);
        assert_eq!(d(1899, 12, 30).days_since_unix_epoch(), DAYS_1899_12_30);
        assert_eq!(d(1899, 12, 31).days_since_unix_epoch(), DAYS_1899_12_31);
        assert_eq!(d(1900, 3, 1).days_since_unix_epoch(), DAYS_1900_03_01);
        assert_eq!(d(1904, 1, 1).days_since_unix_epoch(), DAYS_1904_01_01);
    }

    #[test]
    fn serials_1900() {
        // Reference values as Excel shows them.
        let cases = [
            (d(1900, 1, 1), 1),
            (d(1900, 2, 28), 59),
            (d(1900, 3, 1), 61),
            (d(1970, 1, 1), 25_569),
            (d(2000, 1, 1), 36_526),
            (d(2026, 11, 30), 46_356),
            (d(9999, 12, 31), 2_958_465),
        ];
        for (date, serial) in cases {
            assert_eq!(date.to_excel_serial(false), Some(serial), "{date}");
            assert_eq!(Date::from_excel_serial(f64::from(serial), false), Some(date));
            assert_eq!(Date::from_excel_serial(f64::from(serial) + 0.75, false), Some(date));
        }
        assert_eq!(Date::from_excel_serial(60.0, false), None);
        assert_eq!(Date::from_excel_serial(0.0, false), None);
        assert_eq!(Date::from_excel_serial(-1.0, false), None);
        assert_eq!(Date::from_excel_serial(2_958_466.0, false), None);
        assert_eq!(Date::from_excel_serial(f64::NAN, false), None);
        assert_eq!(d(1899, 12, 31).to_excel_serial(false), None);
    }

    #[test]
    fn serials_1904() {
        assert_eq!(d(1904, 1, 1).to_excel_serial(true), Some(0));
        assert_eq!(d(1904, 1, 2).to_excel_serial(true), Some(1));
        assert_eq!(d(2000, 1, 1).to_excel_serial(true), Some(36_526 - 1462));
        assert_eq!(d(1903, 12, 31).to_excel_serial(true), None);
        assert_eq!(Date::from_excel_serial(0.0, true), Some(d(1904, 1, 1)));
        assert_eq!(Date::from_excel_serial(2_957_003.0, true), Some(d(9999, 12, 31)));
        assert_eq!(Date::from_excel_serial(2_957_004.0, true), None);
    }

    #[test]
    fn round_trip_every_day() {
        let mut serial = 1;
        while let Some(date) = Date::from_excel_serial(f64::from(serial), false) {
            assert_eq!(date.to_excel_serial(false), Some(serial));
            if serial % 97 == 0 {
                assert_eq!(date.to_string().parse::<Date>().unwrap(), date);
            }
            serial += if serial == 59 { 2 } else { 1 };
        }
        assert_eq!(serial, 2_958_466);
    }

    #[test]
    fn parsing() {
        assert_eq!("2024-02-29".parse::<Date>().unwrap(), d(2024, 2, 29));
        for bad in
            ["2023-02-29", "2024-2-29", "24-02-29", "2024/02/29", "+024-02-29", "", "2024-02-2x"]
        {
            assert!(bad.parse::<Date>().is_err(), "{bad}");
        }
    }
}
