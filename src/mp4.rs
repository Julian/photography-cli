//! Reading creation times out of MP4 / `QuickTime` files.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};

/// Seconds between the MP4 epoch (1904-01-01) and the Unix epoch.
const MP4_EPOCH_OFFSET: i64 = 2_082_844_800;

/// The creation time from the file's `mvhd` box, if it has one (and it's set).
pub fn creation_time(path: &Path) -> io::Result<Option<DateTime<Utc>>> {
    let mut reader = BufReader::new(File::open(path)?);
    creation_time_from(&mut reader)
}

pub fn creation_time_from<R: Read + Seek>(reader: &mut R) -> io::Result<Option<DateTime<Utc>>> {
    let end = reader.seek(SeekFrom::End(0))?;
    let Some((moov_start, moov_end)) = find_box(reader, *b"moov", 0, end)? else {
        return Ok(None);
    };
    let Some((mvhd_start, mvhd_end)) = find_box(reader, *b"mvhd", moov_start, moov_end)? else {
        return Ok(None);
    };
    let mvhd_len = mvhd_end - mvhd_start;
    if mvhd_len < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated mvhd box",
        ));
    }

    reader.seek(SeekFrom::Start(mvhd_start))?;
    let mut version_and_flags = [0u8; 4];
    reader.read_exact(&mut version_and_flags)?;
    let seconds = if version_and_flags[0] == 1 {
        if mvhd_len < 12 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated mvhd box",
            ));
        }
        let mut bytes = [0u8; 8];
        reader.read_exact(&mut bytes)?;
        u64::from_be_bytes(bytes)
    } else {
        if mvhd_len < 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated mvhd box",
            ));
        }
        let mut bytes = [0u8; 4];
        reader.read_exact(&mut bytes)?;
        u64::from(u32::from_be_bytes(bytes))
    };
    if seconds == 0 {
        return Ok(None);
    }
    let created = i64::try_from(seconds)
        .ok()
        .and_then(|seconds| TimeDelta::try_seconds(seconds - MP4_EPOCH_OFFSET))
        .and_then(|delta| DateTime::UNIX_EPOCH.checked_add_signed(delta));
    Ok(created)
}

/// Find the payload `(start, end)` offsets of the first box of the given kind.
fn find_box<R: Read + Seek>(
    reader: &mut R,
    kind: [u8; 4],
    start: u64,
    end: u64,
) -> io::Result<Option<(u64, u64)>> {
    let mut offset = start;
    while offset + 8 <= end {
        reader.seek(SeekFrom::Start(offset))?;
        let mut header = [0u8; 8];
        reader.read_exact(&mut header)?;
        let mut size = u64::from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]));
        let found = [header[4], header[5], header[6], header[7]];
        let mut header_size = 8;
        if size == 1 {
            let mut large = [0u8; 8];
            reader.read_exact(&mut large)?;
            size = u64::from_be_bytes(large);
            header_size = 16;
        } else if size == 0 {
            size = end - offset;
        }
        if size < header_size || offset.checked_add(size).is_none_or(|box_end| box_end > end) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "malformed {:?} box at offset {offset}",
                    String::from_utf8_lossy(&found)
                ),
            ));
        }
        if found == kind {
            return Ok(Some((offset + header_size, offset + size)));
        }
        offset += size;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use chrono::TimeZone;

    use super::*;

    fn boxed(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(payload.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend(&kind);
        out.extend(payload);
        out
    }

    fn mp4(mvhd_payload: &[u8]) -> Vec<u8> {
        let mut out = boxed(*b"ftyp", b"isom\0\0\x02\0");
        out.extend(boxed(*b"free", b"hello"));
        out.extend(boxed(*b"moov", &boxed(*b"mvhd", mvhd_payload)));
        out
    }

    #[test]
    fn version_0() {
        let seconds = u32::try_from(1_700_000_000 + MP4_EPOCH_OFFSET).unwrap();
        let mut payload = vec![0, 0, 0, 0];
        payload.extend(seconds.to_be_bytes());
        payload.extend([0u8; 92]);
        assert_eq!(
            creation_time_from(&mut Cursor::new(mp4(&payload))).unwrap(),
            Some(Utc.timestamp_opt(1_700_000_000, 0).unwrap()),
        );
    }

    #[test]
    fn version_1() {
        let seconds = u64::try_from(1_700_000_000 + MP4_EPOCH_OFFSET).unwrap();
        let mut payload = vec![1, 0, 0, 0];
        payload.extend(seconds.to_be_bytes());
        payload.extend([0u8; 100]);
        assert_eq!(
            creation_time_from(&mut Cursor::new(mp4(&payload))).unwrap(),
            Some(Utc.timestamp_opt(1_700_000_000, 0).unwrap()),
        );
    }

    #[test]
    fn unset() {
        let payload = vec![0u8; 100];
        assert_eq!(
            creation_time_from(&mut Cursor::new(mp4(&payload))).unwrap(),
            None
        );
    }

    #[test]
    fn no_moov() {
        let data = boxed(*b"ftyp", b"isom\0\0\x02\0");
        assert_eq!(creation_time_from(&mut Cursor::new(data)).unwrap(), None);
    }

    #[test]
    fn largesize_box() {
        let seconds = u32::try_from(1_700_000_000 + MP4_EPOCH_OFFSET).unwrap();
        let mut payload = vec![0, 0, 0, 0];
        payload.extend(seconds.to_be_bytes());
        payload.extend([0u8; 92]);
        let mvhd = boxed(*b"mvhd", &payload);
        let mut data = boxed(*b"ftyp", b"isom\0\0\x02\0");
        data.extend(1u32.to_be_bytes());
        data.extend(b"moov");
        data.extend(u64::try_from(mvhd.len() + 16).unwrap().to_be_bytes());
        data.extend(&mvhd);
        assert_eq!(
            creation_time_from(&mut Cursor::new(data)).unwrap(),
            Some(Utc.timestamp_opt(1_700_000_000, 0).unwrap()),
        );
    }

    #[test]
    fn fuzz_does_not_panic() {
        let mut payload = vec![1, 0, 0, 0];
        payload.extend(u64::MAX.to_be_bytes());
        payload.extend([0u8; 100]);
        let valid = mp4(&payload);
        let mut rng = crate::exif::tests::XorShift(0xF00D);
        for _ in 0..20_000 {
            let _ = creation_time_from(&mut Cursor::new(rng.mutate(&valid)));
        }
    }

    #[test]
    fn truncated_mvhd() {
        let mut data = boxed(*b"ftyp", b"isom\0\0\x02\0");
        // mvhd claims 6 bytes payload (too short for v0 creation_time), followed by another box.
        let mut moov = boxed(*b"mvhd", &[0, 0, 0, 0, 1, 2]);
        moov.extend(boxed(*b"free", &[0; 16]));
        data.extend(boxed(*b"moov", &moov));
        assert!(creation_time_from(&mut Cursor::new(data)).is_err());
    }

    #[test]
    fn malformed() {
        let data = b"PXL_20240101_000000000.mp4: some junk\n".to_vec();
        assert!(creation_time_from(&mut Cursor::new(data)).is_err());
    }
}
