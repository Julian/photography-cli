//! The `photography import` command, run as a black box.

mod common;

use std::fs;
use std::path::Path;

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp, civil};

use common::{
    Failure, PXL, State, Success, Tree, Workspace, junk, junk_with_mtime, moved, mtime, photo,
    recently, run_in, stderr, stdout, tree, utc, video,
};

fn naive(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> civil::DateTime {
    civil::DateTime::new(year, month, day, hour, minute, second, 0).unwrap()
}

/// Nothing at all.
fn nothing() -> Tree {
    Tree::new()
}

/// Check the import refuses to do anything, mentioning `needle`.
fn assert_refuses(workspace: &Workspace, needle: &str) {
    let before = workspace.state();
    let output = workspace.import(Failure);
    assert!(
        stderr(&output).contains(needle),
        "{needle:?} not in:\n{}",
        stderr(&output)
    );
    assert_eq!(workspace.state(), before);
}

#[test]
fn imports_photo_by_filename_date() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(&format!("{PXL}.jpg"), &format!("2024/01/01/{PXL}.jpg"))]
            ),
            quarantine: nothing(),
        },
    );
}

#[test]
fn imports_several() {
    let workspace = Workspace::new();
    let new = workspace.new_media();
    photo().dng(new.join("PXL_20250101_151542487.RAW-02.ORIGINAL.dng"));
    photo().jpeg(new.join("PXL_20231231_235959999.jpg"));
    video().mp4(new.join("PXL_20240115_101010101.mp4"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[
                    (
                        "PXL_20231231_235959999.jpg",
                        "2023/12/31/PXL_20231231_235959999.jpg"
                    ),
                    (
                        "PXL_20240115_101010101.mp4",
                        "2024/01/15/PXL_20240115_101010101.mp4"
                    ),
                    (
                        "PXL_20250101_151542487.RAW-02.ORIGINAL.dng",
                        "2025/01/01/PXL_20250101_151542487.RAW-02.ORIGINAL.dng",
                    ),
                ],
            ),
            quarantine: nothing(),
        },
    );
}

#[test]
fn prints_each_move() {
    let workspace = Workspace::new();
    let new = workspace.new_media();
    photo().jpeg(new.join("PXL_20240102_000000000.jpg"));
    photo().jpeg(new.join(format!("{PXL}.jpg")));
    let ds_store = junk(new.join(".DS_Store"));

    let output = workspace.import(Success);

    let library = workspace.library();
    let expected = [
        format!(
            "{} -> {}",
            ds_store.display(),
            workspace
                .quarantine()
                .join("trash")
                .join(".DS_Store")
                .display()
        ),
        format!(
            "{} -> {}",
            new.join(format!("{PXL}.jpg")).display(),
            library
                .join("2024")
                .join("01")
                .join("01")
                .join(format!("{PXL}.jpg"))
                .display(),
        ),
        format!(
            "{} -> {}",
            new.join("PXL_20240102_000000000.jpg").display(),
            library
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
    let workspace = Workspace::new();
    photo()
        .taken(naive(2023, 5, 6, 10, 0, 0))
        .mtime(recently())
        .jpeg(workspace.new_media().join("DSC_0001.JPG"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[("DSC_0001.JPG", "2023/05/06/DSC_0001.JPG")]),
            quarantine: nothing(),
        },
    );
}

#[test]
fn uses_exif_date_with_unknown_filename_scheme() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2019:07:08 09:10:11")
        .mtime(recently())
        .jpeg(workspace.new_media().join("IMG_1234.JPG"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[("IMG_1234.JPG", "2019/07/08/IMG_1234.JPG")]),
            quarantine: nothing(),
        },
    );
}

#[test]
fn exif_date_on_dng() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2019:07:08 09:10:11")
        .mtime(recently())
        .dng(workspace.new_media().join("DSC_0001.DNG"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[("DSC_0001.DNG", "2019/07/08/DSC_0001.DNG")]),
            quarantine: nothing(),
        },
    );
}

