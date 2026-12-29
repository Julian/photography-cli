//! Deciding what to do with each new file.
//!
//! Nothing in here moves anything -- it's always safe to plan.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp, civil};

use crate::mover::{lexists, openable, partial_path};
use crate::{exif, mp4};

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

const JPEG_SUFFIXES: &[&str] = &[".jpg", ".jpeg"];
const RAW_SUFFIXES: &[&str] = &[".dng"]; // TODO: other RAW extensions
const VIDEO_SUFFIXES: &[&str] = &[".mp4", ".mov"];

/// GPS tags which occasionally seem missing from RAWs, and I guess who cares:
/// `GPSVersionID`, `GPSImgDirectionRef` and `GPSImgDirection`.
const IGNORED_MISSING_GPS_TAGS: &[u16] = &[0, 16, 17];

/// A point in time together with the UTC offset it was recorded in.
///
/// Equality and ordering compare only the instant (not the offset), so stable
/// sorting breaks same-instant ties by preference order while preserving the
/// local calendar date for folder layout.
#[derive(Debug, Clone, Copy)]
pub struct When {
    instant: Timestamp,
    offset: Offset,
}

impl When {
    const fn utc(instant: Timestamp) -> Self {
        Self {
            instant,
            offset: Offset::UTC,
        }
    }

    fn from_civil(datetime: civil::DateTime, offset: Offset) -> Option<Self> {
        offset
            .to_timestamp(datetime)
            .ok()
            .map(|instant| Self { instant, offset })
    }

    fn date(self) -> civil::Date {
        self.offset.to_datetime(self.instant).date()
    }
}

impl PartialEq for When {
    fn eq(&self, other: &Self) -> bool {
        self.instant == other.instant
    }
}

impl Eq for When {}

impl PartialOrd for When {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for When {
    fn cmp(&self, other: &Self) -> Ordering {
        self.instant.cmp(&other.instant)
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.instant.display_with_offset(self.offset))
    }
}

/// Something seems off about a file we're dealing with.
///
/// It seems wrong enough to refuse to proceed and come back and strengthen
/// this tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub path: PathBuf,
    pub description: String,
}

impl Problem {
    fn new(path: &Path, description: impl Into<String>) -> Self {
        Self {
            path: path.to_path_buf(),
            description: description.into(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.description)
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

/// What we'll do with a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// We know we want this. It goes into the library, filed by date.
    Import { date: When },
    /// We know this is junk.
    Trash,
    /// This is a photo/video, but it duplicates a better (more original)
    /// file which we're keeping instead.
    Duplicated { better: PathBuf },
    /// We think we want this, but don't know where to put it (either because
    /// we found no dates, or because they disagree), so it's quarantined.
    ManualImport { reason: Option<Disagreement> },
    /// A RAW + JPEG pair where the JPEG has (GPS) EXIF data which the RAW is
    /// missing. Both are quarantined together so the data can be merged.
    RawMissingData { raw: PathBuf },
    /// We think we don't need this, but are being cautious, so it's
    /// quarantined for a human to confirm.
    ConfirmTrash,
}

impl Effect {
    /// A short human-readable name for this kind of effect.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Import { .. } => "import",
            Self::Trash => "trash",
            Self::Duplicated { .. } => "duplicate",
            Self::ManualImport { .. } => "manual",
            Self::RawMissingData { .. } => "raw-missing-data",
            Self::ConfirmTrash => "confirm-trash",
        }
    }

    /// Whether this effect puts the file in the trash (i.e. it's known junk).
    pub const fn trashes(&self) -> bool {
        matches!(self, Self::Trash | Self::Duplicated { .. })
    }

    /// Where this effect will move the source file (relative to the new
    /// media directory) to.
    pub fn destination(&self, source: &Path, library: &Path, quarantine: &Path) -> PathBuf {
        let name = source.file_name().unwrap_or_default();
        match self {
            Self::Import { date } => {
                let date = date.date();
                library
                    .join(format!("{:04}", date.year()))
                    .join(format!("{:02}", date.month()))
                    .join(format!("{:02}", date.day()))
                    .join(name)
            }
            Self::Trash | Self::Duplicated { .. } => quarantine.join("trash").join(source),
            Self::ManualImport { .. } => quarantine.join("keep").join(source),
            Self::RawMissingData { .. } => {
                let name_str = name.to_string_lossy();
                let superstem = name_str.split('.').next().unwrap_or_default();
                let mut destination = quarantine.join("confirm").join("keep").join("exif-pairs");
                if let Some(parent) = source.parent() {
                    destination.push(parent);
                }
                destination.join(superstem).join(name)
            }
            Self::ConfirmTrash => {
                // Strip leading `.` (from all path segments) to make these
                // easier to see.
                let mut destination = quarantine.join("confirm").join("trash");
                for part in source {
                    let part = part.to_string_lossy();
                    let stripped = part.trim_start_matches('.');
                    destination.push(if stripped.is_empty() {
                        &*part
                    } else {
                        stripped
                    });
                }
                destination
            }
        }
    }
}

