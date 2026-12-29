"""
The ``photography import`` command, run as a black box.
"""

from __future__ import annotations

from datetime import datetime, timedelta
from pathlib import Path
import os
import shutil
import tempfile

from conftest import tree
from media import UTC
import media
import pytest

PXL = "PXL_20240101_123456789"


def test_imports_photo_by_filename_date(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{PXL}.jpg": before[f"{PXL}.jpg"]},
        "quarantine": {},
    }


def test_imports_several(workspace):
    media.dng(workspace.new / "PXL_20250101_151542487.RAW-02.ORIGINAL.dng")
    media.jpeg(workspace.new / "PXL_20231231_235959999.jpg")
    media.mp4(workspace.new / "PXL_20240115_101010101.mp4")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {
            "2023/12/31/PXL_20231231_235959999.jpg": before[
                "PXL_20231231_235959999.jpg"
            ],
            "2024/01/15/PXL_20240115_101010101.mp4": before[
                "PXL_20240115_101010101.mp4"
            ],
            "2025/01/01/PXL_20250101_151542487.RAW-02.ORIGINAL.dng": before[
                "PXL_20250101_151542487.RAW-02.ORIGINAL.dng"
            ],
        },
        "quarantine": {},
    }


def test_prints_each_move(workspace):
    media.jpeg(workspace.new / "PXL_20240102_000000000.jpg")
    media.jpeg(workspace.new / f"{PXL}.jpg")
    junk = media.junk(workspace.new / ".DS_Store")

    result = workspace.import_()

    assert result.stdout.splitlines() == [
        f"{junk} -> {workspace.quarantine / 'trash/.DS_Store'}",
        (
            f"{workspace.new / PXL}.jpg -> "
            f"{workspace.library / '2024/01/01' / PXL}.jpg"
        ),
        (
            f"{workspace.new / 'PXL_20240102_000000000.jpg'} -> "
            f"{workspace.library / '2024/01/02/PXL_20240102_000000000.jpg'}"
        ),
    ]


def test_uses_exif_date_when_filename_has_none(workspace):
    media.jpeg(
        workspace.new / "DSC_0001.JPG",
        taken=datetime(2023, 5, 6, 10, 0),  # noqa: DTZ001
        mtime=media.recently(),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2023/05/06/DSC_0001.JPG": before["DSC_0001.JPG"]},
        "quarantine": {},
    }


def test_uses_exif_date_with_unknown_filename_scheme(workspace):
    media.jpeg(
        workspace.new / "IMG_1234.JPG",
        taken="2019:07:08 09:10:11",
        mtime=media.recently(),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2019/07/08/IMG_1234.JPG": before["IMG_1234.JPG"]},
        "quarantine": {},
    }


def test_exif_date_on_dng(workspace):
    media.dng(
        workspace.new / "DSC_0001.DNG",
        taken="2019:07:08 09:10:11",
        mtime=media.recently(),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2019/07/08/DSC_0001.DNG": before["DSC_0001.DNG"]},
        "quarantine": {},
    }


def test_exif_offset_is_respected(workspace):
    """
    10pm at UTC-5 is the next day in UTC, which is when the mtime says.

    They agree, and we prefer the (local) metadata date to file the photo.
    """
    media.jpeg(
        workspace.new / "DSC_0002.jpg",
        taken="2023:05:06 22:00:00",
        offset="-05:00",
        mtime=datetime(2023, 5, 7, 3, 0, tzinfo=UTC),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2023/05/06/DSC_0002.jpg": before["DSC_0002.jpg"]},
        "quarantine": {},
    }


@pytest.mark.parametrize(
    "taken",
    ["0000:00:00 00:00:00", "", "    :  :     :  :  ", "1970:01:01 00:00:00"],
)
def test_bogus_exif_dates_are_ignored(workspace, taken):
    media.jpeg(
        workspace.new / "DSC_0003.jpg",
        taken=taken,
        mtime=media.recently(),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {"keep/DSC_0003.jpg": before["DSC_0003.jpg"]},
    }