/// 10pm at UTC-5 is the next day in UTC, which is when the mtime says.
///
/// They agree, and we prefer the (local) metadata date to file the photo.
#[test]
fn exif_offset_is_respected() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2023:05:06 22:00:00")
        .offset("-05:00")
        .mtime(utc(2023, 5, 7, 3, 0, 0))
        .jpeg(workspace.new_media().join("DSC_0002.jpg"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[("DSC_0002.jpg", "2023/05/06/DSC_0002.jpg")]),
            quarantine: nothing(),
        },
    );
}

#[test]
fn non_ascii_exif_offsets_are_ignored() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2023:05:06 10:00:00")
        .offset(b"\xff:00")
        .mtime(recently())
        .jpeg(workspace.new_media().join("DSC_0001.jpg"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[("DSC_0001.jpg", "2023/05/06/DSC_0001.jpg")]),
            quarantine: nothing(),
        },
    );
}

#[test]
fn bogus_exif_dates_are_ignored() {
    for taken in [
        "0000:00:00 00:00:00",
        "",
        "    :  :     :  :  ",
        "1970:01:01 00:00:00",
    ] {
        let workspace = Workspace::new();
        photo()
            .taken_raw(taken)
            .mtime(recently())
            .jpeg(workspace.new_media().join("DSC_0003.jpg"));
        let before = workspace.snapshot();

        workspace.import(Success);

        assert_eq!(
            workspace.state(),
            State {
                new: nothing(),
                library: nothing(),
                quarantine: moved(&before, &[("DSC_0003.jpg", "keep/DSC_0003.jpg")]),
            },
            "{taken:?}",
        );
    }
}

#[test]
fn exif_date_in_the_future_is_ignored() {
    let workspace = Workspace::new();
    let future = Timestamp::now() + SignedDuration::from_hours(400 * 24);
    photo()
        .taken(Offset::UTC.to_datetime(future))
        .mtime(recently())
        .jpeg(workspace.new_media().join("DSC_0003.jpg"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: nothing(),
            quarantine: moved(&before, &[("DSC_0003.jpg", "keep/DSC_0003.jpg")]),
        },
    );
}

#[test]
fn uses_video_creation_time() {
    for version_1 in [false, true] {
        let workspace = Workspace::new();
        let mut clip = video()
            .created(utc(2022, 8, 9, 10, 11, 12))
            .mtime(recently());
        if version_1 {
            clip = clip.version_1();
        }
        clip.mp4(workspace.new_media().join("clip.MOV"));
        let before = workspace.snapshot();

        workspace.import(Success);

        assert_eq!(
            workspace.state(),
            State {
                new: nothing(),
                library: moved(&before, &[("clip.MOV", "2022/08/09/clip.MOV")]),
                quarantine: nothing(),
            },
        );
    }
}

#[test]
fn video_without_creation_time_is_quarantined() {
    let workspace = Workspace::new();
    video()
        .mtime(recently())
        .mp4(workspace.new_media().join("clip.mp4"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: nothing(),
            quarantine: moved(&before, &[("clip.mp4", "keep/clip.mp4")]),
        },
    );
}

#[test]
fn old_mtime_is_trusted() {
    let workspace = Workspace::new();
    photo()
        .mtime(utc(2024, 1, 2, 12, 0, 0))
        .jpeg(workspace.new_media().join("DSC_image.JPG"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[("DSC_image.JPG", "2024/01/02/DSC_image.JPG")]),
            quarantine: nothing(),
        },
    );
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
        let workspace = Workspace::new();
        photo()
            .mtime(mtime)
            .jpeg(workspace.new_media().join("DSC_image.JPG"));
        let before = workspace.snapshot();

        workspace.import(Success);

        assert_eq!(
            workspace.state(),
            State {
                new: nothing(),
                library: nothing(),
                quarantine: moved(&before, &[("DSC_image.JPG", "keep/DSC_image.JPG")]),
            },
            "{mtime}",
        );
    }
}

