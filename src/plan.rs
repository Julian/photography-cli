//! Planning what to do with each new file.
//!
//! Nothing in here moves anything -- planning is always side-effect-free,
//! and produces a [`Plan`] only when every file is accounted for with no
//! problems.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::{Timestamp, civil};
use walkdir::WalkDir;

use crate::media::{self, JpegVsRaw, Kind, PairReadError, split_suffix};
use crate::mover::{lexists, openable, partial_path, same_contents};
use crate::when::{self, Disagreement, When};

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

impl std::error::Error for Problem {}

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

    /// Where this effect will move `source` (relative to the new media dir) to.
    pub fn destination(&self, source: &Path, library: &Path, quarantine: &Path) -> PathBuf {
        let name = source.file_name().unwrap_or_default();
        match self {
            Self::Import { date } => library_path(library, date.date(), name),
            Self::Trash | Self::Duplicated { .. } => quarantine.join("trash").join(source),
            Self::ManualImport { .. } => quarantine.join("keep").join(source),
            Self::RawMissingData { .. } => {
                let name_str = name.to_string_lossy();
                let mut destination = quarantine.join("confirm").join("keep").join("exif-pairs");
                if let Some(parent) = source.parent() {
                    destination.push(parent);
                }
                destination.join(superstem(&name_str)).join(name)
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

/// A single planned move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub source: PathBuf,
    pub effect: Effect,
    pub destination: PathBuf,
}

/// A validated, collision-free sequence of file moves ready to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    moves: Vec<Planned>,
}

impl Plan {
    /// Examine every file in `new_media` and build a validated move plan.
    ///
    /// Returns `Err(problems)` if anything needs attention, so an invalid
    /// plan can never be executed.
    pub fn build(
        new_media: &Path,
        library: &Path,
        quarantine: &Path,
        now: Timestamp,
    ) -> Result<Self, Vec<Problem>> {
        let mut siblings = Siblings::default();
        let mut decisions: BTreeMap<PathBuf, Effect> = BTreeMap::new();
        let mut problems = Vec::new();

        for path in walk_files(new_media, &mut problems) {
            match decide(&path, new_media, library, now, &mut siblings) {
                Ok(effect) => {
                    decisions.insert(path, effect);
                }
                Err(problem) => problems.push(problem),
            }
        }

        propagate_raw_missing_data(&mut decisions);
        deduplicate_against_library(&mut decisions, library, &mut problems);
        verify_duplicate_chains(&decisions, library, &mut problems);
        let moves = assign_destinations(decisions, new_media, library, quarantine, &mut problems);

        if problems.is_empty() {
            Ok(Self { moves })
        } else {
            problems.sort_by(|left, right| left.path.cmp(&right.path));
            Err(problems)
        }
    }

    /// Keep only moves that trash known junk (for `cull`).
    pub fn only_trash(self) -> Self {
        Self {
            moves: self
                .moves
                .into_iter()
                .filter(|each| each.effect.trashes())
                .collect(),
        }
    }

    pub fn moves(&self) -> &[Planned] {
        &self.moves
    }
}

/// Find the RAW file corresponding to a JPEG image.
pub fn raw_for(path: &Path, siblings: &mut Siblings) -> Result<Option<PathBuf>, Problem> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if Kind::from_name(&name) != Some(Kind::Jpeg) {
        return Err(Problem::new(
            path,
            "We're looking for the RAW file for a non-JPEG!",
        ));
    }
    let stem = superstem(&name);
    if stem.is_empty() {
        return Ok(None);
    }
    let raws = siblings.raws_with_superstem(path, stem)?;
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

/// Everything before the first `.` in a file name (e.g. `PXL_1` for `PXL_1.RAW-01.jpg`).
fn superstem(name: &str) -> &str {
    name.split('.').next().unwrap_or_default()
}

/// Indexed regular files in a single directory for O(1) sibling lookups.
#[derive(Debug, Default)]
struct DirListing {
    by_name: HashMap<OsString, PathBuf>,
    by_folded_name: HashMap<String, Vec<PathBuf>>,
    raws_by_superstem: HashMap<String, Vec<PathBuf>>,
}

/// A cache of indexed directory listings (of regular files), as we look at
/// siblings a lot.
#[derive(Debug, Default)]
pub struct Siblings {
    cache: HashMap<PathBuf, DirListing>,
}

impl Siblings {
    fn of(&mut self, directory: &Path) -> io::Result<&DirListing> {
        if !self.cache.contains_key(directory) {
            let mut entries = Vec::new();
            for entry in fs::read_dir(openable(directory))? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    let name = entry.file_name();
                    let path = join(directory, &name);
                    entries.push((name, path));
                }
            }
            entries.sort_by(|left, right| left.1.cmp(&right.1));
            let mut listing = DirListing::default();
            for (name, path) in entries {
                let name_str = name.to_string_lossy();
                if Kind::from_name(&name_str) == Some(Kind::Raw) {
                    listing
                        .raws_by_superstem
                        .entry(superstem(&name_str).to_owned())
                        .or_default()
                        .push(path.clone());
                }
                listing
                    .by_folded_name
                    .entry(collision_key(Path::new(&name)))
                    .or_default()
                    .push(path.clone());
                listing.by_name.insert(name, path);
            }
            self.cache.insert(directory.to_path_buf(), listing);
        }
        Ok(&self.cache[directory])
    }

    fn raws_with_superstem(&mut self, path: &Path, stem: &str) -> Result<Vec<PathBuf>, Problem> {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let listing = self
            .of(parent)
            .map_err(|error| Problem::new(path, error.to_string()))?;
        Ok(listing
            .raws_by_superstem
            .get(stem)
            .cloned()
            .unwrap_or_default())
    }

    fn raws_with_prefix(&mut self, path: &Path, prefix: &str) -> Result<Vec<PathBuf>, Problem> {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let listing = self
            .of(parent)
            .map_err(|error| Problem::new(path, error.to_string()))?;
        Ok(listing
            .raws_by_superstem
            .get(superstem(prefix))
            .map_or_default(|raws| {
                raws.iter()
                    .filter(|each| {
                        each.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .starts_with(prefix)
                    })
                    .cloned()
                    .collect()
            }))
    }

    /// Look up a sibling file by name, returning its exact on-disk path (so
    /// case-insensitive filesystem matches still match the key in `decisions`).
    fn find_named(&mut self, path: &Path, expected: &str) -> Result<Option<PathBuf>, Problem> {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let listing = self
            .of(parent)
            .map_err(|error| Problem::new(path, error.to_string()))?;
        if let Some(found) = listing.by_name.get(OsStr::new(expected)) {
            return Ok(Some(found.clone()));
        }
        let candidate = join(parent, expected);
        if fs::symlink_metadata(&candidate).is_ok_and(|m| m.is_file()) {
            let folded = collision_key(Path::new(expected));
            if let Some(matches) = listing.by_folded_name.get(&folded) {
                return Ok(matches
                    .iter()
                    .find(|each| same_file::is_same_file(each, &candidate).unwrap_or(false))
                    .cloned());
            }
        }
        Ok(None)
    }
}

