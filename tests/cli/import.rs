//! The `photography import` command, run as a black box.

use std::fs;
use std::path::Path;

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp, civil};

use crate::common::{
    self, Failure, PXL, State, Success, Tree, Workspace, files, junk, moved, mtime, photo,
    recently, run_in, stderr, stdout, tree, utc, video,
};

fn naive(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> civil::DateTime {
    civil::DateTime::new(year, month, day, hour, minute, second, 0).unwrap()
}

#[test]
fn imports_photo_by_filename_date() {
    let ws = Workspace::new();
    let name = format!("{PXL}.jpg");
    photo().jpeg(ws.new_file(&name));
    ws.assert_import(&[(&name, &format!("2024/01/01/{name}"))], &[]);
}

#[test]
fn imports_several() {
    let ws = Workspace::new();
    let dng = "PXL_20250101_151542487.RAW-02.ORIGINAL.dng";
    let jpg = "PXL_20231231_235959999.jpg";
    let mp4 = "PXL_20240115_101010101.mp4";
    photo().dng(ws.new_file(dng));
    photo().jpeg(ws.new_file(jpg));
    video().mp4(ws.new_file(mp4));

    ws.assert_import(
        &[
            (jpg, &format!("2023/12/31/{jpg}")),
            (mp4, &format!("2024/01/15/{mp4}")),
            (dng, &format!("2025/01/01/{dng}")),
        ],
        &[],
    );
}

#[test]
fn prints_each_move() {
    let ws = Workspace::new();
    let pxl2 = photo().jpeg(ws.new_file("PXL_20240102_000000000.jpg"));
    let pxl1 = photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    let ds_store = junk(ws.new_file(".DS_Store"));

    let output = ws.import(Success);

    let expected = [
        format!(
            "{} -> {}",
            ds_store.display(),
            ws.quarantine().join("trash").join(".DS_Store").display(),
        ),
        format!(
            "{} -> {}",
            pxl1.display(),
            ws.library()
                .join("2024")
                .join("01")
                .join("01")
                .join(format!("{PXL}.jpg"))
                .display(),
        ),
        format!(
            "{} -> {}",
            pxl2.display(),
            ws.library()
                .join("2024")
                .join("01")
                .join("02")
                .join("PXL_20240102_000000000.jpg")
                .display(),
        ),
    ];
    assert_eq!(stdout(&output).lines().collect::<Vec<_>>(), expected);
}

#[test]
fn uses_exif_date_when_filename_has_none() {
    let ws = Workspace::new();
    photo()
        .taken(naive(2023, 5, 6, 10, 0, 0))
        .mtime(recently())
        .jpeg(ws.new_file("DSC_0001.JPG"));
    ws.assert_import(&[("DSC_0001.JPG", "2023/05/06/DSC_0001.JPG")], &[]);
}

#[test]
fn uses_exif_date_with_unknown_filename_scheme() {
    let ws = Workspace::new();
    photo()
        .taken_raw("2019:07:08 09:10:11")
        .mtime(recently())
        .jpeg(ws.new_file("IMG_1234.JPG"));
    ws.assert_import(&[("IMG_1234.JPG", "2019/07/08/IMG_1234.JPG")], &[]);
}

#[test]
fn exif_date_on_dng() {
    let ws = Workspace::new();
    photo()
        .taken_raw("2019:07:08 09:10:11")
        .mtime(recently())
        .dng(ws.new_file("DSC_0001.DNG"));
    ws.assert_import(&[("DSC_0001.DNG", "2019/07/08/DSC_0001.DNG")], &[]);
}

/// 10pm at UTC-5 is the next day in UTC, which is when the mtime says.
///
/// They agree, and we prefer the (local) metadata date to file the photo.
#[test]
fn exif_offset_is_respected() {
    let ws = Workspace::new();
    photo()
        .taken_raw("2023:05:06 22:00:00")
        .offset("-05:00")
        .mtime(utc(2023, 5, 7, 3, 0, 0))
        .jpeg(ws.new_file("DSC_0002.jpg"));
    ws.assert_import(&[("DSC_0002.jpg", "2023/05/06/DSC_0002.jpg")], &[]);
}

/// A Pixel photo taken at 10pm UTC-5 has a next-day UTC filename, but EXIF's
/// `OffsetTimeOriginal` tells us the local day.
#[test]
fn pixel_evening_photo_uses_local_exif_date() {
    let ws = Workspace::new();
    let name = "PXL_20240109_030000123.jpg";
    photo()
        .taken_raw("2024:01:08 22:00:00")
        .offset("-05:00")
        .jpeg(ws.new_file(name));
    ws.assert_import(&[(name, &format!("2024/01/08/{name}"))], &[]);
}

/// An identical file already in the library on an adjacent day (e.g. filed
/// under UTC vs local date, even across a year boundary) is caught as a
/// duplicate and trashed.
#[test]
fn already_imported_on_adjacent_day_is_trashed() {
    // Copy already in library on the next day (old UTC date 2024/01/09),
    // while the new import targets local date 2024/01/08.
    let ws = Workspace::new();
    let name = "PXL_20240109_030000123.jpg";
    let new_photo = photo()
        .taken_raw("2024:01:08 22:00:00")
        .offset("-05:00")
        .jpeg(ws.new_file(name));
    let existing = ws.lib_file(format!("2024/01/09/{name}"));
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::copy(&new_photo, &existing).unwrap();
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: moved(&before, &[(name, &format!("2024/01/09/{name}"))]),
            quarantine: moved(&before, &[(name, &format!("trash/{name}"))]),
        },
    );

    // Same across a year boundary (2023/12/31 in library vs 2024/01/01 target).
    let ws = Workspace::new();
    let name = "PXL_20240101_010000123.jpg";
    let new_photo = photo().jpeg(ws.new_file(name));
    let existing = ws.lib_file(format!("2023/12/31/{name}"));
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::copy(&new_photo, &existing).unwrap();
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: moved(&before, &[(name, &format!("2023/12/31/{name}"))]),
            quarantine: moved(&before, &[(name, &format!("trash/{name}"))]),
        },
    );
}