#[test]
fn conflicting_dates_are_quarantined() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(workspace.new_media().join("PXL_20240301_120000000.jpg"));
    let before = workspace.snapshot();

    let output = workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: nothing(),
            quarantine: moved(
                &before,
                &[(
                    "PXL_20240301_120000000.jpg",
                    "keep/PXL_20240301_120000000.jpg"
                )],
            ),
        },
    );
    assert!(
        stderr(&output).contains("dates disagree"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn filename_date_is_trusted_when_earliest() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2024:03:01 12:00:00")
        .jpeg(workspace.new_media().join("PXL_20240101_120000000.jpg"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(
                    "PXL_20240101_120000000.jpg",
                    "2024/01/01/PXL_20240101_120000000.jpg"
                )],
            ),
            quarantine: nothing(),
        },
    );
}

#[test]
fn nearby_dates_use_the_earliest() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2024:01:02 01:00:00")
        .mtime(utc(2024, 1, 1, 23, 0, 0))
        .jpeg(workspace.new_media().join("DSC_0004.jpg"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[("DSC_0004.jpg", "2024/01/01/DSC_0004.jpg")]),
            quarantine: nothing(),
        },
    );
}

#[test]
fn android_style_filename_dates() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join("IMG-20230405-WA0001.jpg"));
    video().mp4(workspace.new_media().join("VID_20230406_101010.mp4"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[
                    (
                        "IMG-20230405-WA0001.jpg",
                        "2023/04/05/IMG-20230405-WA0001.jpg"
                    ),
                    (
                        "VID_20230406_101010.mp4",
                        "2023/04/06/VID_20230406_101010.mp4"
                    ),
                ],
            ),
            quarantine: nothing(),
        },
    );
}

#[test]
fn invalid_filename_date_is_quarantined() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join("PXL_20231301_151542487.jpg")); // month 13
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: nothing(),
            quarantine: moved(
                &before,
                &[(
                    "PXL_20231301_151542487.jpg",
                    "keep/PXL_20231301_151542487.jpg"
                )],
            ),
        },
    );
}

#[test]
fn numeric_and_uuid_names_are_quarantined() {
    let workspace = Workspace::new();
    let uuid = "550e8400-e29b-41d4-a716-446655440000";
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(workspace.new_media().join("12345678.jpg"));
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(workspace.new_media().join(format!("{uuid}.jpg")));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: nothing(),
            quarantine: moved(
                &before,
                &[
                    ("12345678.jpg", "keep/12345678.jpg"),
                    (&format!("{uuid}.jpg"), &format!("keep/{uuid}.jpg")),
                ],
            ),
        },
    );
}

#[test]
fn dotfiles() {
    let workspace = Workspace::new();
    let new = workspace.new_media();
    junk(new.join(".DS_Store"));
    junk(new.join("sub").join(".DS_Store"));
    photo().jpeg(new.join(".hidden.jpg"));
    junk(new.join("sub").join("..weird"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: files! {"sub/" => None},
            library: nothing(),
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
    let workspace = Workspace::new();
    let new = workspace.new_media();
    photo().jpeg(new.join("DCIM/.thumbnails").join(format!("{PXL}.jpg")));
    junk(new.join("DCIM/.thumbnails/.DS_Store"));
    photo().jpeg(new.join(".hidden/deeper/1234.jpg"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: files! {"DCIM/.thumbnails/" => None, ".hidden/deeper/" => None},
            library: nothing(),
            quarantine: moved(
                &before,
                &[
                    (
                        &format!("DCIM/.thumbnails/{PXL}.jpg"),
                        &format!("confirm/trash/DCIM/thumbnails/{PXL}.jpg"),
                    ),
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
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    photo().jpeg(workspace.new_media().join(format!("{PXL}~2.jpg")));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(&format!("{PXL}.jpg"), &format!("2024/01/01/{PXL}.jpg"))]
            ),
            quarantine: moved(
                &before,
                &[(&format!("{PXL}~2.jpg"), &format!("trash/{PXL}~2.jpg"))]
            ),
        },
    );
}

#[test]
fn tilde_copy_with_different_case_extension_on_case_insensitive_fs() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.JPG")));
    // Only test the case-insensitive filesystem scenario where PXL.jpg resolves
    // to PXL.JPG on disk.
    if !workspace.new_media().join(format!("{PXL}.jpg")).is_file() {
        return;
    }
    photo().jpeg(workspace.new_media().join(format!("{PXL}~2.jpg")));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(&format!("{PXL}.JPG"), &format!("2024/01/01/{PXL}.JPG"))]
            ),
            quarantine: moved(
                &before,
                &[(&format!("{PXL}~2.jpg"), &format!("trash/{PXL}~2.jpg"))]
            ),
        },
    );
}