fn decide_jpeg_with_raw(path: &Path, raw: PathBuf) -> Result<Option<Effect>, Problem> {
    match media::compare_jpeg_and_raw(path, &raw) {
        Ok(JpegVsRaw::RawMissingGps) => Ok(Some(Effect::RawMissingData { raw })),
        Ok(JpegVsRaw::Disposable) => Ok(Some(Effect::Duplicated { better: raw })),
        // A Motion Photo JPEG carries an embedded video clip not in the RAW,
        // so keep it and let it be imported alongside the RAW.
        Ok(JpegVsRaw::HasMotionPhoto) => Ok(None),
        Err(PairReadError::Raw(error)) => Err(Problem::new(
            path,
            format!("Couldn't read {}: {error}", raw.display()),
        )),
        Err(PairReadError::Jpeg(error)) => Err(Problem::new(
            path,
            format!("Couldn't read this file: {error}"),
        )),
    }
}

fn decide(
    path: &Path,
    root: &Path,
    library: &Path,
    now: Timestamp,
    siblings: &mut Siblings,
) -> Result<Effect, Problem> {
    if relative_to(path, root).to_str().is_none() {
        return Err(Problem::new(path, "This path isn't valid UTF-8."));
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return Err(Problem::new(path, "This file name isn't valid UTF-8."));
    };

    if let Some(effect) = decide_dotfile(path, name, root) {
        return Ok(effect);
    }

    let (stem, suffix) = split_suffix(name);
    let Some(kind) = Kind::from_suffix(suffix) else {
        return Err(Problem::new(
            path,
            format!("We haven't yet handled '{}' files.", suffix.to_lowercase()),
        ));
    };

    if let Some(effect) =
        decide_pixel_duplicate(path, name, stem, suffix, kind, library, now, siblings)?
    {
        return Ok(effect);
    }

    if kind == Kind::Jpeg
        && let Some(raw) = raw_for(path, siblings)?
        && let Some(effect) = decide_jpeg_with_raw(path, raw)?
    {
        return Ok(effect);
    }

    Ok(match select_date(path, stem, kind, now)? {
        Ok(date) => Effect::Import { date },
        Err(reason) => Effect::ManualImport { reason },
    })
}

