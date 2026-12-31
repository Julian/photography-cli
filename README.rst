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

will install it (as will ``cargo install --locked --git https://github.com/Julian/photography-cli``).


Usage
-----

Import a directory of new photos and videos (say, ones copied off of a phone) into a library::

    $ photography import --dry-run ~/phone-dump ~/Pictures/library
    $ photography import ~/phone-dump ~/Pictures/library

Photos and videos are filed into ``LIBRARY/YYYY/MM/DD/``.
Anything the tool isn't sure about is moved into a quarantine directory (``~/Desktop/quarantined`` by default, or wherever ``--quarantine-into`` says, which must not already exist) for a human to look at.

Every file is examined *before* anything is moved.
If anything at all seems wrong -- an unknown file type, a file that can't be read, a symlink, two files which would land in the same place (even differing only by case), a "duplicate" whose better copy isn't being kept, a leftover partial copy from an interrupted run -- nothing is moved, and the problems are listed.

If moving fails partway (e.g. a disk fills up), or is interrupted with Ctrl-C, it stops (abandoning any copy in progress, which is left where it was).
Nothing is lost: every file is where it started or where it was going (or both, if an original couldn't be deleted or synced after being copied), and re-running picks up where it left off (with a new ``--quarantine-into``, if the quarantine directory was created).
Interrupting a second time quits immediately, which can leave a harmless ``.partial`` file behind.

``photography cull`` does the same examination, but only moves the files which are known junk into the trash.
``photography raw JPEG`` prints the RAW file corresponding to a JPEG, if there is one.


How files are handled
---------------------

``.DS_Store`` files
    are trashed.

Other dotfiles, and anything inside a hidden directory (e.g. ``DCIM/.thumbnails``)
    are quarantined into ``confirm/trash/`` (with leading dots stripped so they're easy to see).

Duplicates
    are trashed. These are Pixel ``~2`` copies (when the original exists alongside them or is already in the library), ``.PORTRAIT-01.COVER`` files whose ``.PORTRAIT-02.ORIGINAL`` exists (multi-frame modes like ``LONG_EXPOSURE`` and ``ACTION_PAN`` are kept), still JPEGs whose RAW (``.dng``) exists (Motion Photo JPEGs carrying an embedded video clip are kept alongside the RAW), and files which are already in the library with identical contents.

RAW + JPEG pairs where the JPEG has GPS data the RAW is missing
    are quarantined together into ``confirm/keep/exif-pairs/`` so the metadata can be merged.

Photos and videos
    are filed by date. Up to three dates are considered:

    * the file name (e.g. ``PXL_20240101_123456789.jpg``, ``IMG-20240101-WA0001.jpg``),
    * the metadata (EXIF ``DateTimeOriginal`` for photos; QuickTime ``com.apple.quicktime.creationdate`` or ``mvhd`` creation time for MP4/MOV videos),
    * the file's modification time, unless it's from the last few days (in which case it's probably just when the file was copied).

    Files whose names we don't recognize (e.g. ``DSC_1234.JPG``) use just the other two.

    A file name date is trusted if it's the earliest of these.
    Otherwise, if the dates are all within a day of each other, the earliest is used.
    If they disagree (or there are none), the file is quarantined into ``keep/``, and a note explains why.

    The folder is the calendar date of whichever date was chosen, *in its own time zone*.
    Metadata dates with an explicit UTC offset (EXIF ``OffsetTimeOriginal`` or QuickTime ``creationdate``) are preferred when they agree with the other dates (so a photo or QuickTime video taken at 10pm in New York is filed under that local day, even if its Pixel file name is in UTC).
    File names, modification times, and metadata dates without an offset (including Pixel MP4 ``mvhd`` timestamps) are treated as UTC.
    When checking whether a file is already in the library, the adjacent days (``±1`` day) are also checked for an identical copy.

Files with names starting with a digit, or UUID names
    are quarantined into ``keep/``, since their metadata is often unreliable.

Anything else
    (e.g. HEIC, PNG, other RAW formats) isn't handled yet, and stops the import.

Moves never overwrite anything (atomically so, wherever the filesystem supports hard links).
Moves across filesystems are done by copying, verifying the copy against a fresh read of the original, syncing it to disk, and only then deleting the original.


Development
-----------

Tasks are run with `just <https://just.systems/>`_ (``just --list`` shows them all; on Windows, ``sh`` such as Git Bash is expected on ``PATH``)::

    $ just test     # run the tests
    $ just lint     # rustfmt, clippy, rustdoc, and cargo-machete
    $ just deny     # advisories, licenses, bans, and sources
    $ just build    # build (and check) the PyPI distributions

Besides unit tests, ``tests/`` contains black box tests of the CLI, which build real (tiny) JPEG, DNG and MP4 files to run it on.
The test of moving files across filesystems needs a second filesystem, which it finds at ``/dev/shm`` on Linux; elsewhere, set ``PHOTOGRAPHY_TEST_OTHER_FS`` to a directory on one (e.g. a RAM disk).

To release, bump the version in ``Cargo.toml`` (versions look like ``YEAR.MONTH.N``, with no leading zeros), run ``cargo check`` so ``Cargo.lock`` is updated too, commit both, and push a matching ``v<version>`` tag.
CI checks the tag matches, builds wheels for Linux, macOS and Windows, and publishes them to PyPI.
