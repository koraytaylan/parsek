//! Formatting of numbers, sizes, rates, durations and paths for display.
//!
//! Every user-visible quantity goes through this module so the whole interface
//! formats them the same way. Sizes use binary units with IEC names
//! (`2.0 GiB`), the convention of the command-line tool and of the model
//! catalog, so the same model has the same size everywhere.

use std::path::Path;

const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];

/// Formats a byte count, e.g. `"1023 B"`, `"1.5 KiB"`, `"2.0 GiB"`, `"118 MiB"`.
///
/// Values below 100 of their unit keep one decimal; larger ones show whole
/// units, so the text width stays stable while a download progresses. Like the
/// command-line tool, digits are cut off rather than rounded: a 2.07 GiB model
/// is "2.0 GiB" in both, and a download never shows "2.1 GiB of 2.1 GiB"
/// before it is complete.
pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[expect(clippy::cast_precision_loss, reason = "display rounding only")]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let unit = UNITS[unit];
    if value < 100.0 {
        format!("{:.1} {unit}", (value * 10.0).floor() / 10.0)
    } else {
        format!("{:.0} {unit}", value.floor())
    }
}

/// Formats a transfer rate, e.g. `"4.2 MB/s"`.
pub(crate) fn format_rate(bytes_per_second: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_second))
}

/// Formats a duration in whole seconds, e.g. `"45 s"`, `"3 min"`, `"1 h 5 min"`.
///
/// Durations of a minute or more are rounded up to whole minutes: an estimate
/// that says "1 min" must not still be running two minutes later.
pub(crate) fn format_duration(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds} s");
    }
    let minutes = seconds.div_ceil(60);
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let (hours, minutes) = (minutes / 60, minutes % 60);
    if minutes == 0 { format!("{hours} h") } else { format!("{hours} h {minutes} min") }
}

/// Estimated time left for a transfer, or `None` when the rate is unknown.
pub(crate) fn format_eta(received: u64, total: u64, bytes_per_second: u64) -> Option<String> {
    if bytes_per_second == 0 {
        return None;
    }
    let remaining = total.saturating_sub(received);
    Some(format_duration(remaining.div_ceil(bytes_per_second)))
}

/// Whole percentage of `part` in `total`, clamped to `0..=100`; `0` when `total` is zero.
pub(crate) fn percent(part: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let value = u128::from(part.min(total)) * 100 / u128::from(total);
    u8::try_from(value).unwrap_or(100)
}

/// Whole percentage of a `0.0..=1.0` fraction; out-of-range and NaN values are clamped.
pub(crate) fn fraction_percent(fraction: f32) -> u8 {
    if fraction.is_nan() {
        return 0;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value is clamped to 0..=100 first"
    )]
    let value = (fraction.clamp(0.0, 1.0) * 100.0).round() as u8;
    value
}

/// The final component of `path`, or the whole path when it has none (e.g. `/`).
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_use_binary_units_and_stable_precision() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(102_399), "99.9 KiB");
        assert_eq!(format_bytes(102_400), "100 KiB");
        assert_eq!(format_bytes(123 << 20), "123 MiB");
        assert_eq!(format_bytes(1_048_575), "1023 KiB");
        assert_eq!(format_bytes(1_048_576), "1.0 MiB");
        assert_eq!(format_bytes(2_147_483_648), "2.0 GiB");
        assert_eq!(format_bytes(2_222_000_000), "2.0 GiB");
        assert_eq!(format_bytes(18 << 30), "18.0 GiB");
        assert_eq!(format_bytes(u64::MAX), "16384 PiB");
    }

    #[test]
    fn rates_append_per_second() {
        assert_eq!(format_rate(0), "0 B/s");
        assert_eq!(format_rate(4_404_020), "4.2 MiB/s");
    }

    #[test]
    fn durations_round_up_to_minutes() {
        assert_eq!(format_duration(0), "0 s");
        assert_eq!(format_duration(59), "59 s");
        assert_eq!(format_duration(60), "1 min");
        assert_eq!(format_duration(61), "2 min");
        assert_eq!(format_duration(3600), "1 h");
        assert_eq!(format_duration(3601), "1 h 1 min");
        assert!(format_duration(u64::MAX).starts_with("5124095576030431 h"));
    }

    #[test]
    fn eta_needs_a_rate() {
        assert_eq!(format_eta(0, 100, 0), None);
        assert_eq!(format_eta(0, 100, 10).as_deref(), Some("10 s"));
        assert_eq!(format_eta(0, 101, 10).as_deref(), Some("11 s"));
        assert_eq!(format_eta(200, 100, 10).as_deref(), Some("0 s"));
        assert_eq!(format_eta(0, 6_000, 10).as_deref(), Some("10 min"));
    }

    #[test]
    fn percentages_are_clamped() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(5, 3), 100);
        assert_eq!(percent(u64::MAX, u64::MAX), 100);
        assert_eq!(fraction_percent(0.426), 43);
        assert_eq!(fraction_percent(-1.0), 0);
        assert_eq!(fraction_percent(7.0), 100);
        assert_eq!(fraction_percent(f32::NAN), 0);
    }

    #[test]
    fn file_names_fall_back_to_the_path() {
        assert_eq!(file_name(Path::new("/a/b/invoice.pdf")), "invoice.pdf");
        assert_eq!(file_name(Path::new("/")), "/");
    }
}
