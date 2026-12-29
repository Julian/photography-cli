//! Moving files safely.
//!
//! Moves never overwrite anything: where hard links are supported, files are
//! moved by linking (which fails atomically if the destination exists) and
//! then unlinking the source. Moves across filesystems copy, verify the copy
//! against a fresh read of the source, make the copy durable, and only then
//! delete the source.

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set (e.g. on Ctrl-C) to ask in-progress copies to stop.
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

const CHUNK: usize = 1 << 20;
const COMPARE_CHUNK: usize = 1 << 16;

/// Something went wrong moving a file.
#[derive(Debug)]
pub enum MoveError {
    /// The file wasn't moved (and the source is untouched).
    NotMoved(io::Error),
    /// The file was copied to its destination, but we couldn't sync the
    /// directory entries to disk, so the source was kept.
    CopyNotSynced(io::Error),
    /// The file is now at its destination, but the original couldn't be
    /// removed, so it exists in both places.
    SourceNotRemoved(io::Error),
}

impl From<io::Error> for MoveError {
    fn from(error: io::Error) -> Self {
        Self::NotMoved(error)
    }
}

/// Does anything (including a broken symlink) exist at this path?
pub fn lexists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// A path suitable for opening or listing (i.e. `.` rather than an empty path).
pub fn openable(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

fn already_exists(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("refusing to overwrite {}", path.display()),
    )
}

/// Where a file being copied to the given destination lives until it's done.
pub fn partial_path(to: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(to.file_name().unwrap_or_default());
    name.push(".partial");
    to.with_file_name(name)
}

/// The directories (innermost first) whose entries will change when creating
/// `parent` and placing a file inside it, stopping at the first pre-existing
/// directory.
fn directories_to_sync(parent: &Path) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    for ancestor in parent.ancestors() {
        directories.push(openable(ancestor).to_path_buf());
        if ancestor.as_os_str().is_empty() || ancestor.is_dir() {
            break;
        }
    }
    directories
}

/// How [`link_no_clobber`] put `to` in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkKind {
    /// `to` was hard-linked to `from` (`from` still exists).
    Linked,
    /// `from` was renamed to `to` (`from` is already gone).
    Renamed,
}

/// Move a file, refusing to overwrite anything, even across filesystems.
pub fn move_file(source: &Path, to: &Path) -> Result<(), MoveError> {
    if lexists(to) {
        return Err(already_exists(to).into());
    }
    let parent = to.parent().unwrap_or_else(|| Path::new(""));
    let changed_directories = directories_to_sync(parent);
    fs::create_dir_all(openable(parent))?;

    match link_no_clobber(source, to) {
        Ok(LinkKind::Renamed) => Ok(()),
        Ok(LinkKind::Linked) => remove_source_or_rollback(source, to, |path| fs::remove_file(path)),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            copy_then_delete(source, to, &changed_directories, &INTERRUPTED)
        }
        Err(error) => Err(error.into()),
    }
}

/// Remove `source` after hard-linking it to `to`, rolling back `to` on failure.
fn remove_source_or_rollback(
    source: &Path,
    to: &Path,
    remove_source: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), MoveError> {
    match remove_source(source) {
        Ok(()) => Ok(()),
        Err(error) => {
            // `source` still holds the data, so roll back the link to avoid
            // leaving a hard-linked pair behind.
            if fs::remove_file(to).is_ok() {
                Err(MoveError::NotMoved(error))
            } else {
                Err(MoveError::SourceNotRemoved(error))
            }
        }
    }
}

/// Make `to` refer to the same file as `from`, failing if `to` exists.
///
/// Uses a hard link where possible (which is atomic), otherwise falling
/// back to a rename (after checking `to` doesn't exist, which isn't).
fn link_no_clobber(from: &Path, to: &Path) -> io::Result<LinkKind> {
    link_no_clobber_with(from, to, |a, b| fs::hard_link(a, b))
}

