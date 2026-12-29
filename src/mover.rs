//! Moving files safely.

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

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

/// Move a file, refusing to overwrite anything, even across filesystems.
pub fn move_file(source: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if lexists(to) {
        return Err(already_exists(to));
    }
    match fs::rename(source, to) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => copy_then_delete(source, to),
        result => result,
    }
}

/// Move a file across filesystems, verifying the copy before deleting.
pub fn copy_then_delete(source: &Path, to: &Path) -> io::Result<()> {
    let partial = partial_path(to);
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)?;
    let result = copy_verified(source, &mut destination, &partial, to);
    drop(destination);
    if let Err(error) = result {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    if let Err(error) = rename_no_clobber(&partial, to) {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    fs::remove_file(source)
}

fn partial_path(to: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(to.file_name().unwrap_or_default());
    name.push(".partial");
    to.with_file_name(name)
}

fn copy_verified(
    source: &Path,
    destination: &mut File,
    partial: &Path,
    to: &Path,
) -> io::Result<()> {
    let metadata = fs::metadata(source)?;
    let mut reader = BufReader::with_capacity(1 << 20, File::open(source)?);
    let mut expected = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        expected.update(&buffer[..read]);
        destination.write_all(&buffer[..read])?;
    }
    destination.sync_all()?;
    destination.set_permissions(metadata.permissions())?;
    let mut times = FileTimes::new().set_modified(metadata.modified()?);
    if let Ok(accessed) = metadata.accessed() {
        times = times.set_accessed(accessed);
    }
    destination.set_times(times)?;

    let mut actual = blake3::Hasher::new();
    actual.update_reader(File::open(partial)?)?;
    if actual.finalize() != expected.finalize() {
        return Err(io::Error::other(format!(
            "copying {} to {} corrupted it!",
            source.display(),
            to.display(),
        )));
    }
    Ok(())
}

fn rename_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    if lexists(to) {
        return Err(already_exists(to));
    }
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    #[test]
    fn copy_then_delete_moves_contents_and_mtime() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("sub/to.jpg");
        fs::write(&source, b"some photo").unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        fs::create_dir(directory.path().join("sub")).unwrap();

        copy_then_delete(&source, &to).unwrap();

        assert!(!source.exists());
        assert_eq!(fs::read(&to).unwrap(), b"some photo");
        assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), mtime);
        assert!(!partial_path(&to).exists());
    }

    #[test]
    fn copy_then_delete_refuses_to_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"new").unwrap();
        fs::write(&to, b"old").unwrap();

        let error = copy_then_delete(&source, &to).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(&to).unwrap(), b"old");
        assert!(!partial_path(&to).exists());
    }

    #[test]
    fn copy_then_delete_leaves_stale_partials_alone() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"new").unwrap();
        fs::write(partial_path(&to), b"stale").unwrap();

        let error = copy_then_delete(&source, &to).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(partial_path(&to)).unwrap(), b"stale");
        assert!(!to.exists());
    }

    #[test]
    fn move_file_refuses_to_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.jpg");
        let to = directory.path().join("to.jpg");
        fs::write(&source, b"new").unwrap();
        fs::write(&to, b"old").unwrap();

        let error = move_file(&source, &to).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"old");
    }
}