#[test]
fn tilde_copy_of_a_raw_cover() {
    let workspace = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER~2.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo().jpeg(workspace.new_media().join(&cover));
    photo().dng(workspace.new_media().join(&original));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[(&original, &format!("2024/01/01/{original}"))]),
            quarantine: moved(&before, &[(&cover, &format!("trash/{cover}"))]),
        },
    );
}

#[test]
fn lonely_tilde_copy_refuses_to_import_anything() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}~2.jpg")));
    photo().jpeg(workspace.new_media().join("PXL_20240102_000000000.jpg"));
    assert_refuses(&workspace, &format!("{PXL}~2.jpg"));
}

#[test]
fn raw_is_preferred_over_its_jpeg() {
    let workspace = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo()
        .gps(40.7, -74.0)
        .jpeg(workspace.new_media().join(&cover));
    photo()
        .gps(40.7, -74.0)
        .dng(workspace.new_media().join(&original));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[(&original, &format!("2024/01/01/{original}"))]),
            quarantine: moved(&before, &[(&cover, &format!("trash/{cover}"))]),
        },
    );
}

#[test]
fn raw_is_preferred_over_its_jpeg_uppercase() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.JPG")));
    photo().dng(workspace.new_media().join(format!("{PXL}.DNG")));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(&format!("{PXL}.DNG"), &format!("2024/01/01/{PXL}.DNG"))]
            ),
            quarantine: moved(
                &before,
                &[(&format!("{PXL}.JPG"), &format!("trash/{PXL}.JPG"))]
            ),
        },
    );
}

/// `DSC_1.jpg` has no RAW, even though `DSC_10.dng` exists.
#[test]
fn raw_lookup_is_by_exact_stem() {
    let workspace = Workspace::new();
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .jpeg(workspace.new_media().join("DSC_1.jpg"));
    photo()
        .taken_raw("2024:01:01 12:00:00")
        .dng(workspace.new_media().join("DSC_10.dng"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[
                    ("DSC_1.jpg", "2024/01/01/DSC_1.jpg"),
                    ("DSC_10.dng", "2024/01/01/DSC_10.dng")
                ],
            ),
            quarantine: nothing(),
        },
    );
}

#[test]
fn raw_missing_gps_data_is_quarantined_with_its_jpeg() {
    let workspace = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo()
        .gps(40.7, -74.0)
        .jpeg(workspace.new_media().join(&cover));
    photo().dng(workspace.new_media().join(&original));
    let before = workspace.snapshot();

    workspace.import(Success);

    let pair = format!("confirm/keep/exif-pairs/{PXL}");
    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: nothing(),
            quarantine: moved(
                &before,
                &[
                    (&cover, &format!("{pair}/{cover}")),
                    (&original, &format!("{pair}/{original}"))
                ],
            ),
        },
    );
}

#[test]
fn raw_missing_only_gps_direction_is_fine() {
    let workspace = Workspace::new();
    photo()
        .gps(1.0, 2.0)
        .gps_direction()
        .jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    photo()
        .gps(1.0, 2.0)
        .dng(workspace.new_media().join(format!("{PXL}.dng")));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(&format!("{PXL}.dng"), &format!("2024/01/01/{PXL}.dng"))]
            ),
            quarantine: moved(
                &before,
                &[(&format!("{PXL}.jpg"), &format!("trash/{PXL}.jpg"))]
            ),
        },
    );
}