fn link_no_clobber_with(
    from: &Path,
    to: &Path,
    hard_link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<LinkKind> {
    match hard_link(from, to) {
        Ok(()) => Ok(LinkKind::Linked),
        // Hard links aren't supported or allowed here (e.g. FAT/exFAT or
        // Linux `fs.protected_hardlinks`); fall back to check + rename.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Unsupported
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::InvalidInput
            ) =>
        {
            if lexists(to) {
                return Err(already_exists(to));
            }
            fs::rename(from, to)?;
            Ok(LinkKind::Renamed)
        }
        Err(error) => Err(error),
    }
}

/// Move a file across filesystems, verifying the copy before deleting.
///
/// `changed_directories` are directories (innermost first) whose entries
/// will change, and which therefore need syncing before the source can be
/// safely deleted.
fn copy_then_delete(
    source: &Path,
    to: &Path,
    changed_directories: &[PathBuf],
    stop: &AtomicBool,
) -> Result<(), MoveError> {
    let partial = partial_path(to);
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)?;
    let copied = copy_verified(source, &mut destination, &partial, stop);
    drop(destination);
    let link_kind = match copied.and_then(|()| link_no_clobber(&partial, to)) {
        Ok(kind) => kind,
        Err(error) => {
            let _ = fs::remove_file(&partial);
            return Err(MoveError::NotMoved(error));
        }
    };
    if link_kind == LinkKind::Linked {
        // Leave the partial behind if removing it fails, as it's a harmless
        // second link to the (complete) copy.
        let _ = fs::remove_file(&partial);
    }
    // `to` is now in place with the complete, verified copy. Any error from
    // here on leaves both copies intact.
    for directory in changed_directories {
        sync_directory(directory).map_err(MoveError::CopyNotSynced)?;
    }
    fs::remove_file(source).map_err(MoveError::SourceNotRemoved)
}

#[cfg(unix)]
fn is_unsupported_sync(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
    ) || rustix::io::Errno::from_io_error(error).is_some_and(|errno| {
        errno == rustix::io::Errno::INVAL
            || errno == rustix::io::Errno::NOTSUP
            || errno == rustix::io::Errno::OPNOTSUPP
            || errno == rustix::io::Errno::NOTTY
    })
}

/// Sync a file or directory to disk.
///
/// On Apple platforms, `File::sync_all` uses `F_FULLFSYNC`, which some
/// filesystems (FAT, exFAT, SMB, some FUSE mounts) reject; fall back to plain
/// `fsync(2)` in that case.
#[cfg(target_vendor = "apple")]
fn sync_file(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Err(error) if is_unsupported_sync(&error) => {
            rustix::io::retry_on_intr(|| rustix::fs::fsync(file)).map_err(Into::into)
        }
        result => result,
    }
}