/// A *different* file with the same name on an adjacent day is not a duplicate.
#[test]
fn different_file_on_adjacent_day_is_still_imported() {
    let ws = Workspace::new();
    photo()
        .taken_raw("2024:01:08 12:00:00")
        .mtime(recently())
        .jpeg(ws.lib_file("2024/01/08/DSC_0001.jpg"));
    let existing_hash = common::contents(&ws.lib_file("2024/01/08/DSC_0001.jpg"));
    photo()
        .taken_raw("2024:01:09 12:00:00")
        .mtime(recently())
        .jpeg(ws.new_file("DSC_0001.jpg"));
    let before = ws.snapshot();

    ws.import(Success);

    let mut expected_library = moved(&before, &[("DSC_0001.jpg", "2024/01/09/DSC_0001.jpg")]);
    expected_library.insert("2024/01/08/DSC_0001.jpg".to_owned(), Some(existing_hash));
    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: expected_library,
            quarantine: Tree::new(),
        },
    );
}

#[test]
fn non_ascii_exif_offsets_are_ignored() {
    let ws = Workspace::new();
    photo()
        .taken_raw("2023:05:06 10:00:00")
        .offset(b"\xff:00")
        .mtime(recently())
        .jpeg(ws.new_file("DSC_0001.jpg"));
    ws.assert_import(&[("DSC_0001.jpg", "2023/05/06/DSC_0001.jpg")], &[]);
}

#[test]
fn bogus_exif_dates_are_ignored() {
    for taken in [
        "0000:00:00 00:00:00",
        "",
        "    :  :     :  :  ",
        "1970:01:01 00:00:00",
    ] {
        let ws = Workspace::new();
        photo()
            .taken_raw(taken)
            .mtime(recently())
            .jpeg(ws.new_file("DSC_0003.jpg"));
        ws.assert_import(&[], &[("DSC_0003.jpg", "keep/DSC_0003.jpg")]);
    }
}

#[test]
fn exif_date_in_the_future_is_ignored() {
    let ws = Workspace::new();
    let future = Timestamp::now() + SignedDuration::from_hours(400 * 24);
    photo()
        .taken(Offset::UTC.to_datetime(future))
        .mtime(recently())
        .jpeg(ws.new_file("DSC_0003.jpg"));
    ws.assert_import(&[], &[("DSC_0003.jpg", "keep/DSC_0003.jpg")]);
}

#[test]
fn uses_video_creation_time() {
    for version_1 in [false, true] {
        let ws = Workspace::new();
        let mut clip = video()
            .created(utc(2022, 8, 9, 10, 11, 12))
            .mtime(recently());
        if version_1 {
            clip = clip.version_1();
        }
        clip.mp4(ws.new_file("clip.MOV"));
        ws.assert_import(&[("clip.MOV", "2022/08/09/clip.MOV")], &[]);
    }
}

/// `QuickTime`'s `com.apple.quicktime.creationdate` carries a local UTC offset,
/// so an evening video is filed under its local calendar day rather than UTC.
#[test]
fn quicktime_video_creation_date_offset_is_respected() {
    let ws = Workspace::new();
    video()
        .created(utc(2024, 1, 9, 3, 0, 0))
        .quicktime_creation_date("2024-01-08T22:00:00-0500")
        .mtime(utc(2024, 1, 9, 3, 0, 0))
        .mp4(ws.new_file("clip.MOV"));
    ws.assert_import(&[("clip.MOV", "2024/01/08/clip.MOV")], &[]);
}

#[test]
fn video_without_creation_time_is_quarantined() {
    let ws = Workspace::new();
    video().mtime(recently()).mp4(ws.new_file("clip.mp4"));
    ws.assert_import(&[], &[("clip.mp4", "keep/clip.mp4")]);
}

#[test]
fn old_mtime_is_trusted() {
    let ws = Workspace::new();
    photo()
        .mtime(utc(2024, 1, 2, 12, 0, 0))
        .jpeg(ws.new_file("DSC_image.JPG"));
    ws.assert_import(&[("DSC_image.JPG", "2024/01/02/DSC_image.JPG")], &[]);
}

#[test]
fn untrustworthy_mtimes_are_ignored() {
    let now = Timestamp::now();
    for mtime in [
        recently(),
        now - SignedDuration::from_hours(2 * 24),
        now + SignedDuration::from_hours(3650 * 24),
        utc(1980, 1, 1, 0, 0, 0),
    ] {
        let ws = Workspace::new();
        photo().mtime(mtime).jpeg(ws.new_file("DSC_image.JPG"));
        ws.assert_import(&[], &[("DSC_image.JPG", "keep/DSC_image.JPG")]);
    }
}