/// A file we've decided what to do with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub source: PathBuf,
    pub effect: Effect,
    pub destination: PathBuf,
}

/// Join a file name onto a directory, without introducing a leading `./`.
fn join(directory: &Path, name: impl AsRef<Path>) -> PathBuf {
    if directory.as_os_str().is_empty() || directory == Path::new(".") {
        name.as_ref().to_path_buf()
    } else {
        directory.join(name)
    }
}

/// Split a file name into its stem and suffix (the same way Python does).
fn split_suffix(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => name.split_at(index),
        _ => (name, ""),
    }
}

fn suffix_in(name: &str, suffixes: &[&str]) -> bool {
    let (_, suffix) = split_suffix(name);
    suffixes.contains(&suffix.to_lowercase().as_str())
}

fn is_known_media_suffix(suffix_lower: &str) -> bool {
    JPEG_SUFFIXES.contains(&suffix_lower)
        || RAW_SUFFIXES.contains(&suffix_lower)
        || VIDEO_SUFFIXES.contains(&suffix_lower)
}

/// A cache of directory listings (of regular files), as we look at siblings a lot.
#[derive(Debug, Default)]
pub struct Siblings {
    cache: HashMap<PathBuf, Vec<PathBuf>>,
}

impl Siblings {
    fn of(&mut self, directory: &Path) -> io::Result<&[PathBuf]> {
        if !self.cache.contains_key(directory) {
            let mut files = Vec::new();
            for entry in fs::read_dir(openable(directory))? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    files.push(join(directory, entry.file_name()));
                }
            }
            files.sort();
            self.cache.insert(directory.to_path_buf(), files);
        }
        Ok(&self.cache[directory])
    }

    fn raws_matching(
        &mut self,
        path: &Path,
        predicate: impl Fn(&str) -> bool,
    ) -> Result<Vec<PathBuf>, Problem> {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let listing = self
            .of(parent)
            .map_err(|error| Problem::new(path, error.to_string()))?;
        Ok(listing
            .iter()
            .filter(|each| {
                let name = each.file_name().unwrap_or_default().to_string_lossy();
                predicate(&name) && suffix_in(&name, RAW_SUFFIXES)
            })
            .cloned()
            .collect())
    }

    /// Look up a sibling file by name, returning its exact on-disk path (so
    /// case-insensitive filesystem matches still match the key in `decisions`).
    fn find_named(&mut self, path: &Path, expected: &str) -> Result<Option<PathBuf>, Problem> {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let listing = self
            .of(parent)
            .map_err(|error| Problem::new(path, error.to_string()))?;
        let exact = OsStr::new(expected);
        if let Some(found) = listing.iter().find(|each| each.file_name() == Some(exact)) {
            return Ok(Some(found.clone()));
        }
        let candidate = join(parent, expected);
        if fs::symlink_metadata(&candidate).is_ok_and(|m| m.is_file()) {
            return Ok(listing
                .iter()
                .find(|each| same_file::is_same_file(each, &candidate).unwrap_or(false))
                .cloned());
        }
        Ok(None)
    }
}