def test_exif_date_in_the_future_is_ignored(workspace):
    future = datetime.now(UTC) + timedelta(days=400)
    media.jpeg(
        workspace.new / "DSC_0003.jpg",
        taken=future.replace(tzinfo=None),
        mtime=media.recently(),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {"keep/DSC_0003.jpg": before["DSC_0003.jpg"]},
    }


@pytest.mark.parametrize("version", [0, 1])
def test_uses_video_creation_time(workspace, version):
    media.mp4(
        workspace.new / "clip.MOV",
        created=datetime(2022, 8, 9, 10, 11, 12, tzinfo=UTC),
        version=version,
        mtime=media.recently(),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2022/08/09/clip.MOV": before["clip.MOV"]},
        "quarantine": {},
    }


def test_video_without_creation_time_is_quarantined(workspace):
    media.mp4(workspace.new / "clip.mp4", mtime=media.recently())
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {"keep/clip.mp4": before["clip.mp4"]},
    }


def test_old_mtime_is_trusted(workspace):
    media.jpeg(
        workspace.new / "DSC_image.JPG",
        mtime=datetime(2024, 1, 2, 12, 0, tzinfo=UTC),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2024/01/02/DSC_image.JPG": before["DSC_image.JPG"]},
        "quarantine": {},
    }


@pytest.mark.parametrize(
    "mtime",
    [
        pytest.param(media.recently(), id="recent"),
        pytest.param(datetime.now(UTC) - timedelta(days=2), id="2-days-ago"),
        pytest.param(datetime.now(UTC) + timedelta(days=3650), id="future"),
        pytest.param(datetime(1980, 1, 1, tzinfo=UTC), id="ancient"),
    ],
)
def test_untrustworthy_mtimes_are_ignored(workspace, mtime):
    media.jpeg(workspace.new / "DSC_image.JPG", mtime=mtime)
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {"keep/DSC_image.JPG": before["DSC_image.JPG"]},
    }


def test_conflicting_dates_are_quarantined(workspace):
    media.jpeg(
        workspace.new / "PXL_20240301_120000000.jpg",
        taken="2024:01:01 12:00:00",
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {
            "keep/PXL_20240301_120000000.jpg": before[
                "PXL_20240301_120000000.jpg"
            ],
        },
    }


def test_filename_date_is_trusted_when_earliest(workspace):
    media.jpeg(
        workspace.new / "PXL_20240101_120000000.jpg",
        taken="2024:03:01 12:00:00",
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {
            "2024/01/01/PXL_20240101_120000000.jpg": before[
                "PXL_20240101_120000000.jpg"
            ],
        },
        "quarantine": {},
    }


def test_nearby_dates_use_the_earliest(workspace):
    media.jpeg(
        workspace.new / "DSC_0004.jpg",
        taken="2024:01:02 01:00:00",
        mtime=datetime(2024, 1, 1, 23, 0, tzinfo=UTC),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2024/01/01/DSC_0004.jpg": before["DSC_0004.jpg"]},
        "quarantine": {},
    }


def test_android_style_filename_dates(workspace):
    media.jpeg(workspace.new / "IMG-20230405-WA0001.jpg")
    media.mp4(workspace.new / "VID_20230406_101010.mp4")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {
            "2023/04/05/IMG-20230405-WA0001.jpg": before[
                "IMG-20230405-WA0001.jpg"
            ],
            "2023/04/06/VID_20230406_101010.mp4": before[
                "VID_20230406_101010.mp4"
            ],
        },
        "quarantine": {},
    }


def test_invalid_filename_date_is_quarantined(workspace):
    media.jpeg(workspace.new / "PXL_20231301_151542487.jpg")  # month 13
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {
            "keep/PXL_20231301_151542487.jpg": before[
                "PXL_20231301_151542487.jpg"
            ],
        },
    }


