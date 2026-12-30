//! Reading creation times out of MP4 / `QuickTime` files.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use jiff::Timestamp;

use crate::when::{self, When};

/// Seconds between the MP4 epoch (1904-01-01) and the Unix epoch.
const MP4_EPOCH_OFFSET: i64 = 2_082_844_800;

/// Cap `QuickTime` `keys` entries and metadata values so corrupt files can't OOM.
const MAX_KEYS: u32 = 4096;
const MAX_META_VALUE: usize = 1024;

/// The creation time from the file's `QuickTime` `com.apple.quicktime.creationdate`
/// metadata (if present, preserving its local UTC offset) or its `mvhd` box
/// (in UTC).
pub fn creation_time(path: &Path) -> io::Result<Option<When>> {
    let mut reader = BufReader::new(File::open(path)?);
    creation_time_from(&mut reader)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn creation_time_from<R: Read + Seek>(reader: &mut R) -> io::Result<Option<When>> {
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
    let mvhd_time = read_mvhd_creation_time(reader, moov_start, moov_end)?;
    // Prefer a timezone-aware QuickTime `com.apple.quicktime.creationdate` when
    // present (e.g. Apple `.mov` files), falling back to UTC `mvhd`.
    if let Ok(Some(local)) = read_quicktime_creation_date(reader, moov_start, moov_end) {
        return Ok(Some(local));
    }
    Ok(mvhd_time.map(When::utc))
}

fn read_mvhd_creation_time<R: Read + Seek>(
    reader: &mut R,
    moov_start: u64,
    moov_end: u64,
) -> io::Result<Option<Timestamp>> {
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

/// Read `com.apple.quicktime.creationdate` from `moov -> meta -> (keys, ilst)`.
fn read_quicktime_creation_date<R: Read + Seek>(
    reader: &mut R,
    moov_start: u64,
    moov_end: u64,
) -> io::Result<Option<When>> {
    let Some((meta_start, meta_end)) = find_box(reader, *b"meta", moov_start, moov_end)? else {
        return Ok(None);
    };
    // ISO BMFF `meta` is a FullBox (4-byte version/flags header), whereas
    // QuickTime `meta` puts child boxes (`hdlr`, `keys`, `ilst`) directly at
    // `meta_start`.
    let children_start = if meta_end - meta_start >= 12 {
        reader.seek(SeekFrom::Start(meta_start))?;
        let mut peek = [0u8; 8];
        reader.read_exact(&mut peek)?;
        if matches!(&peek[4..8], b"hdlr" | b"keys" | b"ilst") {
            meta_start
        } else if peek[0..4] == [0, 0, 0, 0] {
            meta_start + 4
        } else {
            return Ok(None);
        }
    } else {
        return Ok(None);
    };

    let Some((keys_start, keys_end)) = find_box(reader, *b"keys", children_start, meta_end)? else {
        return Ok(None);
    };
    let Some(key_index) = find_key_index(
        reader,
        keys_start,
        keys_end,
        b"com.apple.quicktime.creationdate",
    )?
    else {
        return Ok(None);
    };
    let Some((ilst_start, ilst_end)) = find_box(reader, *b"ilst", children_start, meta_end)? else {
        return Ok(None);
    };
    let Some(raw) = read_ilst_utf8(reader, ilst_start, ilst_end, key_index)? else {
        return Ok(None);
    };
    Ok(when::parse_iso8601(&raw))
}

fn find_key_index<R: Read + Seek>(
    reader: &mut R,
    keys_start: u64,
    keys_end: u64,
    target: &[u8],
) -> io::Result<Option<u32>> {
    if keys_end - keys_start < 8 {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(keys_start + 4))?; // skip version + flags
    let mut count_bytes = [0u8; 4];
    reader.read_exact(&mut count_bytes)?;
    let count = u32::from_be_bytes(count_bytes).min(MAX_KEYS);
    let mut offset = keys_start + 8;
    for index in 1..=count {
        if keys_end - offset < 8 {
            break;
        }
        reader.seek(SeekFrom::Start(offset))?;
        let mut header = [0u8; 8];
        reader.read_exact(&mut header)?;
        let size = u64::from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]));
        if size < 8 || offset.checked_add(size).is_none_or(|end| end > keys_end) {
            break;
        }
        let value_len = size - 8;
        if usize::try_from(value_len).ok() == Some(target.len()) {
            let mut value = vec![0u8; target.len()];
            reader.read_exact(&mut value)?;
            if value == target {
                return Ok(Some(index));
            }
        }
        offset += size;
    }
    Ok(None)
}

