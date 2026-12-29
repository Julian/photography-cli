//! Moving files safely.
//!
//! Moves never overwrite anything: where hard links are supported, files are
//! moved by linking (which fails atomically if the destination exists) and
//! then unlinking the source. Moves across filesystems copy, verify the copy
//! against a fresh read of the source, make the copy durable, and only then
//! delete the source.

use std::fmt;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set (e.g. on Ctrl-C) to ask in-progress copies to stop.
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

const CHUNK: usize = 1 << 20;

/// Something went wrong moving a file.
#[derive(Debug)]
pub enum MoveError {
    /// The file wasn't moved (and the source is untouched).
    NotMoved(io::Error),
    /// The file was copied (or linked) to its destination, but the source
    /// couldn't be removed, so it now exists in both places.
    SourceNotRemoved(io::Error),
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MoveError::NotMoved(error) => write!(f, "{error}"),
            MoveError::SourceNotRemoved(error) => {
                write!(
                    f,
                    "it was copied, but the original couldn't be removed: {error}"
                )
            }
        }
    }
}

impl From<io::Error> for MoveError {
    fn from(error: io::Error) -> Self {
        MoveError::NotMoved(error)
    }
}

/// Does anything (including a broken symlink) exist at this path?
pub fn lexists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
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

/// A path suitable for opening (i.e. `.` rather than an empty path).
fn openable(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

/// Move a file, refusing to overwrite anything, even across filesystems.
pub fn move_file(source: &Path, to: &Path) -> Result<(), MoveError> {
    let parent = to.parent().unwrap_or(Path::new(""));
    // The directories whose entries we'll change, which need syncing.
    let mut changed_directories: Vec<PathBuf> = Vec::new();
    for ancestor in parent.ancestors() {
        changed_directories.push(openable(ancestor).to_path_buf());
        if ancestor.as_os_str().is_empty() || ancestor.is_dir() {
            break;
        }
    }
    fs::create_dir_all(openable(parent))?;

    if lexists(to) {
        return Err(already_exists(to).into());
    }
    match link_no_clobber(source, to) {
        Ok(()) => fs::remove_file(source).map_err(MoveError::SourceNotRemoved),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            copy_then_delete(source, to, &changed_directories, &INTERRUPTED)
        }
        Err(error) => Err(error.into()),
    }
}

/// Make `to` refer to the same file as `from`, failing if `to` exists.
///
/// Uses a hard link where possible (which is atomic), otherwise falling
/// back to a rename (after checking `to` doesn't exist, which isn't).
/// On success with a hard link, `from` still exists.
fn link_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::AlreadyExists
                    | io::ErrorKind::CrossesDevices
                    | io::ErrorKind::NotFound
            ) =>
        {
            Err(error)
        }
        // Hard links aren't supported here (e.g. on FAT filesystems).
        Err(_) => {
            if lexists(to) {
                return Err(already_exists(to));
            }
            fs::rename(from, to)
        }
    }
}

/// Move a file across filesystems, verifying the copy before deleting.
///
/// `changed_directories` are directories (innermost first) whose entries
/// will change, and which therefore need syncing before the source can be
/// safely deleted.
pub fn copy_then_delete(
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
    let result = copy_verified(source, &mut destination, &partial, stop);
    drop(destination);
    let result = result.and_then(|()| {
        link_no_clobber(&partial, to)?;
        if lexists(&partial) {
            // We hard linked. Leave the partial behind if this fails, as it's
            // a harmless second link to the (complete) copy.
            let _ = fs::remove_file(&partial);
        }
        for directory in changed_directories {
            sync_directory(directory)?;
        }
        Ok(())
    });
    if let Err(error) = result {
        // The partial is ours (we created it), and if we got as far as
        // linking it into place, `to` still refers to the copy.
        let _ = fs::remove_file(&partial);
        return Err(error.into());
    }
    fs::remove_file(source).map_err(MoveError::SourceNotRemoved)
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn sync_directory(_: &Path) -> io::Result<()> {
    // Directory entries can't be synced this way on Windows, but NTFS
    // journals its metadata.
    Ok(())
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "interrupted")
}

/// Hash a whole file.
fn hash(path: &Path, stop: &AtomicBool) -> io::Result<(u64, blake3::Hash)> {
    let mut hasher = blake3::Hasher::new();
    let mut reader = BufReader::with_capacity(CHUNK, File::open(path)?);
    let mut buffer = vec![0u8; CHUNK];
    let mut length = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(interrupted());
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok((length, hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
        length += read as u64;
    }
}

fn copy_verified(
    source: &Path,
    destination: &mut File,
    partial: &Path,
    stop: &AtomicBool,
) -> io::Result<()> {
    let before = fs::metadata(source)?;
    let mut reader = BufReader::with_capacity(CHUNK, File::open(source)?);
    let mut buffer = vec![0u8; CHUNK];
    let mut written: u64 = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(interrupted());
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        destination.write_all(&buffer[..read])?;
        written += read as u64;
    }
    destination.sync_all()?;
    // Preserving times is nice, but not worth failing over (and the
    // permissions of e.g. files on FAT filesystems aren't worth preserving).
    let mut times = FileTimes::new();
    if let Ok(modified) = before.modified() {
        times = times.set_modified(modified);
    }
    if let Ok(accessed) = before.accessed() {
        times = times.set_accessed(accessed);
    }
    let _ = destination.set_times(times);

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
    let (source_length, source_hash) = hash(source, stop)?;
    let (copy_length, copy_hash) = hash(partial, stop)?;
    if source_length != written || copy_length != written || source_hash != copy_hash {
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

        assert!(matches!(result, Err(MoveError::NotMoved(_))));
        assert!(!lexists(&to));
        assert!(!lexists(&partial_path(&to)));
        assert_eq!(fs::read(&source).unwrap(), b"abc");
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
}
