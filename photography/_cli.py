"""
A tool for managing photography libraries.

To Do:

  * Move modes:
    - interactive-confirm
    - symlink

  * Show more statistics at the end of a run
    - file size
    - number of JPG vs RAW
    - number of videos

  * Build a persistent perceptual hash (e.g. `imagehash`) database, and use it
    to find duplicates which don't have tell-tale names.
  * Write some manifest out on what files we moved where
    - as reversible as possible, so maybe with a command to undo

  * Signal which files are safe to delete from the phone

  * Handle other formats (HEIC, PNG, other RAW extensions, ...)

"""

from __future__ import annotations

from collections import Counter
from datetime import UTC, datetime, timedelta
from pathlib import Path
from time import strptime
from typing import TYPE_CHECKING, Any, ClassVar, Protocol
from uuid import UUID
import errno
import filecmp
import hashlib
import os
import shutil

from attrs import field, frozen
from PIL import ExifTags
from rpds import HashTrieMap
import rich_click as click

from photography._media import Photo, UnreadableMedia, Video, gps_info

if TYPE_CHECKING:
    from collections.abc import Callable, Iterable

    from photography._media import Media

DESKTOP = (
    Path(os.environ["XDG_DESKTOP_DIR"])
    if "XDG_DESKTOP_DIR" in os.environ
    else Path("~/Desktop").expanduser()
)
QUARANTINE = click.option(
    "--quarantine-into",
    "-Q",
    "quarantine",
    type=click.Path(path_type=Path),
    default=DESKTOP / "quarantined",
    help=(
        "The directory to move quarantined photos into. It should *not* exist."
    ),
)
DRY_RUN = click.option(
    "--dry-run",
    "-n",
    is_flag=True,
    default=False,
    help="Only show what would be moved where, without moving anything.",
)
NEW_MEDIA = click.argument(
    "new_media",
    type=click.Path(exists=True, file_okay=False, path_type=Path),
)
LIBRARY = click.argument(
    "library",
    type=click.Path(exists=True, file_okay=False, path_type=Path),
)

#: The earliest year we assume we'll ever see a photo from.
EARLIEST_YEAR = 1989

NOW = datetime.now(UTC)

#: File modification times newer than this long ago are assumed to be the
#: time some broken filesystem copied the file, rather than when it was taken.
MTIME_TRUST_WINDOW = timedelta(days=3)

#: How far apart the different dates we find for a file can be before we
#: consider them to disagree (and therefore need a human to look).
#:
#: We allow for 24 hours of difference because we're not always sure about
#: time zones, and somewhere has probably introduced naive datetimes.
DATE_TOLERANCE = timedelta(days=1)

JPEG_SUFFIXES = frozenset({".jpg", ".jpeg"})
RAW_SUFFIXES = frozenset({".dng"})  # TODO: other RAW extensions
VIDEO_SUFFIXES = frozenset({".mp4", ".mov"})

#: GPS tags which occasionally seem missing from RAWs, and I guess who cares.
IGNORED_MISSING_GPS_TAGS = frozenset(
    {
        ExifTags.GPS.GPSImgDirection,
        ExifTags.GPS.GPSImgDirectionRef,
        ExifTags.GPS.GPSVersionID,
    },
)


@frozen
class WTF(Exception):
    """
    Something seems off about a file we're dealing with.

    It seems wrong enough to refuse to proceed and come back and strengthen
    this script.
    """

    path: Path
    description: str

    def __str__(self) -> str:
        return f"{self.path}: {self.description}"


@click.group()
def main() -> None:
    """
    Manage photos and my photography library.
    """


@main.command()
@click.argument("jpeg", type=click.Path(exists=True, path_type=Path))
@click.pass_context
def raw(ctx: click.Context, jpeg: Path):
    """
    Try to find a RAW file from a given JPEG.

    Exits unsuccessfully if one isn't found, or if this isn't a JPEG.
    """
    try:
        raw = raw_for(jpeg, siblings=_list_directory)
    except WTF as error:
        click.echo(f"error: {error}", err=True)
        ctx.exit(1)
    if raw is None:
        click.echo(f"No RAW found for {jpeg}.", err=True)
        ctx.exit(1)
    click.echo(raw)


@main.command()
@DRY_RUN
@QUARANTINE
@NEW_MEDIA
@LIBRARY
@click.pass_context
def cull(
    ctx: click.Context,
    new_media: Path,
    library: Path,
    quarantine: Path,
    dry_run: bool,
):
    """
    Trash all new media which we know we want to delete.

    Nothing else is touched.
    """
    planned = _plan_or_exit(ctx, new_media, library, quarantine)
    _execute(
        [each for each in planned if each.effect.trashes],
        dry_run=dry_run,
    )


