//! A command line tool for importing to and managing a photography library.

#[cfg(not(unix))]
compile_error!("photography only supports Unix-like operating systems");

mod exif;
mod media;
mod mover;
mod mp4;
mod plan;
mod when;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};
use jiff::Timestamp;

use crate::mover::{INTERRUPTED, MoveError};
use crate::plan::{Effect, Plan, Siblings};

/// Manage photos and my photography library.
#[derive(Debug, Parser)]
#[command(name = "photography", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Import the new photos/videos from the given directory into the library.
    ///
    /// Quarantine anything we're not sure about into the quarantine directory.
    ///
    /// Every file is examined before anything is moved, and if anything seems
    /// wrong, nothing is moved at all.
    Import(Arguments),

    /// Trash all new media which we know we want to delete.
    ///
    /// Nothing else is touched.
    Cull(Arguments),

    /// Try to find a RAW file from a given JPEG.
    ///
    /// Exits unsuccessfully if one isn't found, or if this isn't a JPEG.
    Raw { jpeg: PathBuf },
}

#[derive(Debug, clap::Args)]
struct Arguments {
    /// Only show what would be moved where, without moving anything.
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// The directory to move quarantined photos into. It should *not* exist.
    #[arg(
        short = 'Q',
        long = "quarantine-into",
        value_name = "QUARANTINE",
        default_value_os_t = default_quarantine(),
    )]
    quarantine: PathBuf,

    /// The directory of new photos/videos.
    new_media: PathBuf,

    /// The photo library.
    library: PathBuf,
}

