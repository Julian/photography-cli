//! Timestamps, EXIF/filename date parsing, and choosing a file's date.

use std::fmt;

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp, civil};

/// The earliest year we assume we'll ever see a photo from.
const EARLIEST_YEAR: i16 = 1989;

/// File modification times newer than this long ago are assumed to be the
/// time some broken filesystem copied the file, rather than when it was taken.
const MTIME_TRUST_WINDOW: SignedDuration = SignedDuration::from_hours(72);

/// How far apart the different dates we find for a file can be before we
/// consider them to disagree (and therefore need a human to look).
///
/// We allow for 24 hours of difference because we're not always sure about
/// time zones, and somewhere has probably introduced naive datetimes.
const DATE_TOLERANCE: SignedDuration = SignedDuration::from_hours(24);

/// A point in time together with the UTC offset it was recorded in (if known).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct When {
    instant: Timestamp,
    offset: Option<Offset>,
}

impl When {
    pub const fn utc(instant: Timestamp) -> Self {
        Self {
            instant,
            offset: None,
        }
    }

    pub fn from_civil(datetime: civil::DateTime, offset: Option<Offset>) -> Option<Self> {
        offset
            .unwrap_or(Offset::UTC)
            .to_timestamp(datetime)
            .ok()
            .map(|instant| Self { instant, offset })
    }

    pub const fn instant(self) -> Timestamp {
        self.instant
    }

    pub const fn has_offset(self) -> bool {
        self.offset.is_some()
    }

    pub fn date(self) -> civil::Date {
        self.offset
            .unwrap_or(Offset::UTC)
            .to_datetime(self.instant)
            .date()
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            self.instant
                .display_with_offset(self.offset.unwrap_or(Offset::UTC))
        )
    }
}

/// The dates we found for a file, when they disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disagreement {
    pub path: Option<When>,
    pub metadata: Option<When>,
    pub mtime: Option<When>,
}

impl fmt::Display for Disagreement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show =
            |when: Option<When>| when.map_or_else(|| "-".to_owned(), |when| when.to_string());
        write!(
            f,
            "dates disagree (path: {}, metadata: {}, mtime: {})",
            show(self.path),
            show(self.metadata),
            show(self.mtime),
        )
    }
}

/// Parse an EXIF `DateTime*` value (plus its optional `OffsetTime*`).
///
/// EXIF datetimes look like `2024:01:08 04:37:40`, which is *not* ISO 8601.
/// When there's no offset, we treat the time as UTC (which is wrong by at most
/// a day, a discrepancy we tolerate elsewhere).
pub fn parse_exif(value: &str, offset: Option<&str>) -> Option<When> {
    fn trim(s: &str) -> &str {
        s.trim_matches(['\0', ' '])
    }
    let naive = civil::DateTime::strptime("%Y:%m:%d %H:%M:%S", trim(value)).ok()?;
    let offset = offset.and_then(|offset| parse_offset(trim(offset), true));
    When::from_civil(naive, offset)
}