@main.command(name="import")
@DRY_RUN
@QUARANTINE
@NEW_MEDIA
@LIBRARY
@click.pass_context
def import_(
    ctx: click.Context,
    new_media: Path,
    library: Path,
    quarantine: Path,
    dry_run: bool,
) -> None:
    """
    Import the new photos/videos from the given directory into the library.

    Quarantine anything we're not sure about into the quarantine directory.

    Every file is examined before anything is moved, and if anything seems
    wrong, nothing is moved at all.
    """
    planned = _plan_or_exit(ctx, new_media, library, quarantine)
    _execute(planned, dry_run=dry_run)


def _plan_or_exit(
    ctx: click.Context,
    new_media: Path,
    library: Path,
    quarantine: Path,
) -> list[Planned]:
    if quarantine.exists():
        raise click.BadParameter(
            f"{quarantine} already exists!",
            param_hint="--quarantine-into",
        )
    if library.resolve().is_relative_to(new_media.resolve()):
        raise click.BadParameter(
            f"{library} is inside {new_media}!",
            param_hint="library",
        )

    planned, errors = plan(
        new_media=new_media,
        library=library,
        quarantine=quarantine,
    )
    if errors:
        for error in errors:
            click.echo(f"error: {error}", err=True)
        click.echo(
            f"Refusing to move anything, as {len(errors)} file(s) "
            "need attention.",
            err=True,
        )
        ctx.exit(1)
    return planned


def _execute(planned: Iterable[Planned], dry_run: bool) -> None:
    counts = Counter[str]()
    for each in planned:
        if not dry_run:
            move(each.source, each.destination)
        click.echo(f"{each.source} -> {each.destination}")
        counts[each.effect.kind] += 1

    summary = ", ".join(f"{n} {kind}" for kind, n in sorted(counts.items()))
    verb = "Would move" if dry_run else "Moved"
    click.echo(f"{verb} {counts.total()} file(s). {summary}".strip(), err=True)


def move(source: Path, to: Path) -> None:
    """
    Move a file, refusing to overwrite anything, even across filesystems.
    """
    to.parent.mkdir(parents=True, exist_ok=True)
    if to.exists() or to.is_symlink():
        raise FileExistsError(errno.EEXIST, "Refusing to overwrite", str(to))
    try:
        source.rename(to)
    except OSError as error:
        if error.errno != errno.EXDEV:
            raise
        _copy_then_delete(source=source, to=to)


def _copy_then_delete(source: Path, to: Path) -> None:
    """
    Move a file across filesystems, verifying the copy before deleting.
    """
    partial = to.with_name(f".{to.name}.partial")
    with source.open("rb") as src, partial.open("xb") as dst:
        try:
            expected = hashlib.blake2b()
            while chunk := src.read(1 << 20):
                expected.update(chunk)
                dst.write(chunk)
            dst.flush()
            os.fsync(dst.fileno())
            shutil.copystat(source, partial)

            with partial.open("rb") as copied:
                actual = hashlib.file_digest(copied, "blake2b")
            if actual.digest() != expected.digest():
                raise OSError(f"Copying {source} to {partial} corrupted it!")  # noqa: TRY301
            if to.exists() or to.is_symlink():
                raise FileExistsError(  # noqa: TRY301
                    errno.EEXIST,
                    "Refusing to overwrite",
                    str(to),
                )
            partial.rename(to)
        except BaseException:
            partial.unlink(missing_ok=True)
            raise
    source.unlink()


@frozen
class Planned:
    """
    A file we've decided what to do with.
    """

    source: Path
    effect: Effect
    destination: Path


