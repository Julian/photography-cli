//! Just enough EXIF reading for our purposes.
//!
//! We need `DateTimeOriginal` and `OffsetTimeOriginal` from the EXIF sub-IFD,
//! and to know which GPS tags are present.
//!
//! General purpose EXIF crates exist (e.g. `kamadak-exif`), but they read the
//! whole of TIFF-based files into memory, and DNGs are TIFF-based files which
//! are often tens of megabytes. We instead seek to exactly what we need.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use crate::when::{self, When};

/// TIFF tags we care about.
const EXIF_IFD_POINTER: u16 = 0x8769;
const GPS_IFD_POINTER: u16 = 0x8825;
const DATE_TIME_ORIGINAL: u16 = 0x9003;
const OFFSET_TIME_ORIGINAL: u16 = 0x9011;

/// TIFF field types we care about.
const ASCII: u16 = 2;
const LONG: u16 = 4;
const IFD: u16 = 13;

/// Refuse to believe IFDs with more entries than this.
const MAX_ENTRIES: u16 = 4096;
/// Refuse to believe ASCII values longer than this (for the tags we read).
const MAX_ASCII: u32 = 1024;

/// The bits of EXIF / XMP metadata we look at.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Exif {
    pub taken: Option<When>,
    pub gps_tags: BTreeSet<u16>,
    /// Whether the image's XMP declares an embedded Motion Photo / `MicroVideo`.
    pub has_motion_photo: bool,
}

/// Read the EXIF (and Motion Photo XMP) data from a JPEG or TIFF-based
/// (e.g. DNG) file.
///
/// Files without EXIF data have empty (default) EXIF data, but files which
/// don't seem to be JPEGs or TIFFs at all are errors.
pub fn read(path: &Path) -> io::Result<Exif> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            invalid("file is too short")
        } else {
            error
        }
    })?;
    reader.seek(SeekFrom::Start(0))?;

    if magic[..2] == [0xFF, 0xD8] {
        let (exif_segment, has_motion_photo) = jpeg_metadata(&mut reader)?;
        let mut exif = exif_segment.map_or_else(
            || Ok(Exif::default()),
            |segment| parse_tiff(&mut Cursor::new(segment)),
        )?;
        exif.has_motion_photo = has_motion_photo;
        Ok(exif)
    } else if &magic == b"II*\0" || &magic == b"MM\0*" {
        parse_tiff(&mut reader)
    } else {
        Err(invalid("not a JPEG or TIFF-based file"))
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Whether an XMP packet declares an embedded Motion Photo / `MicroVideo` clip
/// (covering both modern `MotionPhoto` / `Container:Directory` and legacy
/// `MicroVideo` Pixel/Android XMP schemas).
fn xmp_has_motion_photo(xmp: &[u8]) -> bool {
    let text = String::from_utf8_lossy(xmp);
    [
        "MotionPhoto=\"1\"",
        "MotionPhoto='1'",
        "MotionPhoto>1<",
        "MicroVideo=\"1\"",
        "MicroVideo='1'",
        "MicroVideo>1<",
        "Semantic=\"MotionPhoto\"",
        "Semantic='MotionPhoto'",
        "Semantic>MotionPhoto<",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

/// Scan a JPEG's header segments for its EXIF (APP1) TIFF payload and any
/// Motion Photo XMP declaration.
fn jpeg_metadata<R: Read + Seek>(reader: &mut R) -> io::Result<(Option<Vec<u8>>, bool)> {
    reader.seek(SeekFrom::Start(2))?; // SOI
    let mut exif = None;
    let mut has_motion_photo = false;
    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        if byte[0] != 0xFF {
            return Err(invalid("corrupt JPEG (expected a marker)"));
        }
        let mut marker = 0xFF;
        while marker == 0xFF {
            reader.read_exact(&mut byte)?;
            marker = byte[0];
        }
        match marker {
            // Start of scan or end of image: no more metadata.
            0xDA | 0xD9 => return Ok((exif, has_motion_photo)),
            // Standalone markers without a length.
            0x01 | 0xD0..=0xD7 => {}
            _ => {
                let length = read_u16(reader, true)?;
                let length = length
                    .checked_sub(2)
                    .ok_or_else(|| invalid("corrupt JPEG (bad segment length)"))?;
                if marker == 0xE1 {
                    let mut segment = vec![0u8; usize::from(length)];
                    reader.read_exact(&mut segment)?;
                    if exif.is_none()
                        && let Some(tiff) = segment.strip_prefix(b"Exif\0\0")
                    {
                        exif = Some(tiff.to_vec());
                    } else if let Some(xmp) =
                        segment.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0")
                        && xmp_has_motion_photo(xmp)
                    {
                        has_motion_photo = true;
                    }
                } else {
                    reader.seek(SeekFrom::Current(i64::from(length)))?;
                }
            }
        }
    }
}

struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    value: [u8; 4],
}

struct Tiff<'a, R> {
    reader: &'a mut R,
    big_endian: bool,
}