fn select_date(
    path: &Path,
    stem: &str,
    kind: Kind,
    now: Timestamp,
) -> Result<Result<When, Option<Disagreement>>, Problem> {
    let unreadable =
        |error: io::Error| Problem::new(path, format!("Couldn't read this file: {error}"));
    let metadata = kind.metadata_datetime(path).map_err(unreadable)?;
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(unreadable)?;
    let mtime = Timestamp::try_from(mtime).ok().map(When::utc);
    Ok(when::select(stem, metadata, mtime, now))
}

fn decide_dotfile(path: &Path, name: &str, root: &Path) -> Option<Effect> {
    if name == ".DS_Store" {
        return Some(Effect::Trash);
    }
    if name.starts_with('.') {
        return Some(Effect::ConfirmTrash);
    }
    // Things inside hidden directories (e.g. Android's DCIM/.thumbnails)
    let relative = relative_to(path, root);
    if relative
        .iter()
        .any(|part| part.to_string_lossy().starts_with('.'))
    {
        return Some(Effect::ConfirmTrash);
    }
    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper taking already-parsed file components and planning context"
)]
fn decide_pixel_duplicate(
    path: &Path,
    name: &str,
    stem: &str,
    suffix: &str,
    kind: Kind,
    library: &Path,
    now: Timestamp,
    siblings: &mut Siblings,
) -> Result<Option<Effect>, Problem> {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));

    // Undocumented Pixel Camera behavior to make `~2.jpg` (or double-suffixed
    // `foo.LS.mp4~2.mp4`) copies occasionally.
    if let Some((base, tilde)) = stem.rsplit_once('~')
        && !base.is_empty()
        && !tilde.is_empty()
        && tilde.bytes().all(|byte| byte.is_ascii_digit())
    {
        let expected = if Kind::from_name(base) == Some(kind) {
            base.to_owned()
        } else {
            format!("{base}{suffix}")
        };
        if let Some(original) = siblings.find_named(path, &expected)? {
            return Ok(Some(Effect::Duplicated { better: original }));
        }

        // PXL_FOO.RAW-01.MP.COVER~2.jpg -> PXL_FOO.RAW-02.ORIGINAL.dng
        if kind == Kind::Jpeg
            && let Some((real_stem, _)) = base.rsplit_once(".RAW-")
        {
            let prefix = format!("{real_stem}.RAW-");
            let raws = siblings.raws_with_prefix(path, &prefix)?;
            if let [raw] = raws.as_slice()
                && let Some(effect) = decide_jpeg_with_raw(path, raw.clone())?
            {
                return Ok(Some(effect));
            }
        }

        // The original may already have been imported into the library in an
        // earlier run (on this day or an adjacent day).
        if let Ok(when) = select_date(path, stem, kind, now)? {
            if let Some(original) = find_in_library(path, library, when.date(), &expected)? {
                return Ok(Some(Effect::Duplicated { better: original }));
            }
            if kind == Kind::Jpeg
                && let Some((real_stem, _)) = base.rsplit_once(".RAW-")
            {
                let prefix = format!("{real_stem}.RAW-");
                for day in adjacent_days(when.date()) {
                    let day_dir = library_day(library, day);
                    if !day_dir.is_dir() {
                        continue;
                    }
                    let raws = siblings.raws_with_prefix(&day_dir.join(name), &prefix)?;
                    if let [raw] = raws.as_slice()
                        && matches!(
                            media::compare_jpeg_and_raw(path, raw),
                            Ok(JpegVsRaw::Disposable)
                        )
                    {
                        return Ok(Some(Effect::Duplicated {
                            better: raw.clone(),
                        }));
                    }
                }
            }
        }

        return Err(Problem::new(
            path,
            format!(
                "{name} looks like a tilde-suffixed Google Camera file, but {} doesn't exist \
                 alongside it or in the library. Perhaps we should quarantine these files for \
                 manual inspection to decide if they should be imported as the best we've got, \
                 though it would be good to understand when it's possible for this to happen.",
                join(parent, expected).display(),
            ),
        ));
    }

    // Pixel Portrait mode saves a bokeh-blurred `-01.COVER` alongside the
    // unblurred `-02.ORIGINAL`. (By contrast, `LONG_EXPOSURE` and `ACTION_PAN`
    // blend multiple burst frames into `-01.COVER` that aren't in
    // `-02.ORIGINAL`, so we keep both of those.)
    let replaced = name.replace(".PORTRAIT-01.COVER", ".PORTRAIT-02.ORIGINAL");
    if replaced != name {
        if let Some(original) = siblings.find_named(path, &replaced)? {
            return Ok(Some(Effect::Duplicated { better: original }));
        }
        if let Ok(when) = select_date(path, stem, kind, now)?
            && let Some(original) = find_in_library(path, library, when.date(), &replaced)?
        {
            return Ok(Some(Effect::Duplicated { better: original }));
        }
    }

    Ok(None)
}