def plan(
    new_media: Path,
    library: Path,
    quarantine: Path,
) -> tuple[list[Planned], list[WTF]]:
    """
    Decide what to do with every file in the new media directory.

    Nothing is moved -- this is always safe to run.

    Returns the planned moves (sorted by source path) along with any problems
    found, which should prevent the plan from being executed.
    """
    siblings = _caching(_list_directory)
    decisions: dict[Path, Effect] = {}
    errors: list[WTF] = []

    for directory, dirs, files in new_media.walk():
        dirs.sort()
        for file in sorted(files):
            path = directory / file
            try:
                decisions[path] = decide(
                    path=path,
                    siblings=siblings,
                    root=new_media,
                )
            except WTF as error:
                errors.append(error)

    # A RAW whose JPEG has data the RAW is missing goes along with the JPEG.
    for effect in list(decisions.values()):
        if isinstance(effect, RAWMissingData) and effect.raw in decisions:
            decisions[effect.raw] = effect

    # Things which are already in the library are duplicates (if identical).
    for path, effect in decisions.items():
        if not isinstance(effect, Import):
            continue
        existing = effect.will_move_to(
            source=path.relative_to(new_media),
            library=library,
            quarantine=quarantine,
        )
        if not existing.exists() and not existing.is_symlink():
            continue
        if existing.is_file() and filecmp.cmp(path, existing, shallow=False):
            decisions[path] = Duplicated(better=existing)
        else:
            errors.append(
                WTF(
                    path,
                    f"{existing} already exists in the library, but it isn't "
                    "identical to this file.",
                ),
            )

    # Make sure we never trash something unless we're keeping a better copy.
    for path, effect in decisions.items():
        if not isinstance(effect, Duplicated):
            continue
        seen = {path}
        better = effect.better
        while isinstance(next_effect := decisions.get(better), Duplicated):
            if better in seen:
                break
            seen.add(better)
            better = next_effect.better

        final = decisions.get(better)
        if better in seen:
            problem = "is part of a cycle of duplicates"
        elif final is None:
            if better.is_relative_to(library) and better.is_file():
                continue
            problem = "doesn't seem to be getting imported"
        elif final.trashes or isinstance(final, ConfirmTrash):
            problem = "is itself going to be trashed"
        else:
            continue
        errors.append(
            WTF(
                path,
                f"This looks like a duplicate of {better}, "
                f"but that {problem}.",
            ),
        )

    planned: list[Planned] = []
    destinations: dict[Path, Path] = {}
    for path, effect in sorted(decisions.items()):
        destination = effect.will_move_to(
            source=path.relative_to(new_media),
            library=library,
            quarantine=quarantine,
        )
        other = destinations.setdefault(destination, path)
        if other != path:
            errors.append(
                WTF(path, f"{other} would also be moved to {destination}."),
            )
        planned.append(
            Planned(source=path, effect=effect, destination=destination),
        )

    errors.sort(key=lambda error: str(error.path))
    return planned, errors


def decide(
    path: Path,
    siblings: Callable[[Path], list[Path]],
    root: Path,
) -> Effect:
    """
    Decide what we want to do with this file.

    It's likely a photo/movie (otherwise we'll say we want to ignore or delete
    it).

    Note that nothing should actually happen from running this function, it
    just decides what we *will* want to do with each file, so it should always
    be made safe to run this and have no side effects.

    Possible outcomes are:

        * `Import`: we know we want this
        * `Trash`: we know this is junk
        * `Duplicated`: this is a photo/video but it duplicates a more original
                        source file which we will import instead

        * `RAWMissingData`: we want this RAW file but it has less data than its
                            corresponding JPEG, so it will be quarantined to
                            decide how to combine the metadata
        * `ManualImport`: we think we want this but don't know where to put it,
                          so it will be quarantined for inspection
        * `ConfirmTrash`: we think we don't need this but are being cautious,
                          so it will be quarantined to confirm

    or we raise a `WTF` if something seems too odd to make a decision.
    """
    if path.name == ".DS_Store":
        return Trash()

    if path.name.startswith("."):
        return ConfirmTrash()

    # Things inside hidden directories (e.g. Android's DCIM/.thumbnails)
    if any(part.startswith(".") for part in path.relative_to(root).parts):
        return ConfirmTrash()

    suffix = path.suffix.lower()

    # Undocumented Pixel Camera behavior to make `~2.jpg` images occasionally.
    stem, _, tilde = path.stem.rpartition("~")
    if stem and tilde.isdigit():
        original = path.parent.joinpath(stem + path.suffix)
        if original.is_file():
            return Duplicated(better=original)

        # PXL_FOO.RAW-01.MP.COVER~2.jpg -> PXL_FOO.RAW-02.ORIGINAL.dng
        real_stem, raw_marker, _ = stem.rpartition(".RAW-")
        if raw_marker:
            raws = [
                each
                for each in siblings(path.parent)
                if each.name.startswith(f"{real_stem}.RAW-")
                and each.suffix.lower() in RAW_SUFFIXES
            ]
            if len(raws) == 1:
                return Duplicated(better=raws[0])

        raise WTF(
            path,
            f"{path.name} looks like a tilde-suffixed Google Camera "
            f"file, but {original} doesn't exist alongside it. "
            "Perhaps we should quarantine these files for manual "
            "inspection to decide if they should be imported as "
            "the best we've got, though it would be good to understand "
            "when it's possible for this to happen.",
        )

    # Similar for other Pixel processed files like long exposure which get
    # named like PXL_20240108_043740102.LONG_EXPOSURE-01.COVER.jpg
    original = path.parent / path.name.replace("01.COVER", "02.ORIGINAL")
    if original != path and original.is_file():
        return Duplicated(better=original)

    try:
        if suffix in VIDEO_SUFFIXES:
            media = Video.from_path(path)
        elif suffix in JPEG_SUFFIXES:
            raw_path = raw_for(path, siblings=siblings)
            if raw_path is not None:
                jpg_gps, raw_gps = gps_info(path), gps_info(raw_path)
                missing = (
                    jpg_gps.keys() - raw_gps.keys() - IGNORED_MISSING_GPS_TAGS
                )
                if missing:
                    return RAWMissingData(jpeg=path, raw=raw_path)
                return Duplicated(better=raw_path)
            media = Photo.from_path(path)
        elif suffix in RAW_SUFFIXES:
            media = Photo.from_path(path)
        else:
            raise WTF(path, f"We haven't yet handled {suffix!r} files.")
    except UnreadableMedia as error:
        raise WTF(path, f"Couldn't read this file: {error}")

    return Import.if_dates_match(path=path, media=media)