#[test]
fn multiple_raws_for_one_jpeg_refuses() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    photo().dng(workspace.new_media().join(format!("{PXL}.dng")));
    photo().dng(
        workspace
            .new_media()
            .join(format!("{PXL}.RAW-02.ORIGINAL.dng")),
    );
    assert_refuses(&workspace, &format!("{PXL}.jpg"));
}

#[test]
fn long_exposure_cover_is_trashed() {
    let workspace = Workspace::new();
    let cover = format!("{PXL}.LONG_EXPOSURE-01.COVER.jpg");
    let original = format!("{PXL}.LONG_EXPOSURE-02.ORIGINAL.jpg");
    photo().jpeg(workspace.new_media().join(&cover));
    photo().jpeg(workspace.new_media().join(&original));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[(&original, &format!("2024/01/01/{original}"))]),
            quarantine: moved(&before, &[(&cover, &format!("trash/{cover}"))]),
        },
    );
}

#[test]
fn chains_of_duplicates() {
    let workspace = Workspace::new();
    let names = [
        format!("{PXL}.DNG"),
        format!("{PXL}.JPG"),
        format!("{PXL}~2.JPG"),
        format!("{PXL}~3.JPG"),
    ];
    photo().dng(workspace.new_media().join(&names[0]));
    for name in &names[1..] {
        photo().jpeg(workspace.new_media().join(name));
    }
    let before = workspace.snapshot();

    workspace.import(Success);

    let trashed: Vec<(String, String)> = names[1..]
        .iter()
        .map(|name| (name.clone(), format!("trash/{name}")))
        .collect();
    let trashed: Vec<(&str, &str)> = trashed
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(&before, &[(&names[0], &format!("2024/01/01/{}", names[0]))]),
            quarantine: moved(&before, &trashed),
        },
    );
}

#[test]
fn unknown_file_types_refuse() {
    for name in ["notes.txt", "PXL_20240101_000000000.heic"] {
        let workspace = Workspace::new();
        junk(workspace.new_media().join(name));
        photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
        assert_refuses(&workspace, name);
    }
}

#[test]
fn corrupt_files_refuse() {
    for suffix in [".jpg", ".dng", ".mp4"] {
        let workspace = Workspace::new();
        let name = format!("PXL_20240101_000000000{suffix}");
        junk(workspace.new_media().join(&name));
        photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
        assert_refuses(&workspace, &name);
    }
}

#[test]
fn already_imported_identical_files_are_trashed() {
    let workspace = Workspace::new();
    let source = photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    photo().jpeg(workspace.new_media().join(format!("{PXL}~2.jpg")));
    let existing = workspace.library().join(format!("2024/01/01/{PXL}.jpg"));
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::copy(&source, &existing).unwrap();
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(&format!("{PXL}.jpg"), &format!("2024/01/01/{PXL}.jpg"))]
            ),
            quarantine: moved(
                &before,
                &[
                    (&format!("{PXL}.jpg"), &format!("trash/{PXL}.jpg")),
                    (&format!("{PXL}~2.jpg"), &format!("trash/{PXL}~2.jpg")),
                ],
            ),
        },
    );
}

#[test]
fn already_imported_different_files_refuse() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    photo().jpeg(workspace.library().join(format!("2024/01/01/{PXL}.jpg")));
    assert_refuses(&workspace, &format!("{PXL}.jpg"));
}

#[test]
fn colliding_destinations_refuse() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join("a").join(format!("{PXL}.jpg")));
    photo().jpeg(workspace.new_media().join("b").join(format!("{PXL}.jpg")));
    assert_refuses(&workspace, &format!("{PXL}.jpg"));
}

#[test]
fn destinations_differing_only_by_case_refuse() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join("a").join(format!("{PXL}.jpg")));
    photo().jpeg(workspace.new_media().join("b").join(format!("{PXL}.JPG")));
    assert_refuses(&workspace, &format!("{PXL}.JPG"));
}

#[test]
fn leftover_partial_copies_refuse() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    junk(
        workspace
            .library()
            .join(format!("2024/01/01/.{PXL}.jpg.partial")),
    );
    assert_refuses(&workspace, "partial");
}