#[cfg(not(target_vendor = "apple"))]
fn sync_file(file: &File) -> io::Result<()> {
    file.sync_all()
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> io::Result<()> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    match File::open(directory).and_then(|file| sync_file(&file)) {
        Ok(()) => Ok(()),
        Err(error) if is_unsupported_sync(&error) => {
            WARNED.call_once(|| {
                eprintln!(
                    "warning: Couldn't sync directory {} ({error}); continuing without directory sync.",
                    directory.display(),
                );
            });
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn sync_directory(_: &Path) -> io::Result<()> {
    // Directory entries can't be synced this way on Windows, but NTFS
    // journals its metadata.
    Ok(())
}

/// Read a file in chunks, calling `on_chunk` for each and returning the total
/// number of bytes read. Stops with `Interrupted` if `stop` is set.
fn read_chunks(
    path: &Path,
    stop: &AtomicBool,
    mut on_chunk: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; CHUNK];
    let mut total = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"));
        }
        let read = match file.read(&mut buffer) {
            Ok(0) => return Ok(total),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        on_chunk(&buffer[..read])?;
        total += read as u64;
    }
}

/// Check whether two files have identical contents byte-for-byte.
pub fn same_contents(left: &Path, right: &Path) -> io::Result<bool> {
    if fs::metadata(left)?.len() != fs::metadata(right)?.len() {
        return Ok(false);
    }
    same_contents_with_stop(left, right, None, &AtomicBool::new(false))
}

/// Read until the buffer is full or EOF, stopping early if `stop` is set.
fn read_full<R: Read>(reader: &mut R, buffer: &mut [u8], stop: &AtomicBool) -> io::Result<usize> {
    let mut total = 0;
    while total < buffer.len() {
        if stop.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"));
        }
        match reader.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(read) => total += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

fn same_contents_with_stop(
    left: &Path,
    right: &Path,
    expected_len: Option<u64>,
    stop: &AtomicBool,
) -> io::Result<bool> {
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    let mut left_buffer = vec![0u8; COMPARE_CHUNK];
    let mut right_buffer = vec![0u8; COMPARE_CHUNK];
    let mut total = 0u64;
    loop {
        let left_read = read_full(&mut left, &mut left_buffer, stop)?;
        let right_read = read_full(&mut right, &mut right_buffer, stop)?;
        if left_read != right_read || left_buffer[..left_read] != right_buffer[..left_read] {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(expected_len.is_none_or(|expected| total == expected));
        }
        total += left_read as u64;
    }
}

fn copy_verified(
    source: &Path,
    destination: &mut File,
    partial: &Path,
    stop: &AtomicBool,
) -> io::Result<()> {
    let before = fs::metadata(source)?;
    let written = read_chunks(source, stop, |chunk| destination.write_all(chunk))?;
    // Preserving times is nice, but not worth failing over (and the
    // permissions of e.g. files on FAT filesystems aren't worth preserving).
    // Set them before syncing so they're durable too.
    let mut times = FileTimes::new();
    if let Ok(modified) = before.modified() {
        times = times.set_modified(modified);
    }
    if let Ok(accessed) = before.accessed() {
        times = times.set_accessed(accessed);
    }
    let _ = destination.set_times(times);
    sync_file(destination)?;

    let corrupt = |why: &str| {
        io::Error::other(format!(
            "the copy of {} doesn't match the original ({why})",
            source.display(),
        ))
    };

    // Check against the source *as it is on disk*, independently of the
    // stream we copied from (which e.g. a flaky MTP or USB mount could have
    // ended early). N.B. re-reading the copy likely hits the page cache, so
    // this verifies the copy happened correctly, not the destination disk.
    let after = fs::metadata(source)?;
    if written != before.len() || after.len() != before.len() {
        return Err(corrupt("its size differs"));
    }
    if after.modified().ok() != before.modified().ok() {
        return Err(corrupt("the original was modified while copying"));
    }
    if !same_contents_with_stop(source, partial, Some(written), stop)? {
        return Err(corrupt("their contents differ"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    fn set_mtime(path: &Path, mtime: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }

    #[test]
    fn directories_to_sync_stops_at_first_existing_ancestor() {
        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("lib");
        fs::create_dir(&existing).unwrap();

        let target = existing.join("2024/01/01");
        assert_eq!(
            directories_to_sync(&target),
            vec![
                existing.join("2024/01/01"),
                existing.join("2024/01"),
                existing.join("2024"),
                existing.clone(),
            ],
        );
        assert_eq!(directories_to_sync(&existing), vec![existing]);
        assert_eq!(directories_to_sync(Path::new("")), vec![PathBuf::from(".")]);
    }

    #[test]
    fn copy_then_delete_moves_contents_and_mtime() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("sub/to.jpg");
        fs::write(&source, b"some photo").unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        set_mtime(&source, mtime);
        fs::create_dir(directory.path().join("sub")).unwrap();

        copy_then_delete(
            &source,
            &to,
            &[directory.path().join("sub")],
            &AtomicBool::new(false),
        )
        .unwrap();

        assert!(!source.exists());
        assert_eq!(fs::read(&to).unwrap(), b"some photo");
        assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), mtime);
        assert!(!lexists(&partial_path(&to)));
    }

    #[test]
    fn copy_then_delete_refuses_to_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"new").unwrap();
        fs::write(&to, b"old").unwrap();

        let error = copy_then_delete(&source, &to, &[], &AtomicBool::new(false)).unwrap_err();

        let MoveError::NotMoved(error) = error else {
            panic!("{error:?}")
        };
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(&to).unwrap(), b"old");
        assert!(!lexists(&partial_path(&to)));
    }

    #[test]
    fn copy_then_delete_leaves_stale_partials_alone() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"new").unwrap();
        fs::write(partial_path(&to), b"stale").unwrap();

        let error = copy_then_delete(&source, &to, &[], &AtomicBool::new(false)).unwrap_err();

        let MoveError::NotMoved(error) = error else {
            panic!("{error:?}")
        };
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(partial_path(&to)).unwrap(), b"stale");
        assert!(!to.exists());
    }

    #[test]
    fn copy_verification_catches_mismatched_copies() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let partial = directory.path().join("partial.jpg");
        fs::write(&source, b"abc").unwrap();
        // Pretend the copy on disk ended up different from what we wrote.
        fs::write(&partial, b"xyz").unwrap();
        let mut destination = File::create(directory.path().join("elsewhere")).unwrap();

        let error = copy_verified(&source, &mut destination, &partial, &AtomicBool::new(false))
            .unwrap_err();

        assert!(error.to_string().contains("contents differ"), "{error}");
    }

    #[test]
    fn copy_verification_catches_short_copies() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let partial = directory.path().join("partial.jpg");
        fs::write(&source, b"abc").unwrap();
        fs::write(&partial, b"ab").unwrap();
        let mut destination = File::create(directory.path().join("elsewhere")).unwrap();

        let error = copy_verified(&source, &mut destination, &partial, &AtomicBool::new(false))
            .unwrap_err();

        assert!(error.to_string().contains("contents differ"), "{error}");
    }

    #[test]
    fn copy_is_interruptible() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"abc").unwrap();

        let result = copy_then_delete(&source, &to, &[], &AtomicBool::new(true));

        let Err(MoveError::NotMoved(error)) = result else {
            panic!("{result:?}")
        };
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(!lexists(&to));
        assert!(!lexists(&partial_path(&to)));
        assert_eq!(fs::read(&source).unwrap(), b"abc");
    }

    #[cfg(unix)]
    #[test]
    fn sync_failure_after_copy_keeps_source_and_reports_copy_not_synced() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"abc").unwrap();

        let missing_dir = directory.path().join("does-not-exist");
        let result = copy_then_delete(&source, &to, &[missing_dir], &AtomicBool::new(false));

        assert!(matches!(result, Err(MoveError::CopyNotSynced(_))));
        assert_eq!(fs::read(&source).unwrap(), b"abc");
        assert_eq!(fs::read(&to).unwrap(), b"abc");
        assert!(!lexists(&partial_path(&to)));
    }

    #[cfg(unix)]
    #[test]
    fn unsupported_sync_classification() {
        for error in [
            io::Error::from(io::ErrorKind::Unsupported),
            io::Error::from(io::ErrorKind::InvalidInput),
            io::Error::from(rustix::io::Errno::INVAL),
            io::Error::from(rustix::io::Errno::NOTTY),
            io::Error::from(rustix::io::Errno::NOTSUP),
            io::Error::from(rustix::io::Errno::OPNOTSUPP),
        ] {
            assert!(is_unsupported_sync(&error), "{error:?}");
        }
        for error in [
            io::Error::from(io::ErrorKind::NotFound),
            io::Error::from(io::ErrorKind::PermissionDenied),
            io::Error::from(rustix::io::Errno::IO),
            io::Error::from(rustix::io::Errno::DEADLK),
        ] {
            assert!(!is_unsupported_sync(&error), "{error:?}");
        }
    }

    #[test]
    fn remove_source_failure_rolls_back_hard_link() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"photo").unwrap();
        fs::hard_link(&source, &to).unwrap();

        let fail = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let error = remove_source_or_rollback(&source, &to, fail).unwrap_err();

        let MoveError::NotMoved(error) = error else {
            panic!("{error:?}")
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&source).unwrap(), b"photo");
        assert!(!lexists(&to));
    }

    #[test]
    fn remove_source_failure_reports_source_not_removed_if_rollback_fails() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let missing_to = directory.path().join("missing.jpg");
        fs::write(&source, b"photo").unwrap();

        let fail = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let error = remove_source_or_rollback(&source, &missing_to, fail).unwrap_err();

        assert!(matches!(error, MoveError::SourceNotRemoved(_)));
        assert_eq!(fs::read(&source).unwrap(), b"photo");
    }

    #[test]
    fn move_file_refuses_to_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"new").unwrap();
        fs::write(&to, b"old").unwrap();

        let error = move_file(&source, &to).unwrap_err();

        let MoveError::NotMoved(error) = error else {
            panic!("{error:?}")
        };
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(&to).unwrap(), b"old");
    }

    #[test]
    fn move_file_creates_directories() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("a/b/c/to.jpg");
        fs::write(&source, b"photo").unwrap();

        move_file(&source, &to).unwrap();

        assert!(!lexists(&source));
        assert_eq!(fs::read(&to).unwrap(), b"photo");
    }

    #[test]
    fn link_no_clobber_refuses_existing() {
        let directory = tempfile::tempdir().unwrap();
        let from = directory.path().join("from");
        let to = directory.path().join("to");
        fs::write(&from, b"new").unwrap();
        fs::write(&to, b"old").unwrap();

        let error = link_no_clobber(&from, &to).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"old");
    }

    #[test]
    fn link_no_clobber_falls_back_to_rename_when_links_unsupported() {
        let directory = tempfile::tempdir().unwrap();
        let from = directory.path().join("from");
        let to = directory.path().join("to");
        fs::write(&from, b"new").unwrap();

        let unsupported = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));
        let kind = link_no_clobber_with(&from, &to, unsupported).unwrap();

        assert_eq!(kind, LinkKind::Renamed);
        assert!(!lexists(&from));
        assert_eq!(fs::read(&to).unwrap(), b"new");
    }

    #[test]
    fn link_no_clobber_fallback_still_refuses_existing() {
        let directory = tempfile::tempdir().unwrap();
        let from = directory.path().join("from");
        let to = directory.path().join("to");
        fs::write(&from, b"new").unwrap();
        fs::write(&to, b"old").unwrap();

        let unsupported = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));
        let error = link_no_clobber_with(&from, &to, unsupported).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&from).unwrap(), b"new");
        assert_eq!(fs::read(&to).unwrap(), b"old");
    }

    #[test]
    fn link_no_clobber_does_not_mask_io_errors() {
        let directory = tempfile::tempdir().unwrap();
        let from = directory.path().join("from");
        let to = directory.path().join("to");
        fs::write(&from, b"new").unwrap();

        let io_err = |_: &Path, _: &Path| Err(io::Error::other("disk error"));
        let error = link_no_clobber_with(&from, &to, io_err).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(fs::read(&from).unwrap(), b"new");
        assert!(!lexists(&to));
    }

    #[test]
    fn multi_chunk_copy_and_compare() {
        let directory = tempfile::tempdir().unwrap();
        let mut data: Vec<u8> = (0..(CHUNK + 4096))
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let a = directory.path().join("a.bin");
        let b = directory.path().join("b.bin");
        let moved = directory.path().join("moved.bin");
        fs::write(&a, &data).unwrap();
        fs::write(&b, &data).unwrap();

        assert!(same_contents(&a, &b).unwrap());

        // Flip a single byte in the second compare chunk.
        data[COMPARE_CHUNK + 17] ^= 0xFF;
        fs::write(&b, &data).unwrap();
        assert!(!same_contents(&a, &b).unwrap());

        // Copy-then-delete across > 1 MiB (multiple CHUNK reads).
        copy_then_delete(
            &a,
            &moved,
            &[directory.path().to_path_buf()],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!lexists(&a));
        assert_eq!(fs::metadata(&moved).unwrap().len(), (CHUNK + 4096) as u64);
    }
}