class Effect(Protocol):
    """
    An effect we can perform on a file path.

    We represent them explicitly in order to support dry-running, filtering
    which we perform, etc.
    """

    #: A short human-readable name for this kind of effect.
    kind: ClassVar[str]

    #: Whether this effect means we won't immediately import this photo/video.
    problematic: ClassVar[bool]

    #: Whether this effect puts the file in the trash (i.e. it's known junk).
    trashes: ClassVar[bool]

    def will_move_to(
        self,
        source: Path,
        library: Path,
        quarantine: Path,
    ) -> Path:
        """
        Where will this effect will move the source file to?

        The source path is relative to the new media directory.
        """
        ...


@frozen
class Trash:
    """
    A file which we will delete.

    It's known to be useless.
    """

    kind = "trash"
    problematic = True
    trashes = True

    def will_move_to(self, source: Path, library: Path, quarantine: Path):
        return quarantine / "trash" / source


@frozen
class Duplicated:
    """
    Something we'll delete because it's duplicated.

    But it's at least a photo/video file, so the planner double checks we
    really are keeping what it duplicates.
    """

    kind = "duplicate"
    problematic = True
    trashes = True

    #: The path to the better version of this image
    better: Path = field(repr=str)

    def will_move_to(self, source: Path, library: Path, quarantine: Path):
        # TODO: Check the photo is worse than the original before deleting?
        return quarantine / "trash" / source


@frozen
class ManualImport:
    """
    A file which we'll quarantine for manual importing.

    It seems likely to be a photo/video we want, but we can't figure out when
    it was taken, or it seems to have conflicting metadata.
    """

    kind = "manual"
    problematic = True
    trashes = False

    #: Discrepant data which caused us to say this needs manual inspection.
    #: Or, empty if the reason was *no* data.
    reason: HashTrieMap[str, Any] = field(default=HashTrieMap(), repr=dict)

    def will_move_to(self, source: Path, library: Path, quarantine: Path):
        return quarantine / "keep" / source


@frozen
class RAWMissingData:
    """
    A RAW + JPEG pair we want to import, but where the RAW is missing data.

    This means we have a RAW and a JPEG, where we want to import the RAW, but
    the JPEG has EXIF data which hasn't made it into the RAW.

    There's of course no information on why this happened unfortunately.

    Both files are quarantined together. The resolution should be to merge the
    EXIF data into the RAW.

    Perhaps in the future we'll automatically copy EXIF data.
    """

    kind = "raw-missing-data"
    problematic = True
    trashes = False

    jpeg: Path = field(repr=str)
    raw: Path = field(repr=str)

    def will_move_to(self, source: Path, library: Path, quarantine: Path):
        superstem, _, _ = source.name.partition(".")
        return quarantine.joinpath(
            "confirm/keep/exif-pairs",
            source.parent,
            superstem,
            source.name,
        )


