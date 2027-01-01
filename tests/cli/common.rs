//! Shared helpers for running the `photography` CLI as a black box.
//!
//! These write tiny, but real, JPEG, DNG and MP4 files to run it on, and
//! deliberately don't use any of the implementation's code.

use std::collections::BTreeMap;
use std::fs::{self, FileTimes};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp, civil};

pub const PXL: &str = "PXL_20240101_123456789";

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// A UTC timestamp.
pub fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> Timestamp {
    let dt = civil::DateTime::new(year, month, day, hour, minute, second, 0).unwrap();
    Offset::UTC.to_timestamp(dt).unwrap()
}

/// A time recent enough that it shouldn't be trusted as an mtime.
pub fn recently() -> Timestamp {
    Timestamp::now() - SignedDuration::from_hours(1)
}

// ---------------------------------------------------------------------------
// TIFF (and so EXIF) writing
// ---------------------------------------------------------------------------

enum Value {
    Byte(Vec<u8>),
    Ascii(Vec<u8>),
    Short(Vec<u16>),
    Long(Vec<u32>),
    Rational(Vec<(u32, u32)>),
}

impl Value {
    const fn kind(&self) -> u16 {
        match self {
            Self::Byte(_) => 1,
            Self::Ascii(_) => 2,
            Self::Short(_) => 3,
            Self::Long(_) => 4,
            Self::Rational(_) => 5,
        }
    }

    fn encode(&self) -> (u32, Vec<u8>) {
        let (count, data): (usize, Vec<u8>) = match self {
            Self::Byte(bytes) => (bytes.len(), bytes.clone()),
            Self::Ascii(bytes) => {
                let mut data = bytes.clone();
                data.push(0);
                (data.len(), data)
            }
            Self::Short(values) => (
                values.len(),
                values.iter().flat_map(|v| v.to_le_bytes()).collect(),
            ),
            Self::Long(values) => (
                values.len(),
                values.iter().flat_map(|v| v.to_le_bytes()).collect(),
            ),
            Self::Rational(values) => (
                values.len(),
                values
                    .iter()
                    .flat_map(|(n, d)| n.to_le_bytes().into_iter().chain(d.to_le_bytes()))
                    .collect(),
            ),
        };
        (u32::try_from(count).unwrap(), data)
    }
}

type Ifd = BTreeMap<u16, Value>;

fn ascii(value: impl AsRef<[u8]>) -> Value {
    Value::Ascii(value.as_ref().to_vec())
}

/// Serialize an IFD (and its out-of-line data) which will live at `offset`.
fn serialize_ifd(entries: &Ifd, offset: u32) -> Vec<u8> {
    let count = u32::try_from(entries.len()).unwrap();
    let mut data_offset = offset + 2 + 12 * count + 4;
    let mut header = u16::try_from(entries.len()).unwrap().to_le_bytes().to_vec();
    let mut data = Vec::new();
    for (tag, value) in entries {
        let (count, encoded) = value.encode();
        header.extend(tag.to_le_bytes());
        header.extend(value.kind().to_le_bytes());
        header.extend(count.to_le_bytes());
        if encoded.len() <= 4 {
            let mut inline = encoded;
            inline.resize(4, 0);
            header.extend(inline);
        } else {
            header.extend(data_offset.to_le_bytes());
            let mut padded = encoded;
            if padded.len() % 2 == 1 {
                padded.push(0);
            }
            data_offset += u32::try_from(padded.len()).unwrap();
            data.extend(padded);
        }
    }
    header.extend(0u32.to_le_bytes());
    header.extend(data);
    header
}

/// A little-endian TIFF with an EXIF (and optionally a GPS) sub-IFD.
///
/// If `pixel_data` is non-empty, `StripOffsets` points at it.
fn tiff(mut ifd0: Ifd, exif: &Ifd, gps: &Ifd, pixel_data: &[u8]) -> Vec<u8> {
    // Pointer values don't change any sizes, so lay things out with dummies.
    ifd0.insert(0x8769, Value::Long(vec![0]));
    if !gps.is_empty() {
        ifd0.insert(0x8825, Value::Long(vec![0]));
    }
    if !pixel_data.is_empty() {
        ifd0.insert(273, Value::Long(vec![0]));
    }
    let len = |ifd: &Ifd, offset: u32| u32::try_from(serialize_ifd(ifd, offset).len()).unwrap();
    let exif_offset = 8 + len(&ifd0, 8);
    let gps_offset = exif_offset + len(exif, exif_offset);
    let pixel_offset = gps_offset
        + if gps.is_empty() {
            0
        } else {
            len(gps, gps_offset)
        };

    ifd0.insert(0x8769, Value::Long(vec![exif_offset]));
    if !gps.is_empty() {
        ifd0.insert(0x8825, Value::Long(vec![gps_offset]));
    }
    if !pixel_data.is_empty() {
        ifd0.insert(273, Value::Long(vec![pixel_offset]));
    }

    let mut result = b"II*\0".to_vec();
    result.extend(8u32.to_le_bytes());
    result.extend(serialize_ifd(&ifd0, 8));
    result.extend(serialize_ifd(exif, exif_offset));
    if !gps.is_empty() {
        result.extend(serialize_ifd(gps, gps_offset));
    }
    result.extend(pixel_data);
    result
}