/// Parse an ISO 8601 datetime such as `2024-01-08T22:00:00-0500` or
/// `2024-01-08T22:00:00.123-05:00` (as stored in `QuickTime` `creationdate`).
pub fn parse_iso8601(value: &str) -> Option<When> {
    let trimmed = value.trim_matches(['\0', ' ', '\t', '\r', '\n']);
    let bytes = trimmed.as_bytes();
    if bytes.len() < 19 || !bytes[..19].is_ascii() {
        return None;
    }
    let naive = civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", &trimmed[..19]).ok()?;
    let mut rest = &trimmed[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let offset = match rest {
        "" => None,
        "Z" | "z" => Some(Offset::UTC),
        other => Some(parse_offset(other, false)?),
    };
    When::from_civil(naive, offset)
}

/// Parse a UTC offset like `+05:00` (or `+0500` when `require_colon` is false).
fn parse_offset(offset: &str, require_colon: bool) -> Option<Offset> {
    let bytes = offset.as_bytes();
    let minute_start = match bytes.len() {
        6 if bytes[3] == b':' => 4,
        5 if !require_colon => 3,
        _ => return None,
    };
    // N.B. work on bytes, as the value may not be ASCII (so slicing the
    //      string itself could split a character).
    let digits = |range: std::ops::Range<usize>| -> Option<i32> {
        bytes[range].iter().try_fold(0, |total, byte| {
            byte.is_ascii_digit()
                .then(|| total * 10 + i32::from(byte - b'0'))
        })
    };
    let hours = digits(1..3)?;
    let minutes = digits(minute_start..minute_start + 2)?;
    if hours >= 24 || minutes >= 60 {
        return None;
    }
    let seconds = hours * 3600 + minutes * 60;
    match bytes[0] {
        b'+' => Offset::from_seconds(seconds).ok(),
        b'-' => Offset::from_seconds(-seconds).ok(),
        _ => None,
    }
}

/// Parse a datetime out of a `PXL_`/`IMG_`/`VID_` filename's date/time parts.
fn parse_filename(ymd: &str, time_and_rest: &str, now: Timestamp) -> Option<When> {
    if ymd.len() != 8 || !ymd.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let date = civil::Date::strptime("%Y%m%d", ymd).ok()?;
    let time = time_and_rest.split(['.', '_']).next().unwrap_or_default();
    let time = ((6..=12).contains(&time.len()) && time.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| civil::Time::strptime("%H%M%S", &time[..6]).ok())
        .flatten()
        .unwrap_or(civil::Time::MIN);
    plausible(When::from_civil(date.to_datetime(time), None), now)
}

/// The given datetime, if it's a plausible time for a photo to be taken.
fn plausible(when: Option<When>, latest: Timestamp) -> Option<When> {
    when.filter(|when| when.date().year() >= EARLIEST_YEAR && when.instant() <= latest)
}

/// Choose a file's date from its filename, metadata, and mtime.
///
/// Returns `Ok(date)` if the dates agree (or we trust the filename), `Err(None)`
/// if there are no usable dates or the filename is numeric/UUID, or
/// `Err(Some(disagreement))` if the dates disagree by more than a day.
pub fn select(
    stem: &str,
    metadata: Option<When>,
    mtime: Option<When>,
    now: Timestamp,
) -> Result<When, Option<Disagreement>> {
    // If the mtime is in the past few days (or in the future), ignore it,
    // as probably we have media whose mtime has been lost and set to when
    // we copied the files from whatever broken filesystem they came from.
    let from_mtime = plausible(mtime, now - MTIME_TRUST_WINDOW);

    let mut from_path = None;
    let normalized = stem.replace('-', "_");
    let parts: Vec<&str> = normalized.splitn(3, '_').collect();
    match parts.as_slice() {
        [prefix, ymd, rest] if matches!(*prefix, "PXL" | "IMG" | "VID") => {
            from_path = parse_filename(ymd, rest, now);
        }
        _ if stem.starts_with(|c: char| c.is_ascii_digit())
            || uuid::Uuid::try_parse(stem).is_ok() =>
        {
            return Err(None);
        }
        // Some naming scheme we don't (yet?) know how to parse, e.g.
        // DSC_1234.JPG, so rely on the other dates we've got.
        _ => {}
    }

    let from_metadata = plausible(metadata, now);

    // Sorting is stable, so on same-instant ties we prefer path, then metadata.
    let mut dates: Vec<When> = [from_path, from_metadata, from_mtime]
        .into_iter()
        .flatten()
        .collect();
    dates.sort_by_key(|when| when.instant());
    let chosen = match dates.as_slice() {
        [] => return Err(None),
        [date] => *date,
        [earliest, .., latest] => {
            // Trust path dates a lot
            if from_path.is_some_and(|path| earliest.instant() == path.instant()) {
                *earliest
            } else if latest.instant().duration_since(earliest.instant()) > DATE_TOLERANCE {
                return Err(Some(Disagreement {
                    path: from_path,
                    metadata: from_metadata,
                    mtime: from_mtime,
                }));
            } else {
                *earliest
            }
        }
    };
    // If EXIF gave an explicit UTC offset and agrees with the chosen date,
    // prefer it so evening photos are filed under their local calendar day
    // rather than UTC (e.g. from a Pixel filename or mtime).
    if let Some(metadata) = from_metadata
        && metadata.has_offset()
        && metadata.instant().duration_since(chosen.instant()).abs() <= DATE_TOLERANCE
    {
        Ok(metadata)
    } else {
        Ok(chosen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_hms(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> When {
        let dt = civil::DateTime::new(year, month, day, hour, minute, second, 0).unwrap();
        When::from_civil(dt, None).unwrap()
    }

    fn at(year: i16, month: i8, day: i8, hour: i8) -> When {
        at_hms(year, month, day, hour, 0, 0)
    }

    #[test]
    fn exif_datetimes() {
        assert_eq!(
            parse_exif("2024:01:08 04:37:40", None),
            Some(at_hms(2024, 1, 8, 4, 37, 40)),
        );
        let with_offset = parse_exif("2024:01:08 22:00:00\0", Some("-05:00")).unwrap();
        assert_eq!(with_offset.offset, Some(Offset::from_hours(-5).unwrap()));
        assert_eq!(with_offset.instant(), at(2024, 1, 9, 3).instant());
        assert_eq!(parse_exif("0000:00:00 00:00:00", None), None);
        assert_eq!(parse_exif("2024-01-08T04:37:40", None), None);
        for bad in ["+1:00", "+01:99", "+25:00", "-24:00", "+00:60"] {
            assert_eq!(
                parse_exif("2024:01:08 04:37:40", Some(bad)).unwrap().offset,
                None,
                "{bad:?}",
            );
        }
    }

    #[test]
    fn non_ascii_offsets_are_ignored() {
        for offset in [
            "\u{FFFD}:00",
            "é0:00",
            "+0é:00",
            "+00:é0",
            "+\u{FFFD}",
            "+٠٠:٠٠",
        ] {
            let parsed = parse_exif("2024:01:08 04:37:40", Some(offset)).unwrap();
            assert_eq!(parsed.offset, None, "{offset:?}");
        }
    }

    #[test]
    fn iso8601_datetimes() {
        let qt = parse_iso8601("2024-01-08T22:00:00-0500").unwrap();
        assert_eq!(qt.offset, Some(Offset::from_hours(-5).unwrap()));
        assert_eq!(qt.date(), civil::date(2024, 1, 8));
        assert_eq!(qt.instant(), at(2024, 1, 9, 3).instant());

        let with_colon = parse_iso8601("2024-01-09T01:00:00.123+09:00\0").unwrap();
        assert_eq!(with_colon.offset, Some(Offset::from_hours(9).unwrap()));
        assert_eq!(with_colon.date(), civil::date(2024, 1, 9));

        let utc_z = parse_iso8601("2024-01-09T03:00:00Z").unwrap();
        assert_eq!(utc_z.offset, Some(Offset::UTC));

        let naive = parse_iso8601("2024-01-09T03:00:00").unwrap();
        assert_eq!(naive.offset, None);

        for bad in [
            "",
            "2024-01-08",
            "2024-01-08T22:00:00.",
            "2024-01-08T22:00:00+2500",
            "2024-01-08T22:00:00bogus",
            "é024-01-08T22:00:00-0500",
        ] {
            assert_eq!(parse_iso8601(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn fuzz_exif_datetimes_do_not_panic() {
        let mut rng = crate::exif::tests::XorShift(0xDA7E);
        let date = b"2024:01:08 04:37:40";
        let offset = b"-05:00";
        let iso = b"2024-01-08T22:00:00.123-0500";
        for _ in 0..20_000 {
            let date = String::from_utf8_lossy(&rng.mutate(date)).into_owned();
            let offset = String::from_utf8_lossy(&rng.mutate(offset)).into_owned();
            let iso = String::from_utf8_lossy(&rng.mutate(iso)).into_owned();
            let _ = parse_exif(&date, Some(&offset));
            let _ = parse_iso8601(&iso);
        }
    }

    #[test]
    fn filename_datetimes() {
        let now = at(2026, 1, 1, 0).instant();
        assert_eq!(
            parse_filename("20240101", "123456789", now),
            Some(at_hms(2024, 1, 1, 12, 34, 56)),
        );
        assert_eq!(
            parse_filename("20240101", "123456789.RAW_02.ORIGINAL", now),
            Some(at_hms(2024, 1, 1, 12, 34, 56)),
        );
        assert_eq!(
            parse_filename("20240101", "123456_1", now),
            Some(at_hms(2024, 1, 1, 12, 34, 56)),
        );
        assert_eq!(
            parse_filename("20240101", "WA0001", now),
            Some(at(2024, 1, 1, 0))
        );
        assert_eq!(
            parse_filename("20240101", "996199", now),
            Some(at(2024, 1, 1, 0))
        );
        assert_eq!(parse_filename("20231301", "123456789", now), None);
        assert_eq!(parse_filename("19800101", "123456789", now), None);
        assert_eq!(parse_filename("20990101", "123456789", now), None);
        assert_eq!(parse_filename("2024010", "123456789", now), None);
    }

    #[test]
    fn date_selection() {
        let now = at(2026, 1, 1, 0).instant();
        // Path is earliest, so trusted even though metadata disagrees.
        assert_eq!(
            select(
                "PXL_20240101_120000000",
                Some(at(2024, 3, 1, 12)),
                Some(at(2025, 12, 31, 0)),
                now,
            ),
            Ok(at(2024, 1, 1, 12)),
        );
        // Metadata earlier than the path by more than a day disagrees.
        assert!(matches!(
            select(
                "PXL_20240301_120000000",
                Some(at(2024, 1, 1, 12)),
                Some(at(2025, 12, 31, 0)),
                now,
            ),
            Err(Some(_)),
        ));
        // Close enough uses the earliest.
        assert_eq!(
            select(
                "DSC_0001",
                Some(at(2024, 1, 2, 1)),
                Some(at(2024, 1, 1, 23)),
                now,
            ),
            Ok(at(2024, 1, 1, 23)),
        );
        // No dates at all.
        assert_eq!(
            select("DSC_0001", None, Some(at(2025, 12, 31, 0)), now),
            Err(None)
        );
        // Numeric names are always manual.
        assert_eq!(
            select(
                "12345",
                Some(at(2024, 1, 1, 0)),
                Some(at(2024, 1, 1, 0)),
                now,
            ),
            Err(None)
        );
        // Pixel UTC filename + local EXIF offset prefers the local calendar day
        // (both on an exact tie and with a 1-second rounding difference).
        let ny_exif = parse_exif("2024:01:08 22:00:00", Some("-05:00")).unwrap();
        assert_eq!(
            select("PXL_20240109_030000123", Some(ny_exif), None, now)
                .unwrap()
                .date(),
            civil::date(2024, 1, 8),
        );
        let ny_exif_rounded = parse_exif("2024:01:08 22:00:01", Some("-05:00")).unwrap();
        assert_eq!(
            select("PXL_20240109_030000900", Some(ny_exif_rounded), None, now)
                .unwrap()
                .date(),
            civil::date(2024, 1, 8),
        );
        let tokyo_exif = parse_exif("2024:01:09 01:00:00", Some("+09:00")).unwrap();
        assert_eq!(
            select("PXL_20240108_160000123", Some(tokyo_exif), None, now)
                .unwrap()
                .date(),
            civil::date(2024, 1, 9),
        );
        // Local IMG_ filename at 1am UTC-5 does not double-subtract the offset.
        let ny_1am = parse_exif("2024:01:09 01:00:00", Some("-05:00")).unwrap();
        assert_eq!(
            select("IMG_20240109_010000", Some(ny_1am), None, now)
                .unwrap()
                .date(),
            civil::date(2024, 1, 9),
        );
        // Earlier filename still wins over a much later EXIF even with an offset.
        let later_exif = parse_exif("2024:03:01 12:00:00", Some("-05:00")).unwrap();
        assert_eq!(
            select("PXL_20240101_120000000", Some(later_exif), None, now)
                .unwrap()
                .date(),
            civil::date(2024, 1, 1),
        );
    }
}
