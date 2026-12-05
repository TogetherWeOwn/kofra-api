//! RFC 3339 UTC timestamps, as the contract writes them
//! (`2026-11-19T10:00:00Z`), from and to Unix milliseconds.

use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Milliseconds in a day.
pub const DAY_MS: u64 = 86_400_000;

/// `ms` as an RFC 3339 UTC timestamp to the second.
pub fn format(ms: u64) -> String {
    const MAX_RFC3339: &str = "9999-12-31T23:59:59Z";
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
    let Ok(timestamp) = OffsetDateTime::from_unix_timestamp(secs) else {
        return MAX_RFC3339.to_owned();
    };
    let (year, month, day) = timestamp.to_calendar_date();
    if year > 9999 {
        return MAX_RFC3339.to_owned();
    }
    let (hour, minute, second) = timestamp.to_hms();

    // Write the fixed-width UTC form directly so a listing does not run the
    // general formatter for every row.
    let mut bytes = *b"0000-00-00T00:00:00Z";
    write_two_digits(&mut bytes[..2], (year / 100) as u8);
    write_two_digits(&mut bytes[2..4], (year % 100) as u8);
    write_two_digits(&mut bytes[5..7], month.into());
    write_two_digits(&mut bytes[8..10], day);
    write_two_digits(&mut bytes[11..13], hour);
    write_two_digits(&mut bytes[14..16], minute);
    write_two_digits(&mut bytes[17..19], second);
    str::from_utf8(&bytes)
        .expect("timestamp is ASCII")
        .to_owned()
}

fn write_two_digits(bytes: &mut [u8], value: u8) {
    bytes[0] = b'0' + value / 10;
    bytes[1] = b'0' + value % 10;
}

/// An RFC 3339 timestamp (any offset) as Unix milliseconds, if it is valid
/// and not before 1970.
pub fn parse(s: &str) -> Option<u64> {
    let t = OffsetDateTime::parse(s, &Rfc3339).ok()?;
    u64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_the_contract_shape() {
        assert_eq!(format(1_763_546_400_000), "2025-11-19T10:00:00Z");
        assert_eq!(parse("2025-11-19T10:00:00Z"), Some(1_763_546_400_000));
        assert_eq!(parse("2025-11-19T11:00:00+01:00"), Some(1_763_546_400_000));
        assert_eq!(parse("2025-11-19"), None);
        assert_eq!(parse("1969-12-31T23:59:59Z"), None);
    }

    #[test]
    fn response_timestamps_keep_padding_precision_and_range() {
        assert_eq!(format(0), "1970-01-01T00:00:00Z");
        assert_eq!(format(951_782_400_999), "2000-02-29T00:00:00Z");
        assert_eq!(format(951_782_401_000), "2000-02-29T00:00:01Z");
        assert_eq!(format(253_402_300_799_999), "9999-12-31T23:59:59Z");
        assert_eq!(format(253_402_300_800_000), "9999-12-31T23:59:59Z");
        assert_eq!(format(u64::MAX), "9999-12-31T23:59:59Z");
    }
}