fn read_ilst_utf8<R: Read + Seek>(
    reader: &mut R,
    ilst_start: u64,
    ilst_end: u64,
    target_index: u32,
) -> io::Result<Option<String>> {
    let mut offset = ilst_start;
    while offset < ilst_end {
        if ilst_end - offset < 8 {
            break;
        }
        reader.seek(SeekFrom::Start(offset))?;
        let mut header = [0u8; 8];
        reader.read_exact(&mut header)?;
        let size = u64::from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]));
        let index = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        if size < 8 || offset.checked_add(size).is_none_or(|end| end > ilst_end) {
            break;
        }
        let item_end = offset + size;
        if index == target_index {
            let Some((data_start, data_end)) = find_box(reader, *b"data", offset + 8, item_end)?
            else {
                return Ok(None);
            };
            // `data` payload is 4-byte type indicator + 4-byte locale + UTF-8 value.
            if data_end - data_start <= 8 {
                return Ok(None);
            }
            let Ok(value_len) = usize::try_from(data_end - data_start - 8) else {
                return Ok(None);
            };
            if value_len > MAX_META_VALUE {
                return Ok(None);
            }
            reader.seek(SeekFrom::Start(data_start + 8))?;
            let mut bytes = vec![0u8; value_len];
            reader.read_exact(&mut bytes)?;
            return Ok(String::from_utf8(bytes).ok());
        }
        offset = item_end;
    }
    Ok(None)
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
            Some(When::utc(Timestamp::from_second(1_700_000_000).unwrap())),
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
            Some(When::utc(Timestamp::from_second(1_700_000_000).unwrap())),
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
            Some(When::utc(Timestamp::from_second(1_700_000_000).unwrap())),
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
            Some(When::utc(Timestamp::from_second(1_700_000_000).unwrap())),
        );
    }

    #[test]
    fn quicktime_creation_date_with_offset() {
        let mvhd_seconds = u32::try_from(1_704_769_200 + MP4_EPOCH_OFFSET).unwrap(); // 2024-01-09T03:00:00Z
        let mut mvhd_payload = vec![0, 0, 0, 0];
        mvhd_payload.extend(mvhd_seconds.to_be_bytes());
        mvhd_payload.extend([0u8; 92]);

        let mut keys = vec![0, 0, 0, 0]; // version + flags
        keys.extend(2u32.to_be_bytes()); // 2 keys
        keys.extend(boxed(*b"mdta", b"com.apple.quicktime.make"));
        keys.extend(boxed(*b"mdta", b"com.apple.quicktime.creationdate"));

        let mut data_atom_payload = 1u32.to_be_bytes().to_vec(); // UTF-8
        data_atom_payload.extend(0u32.to_be_bytes()); // locale
        data_atom_payload.extend(b"2024-01-08T22:00:00-0500");
        let item = boxed(2u32.to_be_bytes(), &boxed(*b"data", &data_atom_payload));

        for fullbox_meta in [false, true] {
            let mut meta_payload = if fullbox_meta {
                vec![0, 0, 0, 0]
            } else {
                Vec::new()
            };
            meta_payload.extend(boxed(*b"hdlr", &[0u8; 16]));
            meta_payload.extend(boxed(*b"keys", &keys));
            meta_payload.extend(boxed(*b"ilst", &item));

            let mut moov = boxed(*b"mvhd", &mvhd_payload);
            moov.extend(boxed(*b"meta", &meta_payload));

            let mut data = boxed(*b"ftyp", b"qt  \0\0\0\0qt  ");
            data.extend(boxed(*b"moov", &moov));

            let parsed = creation_time_from(&mut Cursor::new(data)).unwrap().unwrap();
            assert_eq!(parsed.date(), jiff::civil::date(2024, 1, 8));
            assert!(parsed.has_offset());
        }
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

        let mut keys = vec![0, 0, 0, 0];
        keys.extend(1u32.to_be_bytes());
        keys.extend(boxed(*b"mdta", b"com.apple.quicktime.creationdate"));
        let mut data_payload = 1u32.to_be_bytes().to_vec();
        data_payload.extend(0u32.to_be_bytes());
        data_payload.extend(b"2024-01-08T22:00:00-0500");
        let item = boxed(1u32.to_be_bytes(), &boxed(*b"data", &data_payload));
        let mut meta = boxed(*b"hdlr", &[0u8; 16]);
        meta.extend(boxed(*b"keys", &keys));
        meta.extend(boxed(*b"ilst", &item));
        let mut moov = boxed(*b"mvhd", &payload);
        moov.extend(boxed(*b"meta", &meta));
        let mut qt = boxed(*b"ftyp", b"qt  \0\0\0\0qt  ");
        qt.extend(boxed(*b"moov", &moov));

        let mut rng = crate::exif::tests::XorShift(0xF00D);
        for _ in 0..20_000 {
            let _ = creation_time_from(&mut Cursor::new(rng.mutate(&valid)));
            let _ = creation_time_from(&mut Cursor::new(rng.mutate(&qt)));
        }
    }

    #[test]
    fn malformed() {
        let data = b"PXL_20240101_000000000.mp4: some junk\n".to_vec();
        assert!(creation_time_from(&mut Cursor::new(data)).is_err());
    }
}