/// Something unique, so every file we create has unique contents.
fn unique() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// How a photo's metadata should look.
#[derive(Default, Clone)]
pub struct Photo {
    taken: Option<Vec<u8>>,
    offset: Option<Vec<u8>>,
    gps: Option<(f64, f64)>,
    gps_direction: bool,
    motion: bool,
    mtime: Option<Timestamp>,
}

/// A photo with no metadata at all.
pub fn photo() -> Photo {
    Photo::default()
}

impl Photo {
    /// Set `DateTimeOriginal` to a (naive) datetime.
    pub fn taken(mut self, when: civil::DateTime) -> Self {
        self.taken = Some(when.strftime("%Y:%m:%d %H:%M:%S").to_string().into_bytes());
        self
    }

    /// Set `DateTimeOriginal` to an arbitrary string.
    pub fn taken_raw(mut self, value: impl AsRef<[u8]>) -> Self {
        self.taken = Some(value.as_ref().to_vec());
        self
    }

    /// Set `OffsetTimeOriginal` (to arbitrary bytes).
    pub fn offset(mut self, value: impl AsRef<[u8]>) -> Self {
        self.offset = Some(value.as_ref().to_vec());
        self
    }

    pub fn gps(mut self, latitude: f64, longitude: f64) -> Self {
        self.gps = Some((latitude, longitude));
        self
    }

    /// Include `GPSImgDirection(Ref)` along with the GPS position.
    pub fn gps_direction(mut self) -> Self {
        self.gps_direction = true;
        self
    }

    /// Include an Android/Pixel Motion Photo XMP declaration.
    pub fn motion_photo(mut self) -> Self {
        self.motion = true;
        self
    }

    pub fn mtime(mut self, mtime: Timestamp) -> Self {
        self.mtime = Some(mtime);
        self
    }

    fn exif(&self) -> Ifd {
        let mut exif = Ifd::new();
        if let Some(taken) = &self.taken {
            exif.insert(0x9003, ascii(taken));
        }
        if let Some(offset) = &self.offset {
            exif.insert(0x9011, ascii(offset));
        }
        exif
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "GPS coordinates are valid finite degrees"
    )]
    fn gps_ifd(&self) -> Ifd {
        let mut gps = Ifd::new();
        let Some((latitude, longitude)) = self.gps else {
            return gps;
        };
        let dms = |degrees: f64| {
            let whole = degrees.abs().trunc();
            let minutes = (degrees.abs() - whole) * 60.0;
            Value::Rational(vec![
                (whole as u32, 1),
                ((minutes * 1000.0) as u32, 1000),
                (0, 1),
            ])
        };
        gps.insert(1, ascii(if latitude >= 0.0 { "N" } else { "S" }));
        gps.insert(2, dms(latitude));
        gps.insert(3, ascii(if longitude >= 0.0 { "E" } else { "W" }));
        gps.insert(4, dms(longitude));
        if self.gps_direction {
            gps.insert(16, ascii("T"));
            gps.insert(17, Value::Rational(vec![(90, 1)]));
        }
        gps
    }

    /// Write a tiny JPEG with this metadata.
    pub fn jpeg(&self, path: impl AsRef<Path>) -> PathBuf {
        let exif = tiff(description(), &self.exif(), &self.gps_ifd(), &[]);
        let mut segment = b"Exif\0\0".to_vec();
        segment.extend(exif);
        let mut data = JPEG[..JPEG_EXIF_AT].to_vec();
        data.extend([0xFF, 0xE1]);
        data.extend(u16::try_from(segment.len() + 2).unwrap().to_be_bytes());
        data.extend(segment);
        if self.motion {
            let xmp = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta><rdf:RDF>\
                <rdf:Description GCamera:MotionPhoto=\"1\" GCamera:MotionPhotoVersion=\"1\"/>\
                </rdf:RDF></x:xmpmeta>";
            data.extend([0xFF, 0xE1]);
            data.extend(u16::try_from(xmp.len() + 2).unwrap().to_be_bytes());
            data.extend(xmp);
        }
        data.extend(&JPEG[JPEG_EXIF_AT..]);
        write(path.as_ref(), &data, self.mtime)
    }

    /// Write a tiny (1x1, uncompressed, grayscale) DNG with this metadata.
    pub fn dng(&self, path: impl AsRef<Path>) -> PathBuf {
        let mut ifd0 = description();
        ifd0.insert(254, Value::Long(vec![0])); // NewSubfileType
        ifd0.insert(256, Value::Short(vec![1])); // ImageWidth
        ifd0.insert(257, Value::Short(vec![1])); // ImageLength
        ifd0.insert(258, Value::Short(vec![8])); // BitsPerSample
        ifd0.insert(259, Value::Short(vec![1])); // Compression: none
        ifd0.insert(262, Value::Short(vec![1])); // PhotometricInterpretation
        ifd0.insert(277, Value::Short(vec![1])); // SamplesPerPixel
        ifd0.insert(278, Value::Short(vec![1])); // RowsPerStrip
        ifd0.insert(279, Value::Long(vec![1])); // StripByteCounts
        ifd0.insert(50706, Value::Byte(vec![1, 4, 0, 0])); // DNGVersion
        let data = tiff(ifd0, &self.exif(), &self.gps_ifd(), &[0x80]);
        write(path.as_ref(), &data, self.mtime)
    }
}