def test_numeric_and_uuid_names_are_quarantined(workspace):
    uuid = "550e8400-e29b-41d4-a716-446655440000"
    media.jpeg(workspace.new / "12345678.jpg", taken="2024:01:01 12:00:00")
    media.jpeg(workspace.new / f"{uuid}.jpg", taken="2024:01:01 12:00:00")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {
            "keep/12345678.jpg": before["12345678.jpg"],
            f"keep/{uuid}.jpg": before[f"{uuid}.jpg"],
        },
    }


def test_dotfiles(workspace):
    media.junk(workspace.new / ".DS_Store")
    media.junk(workspace.new / "sub" / ".DS_Store")
    media.jpeg(workspace.new / ".hidden.jpg")
    media.junk(workspace.new / "sub" / "..weird")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {"sub/": None},
        "library": {},
        "quarantine": {
            "trash/.DS_Store": before[".DS_Store"],
            "trash/sub/.DS_Store": before["sub/.DS_Store"],
            "confirm/trash/hidden.jpg": before[".hidden.jpg"],
            "confirm/trash/sub/weird": before["sub/..weird"],
        },
    }


def test_hidden_directories(workspace):
    """
    E.g. Android's ``DCIM/.thumbnails``.
    """
    media.jpeg(workspace.new / "DCIM" / ".thumbnails" / f"{PXL}.jpg")
    media.junk(workspace.new / "DCIM" / ".thumbnails" / ".DS_Store")
    media.jpeg(workspace.new / ".hidden" / "deeper" / "1234.jpg")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {"DCIM/.thumbnails/": None, ".hidden/deeper/": None},
        "library": {},
        "quarantine": {
            f"confirm/trash/DCIM/thumbnails/{PXL}.jpg": before[
                f"DCIM/.thumbnails/{PXL}.jpg"
            ],
            "confirm/trash/hidden/deeper/1234.jpg": before[
                ".hidden/deeper/1234.jpg"
            ],
            "trash/DCIM/.thumbnails/.DS_Store": before[
                "DCIM/.thumbnails/.DS_Store"
            ],
        },
    }


def test_tilde_copies_are_trashed(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.jpeg(workspace.new / f"{PXL}~2.jpg")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{PXL}.jpg": before[f"{PXL}.jpg"]},
        "quarantine": {f"trash/{PXL}~2.jpg": before[f"{PXL}~2.jpg"]},
    }


def test_tilde_copy_of_a_raw_cover(workspace):
    cover = f"{PXL}.RAW-01.MP.COVER~2.jpg"
    original = f"{PXL}.RAW-02.ORIGINAL.dng"
    media.jpeg(workspace.new / cover)
    media.dng(workspace.new / original)
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{original}": before[original]},
        "quarantine": {f"trash/{cover}": before[cover]},
    }


def test_lonely_tilde_copy_refuses_to_import_anything(workspace):
    media.jpeg(workspace.new / f"{PXL}~2.jpg")
    media.jpeg(workspace.new / "PXL_20240102_000000000.jpg")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert f"{PXL}~2.jpg" in result.stderr
    assert workspace.state() == before


def test_raw_is_preferred_over_its_jpeg(workspace):
    cover = f"{PXL}.RAW-01.MP.COVER.jpg"
    original = f"{PXL}.RAW-02.ORIGINAL.dng"
    media.jpeg(workspace.new / cover, gps=(40.7, -74.0))
    media.dng(workspace.new / original, gps=(40.7, -74.0))
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{original}": before[original]},
        "quarantine": {f"trash/{cover}": before[cover]},
    }


def test_raw_is_preferred_over_its_jpeg_uppercase(workspace):
    media.jpeg(workspace.new / f"{PXL}.JPG")
    media.dng(workspace.new / f"{PXL}.DNG")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{PXL}.DNG": before[f"{PXL}.DNG"]},
        "quarantine": {f"trash/{PXL}.JPG": before[f"{PXL}.JPG"]},
    }