/// Find the RAW file for this (JPEG) image.
pub fn raw_for(path: &Path, siblings: &mut Siblings) -> Result<Option<PathBuf>, Problem> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !suffix_in(&name, JPEG_SUFFIXES) {
        return Err(Problem::new(
            path,
            "We're looking for the RAW file for a non-JPEG!",
        ));
    }
    let superstem = name.split('.').next().unwrap_or_default();
    if superstem.is_empty() {
        return Ok(None);
    }
    let raws = siblings.raws_matching(path, |each| each.split('.').next() == Some(superstem))?;
    match raws.as_slice() {
        [] => Ok(None),
        [raw] => Ok(Some(raw.clone())),
        raws => Err(Problem::new(
            path,
            format!(
                "We seem to have more than one raw file for the same image! Found: {}",
                raws.iter()
                    .map(|each| each.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        )),
    }
}

/// Decides what to do with files, as of a particular moment.
pub struct Decider {
    pub now: Timestamp,
}

impl Decider {
    /// Decide what we want to do with this file (which is inside `root`).
    ///
    /// Nothing happens from calling this -- it just decides what we *will*
    /// want to do with the file.
    fn decide(&self, path: &Path, root: &Path, siblings: &mut Siblings) -> Result<Effect, Problem> {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(Problem::new(path, "This file name isn't valid UTF-8."));
        };

        if let Some(effect) = decide_dotfile(path, name, root) {
            return Ok(effect);
        }

        let (stem, suffix) = split_suffix(name);
        let suffix_lower = suffix.to_lowercase();
        if !is_known_media_suffix(&suffix_lower) {
            return Err(Problem::new(
                path,
                format!("We haven't yet handled '{suffix_lower}' files."),
            ));
        }

        if let Some(effect) =
            decide_pixel_duplicate(path, name, stem, suffix, &suffix_lower, siblings)?
        {
            return Ok(effect);
        }

        self.decide_media(path, stem, &suffix_lower, siblings)
    }

    fn decide_media(
        &self,
        path: &Path,
        stem: &str,
        suffix_lower: &str,
        siblings: &mut Siblings,
    ) -> Result<Effect, Problem> {
        let unreadable =
            |error: io::Error| Problem::new(path, format!("Couldn't read this file: {error}"));
        let metadata_datetime = if VIDEO_SUFFIXES.contains(&suffix_lower) {
            mp4::creation_time(path).map_err(unreadable)?.map(When::utc)
        } else if JPEG_SUFFIXES.contains(&suffix_lower) {
            if let Some(raw) = raw_for(path, siblings)? {
                return compare_raw_pair(path, &raw);
            }
            photo_datetime(&exif::read(path).map_err(unreadable)?)
        } else {
            debug_assert!(RAW_SUFFIXES.contains(&suffix_lower));
            photo_datetime(&exif::read(path).map_err(unreadable)?)
        };

        let mtime = fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .map_err(unreadable)?;
        let mtime = Timestamp::try_from(mtime).ok().map(When::utc);
        Ok(self.if_dates_match(stem, metadata_datetime, mtime))
    }

    /// Import if the file path, metadata and mtime dates match.
    ///
    /// Otherwise (or if all 3 seem wrong) manually import.
    fn if_dates_match(&self, stem: &str, metadata: Option<When>, mtime: Option<When>) -> Effect {
        // If the mtime is in the past few days (or in the future), ignore it,
        // as probably we have media whose mtime has been lost and set to when
        // we copied the files from whatever broken filesystem they came from.
        let from_mtime = plausible(mtime, self.now - MTIME_TRUST_WINDOW);

        let mut from_path = None;
        let normalized = stem.replace('-', "_");
        let parts: Vec<&str> = normalized.splitn(3, '_').collect();
        match parts.as_slice() {
            [prefix, ymd, rest] if matches!(*prefix, "PXL" | "IMG" | "VID") => {
                from_path = self.datetime_from(ymd, rest);
            }
            _ if stem.starts_with(|c: char| c.is_ascii_digit())
                || uuid::Uuid::try_parse(stem).is_ok() =>
            {
                return Effect::ManualImport { reason: None };
            }
            // Some naming scheme we don't (yet?) know how to parse, e.g.
            // DSC_1234.JPG, so rely on the other dates we've got.
            _ => {}
        }

        let from_metadata = plausible(metadata, self.now);

        // Sorting is stable, so on ties we prefer path, then metadata.
        let mut dates: Vec<When> = [from_path, from_metadata, from_mtime]
            .into_iter()
            .flatten()
            .collect();
        dates.sort();
        match dates.as_slice() {
            [] => Effect::ManualImport { reason: None },
            [date] => Effect::Import { date: *date },
            [earliest, .., latest] => {
                // Trust path dates a lot
                if Some(*earliest) == from_path {
                    Effect::Import { date: *earliest }
                } else if latest.instant.duration_since(earliest.instant) > DATE_TOLERANCE {
                    Effect::ManualImport {
                        reason: Some(Disagreement {
                            path: from_path,
                            metadata: from_metadata,
                            mtime: from_mtime,
                        }),
                    }
                } else {
                    Effect::Import { date: *earliest }
                }
            }
        }
    }

    /// Parse a datetime out of the `PXL_`-style file name's date/time parts.
    fn datetime_from(&self, ymd: &str, time_and_rest: &str) -> Option<When> {
        let time = time_and_rest.split(['.', '_']).next().unwrap_or_default();
        if ymd.len() != 8 || !ymd.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let date = civil::Date::new(
            ymd[..4].parse().ok()?,
            ymd[4..6].parse().ok()?,
            ymd[6..].parse().ok()?,
        )
        .ok()?;
        let time =
            if (6..=12).contains(&time.len()) && time.bytes().all(|byte| byte.is_ascii_digit()) {
                civil::Time::new(
                    time[..2].parse().ok()?,
                    time[2..4].parse().ok()?,
                    time[4..6].parse().ok()?,
                    0,
                )
                .ok()
            } else {
                None
            };
        let when = When::from_civil(
            date.to_datetime(time.unwrap_or(civil::Time::MIN)),
            Offset::UTC,
        );
        plausible(when, self.now)
    }

    /// Decide what to do with every file in the new media directory.
    ///
    /// Returns the planned moves (sorted deterministically) along with any
    /// problems found, which should prevent the plan from being executed.
    pub fn plan(
        &self,
        new_media: &Path,
        library: &Path,
        quarantine: &Path,
    ) -> (Vec<Planned>, Vec<Problem>) {
        let mut siblings = Siblings::default();
        let mut decisions: BTreeMap<PathBuf, Effect> = BTreeMap::new();
        let mut problems = Vec::new();

        let mut files = Vec::new();
        walk(new_media, &mut files, &mut problems);
        for path in files {
            match self.decide(&path, new_media, &mut siblings) {
                Ok(effect) => {
                    decisions.insert(path, effect);
                }
                Err(problem) => problems.push(problem),
            }
        }

        propagate_raw_missing_data(&mut decisions);
        deduplicate_against_library(
            &mut decisions,
            new_media,
            library,
            quarantine,
            &mut problems,
        );
        verify_duplicate_chains(&decisions, library, &mut problems);
        let planned = assign_destinations(decisions, new_media, library, quarantine, &mut problems);

        problems.sort_by_key(|problem| problem.path.display().to_string());
        (planned, problems)
    }
}