fn default_quarantine() -> PathBuf {
    let desktop = std::env::var_os("XDG_DESKTOP_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join("Desktop")))
        .unwrap_or_else(|| PathBuf::from("Desktop"));
    desktop.join("quarantined")
}

/// Normalize a path, dropping `.` components (like Python's `pathlib` does).
///
/// An empty path stays empty so it isn't silently treated as `.`.
fn normalized(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    let mut result = PathBuf::new();
    for component in path.components() {
        if component != Component::CurDir {
            result.push(component);
        }
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

/// Resolve a path that may not exist yet, canonicalizing existing prefixes
/// and collapsing `.` / `..` components so containment checks can't be
/// bypassed via symlinks or `nonexistent/..`.
fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut resolved = PathBuf::new();
    let mut missing = false;
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component),
            Component::CurDir => {}
            Component::ParentDir => {
                if !missing {
                    resolved = resolved.canonicalize()?;
                }
                resolved.pop();
                missing = !fs::exists(&resolved)?;
            }
            Component::Normal(name) => {
                resolved.push(name);
                if !missing {
                    match resolved.canonicalize() {
                        Ok(canon) => resolved = canon,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            missing = true;
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
    }
    Ok(resolved)
}

/// Exit with a usage error.
fn usage_error(message: impl std::fmt::Display) -> ! {
    Cli::command()
        .error(ErrorKind::ValueValidation, message)
        .exit()
}

fn require_existing(path: &Path, what: &str, expect_dir: bool) -> PathBuf {
    let path = normalized(path);
    if path.as_os_str().is_empty() {
        usage_error(format!(
            "Invalid value for '{what}': path must not be empty."
        ));
    }
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => usage_error(format!(
            "Invalid value for '{what}': {} does not exist.",
            path.display(),
        )),
        Err(error) => usage_error(format!(
            "Invalid value for '{what}': couldn't inspect {}: {error}",
            path.display(),
        )),
    };
    let ok = if expect_dir {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !ok {
        let expected = if expect_dir { "directory" } else { "file" };
        usage_error(format!(
            "Invalid value for '{what}': {} is not a {expected}.",
            path.display()
        ));
    }
    path
}

fn reject_inside(
    child: &Path,
    child_display: &Path,
    what: &str,
    parent: &Path,
    parent_display: &Path,
) {
    if child.starts_with(parent) {
        usage_error(format!(
            "Invalid value for '{what}': {} is inside {}!",
            child_display.display(),
            parent_display.display(),
        ));
    }
}

/// Whether we've started moving files (after which Ctrl-C stops cleanly).
static EXECUTING: AtomicBool = AtomicBool::new(false);

fn main() -> ExitCode {
    // N.B. `ctrlc` runs this closure on a dedicated thread (not inside a
    //      signal handler), so stderr I/O and `exit` are safe here.
    let _ = ctrlc::set_handler(|| {
        if !EXECUTING.load(Ordering::SeqCst) || INTERRUPTED.swap(true, Ordering::SeqCst) {
            std::process::exit(130);
        }
        eprintln!(
            "Interrupted! Stopping (any copy in progress will be abandoned and left where it was; \
             interrupt again to quit now)."
        );
    });

    match Cli::parse().command {
        Command::Raw { jpeg } => raw(&require_existing(&jpeg, "JPEG", false)),
        Command::Import(arguments) => run(&arguments, false),
        Command::Cull(arguments) => run(&arguments, true),
    }
}

fn raw(jpeg: &Path) -> ExitCode {
    match plan::raw_for(jpeg, &mut Siblings::default()) {
        Ok(Some(raw)) => {
            println!("{}", raw.display());
            ExitCode::SUCCESS
        }
        Ok(None) => {
            eprintln!("No RAW found for {}.", jpeg.display());
            ExitCode::FAILURE
        }
        Err(problem) => {
            eprintln!("error: {problem}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &Arguments, only_trash: bool) -> ExitCode {
    let new_media = require_existing(&arguments.new_media, "NEW_MEDIA", true);
    let library = require_existing(&arguments.library, "LIBRARY", true);
    let quarantine = normalized(&arguments.quarantine);

    if quarantine.as_os_str().is_empty() {
        usage_error("Invalid value for '--quarantine-into': path must not be empty.");
    }
    if mover::lexists(&quarantine) {
        usage_error(format!(
            "Invalid value for '--quarantine-into': {} already exists!",
            quarantine.display(),
        ));
    }
    let canon_new = new_media.canonicalize().unwrap_or_else(|error| {
        usage_error(format!(
            "Invalid value for 'NEW_MEDIA': couldn't resolve {}: {error}",
            new_media.display(),
        ))
    });
    let canon_lib = library.canonicalize().unwrap_or_else(|error| {
        usage_error(format!(
            "Invalid value for 'LIBRARY': couldn't resolve {}: {error}",
            library.display(),
        ))
    });
    let canon_q = resolve_path(&quarantine).unwrap_or_else(|error| {
        usage_error(format!(
            "Invalid value for '--quarantine-into': couldn't resolve {}: {error}",
            quarantine.display(),
        ))
    });
    reject_inside(&canon_lib, &library, "LIBRARY", &canon_new, &new_media);
    reject_inside(&canon_new, &new_media, "NEW_MEDIA", &canon_lib, &library);
    reject_inside(
        &canon_q,
        &quarantine,
        "--quarantine-into",
        &canon_new,
        &new_media,
    );
    reject_inside(
        &canon_q,
        &quarantine,
        "--quarantine-into",
        &canon_lib,
        &library,
    );

    let plan = match Plan::build(&new_media, &library, &quarantine, Timestamp::now()) {
        Ok(plan) => {
            if only_trash {
                plan.only_trash()
            } else {
                plan
            }
        }
        Err(problems) => {
            for problem in &problems {
                eprintln!("error: {problem}");
            }
            eprintln!(
                "Refusing to move anything, as {} file(s) need attention.",
                problems.len(),
            );
            return ExitCode::FAILURE;
        }
    };

    for each in plan.moves() {
        if let Effect::ManualImport {
            reason: Some(reason),
        } = &each.effect
        {
            eprintln!("note: {}: {reason}", each.source.display());
        }
    }
    execute(&plan, arguments.dry_run)
}

fn execute(plan: &Plan, dry_run: bool) -> ExitCode {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut stdout = io::stdout().lock();
    let mut result = ExitCode::SUCCESS;
    if !dry_run {
        EXECUTING.store(true, Ordering::SeqCst);
    }
    for each in plan.moves() {
        if INTERRUPTED.load(Ordering::SeqCst) {
            result = ExitCode::from(130);
            break;
        }
        if !dry_run && let Err(error) = mover::move_file(&each.source, &each.destination) {
            match error {
                MoveError::NotMoved(error)
                    if error.kind() == io::ErrorKind::Interrupted
                        && INTERRUPTED.load(Ordering::SeqCst) =>
                {
                    eprintln!(
                        "Interrupted while copying {}; it was left where it was.",
                        each.source.display(),
                    );
                    result = ExitCode::from(130);
                }
                MoveError::NotMoved(error) => {
                    eprintln!(
                        "error: Couldn't move {} to {}: {error}",
                        each.source.display(),
                        each.destination.display(),
                    );
                    result = ExitCode::FAILURE;
                }
                MoveError::CopyNotSynced(error) => {
                    eprintln!(
                        "error: {} was copied to {}, but couldn't be synced to disk \
                         (the original was kept): {error}",
                        each.source.display(),
                        each.destination.display(),
                    );
                    result = ExitCode::FAILURE;
                }
                MoveError::SourceNotRemoved(error) => {
                    eprintln!(
                        "error: {} is now at {}, but the original couldn't be removed: {error}",
                        each.source.display(),
                        each.destination.display(),
                    );
                    result = ExitCode::FAILURE;
                }
            }
            break;
        }
        // Keep going even if stdout goes away -- we're halfway through moving.
        let _ = writeln!(
            stdout,
            "{} -> {}",
            each.source.display(),
            each.destination.display()
        );
        let _ = stdout.flush();
        *counts.entry(each.effect.kind()).or_default() += 1;
    }

    let total: usize = counts.values().sum();
    let summary: Vec<String> = counts
        .iter()
        .map(|(kind, n)| format!("{n} {kind}"))
        .collect();
    let verb = if dry_run { "Would move" } else { "Moved" };
    if summary.is_empty() {
        eprintln!("{verb} {total} file(s).");
    } else {
        eprintln!("{verb} {total} file(s). {}", summary.join(", "));
    }
    if result != ExitCode::SUCCESS && !dry_run {
        eprintln!(
            "Stopped early. Nothing is lost: everything listed above was moved, and everything \
             else is still where it was. To continue, re-run (with a new --quarantine-into, if the \
             quarantine directory now exists).",
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli() {
        Cli::command().debug_assert();
    }

    #[test]
    fn normalizing() {
        assert_eq!(normalized(Path::new("")), Path::new(""));
        assert_eq!(normalized(Path::new("./a/./b/")), Path::new("a/b"));
        assert_eq!(normalized(Path::new(".")), Path::new("."));
        assert_eq!(normalized(Path::new("./.")), Path::new("."));
        assert_eq!(normalized(Path::new("/a//b")), Path::new("/a/b"));
        assert_eq!(normalized(Path::new("../a")), Path::new("../a"));
    }

    #[test]
    fn resolving_nonexistent_parent_dir() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let candidate = directory.path().join("nonexistent").join("..").join("q");
        assert_eq!(resolve_path(&candidate).unwrap(), root.join("q"));
    }
}