#[test]
fn conflicting_dates_are_quarantined() {
    let ws = Workspace::new();
    let name = "PXL_20240301_120000000.jpg";
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(ws.new_file(name));
    let output = ws.assert_import(&[], &[(name, &format!("keep/{name}"))]);
    assert!(
        stderr(&output).contains("dates disagree"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn filename_date_is_trusted_when_earliest() {
    let ws = Workspace::new();
    let name = "PXL_20240101_120000000.jpg";
    photo()
        .taken_raw("2024:03:01 12:00:00")
        .jpeg(ws.new_file(name));
    ws.assert_import(&[(name, &format!("2024/01/01/{name}"))], &[]);
}

#[test]
fn nearby_dates_use_the_earliest() {
    let ws = Workspace::new();
    photo()
        .taken_raw("2024:01:02 01:00:00")
        .mtime(utc(2024, 1, 1, 23, 0, 0))
        .jpeg(ws.new_file("DSC_0004.jpg"));
    ws.assert_import(&[("DSC_0004.jpg", "2024/01/01/DSC_0004.jpg")], &[]);
}

#[test]
fn android_style_filename_dates() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file("IMG-20230405-WA0001.jpg"));
    video().mp4(ws.new_file("VID_20230406_101010.mp4"));
    ws.assert_import(
        &[
            (
                "IMG-20230405-WA0001.jpg",
                "2023/04/05/IMG-20230405-WA0001.jpg",
            ),
            (
                "VID_20230406_101010.mp4",
                "2023/04/06/VID_20230406_101010.mp4",
            ),
        ],
        &[],
    );
}

#[test]
fn invalid_filename_date_is_quarantined() {
    let ws = Workspace::new();
    let name = "PXL_20231301_151542487.jpg"; // month 13
    photo().jpeg(ws.new_file(name));
    ws.assert_import(&[], &[(name, &format!("keep/{name}"))]);
}

#[test]
fn numeric_and_uuid_names_are_quarantined() {
    let ws = Workspace::new();
    let uuid = "550e8400-e29b-41d4-a716-446655440000.jpg";
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(ws.new_file("12345678.jpg"));
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(ws.new_file(uuid));
    ws.assert_import(
        &[],
        &[
            ("12345678.jpg", "keep/12345678.jpg"),
            (uuid, &format!("keep/{uuid}")),
        ],
    );
}

#[test]
fn dotfiles() {
    let ws = Workspace::new();
    junk(ws.new_file(".DS_Store"));
    junk(ws.new_file("sub/.DS_Store"));
    photo().jpeg(ws.new_file(".hidden.jpg"));
    junk(ws.new_file("sub/..weird"));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: files! {"sub/" => None},
            library: Tree::new(),
            quarantine: moved(
                &before,
                &[
                    (".DS_Store", "trash/.DS_Store"),
                    ("sub/.DS_Store", "trash/sub/.DS_Store"),
                    (".hidden.jpg", "confirm/trash/hidden.jpg"),
                    ("sub/..weird", "confirm/trash/sub/weird"),
                ],
            ),
        },
    );
}

/// E.g. Android's `DCIM/.thumbnails`.
#[test]
fn hidden_directories() {
    let ws = Workspace::new();
    let thumb = format!("DCIM/.thumbnails/{PXL}.jpg");
    photo().jpeg(ws.new_file(&thumb));
    junk(ws.new_file("DCIM/.thumbnails/.DS_Store"));
    photo().jpeg(ws.new_file(".hidden/deeper/1234.jpg"));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: files! {"DCIM/.thumbnails/" => None, ".hidden/deeper/" => None},
            library: Tree::new(),
            quarantine: moved(
                &before,
                &[
                    (&thumb, &format!("confirm/trash/DCIM/thumbnails/{PXL}.jpg")),
                    (
                        ".hidden/deeper/1234.jpg",
                        "confirm/trash/hidden/deeper/1234.jpg"
                    ),
                    (
                        "DCIM/.thumbnails/.DS_Store",
                        "trash/DCIM/.thumbnails/.DS_Store"
                    ),
                ],
            ),
        },
    );
}

#[test]
fn tilde_copies_are_trashed() {
    let ws = Workspace::new();
    let orig = format!("{PXL}.jpg");
    let copy = format!("{PXL}~2.jpg");
    photo().jpeg(ws.new_file(&orig));
    photo().jpeg(ws.new_file(&copy));
    ws.assert_import(
        &[(&orig, &format!("2024/01/01/{orig}"))],
        &[(&copy, &format!("trash/{copy}"))],
    );
}

#[test]
fn tilde_copy_with_different_case_extension_on_case_insensitive_fs() {
    let ws = Workspace::new();
    let orig = format!("{PXL}.JPG");
    let copy = format!("{PXL}~2.jpg");
    photo().jpeg(ws.new_file(&orig));
    // Only test the case-insensitive filesystem scenario where PXL.jpg resolves
    // to PXL.JPG on disk.
    if !ws.new_file(format!("{PXL}.jpg")).is_file() {
        return;
    }
    photo().jpeg(ws.new_file(&copy));
    ws.assert_import(
        &[(&orig, &format!("2024/01/01/{orig}"))],
        &[(&copy, &format!("trash/{copy}"))],
    );
}

#[test]
fn tilde_copy_of_a_raw_cover() {
    let ws = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER~2.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo().jpeg(ws.new_file(&cover));
    photo().dng(ws.new_file(&original));
    ws.assert_import(
        &[(&original, &format!("2024/01/01/{original}"))],
        &[(&cover, &format!("trash/{cover}"))],
    );
}

#[test]
fn lonely_tilde_copy_refuses_to_import_anything() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}~2.jpg")));
    photo().jpeg(ws.new_file("PXL_20240102_000000000.jpg"));
    ws.assert_import_refuses(&format!("{PXL}~2.jpg"));
}