fn decide_dotfile(path: &Path, name: &str, root: &Path) -> Option<Effect> {
    if name == ".DS_Store" {
        return Some(Effect::Trash);
    }
    if name.starts_with('.') {
        return Some(Effect::ConfirmTrash);
    }
    // Things inside hidden directories (e.g. Android's DCIM/.thumbnails)
    let relative = path.strip_prefix(root).unwrap_or(path);
    if relative
        .iter()
        .any(|part| part.to_string_lossy().starts_with('.'))
    {
        return Some(Effect::ConfirmTrash);
    }
    None
}

fn decide_pixel_duplicate(
    path: &Path,
    name: &str,
    stem: &str,
    suffix: &str,
    suffix_lower: &str,
    siblings: &mut Siblings,
) -> Result<Option<Effect>, Problem> {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));

    // Undocumented Pixel Camera behavior to make `~2.jpg` images occasionally.
    if let Some((base, tilde)) = stem.rsplit_once('~')
        && !base.is_empty()
        && !tilde.is_empty()
        && tilde.bytes().all(|byte| byte.is_ascii_digit())
    {
        let expected = format!("{base}{suffix}");
        if let Some(original) = siblings.find_named(path, &expected)? {
            return Ok(Some(Effect::Duplicated { better: original }));
        }

        // PXL_FOO.RAW-01.MP.COVER~2.jpg -> PXL_FOO.RAW-02.ORIGINAL.dng
        if JPEG_SUFFIXES.contains(&suffix_lower)
            && let Some((real_stem, _)) = base.rsplit_once(".RAW-")
        {
            let prefix = format!("{real_stem}.RAW-");
            let raws = siblings.raws_matching(path, |each| each.starts_with(&prefix))?;
            if let [raw] = raws.as_slice() {
                return Ok(Some(Effect::Duplicated {
                    better: raw.clone(),
                }));
            }
        }

        return Err(Problem::new(
            path,
            format!(
                "{name} looks like a tilde-suffixed Google Camera file, but {} doesn't exist \
                 alongside it. Perhaps we should quarantine these files for manual inspection \
                 to decide if they should be imported as the best we've got, though it would \
                 be good to understand when it's possible for this to happen.",
                join(parent, expected).display(),
            ),
        ));
    }

    // Similar for other Pixel processed files like long exposure which get
    // named like PXL_20240108_043740102.LONG_EXPOSURE-01.COVER.jpg
    let replaced = name.replace("01.COVER", "02.ORIGINAL");
    if replaced != name
        && let Some(original) = siblings.find_named(path, &replaced)?
    {
        return Ok(Some(Effect::Duplicated { better: original }));
    }

    Ok(None)
}

