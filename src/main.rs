//! A command line tool for importing to and managing a photography library.

mod exif;
mod mover;
mod mp4;
mod plan;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use chrono::Utc;
use clap::{Parser, Subcommand};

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
    Raw {
        #[arg(value_parser = existing_path)]
        jpeg: PathBuf,
    },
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
        value_parser = normalized,
    )]
    quarantine: PathBuf,

    /// The directory of new photos/videos.
    #[arg(value_parser = existing_directory)]
    new_media: PathBuf,

    /// The photo library.
    #[arg(value_parser = existing_directory)]
    library: PathBuf,
}

fn default_quarantine() -> PathBuf {
    let desktop = std::env::var_os("XDG_DESKTOP_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join("Desktop")))
        .unwrap_or_else(|| PathBuf::from("Desktop"));
    desktop.join("quarantined")
}

/// Normalize a path, dropping `.` components (like Python's `pathlib` does).
#[allow(clippy::unnecessary_wraps)] // clap value parsers return Results
fn normalized(path: &str) -> Result<PathBuf, String> {
    let mut result = PathBuf::new();
    for component in Path::new(path).components() {
        if component != Component::CurDir {
            result.push(component);
        }
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    Ok(result)
}

fn existing_path(path: &str) -> Result<PathBuf, String> {
    let path = normalized(path)?;
    if path.exists() {
        Ok(path)
    } else {
        Err(format!("{} does not exist.", path.display()))
    }
}

fn existing_directory(path: &str) -> Result<PathBuf, String> {
    let path = existing_path(path)?;
    if path.is_dir() {
        Ok(path)
    } else {
        Err(format!("{} is not a directory.", path.display()))
    }
}

/// The exit code for bad command line arguments.
const USAGE: u8 = 2;

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Raw { jpeg } => raw(&jpeg),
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
    let Arguments {
        dry_run,
        quarantine,
        new_media,
        library,
    } = arguments;

    if mover::lexists(quarantine) {
        eprintln!(
            "error: Invalid value for '--quarantine-into': {} already exists!",
            quarantine.display(),
        );
        return ExitCode::from(USAGE);
    }
    let inside = match (library.canonicalize(), new_media.canonicalize()) {
        (Ok(library), Ok(new_media)) => library.starts_with(new_media),
        _ => false,
    };
    if inside {
        eprintln!(
            "error: Invalid value for 'LIBRARY': {} is inside {}!",
            library.display(),
            new_media.display(),
        );
        return ExitCode::from(USAGE);
    }

    let decider = Decider { now: Utc::now() };
    let (planned, problems) = decider.plan(new_media, library, quarantine);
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
    execute(&selected, *dry_run)
}

fn execute(planned: &[Planned], dry_run: bool) -> ExitCode {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut stdout = io::stdout().lock();
    let mut result = ExitCode::SUCCESS;
    for each in planned {
        if !dry_run && let Err(error) = mover::move_file(&each.source, &each.destination) {
            eprintln!(
                "error: Couldn't move {} to {}: {error}",
                each.source.display(),
                each.destination.display(),
            );
            result = ExitCode::FAILURE;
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
    result
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn cli() {
        Cli::command().debug_assert();
    }

    #[test]
    fn normalizing() {
        assert_eq!(normalized("./a/./b/").unwrap(), Path::new("a/b"));
        assert_eq!(normalized(".").unwrap(), Path::new("."));
        assert_eq!(normalized("/a//b").unwrap(), Path::new("/a/b"));
        assert_eq!(normalized("../a").unwrap(), Path::new("../a"));
    }
}
