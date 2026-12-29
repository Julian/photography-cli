//! Reading creation times out of MP4 / `QuickTime` files.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use jiff::Timestamp;

/// Seconds between the MP4 epoch (1904-01-01) and the Unix epoch.
const MP4_EPOCH_OFFSET: i64 = 2_082_844_800;

/// The creation time from the file's `mvhd` box, if it has one (and it's set).
pub fn creation_time(path: &Path) -> io::Result<Option<Timestamp>> {
    let mut reader = BufReader::new(File::open(path)?);
    creation_time_from(&mut reader)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn creation_time_from<R: Read + Seek>(reader: &mut R) -> io::Result<Option<Timestamp>> {
    let end = reader.seek(SeekFrom::End(0))?;
    if end < 8 {
        return Err(invalid("file is too short to be an MP4"));
    }

    // Walk every top-level box so we catch empty, all-zero, or truncated files,
    // while recording the first `moov` box along the way.
    let mut offset = 0;
    let mut moov = None;
    let mut recognized = false;
    while offset < end {
        let (kind, payload_start, box_end) = read_box_header(reader, offset, end)?;
        if matches!(&kind, b"ftyp" | b"moov" | b"mdat") {
            recognized = true;
        }
        if kind == *b"moov" && moov.is_none() {
            moov = Some((payload_start, box_end));
        }
        offset = box_end;
    }
    if !recognized {
        return Err(invalid("not an MP4 / QuickTime file"));
    }

    let Some((moov_start, moov_end)) = moov else {
        return Ok(None);
    };
    let Some((mvhd_start, mvhd_end)) = find_box(reader, *b"mvhd", moov_start, moov_end)? else {
        return Ok(None);
    };
    let mvhd_len = mvhd_end - mvhd_start;
    if mvhd_len < 4 {
        return Err(invalid("truncated mvhd box"));
    }

    reader.seek(SeekFrom::Start(mvhd_start))?;
    let mut version_and_flags = [0u8; 4];
    reader.read_exact(&mut version_and_flags)?;
    let seconds = match version_and_flags[0] {
        0 => {
            if mvhd_len < 8 {
                return Err(invalid("truncated mvhd box"));
            }
            let mut bytes = [0u8; 4];
            reader.read_exact(&mut bytes)?;
            u64::from(u32::from_be_bytes(bytes))
        }
        1 => {
            if mvhd_len < 12 {
                return Err(invalid("truncated mvhd box"));
            }
            let mut bytes = [0u8; 8];
            reader.read_exact(&mut bytes)?;
            u64::from_be_bytes(bytes)
        }
        version => return Err(invalid(format!("unknown mvhd version {version}"))),
    };
    if seconds == 0 {
        return Ok(None);
    }
    let created = i64::try_from(seconds)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds - MP4_EPOCH_OFFSET).ok());
    Ok(created)
}

/// Read the box header at `offset` (bounded by `end`), returning
/// `(kind, payload_start, box_end)`.
fn read_box_header<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    end: u64,
) -> io::Result<([u8; 4], u64, u64)> {
    if end - offset < 8 {
        return Err(invalid(format!("truncated box header at offset {offset}")));
    }
    reader.seek(SeekFrom::Start(offset))?;
    let mut header = [0u8; 8];
    reader.read_exact(&mut header)?;
    let mut size = u64::from(u32::from_be_bytes([
        header[0], header[1], header[2], header[3],
    ]));
    let kind = [header[4], header[5], header[6], header[7]];
    // ISO BMFF / QuickTime 4CCs are printable ASCII, except MacRoman `©` (0xA9)
    // used by QuickTime metadata atoms like `©day`, `©xyz`, `©nam`.
    if !kind
        .iter()
        .all(|byte| (0x20..=0x7E).contains(byte) || *byte == 0xA9)
    {
        return Err(invalid(format!("invalid box type at offset {offset}")));
    }
    let mut header_size = 8;
    if size == 1 {
        if end - offset < 16 {
            return Err(invalid(format!(
                "truncated extended box header at offset {offset}"
            )));
        }
        let mut large = [0u8; 8];
        reader.read_exact(&mut large)?;
        size = u64::from_be_bytes(large);
        header_size = 16;
    } else if size == 0 {
        size = end - offset;
    }
    let Some(box_end) = offset.checked_add(size) else {
        return Err(invalid(format!("box size overflow at offset {offset}")));
    };
    if size < header_size || box_end > end {
        return Err(invalid(format!(
            "malformed {:?} box at offset {offset}",
            String::from_utf8_lossy(&kind),
        )));
    }
    Ok((kind, offset + header_size, box_end))
}

/// Find the payload `(start, end)` offsets of the first box of the given kind.
fn find_box<R: Read + Seek>(
    reader: &mut R,
    target: [u8; 4],
    start: u64,
    end: u64,
) -> io::Result<Option<(u64, u64)>> {
    let mut offset = start;
    while offset < end {
        let (kind, payload_start, box_end) = read_box_header(reader, offset, end)?;
        if kind == target {
            return Ok(Some((payload_start, box_end)));
        }
        offset = box_end;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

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
            Some(Timestamp::from_second(1_700_000_000).unwrap()),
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
            Some(Timestamp::from_second(1_700_000_000).unwrap()),
        );
    }

    #[test]
    fn unknown_mvhd_version_is_rejected() {
        let mut payload = vec![2, 0, 0, 0];
        payload.extend([0u8; 100]);
        assert!(creation_time_from(&mut Cursor::new(mp4(&payload))).is_err());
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
            Some(Timestamp::from_second(1_700_000_000).unwrap()),
        );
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
    fn truncated_largesize_inside_moov_is_rejected() {
        let mut data = boxed(*b"ftyp", b"isom\0\0\x02\0");
        // Inside moov, a box claims size=1 (extended) with only 12 bytes left in moov.
        let bad_child = [0, 0, 0, 1, b'm', b'v', b'h', b'd', 0, 0, 0, 0];
        data.extend(boxed(*b"moov", &bad_child));
        data.extend(boxed(*b"free", &[0; 32]));
        assert!(creation_time_from(&mut Cursor::new(data)).is_err());
    }

    #[test]
    fn quicktime_copyright_atoms() {
        let seconds = u32::try_from(1_700_000_000 + MP4_EPOCH_OFFSET).unwrap();
        let mut payload = vec![0, 0, 0, 0];
        payload.extend(seconds.to_be_bytes());
        payload.extend([0u8; 92]);

        let mut moov = boxed([0xA9, b'd', b'a', b'y'], b"2023-11-14");
        moov.extend(boxed(*b"mvhd", &payload));

        let mut data = boxed(*b"ftyp", b"qt  \0\0\0\0qt  ");
        data.extend(boxed([0xA9, b'x', b'y', b'z'], b"+40.7-074.0/"));
        data.extend(boxed(*b"moov", &moov));

        assert_eq!(
            creation_time_from(&mut Cursor::new(data)).unwrap(),
            Some(Timestamp::from_second(1_700_000_000).unwrap()),
        );
    }

    #[test]
    fn empty_tiny_and_all_zero_files_are_rejected() {
        for bad in [vec![], vec![0; 4], vec![0; 1024], vec![b'a'; 16]] {
            assert!(creation_time_from(&mut Cursor::new(bad)).is_err());
        }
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
    fn malformed() {
        let data = b"PXL_20240101_000000000.mp4: some junk\n".to_vec();
        assert!(creation_time_from(&mut Cursor::new(data)).is_err());
    }
}