#[test]
fn tilde_copy_whose_original_is_already_in_library_is_trashed() {
    // Original already in library on the same day.
    let ws = Workspace::new();
    let orig = format!("{PXL}.MP.jpg");
    let copy = format!("{PXL}.MP~2.jpg");
    let lib_orig = photo().jpeg(ws.lib_file(format!("2024/01/01/{orig}")));
    let lib_hash = common::contents(&lib_orig);
    photo().jpeg(ws.new_file(&copy));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: files! {format!("2024/01/01/{orig}") => Some(lib_hash)},
            quarantine: moved(&before, &[(&copy, &format!("trash/{copy}"))]),
        },
    );

    // Original already in library on an adjacent day (e.g. UTC vs local date).
    let ws = Workspace::new();
    let orig = "PXL_20240109_030000123.MP.jpg";
    let copy = "PXL_20240109_030000123.MP~2.jpg";
    let lib_orig = photo().jpeg(ws.lib_file(format!("2024/01/09/{orig}")));
    let lib_hash = common::contents(&lib_orig);
    photo()
        .taken_raw("2024:01:08 22:00:00")
        .offset("-05:00")
        .jpeg(ws.new_file(copy));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: files! {format!("2024/01/09/{orig}") => Some(lib_hash)},
            quarantine: moved(&before, &[(copy, &format!("trash/{copy}"))]),
        },
    );

    // RAW-02.ORIGINAL.dng already in library -> disposable RAW-01.COVER~2.jpg trashed.
    let ws = Workspace::new();
    let raw = format!("{PXL}.RAW-02.ORIGINAL.dng");
    let cover_tilde = format!("{PXL}.RAW-01.MP.COVER~2.jpg");
    let lib_raw = photo().dng(ws.lib_file(format!("2024/01/01/{raw}")));
    let lib_hash = common::contents(&lib_raw);
    photo().jpeg(ws.new_file(&cover_tilde));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: files! {format!("2024/01/01/{raw}") => Some(lib_hash)},
            quarantine: moved(&before, &[(&cover_tilde, &format!("trash/{cover_tilde}"))]),
        },
    );

    // Double-suffixed video copy (`foo.RAW.LS.mp4~2.mp4`) whose original
    // (`foo.RAW.LS.mp4`) is alongside it or already in the library.
    let ws = Workspace::new();
    let orig = "PXL_20241013_132430566.RAW.LS.mp4";
    let copy = "PXL_20241013_132430566.RAW.LS.mp4~2.mp4";
    video().mp4(ws.new_file(orig));
    video().mp4(ws.new_file(copy));
    ws.assert_import(
        &[(orig, &format!("2024/10/13/{orig}"))],
        &[(copy, &format!("trash/{copy}"))],
    );

    let ws = Workspace::new();
    let lib_orig = video().mp4(ws.lib_file(format!("2024/10/13/{orig}")));
    let lib_hash = common::contents(&lib_orig);
    video().mp4(ws.new_file(copy));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: files! {format!("2024/10/13/{orig}") => Some(lib_hash)},
            quarantine: moved(&before, &[(copy, &format!("trash/{copy}"))]),
        },
    );
}

#[test]
fn raw_is_preferred_over_its_jpeg() {
    let ws = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo().gps(40.7, -74.0).jpeg(ws.new_file(&cover));
    photo().gps(40.7, -74.0).dng(ws.new_file(&original));
    ws.assert_import(
        &[(&original, &format!("2024/01/01/{original}"))],
        &[(&cover, &format!("trash/{cover}"))],
    );
}

#[test]
fn raw_is_preferred_over_its_jpeg_uppercase() {
    let ws = Workspace::new();
    let jpg = format!("{PXL}.JPG");
    let dng = format!("{PXL}.DNG");
    photo().jpeg(ws.new_file(&jpg));
    photo().dng(ws.new_file(&dng));
    ws.assert_import(
        &[(&dng, &format!("2024/01/01/{dng}"))],
        &[(&jpg, &format!("trash/{jpg}"))],
    );
}

/// `DSC_1.jpg` has no RAW, even though `DSC_10.dng` exists.
#[test]
fn raw_lookup_is_by_exact_stem() {
    let ws = Workspace::new();
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(ws.new_file("DSC_1.jpg"));
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .dng(ws.new_file("DSC_10.dng"));
    ws.assert_import(
        &[
            ("DSC_1.jpg", "2024/01/01/DSC_1.jpg"),
            ("DSC_10.dng", "2024/01/01/DSC_10.dng"),
        ],
        &[],
    );
}

#[test]
fn raw_missing_gps_data_is_quarantined_with_its_jpeg() {
    let ws = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo().gps(40.7, -74.0).jpeg(ws.new_file(&cover));
    photo().dng(ws.new_file(&original));
    let pair = format!("confirm/keep/exif-pairs/{PXL}");
    ws.assert_import(
        &[],
        &[
            (&cover, &format!("{pair}/{cover}")),
            (&original, &format!("{pair}/{original}")),
        ],
    );
}