impl<R: Read + Seek> Tiff<'_, R> {
    const fn u16(&self, bytes: [u8; 2]) -> u16 {
        if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        }
    }

    const fn u32(&self, bytes: [u8; 4]) -> u32 {
        if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        }
    }

    fn ifd(&mut self, offset: u32) -> io::Result<Vec<Entry>> {
        self.reader.seek(SeekFrom::Start(u64::from(offset)))?;
        let count = read_u16(self.reader, self.big_endian)?;
        if count > MAX_ENTRIES {
            return Err(invalid(format!("implausible IFD with {count} entries")));
        }
        let mut raw = vec![0u8; usize::from(count) * 12];
        self.reader.read_exact(&mut raw)?;
        Ok(raw
            .as_chunks::<12>()
            .0
            .iter()
            .map(|chunk| Entry {
                tag: self.u16([chunk[0], chunk[1]]),
                kind: self.u16([chunk[2], chunk[3]]),
                count: self.u32([chunk[4], chunk[5], chunk[6], chunk[7]]),
                value: [chunk[8], chunk[9], chunk[10], chunk[11]],
            })
            .collect())
    }

    fn pointer(&self, entries: &[Entry], tag: u16) -> io::Result<Option<u32>> {
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.tag == tag && matches!(entry.kind, LONG | IFD) && entry.count == 1)
        else {
            return Ok(None);
        };
        match self.u32(entry.value) {
            0 => Ok(None),
            1..8 => Err(invalid(format!("invalid IFD offset for tag {tag:#x}"))),
            offset => Ok(Some(offset)),
        }
    }

    fn ascii(&mut self, entries: &[Entry], tag: u16) -> io::Result<Option<String>> {
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.tag == tag && entry.kind == ASCII)
        else {
            return Ok(None);
        };
        if entry.count > MAX_ASCII {
            return Err(invalid(format!("implausibly long value for tag {tag:#x}")));
        }
        let bytes = if entry.count <= 4 {
            entry.value[..entry.count as usize].to_vec()
        } else {
            self.reader
                .seek(SeekFrom::Start(u64::from(self.u32(entry.value))))?;
            let mut bytes = vec![0u8; entry.count as usize];
            self.reader.read_exact(&mut bytes)?;
            bytes
        };
        let end = bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(bytes.len());
        Ok(Some(String::from_utf8_lossy(&bytes[..end]).into_owned()))
    }
}

fn read_u16<R: Read>(reader: &mut R, big_endian: bool) -> io::Result<u16> {
    let mut bytes = [0u8; 2];
    reader.read_exact(&mut bytes)?;
    Ok(if big_endian {
        u16::from_be_bytes(bytes)
    } else {
        u16::from_le_bytes(bytes)
    })
}

