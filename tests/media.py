"""
Helpers for creating (tiny, but real) media files to test with.

These deliberately don't depend on the implementation of ``photography``, so
that the test suite can serve as a specification for any implementation.
"""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
from typing import TYPE_CHECKING
from uuid import uuid4
import os
import struct

if TYPE_CHECKING:
    from pathlib import Path

UTC = timezone.utc

#: TIFF field types
BYTE, ASCII, SHORT, LONG, RATIONAL = 1, 2, 3, 4, 5

#: A while ago, so mtimes are trusted by default when we set them.
OLD = datetime(2020, 2, 2, 12, tzinfo=UTC)

_MP4_EPOCH = datetime(1904, 1, 1, tzinfo=UTC)

#: A complete 1x1 (purple) baseline JPEG, without any EXIF data.
_JPEG = bytes.fromhex(
    """
    ffd8ffe000104a46494600010100000100010000ffdb004300100b0c0e0c0a100e0d0e12
    11101318281a181616183123251d283a333d3c3933383740485c4e404457453738506d51
    575f626768673e4d71797064785c656763ffdb0043011112121815182f1a1a2f63423842
    636363636363636363636363636363636363636363636363636363636363636363636363
    6363636363636363636363636363ffc00011080001000103012200021101031101ffc400
    1500010100000000000000000000000000000006ffc40014100100000000000000000000
    000000000000ffc40014010100000000000000000000000000000005ffc4001411010000
    0000000000000000000000000000ffda000c03010002110311003f009900a197ffd9
    """,
)
#: Where in it to put an EXIF segment (just after the JFIF APP0 segment).
_JPEG_EXIF_AT = 2 + 2 + 0x10


def _encode(kind: int, value) -> tuple[int, bytes]:
    match kind:
        case 1:
            data = bytes(value)
            return len(data), data
        case 2:
            raw = value if isinstance(value, bytes) else value.encode("ascii")
            data = raw + b"\x00"
            return len(data), data
        case 3:
            return len(value), struct.pack(f"<{len(value)}H", *value)
        case 4:
            return len(value), struct.pack(f"<{len(value)}I", *value)
        case 5:
            flat = [part for pair in value for part in pair]
            return len(value), struct.pack(f"<{len(flat)}I", *flat)
    raise ValueError(kind)


def _ifd(entries: dict[int, tuple[int, object]], offset: int) -> bytes:
    """
    Serialize an IFD (and its out-of-line data) which will live at offset.
    """
    entries = dict(sorted(entries.items()))
    header_size = 2 + 12 * len(entries) + 4
    data_offset = offset + header_size
    header = struct.pack("<H", len(entries))
    data = b""
    for tag, (kind, value) in entries.items():
        count, encoded = _encode(kind, value)
        if len(encoded) <= 4:
            header += struct.pack("<HHI", tag, kind, count)
            header += encoded.ljust(4, b"\x00")
        else:
            header += struct.pack(
                "<HHII",
                tag,
                kind,
                count,
                data_offset + len(data),
            )
            data += encoded
            if len(data) % 2:
                data += b"\x00"
    return header + struct.pack("<I", 0) + data


def tiff(
    ifd0: dict[int, tuple[int, object]],
    exif: dict[int, tuple[int, object]],
    gps: dict[int, tuple[int, object]],
    pixel_data: bytes = b"",
) -> bytes:
    """
    A little-endian TIFF with an EXIF and GPS sub-IFD.

    If ``pixel_data`` is given, ``StripOffsets`` is set to point at it.
    """
    ifd0 = dict(ifd0)
    # Pointer values don't change any sizes, so lay things out with dummies.
    ifd0[0x8769] = (LONG, [0])
    if gps:
        ifd0[0x8825] = (LONG, [0])
    if pixel_data:
        ifd0[273] = (LONG, [0])

    exif_offset = 8 + len(_ifd(ifd0, 8))
    gps_offset = exif_offset + len(_ifd(exif, exif_offset))
    pixel_offset = gps_offset + (len(_ifd(gps, gps_offset)) if gps else 0)

    ifd0[0x8769] = (LONG, [exif_offset])
    if gps:
        ifd0[0x8825] = (LONG, [gps_offset])
    if pixel_data:
        ifd0[273] = (LONG, [pixel_offset])

    result = b"II*\x00" + struct.pack("<I", 8) + _ifd(ifd0, 8)
    result += _ifd(exif, exif_offset)
    if gps:
        result += _ifd(gps, gps_offset)
    return result + pixel_data


def _exif_entries(
    taken: datetime | str | None,
    offset: str | bytes | None,
) -> dict[int, tuple[int, object]]:
    exif: dict[int, tuple[int, object]] = {}
    if isinstance(taken, datetime):
        taken = taken.strftime("%Y:%m:%d %H:%M:%S")
    if taken is not None:
        exif[0x9003] = (ASCII, taken)  # DateTimeOriginal
    if offset is not None:
        exif[0x9011] = (ASCII, offset)  # OffsetTimeOriginal
    return exif