#[test]
fn motion_photo_jpeg_is_kept_alongside_its_raw() {
    let ws = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo()
        .gps(40.7, -74.0)
        .motion_photo()
        .jpeg(ws.new_file(&cover));
    photo().gps(40.7, -74.0).dng(ws.new_file(&original));
    ws.assert_import(
        &[
            (&cover, &format!("2024/01/01/{cover}")),
            (&original, &format!("2024/01/01/{original}")),
        ],
        &[],
    );

    // If the Motion Photo JPEG also has GPS missing from the RAW, both still go
    // to exif-pairs so the GPS can be merged into the RAW first.
    let ws = Workspace::new();
    photo()
        .gps(40.7, -74.0)
        .motion_photo()
        .jpeg(ws.new_file(&cover));
    photo().dng(ws.new_file(&original));
    let pair = format!("confirm/keep/exif-pairs/{PXL}");
    ws.assert_import(
        &[],
        &[
            (&cover, &format!("{pair}/{cover}")),
            (&original, &format!("{pair}/{original}")),
        ],
    );
}

#[test]
fn raw_missing_only_gps_direction_is_fine() {
    let ws = Workspace::new();
    let jpg = format!("{PXL}.jpg");
    let dng = format!("{PXL}.dng");
    photo()
        .gps(1.0, 2.0)
        .gps_direction()
        .jpeg(ws.new_file(&jpg));
    photo().gps(1.0, 2.0).dng(ws.new_file(&dng));
    ws.assert_import(
        &[(&dng, &format!("2024/01/01/{dng}"))],
        &[(&jpg, &format!("trash/{jpg}"))],
    );
}

#[test]
fn multiple_raws_for_one_jpeg_refuses() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    photo().dng(ws.new_file(format!("{PXL}.dng")));
    photo().dng(ws.new_file(format!("{PXL}.RAW-02.ORIGINAL.dng")));
    ws.assert_import_refuses(&format!("{PXL}.jpg"));
}

#[test]
fn portrait_cover_is_trashed() {
    let ws = Workspace::new();
    let cover = format!("{PXL}.PORTRAIT-01.COVER.jpg");
    let original = format!("{PXL}.PORTRAIT-02.ORIGINAL.jpg");
    photo().jpeg(ws.new_file(&cover));
    photo().jpeg(ws.new_file(&original));
    ws.assert_import(
        &[(&original, &format!("2024/01/01/{original}"))],
        &[(&cover, &format!("trash/{cover}"))],
    );
}

#[test]
fn long_exposure_and_action_pan_covers_are_kept() {
    let ws = Workspace::new();
    let le_cover = format!("{PXL}.LONG_EXPOSURE-01.COVER.jpg");
    let le_orig = format!("{PXL}.LONG_EXPOSURE-02.ORIGINAL.jpg");
    let ap_cover = format!("{PXL}.ACTION_PAN-01.COVER.jpg");
    let ap_orig = format!("{PXL}.ACTION_PAN-02.ORIGINAL.jpg");
    for name in [&le_cover, &le_orig, &ap_cover, &ap_orig] {
        photo().jpeg(ws.new_file(name));
    }
    ws.assert_import(
        &[
            (&le_cover, &format!("2024/01/01/{le_cover}")),
            (&le_orig, &format!("2024/01/01/{le_orig}")),
            (&ap_cover, &format!("2024/01/01/{ap_cover}")),
            (&ap_orig, &format!("2024/01/01/{ap_orig}")),
        ],
        &[],
    );
}

#[test]
fn chains_of_duplicates() {
    let ws = Workspace::new();
    let dng = format!("{PXL}.DNG");
    let dups = [
        format!("{PXL}.JPG"),
        format!("{PXL}~2.JPG"),
        format!("{PXL}~3.JPG"),
    ];
    photo().dng(ws.new_file(&dng));
    for name in &dups {
        photo().jpeg(ws.new_file(name));
    }
    let trashed: Vec<(String, String)> = dups
        .iter()
        .map(|n| (n.clone(), format!("trash/{n}")))
        .collect();
    let trashed_refs: Vec<(&str, &str)> = trashed
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    ws.assert_import(&[(&dng, &format!("2024/01/01/{dng}"))], &trashed_refs);
}

#[test]
fn unknown_file_types_refuse() {
    for name in ["notes.txt", "PXL_20240101_000000000.heic"] {
        let ws = Workspace::new();
        junk(ws.new_file(name));
        photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
        ws.assert_import_refuses(name);
    }
}

#[test]
fn corrupt_files_refuse() {
    for suffix in [".jpg", ".dng", ".mp4"] {
        let ws = Workspace::new();
        let name = format!("PXL_20240101_000000000{suffix}");
        junk(ws.new_file(&name));
        photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
        ws.assert_import_refuses(&name);
    }
}

#[test]
fn already_imported_identical_files_are_trashed() {
    let ws = Workspace::new();
    let orig = format!("{PXL}.jpg");
    let copy = format!("{PXL}~2.jpg");
    let source = photo().jpeg(ws.new_file(&orig));
    photo().jpeg(ws.new_file(&copy));
    let existing = ws.lib_file(format!("2024/01/01/{orig}"));
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::copy(&source, &existing).unwrap();

    ws.assert_import(
        &[(&orig, &format!("2024/01/01/{orig}"))],
        &[
            (&orig, &format!("trash/{orig}")),
            (&copy, &format!("trash/{copy}")),
        ],
    );
}

#[test]
fn already_imported_different_files_refuse() {
    let ws = Workspace::new();
    let name = format!("{PXL}.jpg");
    photo().jpeg(ws.new_file(&name));
    photo().jpeg(ws.lib_file(format!("2024/01/01/{name}")));
    ws.assert_import_refuses(&name);
}

