//! Supported media formats and metadata extraction.

use std::io;
use std::path::Path;

use crate::when::When;
use crate::{exif, mp4};

/// GPS tags which occasionally seem missing from RAWs, and I guess who cares:
/// `GPSVersionID`, `GPSImgDirectionRef` and `GPSImgDirection`.
const IGNORED_MISSING_GPS_TAGS: &[u16] = &[0, 16, 17];

/// A media format we know how to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Jpeg,
    Raw,
    Video,
}

impl Kind {
    /// Identify a file's media kind from its suffix (case-insensitively).
    pub const fn from_suffix(suffix: &str) -> Option<Self> {
        if suffix.eq_ignore_ascii_case(".jpg") || suffix.eq_ignore_ascii_case(".jpeg") {
            Some(Self::Jpeg)
        } else if suffix.eq_ignore_ascii_case(".dng") {
            // TODO: other RAW extensions
            Some(Self::Raw)
        } else if suffix.eq_ignore_ascii_case(".mp4") || suffix.eq_ignore_ascii_case(".mov") {
            Some(Self::Video)
        } else {
            None
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let (_, suffix) = split_suffix(name);
        Self::from_suffix(suffix)
    }

    /// Read the media's embedded creation timestamp, if any.
    pub fn metadata_datetime(self, path: &Path) -> io::Result<Option<When>> {
        match self {
            Self::Jpeg | Self::Raw => Ok(exif::read(path)?.taken),
            Self::Video => Ok(mp4::creation_time(path)?.map(When::utc)),
        }
    }
}

/// Split a file name into its stem and suffix (matching Python's `pathlib`).
pub fn split_suffix(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => name.split_at(index),
        _ => (name, ""),
    }
}

/// Which file failed to read when comparing GPS tags of a JPEG/RAW pair.
#[derive(Debug)]
pub enum GpsReadError {
    Jpeg(io::Error),
    Raw(io::Error),
}

/// Whether `jpeg` carries GPS EXIF tags that `raw` is missing.
pub fn raw_missing_gps(jpeg: &Path, raw: &Path) -> Result<bool, GpsReadError> {
    let jpeg_gps = exif::read(jpeg).map_err(GpsReadError::Jpeg)?.gps_tags;
    let raw_gps = exif::read(raw).map_err(GpsReadError::Raw)?.gps_tags;
    Ok(jpeg_gps
        .difference(&raw_gps)
        .any(|tag| !IGNORED_MISSING_GPS_TAGS.contains(tag)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_suffix_like_python() {
        assert_eq!(split_suffix("a.jpg"), ("a", ".jpg"));
        assert_eq!(split_suffix("a.b.jpg"), ("a.b", ".jpg"));
        assert_eq!(split_suffix(".bashrc"), (".bashrc", ""));
        assert_eq!(split_suffix("a."), ("a.", ""));
        assert_eq!(split_suffix("a"), ("a", ""));
    }

    #[test]
    fn kind_detection() {
        assert_eq!(Kind::from_name("a.JPG"), Some(Kind::Jpeg));
        assert_eq!(Kind::from_name("a.jpeg"), Some(Kind::Jpeg));
        assert_eq!(Kind::from_name("a.DNG"), Some(Kind::Raw));
        assert_eq!(Kind::from_name("a.MOV"), Some(Kind::Video));
        assert_eq!(Kind::from_name("a.mp4"), Some(Kind::Video));
        assert_eq!(Kind::from_name("a.heic"), None);
    }
}