fn adjacent_days(date: civil::Date) -> impl Iterator<Item = civil::Date> {
    [Some(date), date.yesterday().ok(), date.tomorrow().ok()]
        .into_iter()
        .flatten()
}

fn library_day(library: &Path, date: civil::Date) -> PathBuf {
    library
        .join(format!("{:04}", date.year()))
        .join(format!("{:02}", date.month()))
        .join(format!("{:02}", date.day()))
}

fn library_path(library: &Path, date: civil::Date, name: &OsStr) -> PathBuf {
    library_day(library, date).join(name)
}

/// Look for an existing regular file named `expected` in `library` on `date`
/// or an adjacent (`±1`) day.
fn find_in_library(
    path: &Path,
    library: &Path,
    date: civil::Date,
    expected: &str,
) -> Result<Option<PathBuf>, Problem> {
    let expected = OsStr::new(expected);
    for day in adjacent_days(date) {
        let candidate = library_path(library, day, expected);
        if !fs::symlink_metadata(&candidate).is_ok_and(|m| m.is_file()) {
            continue;
        }
        if same_file::is_same_file(path, &candidate).unwrap_or(false) {
            return Err(Problem::new(
                path,
                format!(
                    "This is the very same file as {} (which is already in the library, \
                     e.g. from a hard link or an interrupted move). Check that the copy in \
                     the library is intact before deleting this one.",
                    candidate.display()
                ),
            ));
        }
        return Ok(Some(candidate));
    }
    Ok(None)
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
///
/// We also check the adjacent days (`±1` day) for an identical copy, so photos
/// previously imported under UTC vs local date are still caught as duplicates.
fn deduplicate_against_library(
    decisions: &mut BTreeMap<PathBuf, Effect>,
    library: &Path,
    problems: &mut Vec<Problem>,
) {
    for (path, effect) in decisions {
        let Effect::Import { date } = *effect else {
            continue;
        };
        let name = path.file_name().unwrap_or_default();
        let target = date.date();
        let candidates = [
            (Some(target), true),
            (target.yesterday().ok(), false),
            (target.tomorrow().ok(), false),
        ];
        for (day, exact) in candidates {
            let Some(day) = day else { continue };
            match check_library_copy(path, library_path(library, day, name), exact) {
                Ok(Some(duplicate)) => {
                    *effect = duplicate;
                    break;
                }
                Ok(None) => {}
                Err(problem) => {
                    problems.push(problem);
                    break;
                }
            }
        }
    }
}

fn check_library_copy(
    path: &Path,
    existing: PathBuf,
    exact: bool,
) -> Result<Option<Effect>, Problem> {
    let Ok(metadata) = fs::symlink_metadata(&existing) else {
        return Ok(None);
    };
    if metadata.is_symlink() {
        return if exact {
            Err(Problem::new(
                path,
                format!(
                    "{} already exists in the library, but it's a symlink.",
                    existing.display()
                ),
            ))
        } else {
            Ok(None)
        };
    }
    if !metadata.is_file() {
        return if exact {
            Err(Problem::new(
                path,
                format!(
                    "{} already exists in the library, but it isn't identical to this file.",
                    existing.display()
                ),
            ))
        } else {
            Ok(None)
        };
    }
    if same_file::is_same_file(path, &existing).unwrap_or(false) {
        return Err(Problem::new(
            path,
            format!(
                "This is the very same file as {} (which is already in the library, \
                 e.g. from a hard link or an interrupted move). Check that the copy in \
                 the library is intact before deleting this one.",
                existing.display()
            ),
        ));
    }
    match same_contents(path, &existing) {
        Ok(true) => Ok(Some(Effect::Duplicated { better: existing })),
        Ok(false) if exact => Err(Problem::new(
            path,
            format!(
                "{} already exists in the library, but it isn't identical to this file.",
                existing.display()
            ),
        )),
        Ok(false) => Ok(None),
        Err(error) => Err(Problem::new(
            path,
            format!("Couldn't compare to {}: {error}", existing.display()),
        )),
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

/// Collect all regular files below `root` (following `root` itself if it's a
/// symlink, but reporting any symlinks or special files inside it as problems).
fn walk_files(root: &Path, problems: &mut Vec<Problem>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root)
        .follow_root_links(true)
        .sort_by_file_name()
    {
        match entry {
            Err(error) => {
                let path = strip_leading_dot(error.path().unwrap_or(root));
                problems.push(Problem::new(&path, format!("Couldn't read entry: {error}")));
            }
            Ok(entry) if entry.depth() == 0 => {}
            Ok(entry) => {
                let kind = entry.file_type();
                let path = strip_leading_dot(entry.path());
                if kind.is_dir() {
                    // WalkDir descends automatically.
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
    }
    files
}

fn strip_leading_dot(path: &Path) -> PathBuf {
    path.strip_prefix(".").unwrap_or(path).to_path_buf()
}

fn join(directory: &Path, name: impl AsRef<Path>) -> PathBuf {
    if directory.as_os_str().is_empty() || directory == Path::new(".") {
        name.as_ref().to_path_buf()
    } else {
        directory.join(name)
    }
}

fn relative_to<'a>(path: &'a Path, root: &Path) -> &'a Path {
    path.strip_prefix(root).unwrap_or(path)
}

/// A key for a path which is equal for paths some filesystems consider equal.
fn collision_key(path: &Path) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.to_string_lossy()
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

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