#[test]
fn colliding_destinations_refuse() {
    let ws = Workspace::new();
    let name = format!("{PXL}.jpg");
    photo().jpeg(ws.new_file(format!("a/{name}")));
    photo().jpeg(ws.new_file(format!("b/{name}")));
    ws.assert_import_refuses(&name);
}

#[test]
fn destinations_differing_only_by_case_refuse() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("a/{PXL}.jpg")));
    photo().jpeg(ws.new_file(format!("b/{PXL}.JPG")));
    ws.assert_import_refuses(&format!("{PXL}.JPG"));
}

#[test]
fn leftover_partial_copies_refuse() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    junk(ws.lib_file(format!("2024/01/01/.{PXL}.jpg.partial")));
    ws.assert_import_refuses("partial");
}

#[test]
fn subdirectories() {
    let ws = Workspace::new();
    let nested = format!("DCIM/Camera/{PXL}.jpg");
    photo().jpeg(ws.new_file(&nested));
    junk(ws.new_file("DCIM/.DS_Store"));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: files! {"DCIM/Camera/" => None},
            library: moved(&before, &[(&nested, &format!("2024/01/01/{PXL}.jpg"))]),
            quarantine: moved(&before, &[("DCIM/.DS_Store", "trash/DCIM/.DS_Store")]),
        },
    );
}

#[test]
fn dry_run_moves_nothing() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    photo().jpeg(ws.new_file(format!("{PXL}~2.jpg")));
    photo().mtime(recently()).jpeg(ws.new_file("DSC_0001.jpg"));
    junk(ws.new_file(".DS_Store"));
    let before = ws.state();

    let dry = ws.import_with(Success, &["--dry-run"]);
    assert_eq!(ws.state(), before);

    let real = ws.import(Success);
    assert_ne!(ws.state(), before);
    assert_eq!(stdout(&dry), stdout(&real));
    assert_eq!(stdout(&dry).lines().count(), 4);
}

#[test]
fn quarantine_must_not_already_exist() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    fs::create_dir(ws.quarantine()).unwrap();
    ws.assert_import_refuses("already exists");
}

#[test]
fn library_must_exist() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    fs::remove_dir(ws.library()).unwrap();
    ws.assert_import_refuses("does not exist");
    assert!(!fs::exists(ws.library()).unwrap());
}

#[test]
fn library_inside_new_media_refuses() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    let library = ws.new_file("library");
    fs::create_dir(&library).unwrap();
    let before = ws.state();

    let quarantine = ws.quarantine();
    ws.run(
        Failure,
        [
            Path::new("import"),
            Path::new("-Q"),
            &quarantine,
            &ws.new_media(),
            &library,
        ],
    );
    assert_eq!(ws.state(), before);
}

#[test]
fn new_media_inside_library_refuses() {
    let ws = Workspace::new();
    let new = ws.lib_file("incoming");
    photo().jpeg(new.join(format!("{PXL}.jpg")));
    let before = ws.state();

    let quarantine = ws.quarantine();
    let library = ws.library();
    ws.run(
        Failure,
        [
            Path::new("import"),
            Path::new("-Q"),
            &quarantine,
            &new,
            &library,
        ],
    );
    assert_eq!(ws.state(), before);
}

#[test]
fn nothing_to_import() {
    Workspace::new().assert_import(&[], &[]);
}

#[test]
fn mtimes_are_preserved() {
    let ws = Workspace::new();
    let when = utc(2024, 1, 1, 20, 9, 10);
    photo().mtime(when).jpeg(ws.new_file(format!("{PXL}.jpg")));

    ws.import(Success);

    assert_eq!(mtime(&ws.lib_file(format!("2024/01/01/{PXL}.jpg"))), when);
}

#[test]
fn failing_midway_loses_nothing() {
    let ws = Workspace::new();
    let f23 = "PXL_20230101_000000000.jpg";
    let f24 = format!("{PXL}.jpg");
    let f25 = "PXL_20250101_000000000.jpg";
    photo().jpeg(ws.new_file(f23));
    photo().jpeg(ws.new_file(&f24));
    photo().jpeg(ws.new_file(f25));
    // The 2024 file can't be moved, as its year directory can't be created.
    let year = junk(ws.lib_file("2024"));
    let before = ws.snapshot();

    let output = ws.import(Failure);

    let mut library = moved(&before, &[(f23, &format!("2023/01/01/{f23}"))]);
    library.insert("2024".to_owned(), Some(common::contents(&year)));
    assert_eq!(
        ws.state(),
        State {
            new: moved(&before, &[(&f24, &f24), (f25, f25)]),
            library,
            quarantine: Tree::new(),
        },
    );
    assert_eq!(stdout(&output).lines().count(), 1);
}

#[test]
fn relative_paths() {
    let ws = Workspace::new();
    let name = format!("{PXL}.jpg");
    photo().jpeg(ws.new_file(&name));
    let before = ws.snapshot();

    let output = run_in(
        &ws.new_media(),
        Success,
        ["import", "-Q", "../quarantine", ".", "../library"],
    );

    assert_eq!(
        ws.state(),
        State {
            new: Tree::new(),
            library: moved(&before, &[(&name, &format!("2024/01/01/{name}"))]),
            quarantine: Tree::new(),
        },
    );
    let expected = Path::new("..")
        .join("library")
        .join("2024")
        .join("01")
        .join("01")
        .join(&name);
    assert_eq!(
        stdout(&output),
        format!("{name} -> {}\n", expected.display())
    );
}