fn compare_raw_pair(jpeg: &Path, raw: &Path) -> Result<Effect, Problem> {
    let jpeg_gps = exif::read(jpeg)
        .map_err(|error| Problem::new(jpeg, format!("Couldn't read this file: {error}")))?
        .gps_tags;
    let raw_gps = exif::read(raw)
        .map_err(|error| Problem::new(jpeg, format!("Couldn't read {}: {error}", raw.display())))?
        .gps_tags;
    let missing = jpeg_gps
        .difference(&raw_gps)
        .any(|tag| !IGNORED_MISSING_GPS_TAGS.contains(tag));
    if missing {
        Ok(Effect::RawMissingData {
            raw: raw.to_path_buf(),
        })
    } else {
        Ok(Effect::Duplicated {
            better: raw.to_path_buf(),
        })
    }
}

/// A RAW whose JPEG has data the RAW is missing goes along with the JPEG.
fn propagate_raw_missing_data(decisions: &mut BTreeMap<PathBuf, Effect>) {
    let raws: Vec<PathBuf> = decisions
        .values()
        .filter_map(|effect| match effect {
            Effect::RawMissingData { raw } => Some(raw.clone()),
            _ => None,
        })
        .collect();
    for raw in raws {
        if let Some(effect) = decisions.get_mut(&raw) {
            *effect = Effect::RawMissingData { raw };
        }
    }
}

/// Things which are already in the library are duplicates (if identical).
fn deduplicate_against_library(
    decisions: &mut BTreeMap<PathBuf, Effect>,
    new_media: &Path,
    library: &Path,
    quarantine: &Path,
    problems: &mut Vec<Problem>,
) {
    for (path, effect) in decisions {
        if !matches!(effect, Effect::Import { .. }) {
            continue;
        }
        let existing = effect.destination(relative_to(path, new_media), library, quarantine);
        if !lexists(&existing) {
            continue;
        }
        if fs::symlink_metadata(&existing).is_ok_and(|m| m.is_symlink()) {
            problems.push(Problem::new(
                path,
                format!(
                    "{} already exists in the library, but it's a symlink.",
                    existing.display()
                ),
            ));
            continue;
        }
        if same_file::is_same_file(path, &existing).unwrap_or(false) {
            problems.push(Problem::new(
                path,
                format!(
                    "This is the very same file as {} (which is already in the library, \
                     e.g. from a hard link or an interrupted move). Check that the copy in \
                     the library is intact before deleting this one.",
                    existing.display()
                ),
            ));
            continue;
        }
        match existing.is_file().then(|| same_contents(path, &existing)) {
            Some(Ok(true)) => *effect = Effect::Duplicated { better: existing },
            Some(Err(error)) => problems.push(Problem::new(
                path,
                format!("Couldn't compare to {}: {error}", existing.display()),
            )),
            Some(Ok(false)) | None => problems.push(Problem::new(
                path,
                format!(
                    "{} already exists in the library, but it isn't identical to this file.",
                    existing.display()
                ),
            )),
        }
    }
}

/// Make sure we never trash something unless we're keeping a better copy.
fn verify_duplicate_chains(
    decisions: &BTreeMap<PathBuf, Effect>,
    library: &Path,
    problems: &mut Vec<Problem>,
) {
    for (path, effect) in decisions {
        let Effect::Duplicated { better } = effect else {
            continue;
        };
        let mut seen = HashSet::from([path.clone()]);
        let mut better = better.clone();
        let mut cycle = false;
        while let Some(Effect::Duplicated { better: next }) = decisions.get(&better) {
            if !seen.insert(better.clone()) {
                cycle = true;
                break;
            }
            better = next.clone();
        }
        let problem = if cycle {
            "is part of a cycle of duplicates"
        } else {
            match decisions.get(&better) {
                None if better.starts_with(library)
                    && fs::symlink_metadata(&better).is_ok_and(|m| m.is_file()) =>
                {
                    continue;
                }
                None => "doesn't seem to be getting imported",
                Some(Effect::Trash | Effect::ConfirmTrash) => "is itself going to be trashed",
                Some(_) => continue,
            }
        };
        problems.push(Problem::new(
            path,
            format!(
                "This looks like a duplicate of {}, but that {problem}.",
                better.display()
            ),
        ));
    }
}

