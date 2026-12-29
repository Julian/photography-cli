//! A command line tool for importing to and managing a photography library.

mod exif;
mod mover;
mod mp4;
mod plan;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};
use jiff::Timestamp;

use crate::mover::{INTERRUPTED, MoveError};
use crate::plan::{Decider, Effect, Planned, Siblings};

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

/// Resolve a path that may not exist yet by canonicalizing its nearest
/// existing ancestor and re-attaching the remaining components.
fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut tail = Vec::new();
    let mut current = absolute.as_path();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    let mut resolved = current.canonicalize()?;
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Exit with a usage error.
fn usage_error(message: impl std::fmt::Display) -> ! {
    Cli::command()
        .error(ErrorKind::ValueValidation, message)
        .exit()
}

fn existing_path(path: &Path, what: &str) -> PathBuf {
    let path = normalized(path);
    if path.as_os_str().is_empty() {
        usage_error(format!(
            "Invalid value for '{what}': path must not be empty."
        ));
    }
    if !path.exists() {
        usage_error(format!(
            "Invalid value for '{what}': {} does not exist.",
            path.display()
        ));
    }
    path
}

fn existing_file(path: &Path, what: &str) -> PathBuf {
    let path = existing_path(path, what);
    if !path.is_file() {
        usage_error(format!(
            "Invalid value for '{what}': {} is not a file.",
            path.display()
        ));
    }
    path
}

fn existing_directory(path: &Path, what: &str) -> PathBuf {
    let path = existing_path(path, what);
    if !path.is_dir() {
        usage_error(format!(
            "Invalid value for '{what}': {} is not a directory.",
            path.display()
        ));
    }
    path
}

/// Whether we've started moving files (after which Ctrl-C finishes up).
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
        Command::Raw { jpeg } => raw(&existing_file(&jpeg, "JPEG")),
        Command::Import(arguments) => run(&arguments, |_| true),
        Command::Cull(arguments) => run(&arguments, Effect::trashes),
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

fn run(arguments: &Arguments, select: impl Fn(&Effect) -> bool) -> ExitCode {
    let new_media = existing_directory(&arguments.new_media, "NEW_MEDIA");
    let library = existing_directory(&arguments.library, "LIBRARY");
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
    if let (Ok(canonical_library), Ok(canonical_new)) =
        (library.canonicalize(), new_media.canonicalize())
    {
        if canonical_library.starts_with(&canonical_new) {
            usage_error(format!(
                "Invalid value for 'LIBRARY': {} is inside {}!",
                library.display(),
                new_media.display(),
            ));
        }
        if canonical_new.starts_with(&canonical_library) {
            usage_error(format!(
                "Invalid value for 'NEW_MEDIA': {} is inside {}!",
                new_media.display(),
                library.display(),
            ));
        }
        if let Ok(resolved_quarantine) = resolve_path(&quarantine) {
            if resolved_quarantine.starts_with(&canonical_new) {
                usage_error(format!(
                    "Invalid value for '--quarantine-into': {} is inside {}!",
                    quarantine.display(),
                    new_media.display(),
                ));
            }
            if resolved_quarantine.starts_with(&canonical_library) {
                usage_error(format!(
                    "Invalid value for '--quarantine-into': {} is inside {}!",
                    quarantine.display(),
                    library.display(),
                ));
            }
        }
    }

    let decider = Decider {
        now: Timestamp::now(),
    };
    let (planned, problems) = decider.plan(&new_media, &library, &quarantine);
    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("error: {problem}");
        }
        eprintln!(
            "Refusing to move anything, as {} file(s) need attention.",
            problems.len(),
        );
        return ExitCode::FAILURE;
    }

    let selected: Vec<Planned> = planned
        .into_iter()
        .filter(|each| select(&each.effect))
        .collect();
    for each in &selected {
        if let Effect::ManualImport {
            reason: Some(reason),
        } = &each.effect
        {
            eprintln!("note: {}: {reason}", each.source.display());
        }
    }
    execute(&selected, arguments.dry_run)
}

fn execute(planned: &[Planned], dry_run: bool) -> ExitCode {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut stdout = io::stdout().lock();
    let mut result = ExitCode::SUCCESS;
    if !dry_run {
        EXECUTING.store(true, Ordering::SeqCst);
    }
    for each in planned {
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
        *counts.entry(each.effect.kind()).or_default() += 1;
    }

    let total: usize = counts.values().sum();
    let summary: Vec<String> = counts
        .iter()
        .map(|(kind, n)| format!("{n} {kind}"))
        .collect();
    let verb = if dry_run { "Would move" } else { "Moved" };
    eprintln!(
        "{}",
        format!("{verb} {total} file(s). {}", summary.join(", ")).trim_end()
    );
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
}