fn description() -> Ifd {
    Ifd::from([(270, ascii(format!("photography test file {}", unique())))])
}

/// A complete 1x1 (purple) baseline JPEG, without any EXIF data.
const JPEG: [u8; 286] = hex(concat!(
    "ffd8ffe000104a46494600010100000100010000ffdb004300100b0c0e0c0a100e0d0e12",
    "11101318281a181616183123251d283a333d3c3933383740485c4e404457453738506d51",
    "575f626768673e4d71797064785c656763ffdb0043011112121815182f1a1a2f63423842",
    "636363636363636363636363636363636363636363636363636363636363636363636363",
    "6363636363636363636363636363ffc00011080001000103012200021101031101ffc400",
    "1500010100000000000000000000000000000006ffc40014100100000000000000000000",
    "000000000000ffc40014010100000000000000000000000000000005ffc4001411010000",
    "0000000000000000000000000000ffda000c03010002110311003f009900a197ffd9",
));

/// Where in it to put an EXIF segment (just after the JFIF APP0 segment).
const JPEG_EXIF_AT: usize = 2 + 2 + 0x10;

const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("bad hex"),
    }
}

const fn hex<const N: usize>(digits: &str) -> [u8; N] {
    let digits = digits.as_bytes();
    assert!(digits.len() == 2 * N);
    let mut bytes = [0u8; N];
    let mut i = 0;
    while i < N {
        bytes[i] = nibble(digits[2 * i]) << 4 | nibble(digits[2 * i + 1]);
        i += 1;
    }
    bytes
}

// ---------------------------------------------------------------------------
// MP4 and other files
// ---------------------------------------------------------------------------

fn mp4_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    out.extend(&kind);
    out.extend(payload);
    out
}

/// How a video's metadata should look.
#[derive(Default, Clone)]
pub struct Video {
    created: Option<Timestamp>,
    quicktime_creation_date: Option<String>,
    version: u8,
    mtime: Option<Timestamp>,
}

/// A video with no metadata.
pub fn video() -> Video {
    Video::default()
}

impl Video {
    pub fn created(mut self, created: Timestamp) -> Self {
        self.created = Some(created);
        self
    }

    /// Set `QuickTime`'s timezone-aware `com.apple.quicktime.creationdate`.
    pub fn quicktime_creation_date(mut self, iso8601: impl Into<String>) -> Self {
        self.quicktime_creation_date = Some(iso8601.into());
        self
    }

    /// Use a version 1 (64-bit times) `mvhd` box.
    pub fn version_1(mut self) -> Self {
        self.version = 1;
        self
    }

    pub fn mtime(mut self, mtime: Timestamp) -> Self {
        self.mtime = Some(mtime);
        self
    }

