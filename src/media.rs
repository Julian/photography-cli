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
            Self::Video => mp4::creation_time(path),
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

/// Which file failed to read when comparing a JPEG/RAW pair.
#[derive(Debug)]
pub enum PairReadError {
    Jpeg(io::Error),
    Raw(io::Error),
}

/// Whether a JPEG alongside a RAW is disposable or carries data the RAW lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JpegVsRaw {
    /// The RAW has everything we need; the JPEG is disposable.
    Disposable,
    /// The JPEG carries GPS EXIF tags missing from the RAW (quarantine pair to merge).
    RawMissingGps,
    /// The JPEG carries an embedded Motion Photo video clip not present in the RAW.
    HasMotionPhoto,
}

/// Compare a JPEG with its paired RAW to see whether the JPEG is disposable.
pub fn compare_jpeg_and_raw(jpeg: &Path, raw: &Path) -> Result<JpegVsRaw, PairReadError> {
    let jpeg_exif = exif::read(jpeg).map_err(PairReadError::Jpeg)?;
    let raw_exif = exif::read(raw).map_err(PairReadError::Raw)?;
    if jpeg_exif
        .gps_tags
        .difference(&raw_exif.gps_tags)
        .any(|tag| !IGNORED_MISSING_GPS_TAGS.contains(tag))
    {
        Ok(JpegVsRaw::RawMissingGps)
    } else if jpeg_exif.has_motion_photo {
        Ok(JpegVsRaw::HasMotionPhoto)
    } else {
        Ok(JpegVsRaw::Disposable)
    }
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