#[test]
fn hard_link_in_library_refuses() {
    let ws = Workspace::new();
    let name = format!("{PXL}.jpg");
    let source = photo().jpeg(ws.new_file(&name));
    let link = ws.lib_file(format!("2024/01/01/{name}"));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::hard_link(&source, &link).unwrap();
    ws.assert_import_refuses("same file");
}

#[cfg(unix)]
#[test]
fn symlinks_in_new_media_refuse() {
    let ws = Workspace::new();
    let elsewhere = photo().jpeg(ws.root().join("elsewhere").join(format!("{PXL}.jpg")));
    std::os::unix::fs::symlink(&elsewhere, ws.new_file(format!("{PXL}.jpg"))).unwrap();
    ws.assert_import_refuses("symlink");
}

/// The real file mustn't be trashed as a "duplicate" of a link to itself.
#[cfg(unix)]
#[test]
fn symlink_in_library_refuses() {
    let ws = Workspace::new();
    let name = format!("{PXL}.jpg");
    let source = photo().jpeg(ws.new_file(&name));
    let link = ws.lib_file(format!("2024/01/01/{name}"));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&source, &link).unwrap();
    ws.assert_import_refuses("symlink");
}

/// A directory on a different filesystem than the workspace, if there is one.
#[cfg(unix)]
fn other_filesystem(than: &Path) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let device = fs::metadata(than).unwrap().dev();
    std::env::var_os("PHOTOGRAPHY_TEST_OTHER_FS")
        .map(std::path::PathBuf::from)
        .into_iter()
        .chain([std::path::PathBuf::from("/dev/shm")])
        .find(|candidate| fs::metadata(candidate).is_ok_and(|m| m.is_dir() && m.dev() != device))
}

#[cfg(unix)]
#[test]
fn imports_across_filesystems() {
    let ws = Workspace::new();
    let Some(other) = other_filesystem(ws.root()) else {
        assert!(
            !std::env::var("PHOTOGRAPHY_TEST_REQUIRE_OTHER_FS")
                .is_ok_and(|value| !value.is_empty() && value != "0"),
            "PHOTOGRAPHY_TEST_REQUIRE_OTHER_FS is set, but no other filesystem was found",
        );
        eprintln!(
            "skipping: no other filesystem available. \
             Set PHOTOGRAPHY_TEST_OTHER_FS to a directory on one."
        );
        return;
    };
    let directory = tempfile::tempdir_in(other).unwrap();
    fs::remove_dir(ws.new_media()).unwrap();
    std::os::unix::fs::symlink(directory.path(), ws.new_media()).unwrap();

    let when = utc(2024, 1, 1, 20, 9, 10);
    let name = format!("{PXL}.jpg");
    photo().mtime(when).jpeg(ws.new_file(&name));
    common::junk_with_mtime(ws.new_file("sub/.DS_Store"), when);
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(tree(directory.path()), files! {"sub/" => None});
    assert_eq!(
        tree(&ws.library()),
        moved(&before, &[(&name, &format!("2024/01/01/{name}"))]),
    );
    assert_eq!(
        tree(&ws.quarantine()),
        moved(&before, &[("sub/.DS_Store", "trash/sub/.DS_Store")]),
    );
    assert_eq!(mtime(&ws.lib_file(format!("2024/01/01/{name}"))), when);
}

#[test]
fn apple_double_files_move_before_siblings() {
    let ws = Workspace::new();
    let ds_store = junk(ws.new_file(".DS_Store"));
    let apple_double = junk(ws.new_file("._.DS_Store"));

    let output = ws.import(Success);

    let expected = [
        format!(
            "{} -> {}",
            apple_double.display(),
            ws.quarantine()
                .join("confirm")
                .join("trash")
                .join("_.DS_Store")
                .display(),
        ),
        format!(
            "{} -> {}",
            ds_store.display(),
            ws.quarantine().join("trash").join(".DS_Store").display(),
        ),
    ];
    assert_eq!(stdout(&output).lines().collect::<Vec<_>>(), expected);
}

#[test]
fn empty_and_all_zero_videos_refuse() {
    for bytes in [vec![], vec![0u8; 4], vec![0u8; 512]] {
        let ws = Workspace::new();
        let bad = "PXL_20240101_000000000.mp4";
        fs::write(ws.new_file(bad), &bytes).unwrap();
        photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
        ws.assert_import_refuses(bad);
    }
}

#[test]
fn empty_path_argument_refuses() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    let quarantine = ws.quarantine();
    let library = ws.library();
    run_in(
        &ws.new_media(),
        Failure,
        [
            Path::new("import"),
            Path::new("-Q"),
            &quarantine,
            Path::new(""),
            &library,
        ],
    );
    assert_eq!(tree(&ws.library()), Tree::new());
}

#[test]
fn quarantine_inside_new_media_or_library_refuses() {
    let ws = Workspace::new();
    photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    let before = ws.state();

    for bad_q in [
        ws.new_file("q"),
        ws.new_file("sub/q"),
        ws.new_file("nonexistent/../q"),
        ws.lib_file("q"),
        ws.lib_file("2024/q"),
        ws.lib_file("nonexistent/../q"),
    ] {
        let output = ws.run(
            Failure,
            [
                Path::new("import"),
                Path::new("-Q"),
                &bad_q,
                &ws.new_media(),
                &ws.library(),
            ],
        );
        assert!(stderr(&output).contains("inside"), "{}", stderr(&output));
        assert_eq!(ws.state(), before);
    }
}