def _gps_entries(
    gps: tuple[float, float] | None,
    direction: bool,
) -> dict[int, tuple[int, object]]:
    if gps is None:
        return {}

    def dms(degrees: float):
        whole = int(abs(degrees))
        minutes = (abs(degrees) - whole) * 60
        return [(whole, 1), (int(minutes * 1000), 1000), (0, 1)]

    latitude, longitude = gps
    entries: dict[int, tuple[int, object]] = {
        1: (ASCII, "N" if latitude >= 0 else "S"),
        2: (RATIONAL, dms(latitude)),
        3: (ASCII, "E" if longitude >= 0 else "W"),
        4: (RATIONAL, dms(longitude)),
    }
    if direction:
        entries[16] = (ASCII, "T")
        entries[17] = (RATIONAL, [(90, 1)])
    return entries


def _set_mtime(path: Path, mtime: datetime | None) -> Path:
    if mtime is not None:
        timestamp = mtime.timestamp()
        os.utime(path, (timestamp, timestamp))
    return path


def _description() -> tuple[int, tuple[int, object]]:
    # Make every file we create unique
    return 270, (ASCII, f"photography test file {uuid4()}")


def jpeg(
    path: Path,
    taken: datetime | str | None = None,
    offset: str | bytes | None = None,
    gps: tuple[float, float] | None = None,
    gps_direction: bool = False,
    mtime: datetime | None = None,
) -> Path:
    """
    Write a tiny JPEG, optionally with EXIF data.
    """
    tag, description = _description()
    exif = tiff(
        ifd0={tag: description},
        exif=_exif_entries(taken=taken, offset=offset),
        gps=_gps_entries(gps, direction=gps_direction),
    )
    segment = b"Exif\x00\x00" + exif
    app1 = b"\xff\xe1" + struct.pack(">H", len(segment) + 2) + segment
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(_JPEG[:_JPEG_EXIF_AT] + app1 + _JPEG[_JPEG_EXIF_AT:])
    return _set_mtime(path, mtime)


def dng(
    path: Path,
    taken: datetime | str | None = None,
    offset: str | bytes | None = None,
    gps: tuple[float, float] | None = None,
    gps_direction: bool = False,
    mtime: datetime | None = None,
) -> Path:
    """
    Write a tiny (1x1, uncompressed, grayscale) DNG.
    """
    tag, description = _description()
    ifd0 = {
        tag: description,
        254: (LONG, [0]),  # NewSubfileType
        256: (SHORT, [1]),  # ImageWidth
        257: (SHORT, [1]),  # ImageLength
        258: (SHORT, [8]),  # BitsPerSample
        259: (SHORT, [1]),  # Compression: none
        262: (SHORT, [1]),  # PhotometricInterpretation: BlackIsZero
        277: (SHORT, [1]),  # SamplesPerPixel
        278: (SHORT, [1]),  # RowsPerStrip
        279: (LONG, [1]),  # StripByteCounts
        50706: (BYTE, [1, 4, 0, 0]),  # DNGVersion
    }
    data = tiff(
        ifd0=ifd0,
        exif=_exif_entries(taken=taken, offset=offset),
        gps=_gps_entries(gps, direction=gps_direction),
        pixel_data=b"\x80",
    )
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return _set_mtime(path, mtime)


def _box(kind: bytes, payload: bytes) -> bytes:
    return struct.pack(">I", 8 + len(payload)) + kind + payload


def mp4(
    path: Path,
    created: datetime | None = None,
    version: int = 0,
    mtime: datetime | None = None,
) -> Path:
    """
    Write a (minimal, track-less) MP4 with the given ``mvhd`` creation time.
    """
    seconds = (
        0 if created is None else int((created - _MP4_EPOCH).total_seconds())
    )
    if version == 1:
        times = struct.pack(">QQIQ", seconds, seconds, 1000, 0)
    else:
        times = struct.pack(">IIII", seconds, seconds, 1000, 0)
    matrix = struct.pack(">9I", 0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000)
    mvhd = (
        bytes([version, 0, 0, 0])
        + times
        + struct.pack(">IH", 0x10000, 0x100)  # rate, volume
        + bytes(10)  # reserved
        + matrix
        + bytes(24)  # pre_defined
        + struct.pack(">I", 2)  # next_track_ID
    )
    data = (
        _box(b"ftyp", b"isom" + struct.pack(">I", 0x200) + b"isomiso2mp41")
        + _box(b"free", str(uuid4()).encode())
        + _box(b"moov", _box(b"mvhd", mvhd))
    )
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return _set_mtime(path, mtime)


def junk(path: Path, mtime: datetime | None = None) -> Path:
    """
    Write a file with unique (non-media) contents.
    """
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"{path.name}: {uuid4()}\n")
    return _set_mtime(path, mtime)


def recently() -> datetime:
    """
    A time recent enough that it shouldn't be trusted as an mtime.
    """
    return datetime.now(UTC) - timedelta(hours=1)