    /// Write a (minimal, track-less) MP4.
    pub fn mp4(&self, path: impl AsRef<Path>) -> PathBuf {
        let seconds = self.created.map_or(0, |created| {
            u64::try_from(created.as_second() + 2_082_844_800).unwrap()
        });
        let mut mvhd = vec![self.version, 0, 0, 0];
        if self.version == 1 {
            mvhd.extend(seconds.to_be_bytes());
            mvhd.extend(seconds.to_be_bytes());
            mvhd.extend(1000u32.to_be_bytes());
            mvhd.extend(0u64.to_be_bytes());
        } else {
            let seconds = u32::try_from(seconds).unwrap();
            mvhd.extend(seconds.to_be_bytes());
            mvhd.extend(seconds.to_be_bytes());
            mvhd.extend(1000u32.to_be_bytes());
            mvhd.extend(0u32.to_be_bytes());
        }
        mvhd.extend(0x10000u32.to_be_bytes()); // rate
        mvhd.extend(0x100u16.to_be_bytes()); // volume
        mvhd.extend([0u8; 10]); // reserved
        for value in [0x10000u32, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000] {
            mvhd.extend(value.to_be_bytes()); // matrix
        }
        mvhd.extend([0u8; 24]); // pre_defined
        mvhd.extend(2u32.to_be_bytes()); // next_track_ID

        let mut moov = mp4_box(*b"mvhd", &mvhd);
        if let Some(iso) = &self.quicktime_creation_date {
            let mut keys = vec![0, 0, 0, 0];
            keys.extend(1u32.to_be_bytes());
            keys.extend(mp4_box(*b"mdta", b"com.apple.quicktime.creationdate"));
            let mut data_payload = 1u32.to_be_bytes().to_vec();
            data_payload.extend(0u32.to_be_bytes());
            data_payload.extend(iso.as_bytes());
            let item = mp4_box(1u32.to_be_bytes(), &mp4_box(*b"data", &data_payload));
            let mut meta = mp4_box(*b"hdlr", &[0u8; 16]);
            meta.extend(mp4_box(*b"keys", &keys));
            meta.extend(mp4_box(*b"ilst", &item));
            moov.extend(mp4_box(*b"meta", &meta));
        }

        let mut data = mp4_box(*b"ftyp", b"isom\0\0\x02\0isomiso2mp41");
        data.extend(mp4_box(*b"free", unique().as_bytes()));
        data.extend(mp4_box(*b"moov", &moov));
        write(path.as_ref(), &data, self.mtime)
    }
}

/// Write a file with unique (non-media) contents.
pub fn junk(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let name = path.file_name().unwrap().display();
    write(path, format!("{name}: {}\n", unique()).as_bytes(), None)
}

/// Write some junk with the given mtime.
#[cfg(unix)]
pub fn junk_with_mtime(path: impl AsRef<Path>, mtime: Timestamp) -> PathBuf {
    let path = junk(path);
    set_mtime(&path, mtime);
    path
}

fn write(path: &Path, data: &[u8], mtime: Option<Timestamp>) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    if let Some(mtime) = mtime {
        set_mtime(path, mtime);
    }
    path.to_path_buf()
}

pub fn set_mtime(path: &Path, mtime: Timestamp) {
    let seconds = mtime.as_second();
    let when = if seconds >= 0 {
        SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).unwrap())
    } else {
        SystemTime::UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
    };
    fs::set_times(path, FileTimes::new().set_modified(when)).unwrap();
}

pub fn mtime(path: &Path) -> Timestamp {
    Timestamp::try_from(fs::metadata(path).unwrap().modified().unwrap()).unwrap()
}

// ---------------------------------------------------------------------------
// Running the CLI
// ---------------------------------------------------------------------------

/// The contents of all files (and empty directories) below a directory.
///
/// File contents are summarized by a hash (so failures are readable), and
/// empty directories (which we include in order to notice when we create one
/// and don't populate it) have a trailing slash and no contents.
pub type Tree = BTreeMap<String, Option<String>>;

pub fn tree(directory: &Path) -> Tree {
    let mut result = Tree::new();
    if fs::symlink_metadata(directory).is_ok() {
        walk(directory, directory, &mut result);
    }
    result
}

fn walk(root: &Path, directory: &Path, result: &mut Tree) {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        let relative = path
            .strip_prefix(root)
            .unwrap()
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_symlink() {
            let target = fs::read_link(&path).unwrap();
            result.insert(relative, Some(format!("symlink -> {}", target.display())));
        } else if metadata.is_dir() {
            if fs::read_dir(&path).unwrap().next().is_none() {
                result.insert(format!("{relative}/"), None);
            } else {
                walk(root, &path, result);
            }
        } else {
            result.insert(relative, Some(contents(&path)));
        }
    }
}