/// Compute each file's destination, checking for collisions and stale partials.
fn assign_destinations(
    decisions: BTreeMap<PathBuf, Effect>,
    new_media: &Path,
    library: &Path,
    quarantine: &Path,
    problems: &mut Vec<Problem>,
) -> Vec<Planned> {
    let mut planned = Vec::with_capacity(decisions.len());
    // Be conservative, and consider paths differing only by case or Unicode
    // normalization to collide, as they do on some filesystems.
    let mut destinations: HashMap<String, PathBuf> = HashMap::new();
    let mut ancestor_dirs: HashMap<String, PathBuf> = HashMap::new();
    for (path, effect) in decisions {
        let destination = effect.destination(relative_to(&path, new_media), library, quarantine);
        let partial = partial_path(&destination);
        if lexists(&partial) {
            problems.push(Problem::new(
                &path,
                format!(
                    "{} exists, which looks like a partial copy left by an earlier run. \
                     Check it's safe to delete, and delete it.",
                    partial.display()
                ),
            ));
        }
        let dest_key = collision_key(&destination);
        if let Some(other) = destinations.get(&dest_key) {
            problems.push(Problem::new(
                &path,
                format!(
                    "{} would also be moved to {}.",
                    other.display(),
                    destination.display()
                ),
            ));
        } else if let Some(other) = ancestor_dirs.get(&dest_key) {
            problems.push(Problem::new(
                &path,
                format!(
                    "{} needs {} as a directory, so this can't be moved there.",
                    other.display(),
                    destination.display()
                ),
            ));
        }
        if let Some(parent) = destination.parent() {
            for ancestor in parent.ancestors() {
                if ancestor.as_os_str().is_empty() {
                    break;
                }
                let key = collision_key(ancestor);
                if let Some(other) = destinations.get(&key) {
                    problems.push(Problem::new(
                        &path,
                        format!(
                            "{} would be moved to {}, which this needs as a directory.",
                            other.display(),
                            ancestor.display()
                        ),
                    ));
                }
                ancestor_dirs.entry(key).or_insert_with(|| path.clone());
            }
        }
        destinations.entry(dest_key).or_insert_with(|| path.clone());
        planned.push(Planned {
            source: path,
            effect,
            destination,
        });
    }

    // On macOS FAT/exFAT volumes (e.g. camera SD cards), moving a file such as
    // `.DS_Store` causes the kernel to also remove its `._` AppleDouble sidecar.
    // Moving `._*` files before their siblings avoids ENOENT mid-run.
    planned.sort_by(|left, right| move_order(&left.source).cmp(&move_order(&right.source)));
    planned
}

fn move_order(path: &Path) -> (Option<&Path>, bool, &OsStr) {
    let name = path.file_name().unwrap_or_default();
    let is_not_apple_double = !name.to_string_lossy().starts_with("._");
    (path.parent(), is_not_apple_double, name)
}

fn relative_to<'a>(path: &'a Path, root: &Path) -> &'a Path {
    path.strip_prefix(root).unwrap_or(path)
}

/// Collect all regular files below a directory.
///
/// Symlinks and special files (FIFOs, sockets, ...) are reported as problems.
fn walk(directory: &Path, files: &mut Vec<PathBuf>, problems: &mut Vec<Problem>) {
    let entries = match fs::read_dir(openable(directory)) {
        Ok(entries) => entries,
        Err(error) => {
            problems.push(Problem::new(
                directory,
                format!("Couldn't list this directory: {error}"),
            ));
            return;
        }
    };
    let mut children = Vec::new();
    for entry in entries {
        match entry.and_then(|entry| Ok((entry.file_name(), entry.file_type()?))) {
            Ok(child) => children.push(child),
            Err(error) => problems.push(Problem::new(
                directory,
                format!("Couldn't list this directory: {error}"),
            )),
        }
    }
    children.sort_by(|(left, _), (right, _)| left.cmp(right));
    for (name, kind) in children {
        let path = join(directory, name);
        if kind.is_dir() {
            walk(&path, files, problems);
        } else if kind.is_symlink() {
            problems.push(Problem::new(
                &path,
                "This is a symlink, which we won't import (as we'd move the link, not the file).",
            ));
        } else if kind.is_file() {
            files.push(path);
        } else {
            problems.push(Problem::new(&path, "This isn't a regular file."));
        }
    }
}

fn photo_datetime(exif: &exif::Exif) -> Option<When> {
    exif_datetime(
        exif.date_time_original.as_deref(),
        exif.offset_time_original.as_deref(),
    )
}

/// Parse an EXIF `DateTime*` value (plus its optional `OffsetTime*`).
///
/// EXIF datetimes look like `2024:01:08 04:37:40`, which is *not* ISO 8601.
/// When there's no offset, we treat the time as UTC (which is wrong by at most
/// a day, a discrepancy we tolerate elsewhere).
fn exif_datetime(value: Option<&str>, offset: Option<&str>) -> Option<When> {
    fn trim(s: &str) -> &str {
        s.trim_matches(['\0', ' '])
    }
    let naive = civil::DateTime::strptime("%Y:%m:%d %H:%M:%S", trim(value?)).ok()?;
    let offset = offset
        .and_then(|offset| parse_offset(trim(offset)))
        .unwrap_or(Offset::UTC);
    When::from_civil(naive, offset)
}