@frozen
class ConfirmTrash:
    """
    A file which we will quarantine for verification.

    It seems likely to be deletable, but we'll let a human decide.
    """

    kind = "confirm-trash"
    problematic = True
    trashes = False

    def will_move_to(self, source: Path, library: Path, quarantine: Path):
        """
        Strip leading `.` (from all path segments) to make these easier to see.
        """
        return quarantine.joinpath(
            "confirm/trash",
            *(part.lstrip(".") or part for part in source.parts),
        )


def datetime_from(maybe_ymd: str, maybe_time_and_rest: str) -> datetime | None:
    """
    Parse a datetime out of the PXL_-style file format's date/time components.
    """
    maybe_time, _, _ = maybe_time_and_rest.partition(".")
    try:
        struct = strptime(f"{maybe_ymd}_{maybe_time}", "%Y%m%d_%H%M%S%f")
    except ValueError:
        try:
            struct = strptime(maybe_ymd, "%Y%m%d")
        except ValueError:
            return

    return _plausible(datetime(*struct[0:6], tzinfo=UTC))


def _plausible(
    when: datetime | None,
    latest: datetime = NOW,
) -> datetime | None:
    """
    The given datetime, if it's a plausible time for a photo to be taken.
    """
    if when is not None and when.year >= EARLIEST_YEAR and when <= latest:
        return when


@frozen
class Import:
    """
    A photo/video we'll import.

    It seems likely to be new to the library!
    """

    kind = "import"
    problematic = False
    trashes = False

    date: datetime

    @classmethod
    def if_dates_match(cls, path: Path, media: Media) -> Import | ManualImport:
        """
        Import if the file path, metadata and `mtime` dates match.

        Otherwise (or if all 3 seem wrong) manually import.
        """
        # if the mtime is in the past few days (or in the future), ignore it
        # as probably we have media whose mtime has been lost and set to when
        # we copied the files from whatever broken filesystem they came from
        from_mtime = _plausible(
            datetime.fromtimestamp(path.stat().st_mtime, tz=UTC),
            latest=NOW - MTIME_TRUST_WINDOW,
        )

        from_path = None
        match path.stem.replace("-", "_").split("_", 2):
            case ["PXL" | "IMG" | "VID", ymd, rest]:
                from_path = datetime_from(ymd, rest)
            case _ if path.stem[0].isdigit() or _is_uuid(path.stem):
                return ManualImport()
            case _:
                # Some naming scheme we don't (yet?) know how to parse, e.g.
                # DSC_1234.JPG, so rely on the other dates we've got.
                pass

        from_metadata = _plausible(media.metadata_datetime)

        # Sorting is stable, so on ties we prefer path, then metadata.
        candidates = [from_path, from_metadata, from_mtime]
        match sorted(each for each in candidates if each is not None):
            case []:
                return ManualImport()
            case [date]:
                return cls(date=date)
            case [earliest, *_, latest]:
                # Trust path dates a lot
                if earliest == from_path:
                    return cls(date=from_path)

                if latest - earliest > DATE_TOLERANCE:
                    return ManualImport(
                        reason=HashTrieMap(
                            mtime=from_mtime,
                            path=from_path,
                            metadata=from_metadata,
                        ),
                    )
                return cls(date=earliest)

    def will_move_to(self, source: Path, library: Path, quarantine: Path):
        return library / self.date.strftime("%Y/%m/%d") / source.name


def raw_for(path: Path, siblings: Callable[[Path], list[Path]]) -> Path | None:
    """
    Find the raw file for this (JPEG) image.

    So only call me with JPEGs.
    """
    if path.suffix.lower() not in JPEG_SUFFIXES:
        raise WTF(path, "We're looking for the RAW file for a non-JPEG!")

    superstem, _, _ = path.name.partition(".")
    match [
        each
        for each in siblings(path.parent)
        if each.name.partition(".")[0] == superstem
        and each.suffix.lower() in RAW_SUFFIXES
    ]:
        case []:
            return
        case [raw]:
            return raw
        case raws:
            raise WTF(
                path,
                "We seem to have more than one raw file for the same image! "
                f"Found: {', '.join(str(each) for each in sorted(raws))}",
            )


def _list_directory(directory: Path) -> list[Path]:
    return sorted(each for each in directory.iterdir() if each.is_file())


def _caching(
    fn: Callable[[Path], list[Path]],
) -> Callable[[Path], list[Path]]:
    cache: dict[Path, list[Path]] = {}

    def cached(path: Path) -> list[Path]:
        if path not in cache:
            cache[path] = fn(path)
        return cache[path]

    return cached


def _is_uuid(s: str) -> bool:
    try:
        UUID(s)
    except ValueError:
        return False
    return True
