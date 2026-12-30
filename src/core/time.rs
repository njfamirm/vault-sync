/// Convert Unix seconds (UTC) to a compact `YYYYMMDD-HHMMSS` stamp.
/// Pure and dependency-free so it can be used inside the core engine.
pub fn format_timestamp_compact(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Howard Hinnant's days-from-civil inverse, valid for proleptic Gregorian dates.
fn civil_from_days(days_since_unix_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_unix_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_instants() {
        assert_eq!(format_timestamp_compact(0), "19700101-000000");
        assert_eq!(format_timestamp_compact(1_767_225_600), "20260101-000000");
        assert_eq!(
            format_timestamp_compact(1_767_225_600 + 86_400 + 3661),
            "20260102-010101"
        );
        assert_eq!(format_timestamp_compact(951_827_696), "20000229-123456");
    }
}
