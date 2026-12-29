"""
Media type specific behavior.

(I.e. more in-depth stuff we do which is different for photos and videos).
"""

from __future__ import annotations

from datetime import UTC, datetime, timedelta, timezone
from typing import TYPE_CHECKING, Any, BinaryIO, Protocol
import re
import struct

from attrs import frozen
from PIL import ExifTags, Image, UnidentifiedImageError

if TYPE_CHECKING:
    from pathlib import Path

#: The epoch used by the QuickTime / ISO base media file format.
_MP4_EPOCH = datetime(1904, 1, 1, tzinfo=UTC)

_EXIF_OFFSET = re.compile(r"^([+-])(\d{2}):(\d{2})$")


class UnreadableMedia(Exception):
    """
    We couldn't parse the given media file at all.
    """


class Media(Protocol):
    """
    A photo or video.
    """

    metadata_datetime: datetime | None

    @classmethod
    def from_path(cls, path: Path) -> Media:
        """
        Parse the media at the given path.
        """
        ...


@frozen
class Photo:
    """
    A photo.
    """

    metadata_datetime: datetime | None

    @classmethod
    def from_path(cls, path: Path):
        exif = _read_ifd(path, ExifTags.IFD.Exif)
        return cls(
            metadata_datetime=exif_datetime(
                exif.get(ExifTags.Base.DateTimeOriginal),
                offset=exif.get(ExifTags.Base.OffsetTimeOriginal),
            ),
        )


@frozen
class Video:
    """
    A video.
    """

    metadata_datetime: datetime | None

    @classmethod
    def from_path(cls, path: Path):
        with path.open("rb") as file:
            try:
                created = mp4_creation_time(file)
            except (struct.error, ValueError) as error:
                raise UnreadableMedia(f"{path}: {error}") from error
        return cls(metadata_datetime=created)


def gps_info(path: Path) -> dict[int, Any]:
    """
    The GPS EXIF tags for the image at the given path.
    """
    return _read_ifd(path, ExifTags.IFD.GPSInfo)


def _read_ifd(path: Path, ifd: ExifTags.IFD) -> dict[int, Any]:
    # N.B. Pillow reads sub-IFDs lazily (at least for TIFFs), so this needs to
    #      happen while the file is still open.
    try:
        with Image.open(path) as image:
            return dict(image.getexif().get_ifd(ifd))
    except (UnidentifiedImageError, OSError, SyntaxError, ValueError) as error:
        raise UnreadableMedia(f"{path}: {error}") from error


def exif_datetime(value: object, offset: object = None) -> datetime | None:
    """
    Parse an EXIF ``DateTime*`` value (plus its optional ``OffsetTime*``).

    EXIF datetimes look like ``2024:01:08 04:37:40``, which is *not* ISO 8601.
    When there's no offset, we treat the time as UTC (which is wrong by at most
    a day, a discrepancy we tolerate elsewhere).
    """
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.strptime(  # noqa: DTZ007
            value.strip("\x00 "),
            "%Y:%m:%d %H:%M:%S",
        )
    except ValueError:
        return None

    tz = UTC
    if isinstance(offset, str):
        match = _EXIF_OFFSET.match(offset.strip("\x00 "))
        if match is not None:
            sign, hours, minutes = match.groups()
            delta = timedelta(hours=int(hours), minutes=int(minutes))
            tz = timezone(-delta if sign == "-" else delta)
    return parsed.replace(tzinfo=tz)


def mp4_creation_time(file: BinaryIO) -> datetime | None:
    """
    Read the creation time out of an MP4 / QuickTime file's ``mvhd`` box.

    Returns None if there isn't one (or it's unset, i.e. 0).
    """
    file.seek(0, 2)
    end = file.tell()
    moov = _find_box(file, b"moov", start=0, end=end)
    if moov is None:
        return None
    mvhd = _find_box(file, b"mvhd", start=moov[0], end=moov[1])
    if mvhd is None:
        return None

    file.seek(mvhd[0])
    version = file.read(4)[0]
    if version == 1:
        (seconds,) = struct.unpack(">Q", file.read(8))
    else:
        (seconds,) = struct.unpack(">I", file.read(4))
    if seconds == 0:
        return None
    return _MP4_EPOCH + timedelta(seconds=seconds)


def _find_box(
    file: BinaryIO,
    kind: bytes,
    start: int,
    end: int,
) -> tuple[int, int] | None:
    """
    Find the payload (start, end) offsets of the first box of the given kind.
    """
    offset = start
    while offset + 8 <= end:
        file.seek(offset)
        size, found = struct.unpack(">I4s", file.read(8))
        header = 8
        if size == 1:
            (size,) = struct.unpack(">Q", file.read(8))
            header = 16
        elif size == 0:
            size = end - offset
        if size < header or offset + size > end:
            raise ValueError(f"Malformed {found!r} box at offset {offset}")
        if found == kind:
            return offset + header, offset + size
        offset += size
    return None