/// Parse an EXIF `OffsetTime*` value, which looks like `+05:00`.
fn parse_offset(offset: &str) -> Option<Offset> {
    let bytes = offset.as_bytes();
    if bytes.len() != 6 || bytes[3] != b':' {
        return None;
    }
    // N.B. work on bytes, as the value may not be ASCII (so slicing the
    //      string itself could split a character).
    let digits = |range: std::ops::Range<usize>| -> Option<i32> {
        bytes[range].iter().try_fold(0, |total, byte| {
            byte.is_ascii_digit()
                .then(|| total * 10 + i32::from(byte - b'0'))
        })
    };
    let hours = digits(1..3)?;
    let minutes = digits(4..6)?;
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

/// A key for a path which is equal for paths some filesystems consider equal.
fn collision_key(path: &Path) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.to_string_lossy()
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

/// The given datetime, if it's a plausible time for a photo to be taken.
fn plausible(when: Option<When>, latest: Timestamp) -> Option<When> {
    when.filter(|when| when.date().year() >= EARLIEST_YEAR && when.instant <= latest)
}

fn same_contents(left: &Path, right: &Path) -> io::Result<bool> {
    if fs::metadata(left)?.len() != fs::metadata(right)?.len() {
        return Ok(false);
    }
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    let mut left_buffer = vec![0u8; 1 << 16];
    let mut right_buffer = vec![0u8; 1 << 16];
    loop {
        let left_read = read_full(&mut left, &mut left_buffer)?;
        let right_read = read_full(&mut right, &mut right_buffer)?;
        if left_read != right_read || left_buffer[..left_read] != right_buffer[..left_read] {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
    }
}

/// Read until the buffer is full or we hit EOF.
fn read_full<R: Read>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buffer.len() {
        match reader.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(read) => total += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_hms(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> When {
        let dt = civil::DateTime::new(year, month, day, hour, minute, second, 0).unwrap();
        When::from_civil(dt, Offset::UTC).unwrap()
    }

    fn at(year: i16, month: i8, day: i8, hour: i8) -> When {
        at_hms(year, month, day, hour, 0, 0)
    }

    fn decider() -> Decider {
        Decider {
            now: at(2026, 1, 1, 0).instant,
        }
    }

    #[test]
    fn split_suffix_like_python() {
        assert_eq!(split_suffix("a.jpg"), ("a", ".jpg"));
        assert_eq!(split_suffix("a.b.jpg"), ("a.b", ".jpg"));
        assert_eq!(split_suffix(".bashrc"), (".bashrc", ""));
        assert_eq!(split_suffix("a."), ("a.", ""));
        assert_eq!(split_suffix("a"), ("a", ""));
    }

    #[test]
    fn exif_datetimes() {
        assert_eq!(
            exif_datetime(Some("2024:01:08 04:37:40"), None),
            Some(at_hms(2024, 1, 8, 4, 37, 40)),
        );
        let with_offset = exif_datetime(Some("2024:01:08 22:00:00\0"), Some("-05:00")).unwrap();
        assert_eq!(with_offset.offset, Offset::from_hours(-5).unwrap());
        assert_eq!(with_offset.instant, at(2024, 1, 9, 3).instant);
        assert_eq!(exif_datetime(Some("0000:00:00 00:00:00"), None), None);
        assert_eq!(exif_datetime(Some("2024-01-08T04:37:40"), None), None);
        assert_eq!(exif_datetime(None, Some("+01:00")), None);
        // Bogus offsets are ignored.
        for bad in ["+1:00", "+01:99", "+25:00", "-24:00", "+00:60"] {
            assert_eq!(
                exif_datetime(Some("2024:01:08 04:37:40"), Some(bad))
                    .unwrap()
                    .offset,
                Offset::UTC,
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
            let parsed = exif_datetime(Some("2024:01:08 04:37:40"), Some(offset)).unwrap();
            assert_eq!(parsed.offset, Offset::UTC, "{offset:?}");
        }
    }

    #[test]
    fn fuzz_exif_datetimes_do_not_panic() {
        let mut rng = exif::tests::XorShift(0xDA7E);
        let date = b"2024:01:08 04:37:40";
        let offset = b"-05:00";
        for _ in 0..20_000 {
            let date = String::from_utf8_lossy(&rng.mutate(date)).into_owned();
            let offset = String::from_utf8_lossy(&rng.mutate(offset)).into_owned();
            let _ = exif_datetime(Some(&date), Some(&offset));
        }
    }

    #[test]
    fn filename_datetimes() {
        let decider = decider();
        assert_eq!(
            decider.datetime_from("20240101", "123456789"),
            Some(at_hms(2024, 1, 1, 12, 34, 56)),
        );
        assert_eq!(
            decider.datetime_from("20240101", "123456789.RAW_02.ORIGINAL"),
            Some(at_hms(2024, 1, 1, 12, 34, 56)),
        );
        assert_eq!(
            decider.datetime_from("20240101", "123456_1"),
            Some(at_hms(2024, 1, 1, 12, 34, 56)),
        );
        assert_eq!(
            decider.datetime_from("20240101", "WA0001"),
            Some(at(2024, 1, 1, 0))
        );
        assert_eq!(
            decider.datetime_from("20240101", "996199"),
            Some(at(2024, 1, 1, 0))
        );
        assert_eq!(decider.datetime_from("20231301", "123456789"), None);
        assert_eq!(decider.datetime_from("19800101", "123456789"), None);
        assert_eq!(decider.datetime_from("20990101", "123456789"), None);
        assert_eq!(decider.datetime_from("2024010", "123456789"), None);
    }

    #[test]
    fn date_selection() {
        let decider = decider();
        // Path is earliest, so trusted even though metadata disagrees.
        assert_eq!(
            decider.if_dates_match(
                "PXL_20240101_120000000",
                Some(at(2024, 3, 1, 12)),
                Some(at(2025, 12, 31, 0)),
            ),
            Effect::Import {
                date: at(2024, 1, 1, 12)
            },
        );
        // Metadata earlier than the path by more than a day disagrees.
        assert!(matches!(
            decider.if_dates_match(
                "PXL_20240301_120000000",
                Some(at(2024, 1, 1, 12)),
                Some(at(2025, 12, 31, 0)),
            ),
            Effect::ManualImport { reason: Some(_) },
        ));
        // Close enough uses the earliest.
        assert_eq!(
            decider.if_dates_match(
                "DSC_0001",
                Some(at(2024, 1, 2, 1)),
                Some(at(2024, 1, 1, 23))
            ),
            Effect::Import {
                date: at(2024, 1, 1, 23)
            },
        );
        // No dates at all.
        assert_eq!(
            decider.if_dates_match("DSC_0001", None, Some(at(2025, 12, 31, 0))),
            Effect::ManualImport { reason: None }
        );
        // Numeric names are always manual.
        assert_eq!(
            decider.if_dates_match("12345", Some(at(2024, 1, 1, 0)), Some(at(2024, 1, 1, 0))),
            Effect::ManualImport { reason: None }
        );
    }

    #[test]
    fn duplicate_chain_verification() {
        let library = Path::new("/lib");

        // Self-loop
        let mut decisions = BTreeMap::from([(
            PathBuf::from("a"),
            Effect::Duplicated {
                better: PathBuf::from("a"),
            },
        )]);
        let mut problems = Vec::new();
        verify_duplicate_chains(&decisions, library, &mut problems);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].description.contains("cycle"));

        // Two-node cycle
        decisions = BTreeMap::from([
            (
                PathBuf::from("a"),
                Effect::Duplicated {
                    better: PathBuf::from("b"),
                },
            ),
            (
                PathBuf::from("b"),
                Effect::Duplicated {
                    better: PathBuf::from("a"),
                },
            ),
        ]);
        problems.clear();
        verify_duplicate_chains(&decisions, library, &mut problems);
        assert_eq!(problems.len(), 2);
        assert!(problems.iter().all(|p| p.description.contains("cycle")));

        // Better is itself trashed
        decisions = BTreeMap::from([
            (
                PathBuf::from("a"),
                Effect::Duplicated {
                    better: PathBuf::from("b"),
                },
            ),
            (PathBuf::from("b"), Effect::ConfirmTrash),
        ]);
        problems.clear();
        verify_duplicate_chains(&decisions, library, &mut problems);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].description.contains("trashed"));

        // Better is missing from decisions (and not in library)
        decisions = BTreeMap::from([(
            PathBuf::from("a"),
            Effect::Duplicated {
                better: PathBuf::from("missing"),
            },
        )]);
        problems.clear();
        verify_duplicate_chains(&decisions, library, &mut problems);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].description.contains("imported"));
    }

    #[test]
    fn confirm_trash_destination_strips_dots() {
        let destination = Effect::ConfirmTrash.destination(
            Path::new(".a/..b/.c.jpg"),
            Path::new("/l"),
            Path::new("/q"),
        );
        assert_eq!(destination, Path::new("/q/confirm/trash/a/b/c.jpg"));
        let destination =
            Effect::ConfirmTrash.destination(Path::new("..."), Path::new("/l"), Path::new("/q"));
        assert_eq!(destination, Path::new("/q/confirm/trash/..."));
    }
}
