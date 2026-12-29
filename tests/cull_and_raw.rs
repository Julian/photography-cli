//! The `photography cull` and `photography raw` commands, run as black boxes.

mod common;

use std::path::Path;

use common::{
    Failure, PXL, State, Success, Tree, Workspace, junk, moved, photo, recently, stderr, stdout,
};

#[test]
fn cull_only_trashes_known_junk() {
    let workspace = Workspace::new();
    let new = workspace.new_media();
    photo().jpeg(new.join(format!("{PXL}.jpg")));
    photo().jpeg(new.join(format!("{PXL}~2.jpg")));
    photo().mtime(recently()).jpeg(new.join("DSC_0001.jpg"));
    photo().jpeg(new.join(".hidden.jpg"));
    junk(new.join("sub/.DS_Store"));
    let before = workspace.snapshot();

    let output = workspace.cull(Success);

    let mut remaining = moved(
        &before,
        &[
            (&format!("{PXL}.jpg"), &format!("{PXL}.jpg")),
            ("DSC_0001.jpg", "DSC_0001.jpg"),
            (".hidden.jpg", ".hidden.jpg"),
        ],
    );
    remaining.insert("sub/".to_owned(), None);
    assert_eq!(
        workspace.state(),
        State {
            new: remaining,
            library: Tree::new(),
            quarantine: moved(
                &before,
                &[
                    (&format!("{PXL}~2.jpg"), &format!("trash/{PXL}~2.jpg")),
                    ("sub/.DS_Store", "trash/sub/.DS_Store"),
                ],
            ),
        },
    );
    assert_eq!(stdout(&output).lines().count(), 2);
}

#[test]
fn cull_trashes_already_imported_files() {
    let workspace = Workspace::new();
    let source = workspace.new_media().join(format!("{PXL}.jpg"));
    photo().jpeg(&source);
    workspace.import(Success);
    let imported = workspace.library().join(format!("2024/01/01/{PXL}.jpg"));
    std::fs::copy(&imported, &source).unwrap();

    workspace.cull(Success);

    assert_eq!(common::tree(&workspace.new_media()), Tree::new());
    assert_eq!(
        common::tree(&workspace.quarantine()),
        files! {format!("trash/{PXL}.jpg") => Some(common::contents(&imported))},
    );
}

#[test]
fn cull_with_nothing_to_do_creates_nothing() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let before = workspace.state();

    workspace.cull(Success);

    assert_eq!(workspace.state(), before);
}

#[test]
fn cull_dry_run() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    let tilde = photo().jpeg(workspace.new_media().join(format!("{PXL}~2.jpg")));
    let before = workspace.state();

    let output = workspace.cull_with(Success, &["--dry-run"]);

    assert_eq!(workspace.state(), before);
    let destination = workspace
        .quarantine()
        .join("trash")
        .join(format!("{PXL}~2.jpg"));
    assert_eq!(
        stdout(&output),
        format!("{} -> {}\n", tilde.display(), destination.display())
    );
}

#[test]
fn cull_refuses_if_anything_is_confusing() {
    let workspace = Workspace::new();
    junk(workspace.new_media().join(".DS_Store"));
    junk(workspace.new_media().join("notes.txt"));
    let before = workspace.state();

    let output = workspace.cull(Failure);

    assert!(stderr(&output).contains("notes.txt"));
    assert_eq!(workspace.state(), before);
}

#[test]
fn cull_does_not_trash_raw_missing_data_pair() {
    let workspace = Workspace::new();
    let cover = format!("{PXL}.RAW-01.MP.COVER.jpg");
    let original = format!("{PXL}.RAW-02.ORIGINAL.dng");
    photo()
        .gps(40.7, -74.0)
        .jpeg(workspace.new_media().join(&cover));
    photo().dng(workspace.new_media().join(&original));
    let before = workspace.state();

    workspace.cull(Success);

    assert_eq!(workspace.state(), before);
}