#[test]
fn subdirectories() {
    let workspace = Workspace::new();
    photo().jpeg(
        workspace
            .new_media()
            .join("DCIM/Camera")
            .join(format!("{PXL}.jpg")),
    );
    junk(workspace.new_media().join("DCIM/.DS_Store"));
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(
        workspace.state(),
        State {
            new: files! {"DCIM/Camera/" => None},
            library: moved(
                &before,
                &[(
                    &format!("DCIM/Camera/{PXL}.jpg"),
                    &format!("2024/01/01/{PXL}.jpg")
                )],
            ),
            quarantine: moved(&before, &[("DCIM/.DS_Store", "trash/DCIM/.DS_Store")]),
        },
    );
}

#[test]
fn dry_run_moves_nothing() {
    let workspace = Workspace::new();
    let new = workspace.new_media();
    photo().jpeg(new.join(format!("{PXL}.jpg")));
    photo().jpeg(new.join(format!("{PXL}~2.jpg")));
    photo().mtime(recently()).jpeg(new.join("DSC_0001.jpg"));
    junk(new.join(".DS_Store"));
    let before = workspace.state();

    let dry = workspace.import_with(Success, &["--dry-run"]);
    assert_eq!(workspace.state(), before);

    let real = workspace.import(Success);
    assert_ne!(workspace.state(), before);
    assert_eq!(stdout(&dry), stdout(&real));
    assert_eq!(stdout(&dry).lines().count(), 4);
}

#[test]
fn quarantine_must_not_already_exist() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    fs::create_dir(workspace.quarantine()).unwrap();
    assert_refuses(&workspace, "already exists");
}

#[test]
fn library_must_exist() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    fs::remove_dir(workspace.library()).unwrap();
    assert_refuses(&workspace, "does not exist");
    assert!(!workspace.library().exists());
}

#[test]
fn library_inside_new_media_refuses() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let library = workspace.new_media().join("library");
    fs::create_dir(&library).unwrap();
    let before = workspace.state();

    let quarantine = workspace.quarantine();
    let args = [
        Path::new("import"),
        Path::new("-Q"),
        &quarantine,
        &workspace.new_media(),
        &library,
    ];
    workspace.run(Failure, args);

    assert_eq!(workspace.state(), before);
}

#[test]
fn new_media_inside_library_refuses() {
    let workspace = Workspace::new();
    let new = workspace.library().join("incoming");
    photo().jpeg(new.join(format!("{PXL}.jpg")));
    let before = workspace.state();

    let quarantine = workspace.quarantine();
    let library = workspace.library();
    let args = [
        Path::new("import"),
        Path::new("-Q"),
        &quarantine,
        &new,
        &library,
    ];
    workspace.run(Failure, args);

    assert_eq!(workspace.state(), before);
}

#[test]
fn nothing_to_import() {
    let workspace = Workspace::new();
    workspace.import(Success);
    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: nothing(),
            quarantine: nothing()
        },
    );
}

#[test]
fn mtimes_are_preserved() {
    let workspace = Workspace::new();
    let when = utc(2024, 1, 1, 20, 9, 10);
    photo()
        .mtime(when)
        .jpeg(workspace.new_media().join(format!("{PXL}.jpg")));

    workspace.import(Success);

    assert_eq!(
        mtime(&workspace.library().join(format!("2024/01/01/{PXL}.jpg"))),
        when
    );
}