def test_raw_lookup_is_by_exact_stem(workspace):
    """
    DSC_1.jpg has no RAW, even though DSC_10.dng exists.
    """
    taken = "2024:01:01 12:00:00"
    media.jpeg(workspace.new / "DSC_1.jpg", taken=taken)
    media.dng(workspace.new / "DSC_10.dng", taken=taken)
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {
            "2024/01/01/DSC_1.jpg": before["DSC_1.jpg"],
            "2024/01/01/DSC_10.dng": before["DSC_10.dng"],
        },
        "quarantine": {},
    }


def test_raw_missing_gps_data_is_quarantined_with_its_jpeg(workspace):
    cover = f"{PXL}.RAW-01.MP.COVER.jpg"
    original = f"{PXL}.RAW-02.ORIGINAL.dng"
    media.jpeg(workspace.new / cover, gps=(40.7, -74.0))
    media.dng(workspace.new / original)
    before = tree(workspace.new)

    workspace.import_()

    pair = f"confirm/keep/exif-pairs/{PXL}"
    assert workspace.state() == {
        "new": {},
        "library": {},
        "quarantine": {
            f"{pair}/{cover}": before[cover],
            f"{pair}/{original}": before[original],
        },
    }


def test_raw_missing_only_gps_direction_is_fine(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg", gps=(1, 2), gps_direction=True)
    media.dng(workspace.new / f"{PXL}.dng", gps=(1, 2))
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{PXL}.dng": before[f"{PXL}.dng"]},
        "quarantine": {f"trash/{PXL}.jpg": before[f"{PXL}.jpg"]},
    }


def test_multiple_raws_for_one_jpeg_refuses(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.dng(workspace.new / f"{PXL}.dng")
    media.dng(workspace.new / f"{PXL}.RAW-02.ORIGINAL.dng")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert f"{PXL}.jpg" in result.stderr
    assert workspace.state() == before


def test_long_exposure_cover_is_trashed(workspace):
    cover = f"{PXL}.LONG_EXPOSURE-01.COVER.jpg"
    original = f"{PXL}.LONG_EXPOSURE-02.ORIGINAL.jpg"
    media.jpeg(workspace.new / cover)
    media.jpeg(workspace.new / original)
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{original}": before[original]},
        "quarantine": {f"trash/{cover}": before[cover]},
    }


def test_chains_of_duplicates(workspace):
    names = [f"{PXL}.DNG", f"{PXL}.JPG", f"{PXL}~2.JPG", f"{PXL}~3.JPG"]
    media.dng(workspace.new / names[0])
    for name in names[1:]:
        media.jpeg(workspace.new / name)
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{names[0]}": before[names[0]]},
        "quarantine": {f"trash/{name}": before[name] for name in names[1:]},
    }


@pytest.mark.parametrize("name", ["notes.txt", "PXL_20240101_000000000.heic"])
def test_unknown_file_types_refuse(workspace, name):
    media.junk(workspace.new / name)
    media.jpeg(workspace.new / f"{PXL}.jpg")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert name in result.stderr
    assert workspace.state() == before


@pytest.mark.parametrize("suffix", [".jpg", ".dng", ".mp4"])
def test_corrupt_files_refuse(workspace, suffix):
    media.junk(workspace.new / f"PXL_20240101_000000000{suffix}")
    media.jpeg(workspace.new / f"{PXL}.jpg")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert f"PXL_20240101_000000000{suffix}" in result.stderr
    assert workspace.state() == before


def test_already_imported_identical_files_are_trashed(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.jpeg(workspace.new / f"{PXL}~2.jpg")
    existing = workspace.library / f"2024/01/01/{PXL}.jpg"
    existing.parent.mkdir(parents=True)
    shutil.copy(workspace.new / f"{PXL}.jpg", existing)
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{PXL}.jpg": before[f"{PXL}.jpg"]},
        "quarantine": {
            f"trash/{PXL}.jpg": before[f"{PXL}.jpg"],
            f"trash/{PXL}~2.jpg": before[f"{PXL}~2.jpg"],
        },
    }