#[test]
fn raw_finds_the_raw() {
    let workspace = Workspace::new();
    let jpeg = photo().jpeg(
        workspace
            .new_media()
            .join(format!("{PXL}.RAW-01.MP.COVER.jpg")),
    );
    let raw = photo().dng(
        workspace
            .new_media()
            .join(format!("{PXL}.RAW-02.ORIGINAL.dng")),
    );

    let output = workspace.run(Success, [Path::new("raw"), &jpeg]);

    assert_eq!(stdout(&output), format!("{}\n", raw.display()));
}

#[test]
fn raw_uppercase() {
    let workspace = Workspace::new();
    let jpeg = photo().jpeg(workspace.new_media().join(format!("{PXL}.JPG")));
    let raw = photo().dng(workspace.new_media().join(format!("{PXL}.DNG")));

    let output = workspace.run(Success, [Path::new("raw"), &jpeg]);

    assert_eq!(stdout(&output), format!("{}\n", raw.display()));
}

#[test]
fn raw_relative_path() {
    let workspace = Workspace::new();
    photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    photo().dng(workspace.new_media().join(format!("{PXL}.dng")));

    let output = workspace.run(Success, ["raw".to_owned(), format!("new/{PXL}.jpg")]);

    let expected = Path::new("new").join(format!("{PXL}.dng"));
    assert_eq!(stdout(&output), format!("{}\n", expected.display()));
}

#[test]
fn raw_missing() {
    let workspace = Workspace::new();
    let jpeg = photo().jpeg(workspace.new_media().join("DSC_1.jpg"));
    photo().dng(workspace.new_media().join("DSC_10.dng"));

    let output = workspace.run(Failure, [Path::new("raw"), &jpeg]);

    assert_eq!(stdout(&output), "");
    assert!(stderr(&output).contains("DSC_1.jpg"));
}

#[test]
fn raw_not_a_jpeg() {
    let workspace = Workspace::new();
    let raw = photo().dng(workspace.new_media().join(format!("{PXL}.dng")));

    let output = workspace.run(Failure, [Path::new("raw"), &raw]);

    assert_eq!(stdout(&output), "");
}

#[test]
fn raw_multiple_raws() {
    let workspace = Workspace::new();
    let jpeg = photo().jpeg(workspace.new_media().join(format!("{PXL}.jpg")));
    photo().dng(workspace.new_media().join(format!("{PXL}.dng")));
    photo().dng(
        workspace
            .new_media()
            .join(format!("{PXL}.RAW-02.ORIGINAL.dng")),
    );

    let output = workspace.run(Failure, [Path::new("raw"), &jpeg]);

    assert_eq!(stdout(&output), "");
    assert!(stderr(&output).contains("more than one"));
}

#[test]
fn raw_dotfile_jpeg_does_not_match_other_dotfile_raws() {
    let workspace = Workspace::new();
    let jpeg = photo().jpeg(workspace.new_media().join(".foo.jpg"));
    photo().dng(workspace.new_media().join(".bar.dng"));

    let output = workspace.run(Failure, [Path::new("raw"), &jpeg]);

    assert_eq!(stdout(&output), "");
    assert!(stderr(&output).contains("No RAW found"));
}

#[test]
fn raw_directory_refuses() {
    let workspace = Workspace::new();
    let dir = workspace.new_media().join(format!("{PXL}.jpg"));
    std::fs::create_dir(&dir).unwrap();

    let output = workspace.run(Failure, [Path::new("raw"), &dir]);

    assert_eq!(stdout(&output), "");
    assert!(stderr(&output).contains("not a file"));
}

#[test]
fn raw_nonexistent_file() {
    let workspace = Workspace::new();
    let output = workspace.run(
        Failure,
        [Path::new("raw"), &workspace.new_media().join("nope.jpg")],
    );
    assert_eq!(stdout(&output), "");
}
