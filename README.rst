===============
``photography``
===============

|PyPI| |CI|

.. |PyPI| image:: https://img.shields.io/pypi/v/photography.svg
  :alt: PyPI version
  :target: https://pypi.org/project/photography/

.. |CI| image:: https://github.com/Julian/photography-cli/workflows/CI/badge.svg
  :alt: Build status
  :target: https://github.com/Julian/photography-cli/actions?query=workflow%3ACI

A command line tool for importing to and managing a photography library.

It's written in Rust, but distributed (as a single binary) via PyPI, so either of::

    $ uv tool install photography
    $ pipx install photography

will install it (as will ``cargo install --git https://github.com/Julian/photography-cli``).


Usage
-----

Import a directory of new photos and videos (say, ones copied off of a phone) into a library::

    $ photography import --dry-run ~/phone-dump ~/Pictures/library
    $ photography import ~/phone-dump ~/Pictures/library

Photos and videos are filed into ``LIBRARY/YYYY/MM/DD/``.
Anything the tool isn't sure about is moved into a quarantine directory (``~/Desktop/quarantined`` by default, or wherever ``--quarantine-into`` says, which must not already exist) for a human to look at.

Every file is examined *before* anything is moved.
If anything at all seems wrong -- an unknown file type, a file that can't be read, two files which would land in the same place, a "duplicate" whose better copy isn't being kept -- nothing is moved, and the problems are listed.

``photography cull`` does the same examination, but only moves the files which are known junk into the trash.
``photography raw JPEG`` prints the RAW file corresponding to a JPEG, if there is one.


How files are handled
---------------------

``.DS_Store`` files
    are trashed.

Other dotfiles, and anything inside a hidden directory (e.g. ``DCIM/.thumbnails``)
    are quarantined into ``confirm/trash/`` (with leading dots stripped so they're easy to see).

Duplicates
    are trashed. These are Pixel ``~2`` copies, ``*-01.COVER`` files whose ``*-02.ORIGINAL`` exists, JPEGs whose RAW (``.dng``) exists, and files which are already in the library with identical contents.

RAW + JPEG pairs where the JPEG has GPS data the RAW is missing
    are quarantined together into ``confirm/keep/exif-pairs/`` so the metadata can be merged.

Photos and videos
    are filed by date. Up to three dates are considered:

    * the file name (e.g. ``PXL_20240101_123456789.jpg``, ``IMG-20240101-WA0001.jpg``),
    * the metadata (EXIF ``DateTimeOriginal`` for photos, the ``mvhd`` creation time for MP4/MOV videos),
    * the file's modification time, unless it's from the last few days (in which case it's probably just when the file was copied).

    A file name date is trusted if it's the earliest of these.
    Otherwise, if the dates are all within a day of each other, the earliest is used.
    If they disagree (or there are none), the file is quarantined into ``keep/``.

Files with numeric or UUID names
    are quarantined into ``keep/``, since their metadata is often unreliable.

Anything else
    (e.g. HEIC, PNG, other RAW formats) isn't handled yet, and stops the import.

Moves never overwrite anything.
Moves across filesystems are done by copying, verifying the copy, and only then deleting the original.


Development
-----------

The test suite (in ``tests/``) is written in Python, and treats the CLI as a black box, building real (tiny) JPEG, DNG and MP4 files to run it on.
Run it (along with linters and the Rust unit tests) with ``nox``, or directly with::

    $ uv run pytest

which tests the binary installed into the virtualenv.
Set ``PHOTOGRAPHY_BIN`` to test some other binary (e.g. ``target/debug/photography`` after a ``cargo build``).

Releases are made by bumping the version in ``Cargo.toml`` and pushing a matching ``v<version>`` tag.
