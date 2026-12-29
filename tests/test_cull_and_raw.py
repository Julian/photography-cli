"""
The ``photography cull`` and ``photography raw`` commands, run as black boxes.
"""

from __future__ import annotations

from pathlib import Path

from conftest import tree
import media

PXL = "PXL_20240101_123456789"


def test_cull_only_trashes_known_junk(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.jpeg(workspace.new / f"{PXL}~2.jpg")
    media.jpeg(workspace.new / "DSC_0001.jpg", mtime=media.recently())
    media.jpeg(workspace.new / ".hidden.jpg")
    media.junk(workspace.new / "sub" / ".DS_Store")
    before = tree(workspace.new)

    result = workspace.cull()

    assert workspace.state() == {
        "new": {
            f"{PXL}.jpg": before[f"{PXL}.jpg"],
            "DSC_0001.jpg": before["DSC_0001.jpg"],
            ".hidden.jpg": before[".hidden.jpg"],
            "sub/": None,
        },
        "library": {},
        "quarantine": {
            f"trash/{PXL}~2.jpg": before[f"{PXL}~2.jpg"],
            "trash/sub/.DS_Store": before["sub/.DS_Store"],
        },
    }
    assert len(result.stdout.splitlines()) == 2


def test_cull_trashes_already_imported_files(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    workspace.import_()
    imported = workspace.library / f"2024/01/01/{PXL}.jpg"
    (workspace.new / f"{PXL}.jpg").write_bytes(imported.read_bytes())

    workspace.cull()

    assert tree(workspace.new) == {}
    assert tree(workspace.quarantine) == {
        f"trash/{PXL}.jpg": imported.read_bytes(),
    }


def test_cull_with_nothing_to_do_creates_nothing(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    before = workspace.state()

    workspace.cull()

    assert workspace.state() == before


def test_cull_dry_run(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.jpeg(workspace.new / f"{PXL}~2.jpg")
    before = workspace.state()

    result = workspace.cull("--dry-run")

    assert workspace.state() == before
    assert result.stdout.splitlines() == [
        (
            f"{workspace.new / PXL}~2.jpg -> "
            f"{workspace.quarantine / 'trash' / PXL}~2.jpg"
        ),
    ]


def test_cull_refuses_if_anything_is_confusing(workspace):
    media.junk(workspace.new / ".DS_Store")
    media.junk(workspace.new / "notes.txt")
    before = workspace.state()

    result = workspace.cull(succeed=False)

    assert "notes.txt" in result.stderr
    assert workspace.state() == before


def test_raw_finds_the_raw(workspace):
    jpeg = media.jpeg(workspace.new / f"{PXL}.RAW-01.MP.COVER.jpg")
    raw = media.dng(workspace.new / f"{PXL}.RAW-02.ORIGINAL.dng")

    result = workspace.run("raw", jpeg)

    assert result.stdout == f"{raw}\n"


def test_raw_uppercase(workspace):
    jpeg = media.jpeg(workspace.new / f"{PXL}.JPG")
    raw = media.dng(workspace.new / f"{PXL}.DNG")

    result = workspace.run("raw", jpeg)

    assert result.stdout == f"{raw}\n"


def test_raw_relative_path(workspace):
    media.jpeg(workspace.new / f"{PXL}.jpg")
    media.dng(workspace.new / f"{PXL}.dng")

    result = workspace.run("raw", f"new/{PXL}.jpg")

    assert result.stdout == f"{Path('new', PXL)}.dng\n"


def test_raw_missing(workspace):
    jpeg = media.jpeg(workspace.new / "DSC_1.jpg")
    media.dng(workspace.new / "DSC_10.dng")

    result = workspace.run("raw", jpeg, succeed=False)

    assert result.stdout == ""
    assert "DSC_1.jpg" in result.stderr


def test_raw_not_a_jpeg(workspace):
    raw = media.dng(workspace.new / f"{PXL}.dng")

    result = workspace.run("raw", raw, succeed=False)

    assert result.stdout == ""


def test_raw_multiple_raws(workspace):
    jpeg = media.jpeg(workspace.new / f"{PXL}.jpg")
    media.dng(workspace.new / f"{PXL}.dng")
    media.dng(workspace.new / f"{PXL}.RAW-02.ORIGINAL.dng")

    result = workspace.run("raw", jpeg, succeed=False)

    assert result.stdout == ""
    assert "more than one" in result.stderr


def test_raw_nonexistent_file(workspace):
    result = workspace.run("raw", workspace.new / "nope.jpg", succeed=False)
    assert result.stdout == ""