#[test]
fn same_new_media_and_library_and_non_dir_args_refuse() {
    let ws = Workspace::new();
    let file = photo().jpeg(ws.new_file(format!("{PXL}.jpg")));
    let quarantine = ws.quarantine();
    let new = ws.new_media();
    let lib = ws.library();

    // Same directory for new_media and library
    let output = ws.run(
        Failure,
        [
            Path::new("import"),
            Path::new("-Q"),
            &quarantine,
            &new,
            &new,
        ],
    );
    assert!(stderr(&output).contains("inside"), "{}", stderr(&output));

    // File passed where directory expected
    let output = ws.run(
        Failure,
        [
            Path::new("import"),
            Path::new("-Q"),
            &quarantine,
            &file,
            &lib,
        ],
    );
    assert!(
        stderr(&output).contains("not a directory"),
        "{}",
        stderr(&output),
    );

    // Existing file at quarantine path
    junk(&quarantine);
    let output = ws.import(Failure);
    assert!(
        stderr(&output).contains("already exists"),
        "{}",
        stderr(&output),
    );
    fs::remove_file(&quarantine).unwrap();

    // Broken symlink at quarantine path
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(ws.root().join("missing"), &quarantine).unwrap();
        let output = ws.import(Failure);
        assert!(
            stderr(&output).contains("already exists"),
            "{}",
            stderr(&output),
        );
    }
}

#[test]
fn raw_missing_gps_in_subdirectory_preserves_parent() {
    let ws = Workspace::new();
    let cover = format!("DCIM/Camera/{PXL}.RAW-01.MP.COVER.jpg");
    let original = format!("DCIM/Camera/{PXL}.RAW-02.ORIGINAL.dng");
    photo().gps(40.7, -74.0).jpeg(ws.new_file(&cover));
    photo().dng(ws.new_file(&original));
    let before = ws.snapshot();

    ws.import(Success);

    assert_eq!(
        ws.state(),
        State {
            new: files! {"DCIM/Camera/" => None},
            library: Tree::new(),
            quarantine: moved(
                &before,
                &[
                    (
                        &cover,
                        &format!(
                            "confirm/keep/exif-pairs/DCIM/Camera/{PXL}/{PXL}.RAW-01.MP.COVER.jpg"
                        ),
                    ),
                    (
                        &original,
                        &format!(
                            "confirm/keep/exif-pairs/DCIM/Camera/{PXL}/{PXL}.RAW-02.ORIGINAL.dng"
                        ),
                    ),
                ],
            ),
        },
    );
}

#[test]
fn tilde_copy_of_raw_cover_with_gps_missing_from_raw_is_quarantined() {
    let ws = Workspace::new();
    let cover_tilde = format!("{PXL}.RAW-01.MP.COVER~2.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo().gps(40.7, -74.0).jpeg(ws.new_file(&cover_tilde));
    photo().dng(ws.new_file(&original));

    ws.assert_import(
        &[],
        &[
            (
                &cover_tilde,
                &format!("confirm/keep/exif-pairs/{PXL}/{cover_tilde}"),
            ),
            (
                &original,
                &format!("confirm/keep/exif-pairs/{PXL}/{original}"),
            ),
        ],
    );
}

#[test]
fn unicode_normalization_collisions_refuse() {
    let ws = Workspace::new();
    // NFC ("é") vs NFD ("e\u{0301}") in two subdirectories.
    photo().jpeg(ws.new_file(format!("a/{PXL}_caf\u{00e9}.jpg")));
    photo().jpeg(ws.new_file(format!("b/{PXL}_cafe\u{0301}.jpg")));
    ws.assert_import_refuses("would also be moved");
}

#[test]
fn file_vs_directory_destination_collision_refuses() {
    let ws = Workspace::new();
    junk(ws.new_file("..a"));
    photo().jpeg(ws.new_file(".a/foo.jpg"));
    ws.assert_import_refuses("as a directory");
}

#[test]
fn tilde_unknown_extension_is_refused_not_trashed() {
    let ws = Workspace::new();
    let weird = format!("{PXL}.RAW-01.MP.COVER~2.txt");
    photo().dng(ws.new_file(format!("{PXL}.RAW-02.ORIGINAL.dng")));
    junk(ws.new_file(&weird));
    ws.assert_import_refuses(&weird);
}

#[cfg(unix)]
#[test]
fn non_utf8_filename_refuses() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let ws = Workspace::new();
    let bad = ws.new_file(OsStr::from_bytes(b"bad_\xff.jpg"));
    // macOS APFS rejects non-UTF-8 filenames at creation time; skip if the OS
    // itself won't let us create one.
    if fs::write(&bad, b"junk").is_err() {
        return;
    }
    ws.assert_import_refuses("UTF-8");
}

#[cfg(unix)]
#[test]
fn non_utf8_directory_refuses() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let ws = Workspace::new();
    let bad_dir = ws.new_file(OsStr::from_bytes(b"bad_\xff"));
    if fs::create_dir(&bad_dir).is_err() {
        return;
    }
    junk(bad_dir.join(".hidden.jpg"));
    ws.assert_import_refuses("UTF-8");
}

#[cfg(unix)]
#[test]
fn fifo_in_new_media_refuses() {
    let ws = Workspace::new();
    let fifo = ws.new_file("pipe.jpg");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let output = ws.import(Failure);
    assert!(
        stderr(&output).contains("regular file"),
        "{}",
        stderr(&output)
    );
    assert!(fs::symlink_metadata(&fifo).is_ok());
}

#[test]
fn help() {
    let ws = Workspace::new();
    let output = ws.run(Success, ["import", "--help"]);
    assert!(stdout(&output).contains("--dry-run"));
}