def test_already_imported_different_files_refuse(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.jpeg(workspace.library / f"2024/01/01/{PXL}.jpg")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert f"{PXL}.jpg" in result.stderr
    assert workspace.state() == before


def test_colliding_destinations_refuse(workspace):
    media.jpeg(workspace.new / "a" / f"{PXL}.jpg")
    media.jpeg(workspace.new / "b" / f"{PXL}.jpg")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert f"{PXL}.jpg" in result.stderr
    assert workspace.state() == before


def test_subdirectories(workspace):
    media.jpeg(workspace.new / "DCIM" / "Camera" / f"{PXL}.jpg")
    media.junk(workspace.new / "DCIM" / ".DS_Store")
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {"DCIM/Camera/": None},
        "library": {
            f"2024/01/01/{PXL}.jpg": before[f"DCIM/Camera/{PXL}.jpg"],
        },
        "quarantine": {"trash/DCIM/.DS_Store": before["DCIM/.DS_Store"]},
    }


def test_dry_run_moves_nothing(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.jpeg(workspace.new / f"{PXL}~2.jpg")
    media.jpeg(workspace.new / "DSC_0001.jpg", mtime=media.recently())
    media.junk(workspace.new / ".DS_Store")
    before = workspace.state()

    dry = workspace.import_("--dry-run")
    assert workspace.state() == before

    real = workspace.import_()
    assert workspace.state() != before
    assert dry.stdout == real.stdout
    assert len(dry.stdout.splitlines()) == 4


def test_quarantine_must_not_already_exist(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    workspace.quarantine.mkdir()
    before = workspace.state()

    workspace.import_(succeed=False)

    assert workspace.state() == before


def test_library_must_exist(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    workspace.library.rmdir()
    before = workspace.state()

    workspace.import_(succeed=False)

    assert workspace.state() == before
    assert not workspace.library.exists()


def test_library_inside_new_media_refuses(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    library = workspace.new / "library"
    library.mkdir()
    before = workspace.state()

    workspace.run(
        "import",
        "-Q",
        workspace.quarantine,
        workspace.new,
        library,
        succeed=False,
    )

    assert workspace.state() == before


def test_nothing_to_import(workspace):
    workspace.import_()
    assert workspace.state() == {"new": {}, "library": {}, "quarantine": {}}


def test_mtimes_are_preserved(workspace):
    when = datetime(2024, 1, 1, 20, 9, 10, tzinfo=UTC)
    media.jpeg(workspace.new / f"{PXL}.jpg", mtime=when)

    workspace.import_()

    imported = workspace.library / f"2024/01/01/{PXL}.jpg"
    assert imported.stat().st_mtime == when.timestamp()


def _other_filesystem(than: Path) -> Path | None:
    candidates = [os.environ.get("PHOTOGRAPHY_TEST_OTHER_FS"), "/dev/shm"]
    for candidate in candidates:
        if not candidate or not Path(candidate).is_dir():
            continue
        if Path(candidate).stat().st_dev != than.stat().st_dev:
            return Path(candidate)
    return None


def test_imports_across_filesystems(workspace):
    other = _other_filesystem(than=workspace.root)
    if other is None:
        pytest.skip(
            "No other filesystem available. "
            "Set PHOTOGRAPHY_TEST_OTHER_FS to a directory on one.",
        )

    with tempfile.TemporaryDirectory(dir=other) as directory:
        workspace.new.rmdir()
        workspace.new.symlink_to(directory)

        when = datetime(2024, 1, 1, 20, 9, 10, tzinfo=UTC)
        media.jpeg(workspace.new / f"{PXL}.jpg", mtime=when)
        media.junk(workspace.new / "sub" / ".DS_Store")
        before = tree(workspace.new)

        workspace.import_()

        assert (tree(Path(directory)), tree(workspace.library)) == (
            {"sub/": None},
            {f"2024/01/01/{PXL}.jpg": before[f"{PXL}.jpg"]},
        )
        assert tree(workspace.quarantine) == {
            "trash/sub/.DS_Store": before["sub/.DS_Store"],
        }
        imported = workspace.library / f"2024/01/01/{PXL}.jpg"
        assert imported.stat().st_mtime == when.timestamp()


def test_help(workspace):
    result = workspace.run("import", "--help")
    assert "--dry-run" in result.stdout


def test_symlinks_in_new_media_refuse(workspace):
    elsewhere = media.jpeg(workspace.root / "elsewhere" / f"{PXL}.jpg")
    (workspace.new / f"{PXL}.jpg").symlink_to(elsewhere)
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert "symlink" in result.stderr
    assert workspace.state() == before


def test_symlink_in_library_refuses(workspace):
    """
    The real file mustn't be trashed as a "duplicate" of a link to itself.
    """
    source = media.jpeg(workspace.new / f"{PXL}.jpg")
    link = workspace.library / f"2024/01/01/{PXL}.jpg"
    link.parent.mkdir(parents=True)
    link.symlink_to(source)
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert "symlink" in result.stderr
    assert workspace.state() == before


def test_hard_link_in_library_refuses(workspace):
    source = media.jpeg(workspace.new / f"{PXL}.jpg")
    link = workspace.library / f"2024/01/01/{PXL}.jpg"
    link.parent.mkdir(parents=True)
    os.link(source, link)
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert "same file" in result.stderr
    assert workspace.state() == before


def test_destinations_differing_only_by_case_refuse(workspace):
    media.jpeg(workspace.new / "a" / f"{PXL}.jpg")
    media.jpeg(workspace.new / "b" / f"{PXL}.JPG")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert f"{PXL}.JPG" in result.stderr
    assert workspace.state() == before


def test_leftover_partial_copies_refuse(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.junk(workspace.library / f"2024/01/01/.{PXL}.jpg.partial")
    before = workspace.state()

    result = workspace.import_(succeed=False)

    assert "partial" in result.stderr
    assert workspace.state() == before


def test_non_ascii_exif_offset(workspace):
    media.jpeg(
        workspace.new / "DSC_0001.jpg",
        taken="2023:05:06 10:00:00",
        offset=b"\xff:00",
        mtime=media.recently(),
    )
    before = tree(workspace.new)

    workspace.import_()

    assert workspace.state() == {
        "new": {},
        "library": {"2023/05/06/DSC_0001.jpg": before["DSC_0001.jpg"]},
        "quarantine": {},
    }


def test_failing_midway_loses_nothing(workspace):
    media.jpeg(workspace.new / "PXL_20230101_000000000.jpg")
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.jpeg(workspace.new / "PXL_20250101_000000000.jpg")
    # The 2024 file can't be moved, as its year directory can't be created.
    year = media.junk(workspace.library / "2024").read_bytes()
    before = tree(workspace.new)

    result = workspace.import_(succeed=False)

    assert workspace.state() == {
        "new": {
            f"{PXL}.jpg": before[f"{PXL}.jpg"],
            "PXL_20250101_000000000.jpg": before["PXL_20250101_000000000.jpg"],
        },
        "library": {
            "2023/01/01/PXL_20230101_000000000.jpg": before[
                "PXL_20230101_000000000.jpg"
            ],
            "2024": year,
        },
        "quarantine": {},
    }
    assert len(result.stdout.splitlines()) == 1


def test_relative_paths(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    before = tree(workspace.new)

    result = workspace.run(
        "import",
        "-Q",
        Path("..") / "quarantine",
        ".",
        Path("..") / "library",
        cwd=workspace.new,
    )

    assert workspace.state() == {
        "new": {},
        "library": {f"2024/01/01/{PXL}.jpg": before[f"{PXL}.jpg"]},
        "quarantine": {},
    }
    destination = Path("..") / "library" / "2024" / "01" / "01" / f"{PXL}.jpg"
    assert result.stdout == f"{PXL}.jpg -> {destination}\n"


def test_new_media_inside_library_refuses(workspace):
    new = workspace.library / "incoming"
    media.jpeg(new / f"{PXL}.jpg")
    before = workspace.state()

    workspace.run(
        "import",
        "-Q",
        workspace.quarantine,
        new,
        workspace.library,
        succeed=False,
    )

    assert workspace.state() == before