#[test]
fn failing_midway_loses_nothing() {
    let workspace = Workspace::new();
    let new = workspace.new_media();
    photo().jpeg(new.join("PXL_20230101_000000000.jpg"));
    photo().jpeg(new.join(format!("{PXL}.jpg")));
    photo().jpeg(new.join("PXL_20250101_000000000.jpg"));
    // The 2024 file can't be moved, as its year directory can't be created.
    let year = junk(workspace.library().join("2024"));
    let before = workspace.snapshot();

    let output = workspace.import(Failure);

    let mut library = moved(
        &before,
        &[(
            "PXL_20230101_000000000.jpg",
            "2023/01/01/PXL_20230101_000000000.jpg",
        )],
    );
    library.insert("2024".to_owned(), Some(common::contents(&year)));
    assert_eq!(
        workspace.state(),
        State {
            new: moved(
                &before,
                &[
                    (&format!("{PXL}.jpg"), &format!("{PXL}.jpg")),
                    ("PXL_20250101_000000000.jpg", "PXL_20250101_000000000.jpg"),
                ],
            ),
            library,
            quarantine: nothing(),
        },
    );
    assert_eq!(stdout(&output).lines().count(), 1);
}

#[test]
fn relative_paths() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let before = workspace.snapshot();

    let output = run_in(
        &workspace.new_media(),
        Success,
        ["import", "-Q", "../quarantine", ".", "../library"],
    );

    assert_eq!(
        workspace.state(),
        State {
            new: nothing(),
            library: moved(
                &before,
                &[(&format!("{PXL}.jpg"), &format!("2024/01/01/{PXL}.jpg"))]
            ),
            quarantine: nothing(),
        },
    );
    let destination = Path::new("..")
        .join("library")
        .join("2024")
        .join("01")
        .join("01");
    assert_eq!(
        stdout(&output),
        format!(
            "{PXL}.jpg -> {}\n",
            destination.join(format!("{PXL}.jpg")).display()
        ),
    );
}

#[test]
fn hard_link_in_library_refuses() {
    let workspace = Workspace::new();
    let source = photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let link = workspace.library().join(format!("2024/01/01/{PXL}.jpg"));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::hard_link(&source, &link).unwrap();
    assert_refuses(&workspace, "same file");
}

#[cfg(unix)]
#[test]
fn symlinks_in_new_media_refuse() {
    let workspace = Workspace::new();
    let elsewhere = photo().jpeg(
        workspace
            .root()
            .join("elsewhere")
            .join(format!("{PXL}.jpg")),
    );
    std::os::unix::fs::symlink(&elsewhere, workspace.new_media().join(format!("{PXL}.jpg")))
        .unwrap();
    assert_refuses(&workspace, "symlink");
}

/// The real file mustn't be trashed as a "duplicate" of a link to itself.
#[cfg(unix)]
#[test]
fn symlink_in_library_refuses() {
    let workspace = Workspace::new();
    let source = photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let link = workspace.library().join(format!("2024/01/01/{PXL}.jpg"));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&source, &link).unwrap();
    assert_refuses(&workspace, "symlink");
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
    let workspace = Workspace::new();
    let Some(other) = other_filesystem(workspace.root()) else {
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
    fs::remove_dir(workspace.new_media()).unwrap();
    std::os::unix::fs::symlink(directory.path(), workspace.new_media()).unwrap();

    let when = utc(2024, 1, 1, 20, 9, 10);
    photo()
        .mtime(when)
        .jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    junk_with_mtime(workspace.new_media().join("sub/.DS_Store"), when);
    let before = workspace.snapshot();

    workspace.import(Success);

    assert_eq!(tree(directory.path()), files! {"sub/" => None});
    assert_eq!(
        tree(&workspace.library()),
        moved(
            &before,
            &[(&format!("{PXL}.jpg"), &format!("2024/01/01/{PXL}.jpg"))]
        ),
    );
    assert_eq!(
        tree(&workspace.quarantine()),
        moved(&before, &[("sub/.DS_Store", "trash/sub/.DS_Store")]),
    );
    assert_eq!(
        mtime(&workspace.library().join(format!("2024/01/01/{PXL}.jpg"))),
        when
    );
}

#[test]
fn apple_double_files_move_before_siblings() {
    let workspace = Workspace::new();
    let new = workspace.new_media();
    let ds_store = junk(new.join(".DS_Store"));
    let apple_double = junk(new.join("._.DS_Store"));

    let output = workspace.import(Success);

    let expected = [
        format!(
            "{} -> {}",
            apple_double.display(),
            workspace
                .quarantine()
                .join("confirm")
                .join("trash")
                .join("_.DS_Store")
                .display(),
        ),
        format!(
            "{} -> {}",
            ds_store.display(),
            workspace
                .quarantine()
                .join("trash")
                .join(".DS_Store")
                .display(),
        ),
    ];
    assert_eq!(stdout(&output).lines().collect::<Vec<_>>(), expected);
}