fn parse_tiff<R: Read + Seek>(reader: &mut R) -> io::Result<Exif> {
    let mut header = [0u8; 8];
    reader.read_exact(&mut header)?;
    let big_endian = match &header[..4] {
        b"II*\0" => false,
        b"MM\0*" => true,
        _ => return Err(invalid("corrupt TIFF header")),
    };
    let mut tiff = Tiff { reader, big_endian };
    let ifd0_offset = tiff.u32([header[4], header[5], header[6], header[7]]);
    if ifd0_offset < 8 {
        return Err(invalid("invalid IFD0 offset"));
    }
    let ifd0 = tiff.ifd(ifd0_offset)?;

    let (mut date_time_original, mut offset_time_original) =
        if let Some(offset) = tiff.pointer(&ifd0, EXIF_IFD_POINTER)? {
            let entries = tiff.ifd(offset)?;
            (
                tiff.ascii(&entries, DATE_TIME_ORIGINAL)?,
                tiff.ascii(&entries, OFFSET_TIME_ORIGINAL)?,
            )
        } else {
            (None, None)
        };
    // Some (TIFF/EP style) writers put these in IFD0 instead.
    if date_time_original.is_none() {
        date_time_original = tiff.ascii(&ifd0, DATE_TIME_ORIGINAL)?;
    }
    if offset_time_original.is_none() {
        offset_time_original = tiff.ascii(&ifd0, OFFSET_TIME_ORIGINAL)?;
    }
    let gps_tags = if let Some(offset) = tiff.pointer(&ifd0, GPS_IFD_POINTER)? {
        tiff.ifd(offset)?.iter().map(|entry| entry.tag).collect()
    } else {
        BTreeSet::new()
    };
    let taken = date_time_original
        .as_deref()
        .and_then(|date| when::parse_exif(date, offset_time_original.as_deref()));
    Ok(Exif {
        taken,
        gps_tags,
        has_motion_photo: false,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A little TIFF writer, for building test inputs.
    fn tiff(big_endian: bool, date: &str, gps: &[u16]) -> Vec<u8> {
        let u16b = |n: u16| {
            if big_endian {
                n.to_be_bytes()
            } else {
                n.to_le_bytes()
            }
        };
        let u32b = |n: u32| {
            if big_endian {
                n.to_be_bytes()
            } else {
                n.to_le_bytes()
            }
        };
        let entry = |out: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32| {
            out.extend(u16b(tag));
            out.extend(u16b(kind));
            out.extend(u32b(count));
            out.extend(u32b(value));
        };

        let mut out = Vec::new();
        out.extend(if big_endian { b"MM\0*" } else { b"II*\0" });
        out.extend(u32b(8));
        // IFD0 at 8: 2 entries -> 2 + 24 + 4 = 30 bytes, so Exif IFD at 38.
        let exif_offset = 38;
        // Exif IFD: 1 entry -> 18 bytes, then the date string, then GPS IFD.
        let date_offset = exif_offset + 18;
        let date_len = u32::try_from(date.len()).unwrap() + 1;
        let gps_offset = date_offset + date_len + (date_len % 2);
        out.extend(u16b(2));
        entry(&mut out, EXIF_IFD_POINTER, LONG, 1, exif_offset);
        entry(&mut out, GPS_IFD_POINTER, LONG, 1, gps_offset);
        out.extend(u32b(0));
        out.extend(u16b(1));
        entry(&mut out, DATE_TIME_ORIGINAL, ASCII, date_len, date_offset);
        out.extend(u32b(0));
        out.extend(date.as_bytes());
        out.push(0);
        if date_len % 2 == 1 {
            out.push(0);
        }
        out.extend(u16b(u16::try_from(gps.len()).unwrap()));
        for &tag in gps {
            entry(&mut out, tag, ASCII, 2, u32::from_le_bytes(*b"N\0\0\0"));
        }
        out.extend(u32b(0));
        out
    }

    #[test]
    fn little_endian() {
        let data = tiff(false, "2024:01:08 04:37:40", &[1, 3]);
        let exif = parse_tiff(&mut Cursor::new(data)).unwrap();
        assert_eq!(
            exif,
            Exif {
                taken: when::parse_exif("2024:01:08 04:37:40", None),
                gps_tags: BTreeSet::from([1, 3]),
                has_motion_photo: false,
            },
        );
    }

    #[test]
    fn big_endian() {
        let data = tiff(true, "2024:01:08 04:37:40", &[2]);
        let exif = parse_tiff(&mut Cursor::new(data)).unwrap();
        assert_eq!(exif.taken, when::parse_exif("2024:01:08 04:37:40", None));
        assert_eq!(exif.gps_tags, BTreeSet::from([2]));
    }

    #[test]
    fn jpeg_without_exif() {
        // SOI, an APP0 segment, then SOS.
        let mut data = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, b'J', b'F', 0xFF, 0xDA];
        data.extend([0u8; 16]);
        assert_eq!(
            jpeg_metadata(&mut Cursor::new(data)).unwrap(),
            (None, false)
        );
    }

    #[test]
    fn jpeg_with_exif_and_motion_photo_xmp() {
        let tiff = tiff(false, "2024:01:08 04:37:40", &[]);
        let xmp = b"http://ns.adobe.com/xap/1.0/\0<rdf:Description GCamera:MotionPhoto=\"1\"/>";
        let mut data = vec![0xFF, 0xD8];
        // APP1 EXIF
        data.extend([0xFF, 0xE1]);
        data.extend(u16::try_from(tiff.len() + 8).unwrap().to_be_bytes());
        data.extend(b"Exif\0\0");
        data.extend(&tiff);
        // APP1 XMP
        data.extend([0xFF, 0xE1]);
        data.extend(u16::try_from(xmp.len() + 2).unwrap().to_be_bytes());
        data.extend(xmp);
        data.extend([0xFF, 0xDA]);
        assert_eq!(
            jpeg_metadata(&mut Cursor::new(data)).unwrap(),
            (Some(tiff), true)
        );

        assert!(xmp_has_motion_photo(
            b"<GCamera:MicroVideo>1</GCamera:MicroVideo>"
        ));
        assert!(xmp_has_motion_photo(b"Item:Semantic=\"MotionPhoto\""));
        assert!(!xmp_has_motion_photo(
            b"<rdf:Description GCamera:MotionPhoto=\"0\"/>"
        ));
    }

    #[test]
    fn corrupt_jpeg() {
        let data = vec![0xFF, 0xD8, 0x00, 0x01];
        assert!(jpeg_metadata(&mut Cursor::new(data)).is_err());
    }

    #[test]
    fn date_in_ifd0() {
        let value = b"2020:02:02 02:02:02\0";
        let mut data = b"II*\0".to_vec();
        data.extend(8u32.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(DATE_TIME_ORIGINAL.to_le_bytes());
        data.extend(ASCII.to_le_bytes());
        data.extend(u32::try_from(value.len()).unwrap().to_le_bytes());
        data.extend(26u32.to_le_bytes()); // 8 + 2 + 12 + 4
        data.extend(0u32.to_le_bytes());
        data.extend(value);
        let exif = parse_tiff(&mut Cursor::new(data)).unwrap();
        assert_eq!(exif.taken, when::parse_exif("2020:02:02 02:02:02", None));
    }

    /// A tiny deterministic PRNG, so we can fuzz without dependencies.
    pub struct XorShift(pub u64);

    impl XorShift {
        pub fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        pub fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % (n as u64)).unwrap()
        }

        /// Randomly corrupt (and maybe truncate or extend) some bytes.
        pub fn mutate(&mut self, data: &[u8]) -> Vec<u8> {
            let mut data = data.to_vec();
            for _ in 0..=self.below(8) {
                if data.is_empty() {
                    break;
                }
                let index = self.below(data.len());
                data[index] = self.next().to_le_bytes()[0];
            }
            match self.below(4) {
                0 => data.truncate(self.below(data.len() + 1)),
                1 => data.extend((0..self.below(64)).map(|_| self.next().to_le_bytes()[0])),
                _ => {}
            }
            data
        }
    }

    #[test]
    fn date_in_ifd0_preserves_exif_ifd_offset() {
        // IFD0 has DateTimeOriginal + Exif IFD pointer; Exif IFD has only OffsetTimeOriginal.
        let taken = b"2020:02:02 02:02:02\0";
        let offset = b"-05:00\0";
        let mut data = b"II*\0".to_vec();
        data.extend(8u32.to_le_bytes());
        // IFD0 at 8: 2 entries -> 2 + 24 + 4 = 30 bytes -> Exif IFD at 38.
        let exif_offset: u32 = 38;
        // Exif IFD at 38: 1 entry -> 2 + 12 + 4 = 18 bytes -> strings at 56.
        let taken_offset: u32 = 56;
        let offset_offset: u32 = taken_offset + u32::try_from(taken.len()).unwrap();
        data.extend(2u16.to_le_bytes());
        data.extend(EXIF_IFD_POINTER.to_le_bytes());
        data.extend(LONG.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        data.extend(exif_offset.to_le_bytes());
        data.extend(DATE_TIME_ORIGINAL.to_le_bytes());
        data.extend(ASCII.to_le_bytes());
        data.extend(u32::try_from(taken.len()).unwrap().to_le_bytes());
        data.extend(taken_offset.to_le_bytes());
        data.extend(0u32.to_le_bytes());
        // Exif IFD
        data.extend(1u16.to_le_bytes());
        data.extend(OFFSET_TIME_ORIGINAL.to_le_bytes());
        data.extend(ASCII.to_le_bytes());
        data.extend(u32::try_from(offset.len()).unwrap().to_le_bytes());
        data.extend(offset_offset.to_le_bytes());
        data.extend(0u32.to_le_bytes());
        // Out-of-line strings
        data.extend(taken);
        data.extend(offset);

        let exif = parse_tiff(&mut Cursor::new(data)).unwrap();
        assert_eq!(
            exif.taken,
            when::parse_exif("2020:02:02 02:02:02", Some("-05:00")),
        );
    }

    #[test]
    fn fuzz_does_not_panic() {
        let big = tiff(true, "2024:01:08 04:37:40", &[1, 2, 3, 4]);
        let little = tiff(false, "2024:01:08 04:37:40", &[1, 2, 3, 4]);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend(u16::try_from(little.len() + 8).unwrap().to_be_bytes());
        jpeg.extend(b"Exif\0\0");
        jpeg.extend(&little);
        jpeg.extend([0xFF, 0xDA, 0, 0]);

        let mut rng = XorShift(0x5EED);
        for _ in 0..20_000 {
            let _ = parse_tiff(&mut Cursor::new(rng.mutate(&big)));
            let _ = parse_tiff(&mut Cursor::new(rng.mutate(&little)));
            if let Ok((Some(segment), _)) = jpeg_metadata(&mut Cursor::new(rng.mutate(&jpeg))) {
                let _ = parse_tiff(&mut Cursor::new(segment));
            }
        }
    }

    #[test]
    fn null_and_multi_count_ifd_pointers_are_ignored() {
        let mut data = b"II*\0".to_vec();
        data.extend(8u32.to_le_bytes());
        data.extend(3u16.to_le_bytes());
        // Null EXIF pointer (value 0)
        data.extend(EXIF_IFD_POINTER.to_le_bytes());
        data.extend(LONG.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        data.extend(0u32.to_le_bytes());
        // Null GPS pointer (value 0)
        data.extend(GPS_IFD_POINTER.to_le_bytes());
        data.extend(LONG.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        data.extend(0u32.to_le_bytes());
        // Multi-count pointer (count 2 -> value is an array offset, not an IFD)
        data.extend(GPS_IFD_POINTER.to_le_bytes());
        data.extend(LONG.to_le_bytes());
        data.extend(2u32.to_le_bytes());
        data.extend(999u32.to_le_bytes());
        data.extend(0u32.to_le_bytes());

        assert_eq!(parse_tiff(&mut Cursor::new(data)).unwrap(), Exif::default());
    }

    #[test]
    fn truncated_tiff() {
        let mut data = tiff(false, "2024:01:08 04:37:40", &[1]);
        data.truncate(40);
        assert!(parse_tiff(&mut Cursor::new(data)).is_err());
    }
}