/// A short summary of a file's contents.
pub fn contents(path: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    fs::read(path).unwrap().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Build a `Tree` literal.
macro_rules! files {
    () => {
        crate::common::Tree::new()
    };
    ($($path:expr => $contents:expr),+ $(,)?) => {{
        let mut tree = crate::common::Tree::new();
        $(tree.insert(::std::string::String::from($path), $contents);)+
        tree
    }};
}

pub(crate) use files;

/// The state of everything in a workspace.
#[derive(Debug, PartialEq, Eq)]
pub struct State {
    pub new: Tree,
    pub library: Tree,
    pub quarantine: Tree,
}

/// A new media directory, a library, and a (not yet existing) quarantine.
pub struct Workspace {
    directory: tempfile::TempDir,
}

/// Whether we expect a command to succeed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    Success,
    Failure,
}

pub use Expect::{Failure, Success};

impl Workspace {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("new")).unwrap();
        fs::create_dir(directory.path().join("library")).unwrap();
        Self { directory }
    }

    pub fn root(&self) -> &Path {
        self.directory.path()
    }

    pub fn new_media(&self) -> PathBuf {
        self.root().join("new")
    }

    pub fn new_file(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.new_media().join(relative)
    }

    pub fn library(&self) -> PathBuf {
        self.root().join("library")
    }

    pub fn lib_file(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.library().join(relative)
    }

    pub fn quarantine(&self) -> PathBuf {
        self.root().join("quarantine")
    }

    /// Run `import`, asserting it succeeds, empties `new_media`, and places
    /// the expected files in `library` and `quarantine`.
    pub fn assert_import(&self, library: &[(&str, &str)], quarantine: &[(&str, &str)]) -> Output {
        let before = self.snapshot();
        let output = self.import(Success);
        assert_eq!(
            self.state(),
            State {
                new: Tree::new(),
                library: moved(&before, library),
                quarantine: moved(&before, quarantine),
            },
        );
        output
    }

    /// Run `import`, asserting it fails with `needle` in stderr and touches
    /// nothing on disk.
    pub fn assert_import_refuses(&self, needle: &str) {
        let before = self.state();
        let output = self.import(Failure);
        assert!(
            stderr(&output).contains(needle),
            "{needle:?} not in:\n{}",
            stderr(&output),
        );
        assert_eq!(self.state(), before);
    }

    /// Run the CLI (in the workspace), checking it succeeds or fails.
    pub fn run<I, S>(&self, expect: Expect, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        run_in(self.root(), expect, args)
    }

    fn command(&self, command: &str, expect: Expect, extra: &[&str]) -> Output {
        let mut args: Vec<std::ffi::OsString> = vec![
            command.into(),
            "--quarantine-into".into(),
            self.quarantine().into(),
        ];
        args.extend(extra.iter().map(Into::into));
        args.push(self.new_media().into());
        args.push(self.library().into());
        self.run(expect, args)
    }

    pub fn import(&self, expect: Expect) -> Output {
        self.command("import", expect, &[])
    }

    pub fn import_with(&self, expect: Expect, extra: &[&str]) -> Output {
        self.command("import", expect, extra)
    }

    pub fn cull(&self, expect: Expect) -> Output {
        self.command("cull", expect, &[])
    }

    pub fn cull_with(&self, expect: Expect, extra: &[&str]) -> Output {
        self.command("cull", expect, extra)
    }

    pub fn state(&self) -> State {
        State {
            new: tree(&self.new_media()),
            library: tree(&self.library()),
            quarantine: tree(&self.quarantine()),
        }
    }

    /// The contents of each file in the new media directory, by path.
    pub fn snapshot(&self) -> Tree {
        tree(&self.new_media())
    }
}

/// Run the CLI in some directory, checking it succeeds or fails.
pub fn run_in<I, S>(directory: &Path, expect: Expect, args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let output = Command::new(env!("CARGO_BIN_EXE_photography"))
        .args(args)
        .current_dir(directory)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        expect == Success,
        "unexpected exit status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

/// What a directory should contain after moving the given `(from, to)` files
/// out of a pre-run snapshot.
pub fn moved(snapshot: &Tree, moves: &[(&str, &str)]) -> Tree {
    moves
        .iter()
        .map(|(from, to)| {
            let hash = snapshot
                .get(*from)
                .unwrap_or_else(|| panic!("{from} isn't in {snapshot:?}"))
                .clone()
                .unwrap_or_else(|| panic!("{from} is a directory"));
            ((*to).to_owned(), Some(hash))
        })
        .collect()
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}