#[test]
fn empty_and_all_zero_videos_refuse() {
    for bytes in [vec![], vec![0u8; 4], vec![0u8; 512]] {
        let workspace = Workspace::new();
        let bad = workspace.new_media().join("PXL_20240101_000000000.mp4");
        fs::write(&bad, &bytes).unwrap();
        photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
        assert_refuses(&workspace, "PXL_20240101_000000000.mp4");
    }
}

#[test]
fn empty_path_argument_refuses() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let quarantine = workspace.quarantine();
    let library = workspace.library();
    let args = [
        Path::new("import"),
        Path::new("-Q"),
        &quarantine,
        Path::new(""),
        &library,
    ];
    run_in(&workspace.new_media(), Failure, args);
    assert_eq!(tree(&workspace.library()), nothing());
}

#[test]
fn quarantine_inside_new_media_or_library_refuses() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let before = workspace.state();

    for bad_q in [
        workspace.new_media().join("q"),
        workspace.new_media().join("sub/q"),
        workspace.library().join("q"),
        workspace.library().join("2024/q"),
    ] {
        let args = [
            Path::new("import"),
            Path::new("-Q"),
            &bad_q,
            &workspace.new_media(),
            &workspace.library(),
        ];
        let output = workspace.run(Failure, args);
        assert!(stderr(&output).contains("inside"), "{}", stderr(&output));
        assert_eq!(workspace.state(), before);
    }
}

#[test]
fn unicode_normalization_collisions_refuse() {
    let workspace = Workspace::new();
    // NFC ("é") vs NFD ("e\u{0301}") in two subdirectories.
    photo().jpeg(
        workspace
            .new_media()
            .join("a")
            .join(format!("{PXL}_caf\u{00e9}.jpg")),
    );
    photo().jpeg(
        workspace
            .new_media()
            .join("b")
            .join(format!("{PXL}_cafe\u{0301}.jpg")),
    );
    assert_refuses(&workspace, "would also be moved");
}

#[test]
fn file_vs_directory_destination_collision_refuses() {
    let workspace = Workspace::new();
    junk(workspace.new_media().join("..a"));
    photo().jpeg(workspace.new_media().join(".a/foo.jpg"));
    assert_refuses(&workspace, "as a directory");
}

#[test]
fn tilde_unknown_extension_is_refused_not_trashed() {
    let workspace = Workspace::new();
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    let weird = format!("{PXL}.RAW-01.MP.COVER~2.txt");
    photo().dng(workspace.new_media().join(&original));
    junk(workspace.new_media().join(&weird));
    assert_refuses(&workspace, &weird);
}

#[cfg(unix)]
#[test]
fn non_utf8_filename_refuses() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let workspace = Workspace::new();
    let bad = workspace
        .new_media()
        .join(OsStr::from_bytes(b"bad_\xff.jpg"));
    // macOS APFS rejects non-UTF-8 filenames at creation time; skip if the OS
    // itself won't let us create one.
    if fs::write(&bad, b"junk").is_err() {
        return;
    }
    assert_refuses(&workspace, "UTF-8");
}

#[cfg(unix)]
#[test]
fn fifo_in_new_media_refuses() {
    let workspace = Workspace::new();
    let fifo = workspace.new_media().join("pipe.jpg");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let output = workspace.import(Failure);
    assert!(
        stderr(&output).contains("regular file"),
        "{}",
        stderr(&output)
    );
    assert!(fs::symlink_metadata(&fifo).is_ok());
}

#[test]
fn help() {
    let workspace = Workspace::new();
    let output = workspace.run(Success, ["import", "--help"]);
    assert!(stdout(&output).contains("--dry-run"));
}
