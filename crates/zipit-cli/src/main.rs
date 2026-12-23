//! The `zipit` command.
//!
//! Exit codes: 0 done, 1 failed, 2 wrong usage, 3 done, but something was skipped or
//! is damaged.

use std::ffi::OsString;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressState, ProgressStyle};
use zipit_core::format::EntryKind;
use zipit_core::{
    Archive, Error, Existing, ExtractOptions, Mode, PackOptions, Progress, Skipped, extract, pack,
    test_archive,
};

/// Packs files and folders into small archives, and extracts them.
#[derive(Parser)]
#[command(version, about, max_term_width = 90)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pack files or folders into a new archive
    Pack {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// The archive to create [default: named after the first item, and beside it]
        #[arg(short, long, value_name = "ARCHIVE")]
        output: Option<PathBuf>,
        #[arg(short, long, value_enum, default_value_t)]
        mode: ModeArg,
        /// Replace the archive if it exists
        #[arg(long)]
        overwrite: bool,
    },
    /// Extract an archive into a folder
    Extract {
        archive: PathBuf,
        /// The folder to extract into [default: named after the archive, and beside it]
        #[arg(short, long, value_name = "FOLDER")]
        output: Option<PathBuf>,
        /// Extract only this file or folder
        #[arg(long, value_name = "PATH")]
        only: Option<String>,
        /// Replace files that exist
        #[arg(long)]
        overwrite: bool,
        /// Keep files that exist and extract the others
        #[arg(long, conflicts_with = "overwrite")]
        skip_existing: bool,
    },
    /// List the contents of an archive
    List { archive: PathBuf },
    /// Check an archive for damage without extracting it
    Test { archive: PathBuf },
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum ModeArg {
    /// Quickest
    Fast,
    /// Small, and very fast to extract
    #[default]
    Balanced,
    /// Smallest, but slow to pack
    Max,
}

/// What goes to the user when a command can't be carried out.
enum Failure {
    Failed(String),
    WrongUsage(String),
}

type Outcome = Result<Vec<Skipped>, Failure>;

static CANCELLED: AtomicBool = AtomicBool::new(false);

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Without the handler Ctrl+C still works, but leaves a partly written file behind.
    // The second time, the user doesn't want to wait for the cleaning up.
    let _ = ctrlc::set_handler(|| {
        if CANCELLED.swap(true, Ordering::Relaxed) {
            std::process::exit(1);
        }
    });
    let outcome = match cli.command {
        Command::Pack { paths, output, mode, overwrite } => {
            run_pack(paths, output, mode, overwrite)
        }
        Command::Extract { archive, output, only, overwrite, skip_existing } => {
            let existing = match (overwrite, skip_existing) {
                (true, _) => Existing::Overwrite,
                (_, true) => Existing::Skip,
                _ => Existing::Stop,
            };
            run_extract(&without_quote(archive), output, only, existing)
        }
        Command::List { archive } => run_list(&without_quote(archive)),
        Command::Test { archive } => run_test(&without_quote(archive)),
    };
    match outcome {
        Ok(skipped) if skipped.is_empty() => ExitCode::SUCCESS,
        Ok(skipped) => {
            eprintln!("{} skipped or damaged:", count(skipped.len() as u64, "item"));
            for item in skipped {
                eprintln!("  {}: {}", shown(&item.path), item.reason);
            }
            ExitCode::from(3)
        }
        Err(Failure::Failed(message)) => {
            eprintln!("{message}");
            ExitCode::from(1)
        }
        Err(Failure::WrongUsage(message)) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

fn run_pack(
    paths: Vec<PathBuf>,
    output: Option<PathBuf>,
    mode: ModeArg,
    overwrite: bool,
) -> Outcome {
    let paths: Vec<_> = paths.into_iter().map(without_quote).collect();
    let out = match output {
        Some(out) => without_quote(out),
        None => default_archive(&paths).ok_or_else(|| {
            Failure::WrongUsage(
                "choose a name for the archive with -o, like -o backup.zipit".into(),
            )
        })?,
    };
    let mode = match mode {
        ModeArg::Fast => Mode::Fast,
        ModeArg::Balanced => Mode::Balanced,
        ModeArg::Max => Mode::Max,
    };
    let bar = Bar::new();
    let report = pack(&paths, &out, &PackOptions { overwrite, ..PackOptions::new(mode) }, &bar);
    bar.0.finish_and_clear();
    let report = report.map_err(|e| match e {
        Error::OutputExists(path) if path.is_dir() => {
            Failure::Failed(format!("{} is a folder", shown(&path)))
        }
        Error::OutputExists(path) => {
            Failure::Failed(format!("{} already exists. --overwrite replaces it.", shown(&path)))
        }
        other => explain(other, &out),
    })?;
    let name = out.file_name().map_or(&*out, Path::new);
    println!(
        "{}: {}, was {} ({})",
        shown(name),
        size(report.packed_bytes),
        size(report.raw_bytes),
        saving(report.raw_bytes, report.packed_bytes)
    );
    Ok(report.skipped)
}

fn run_extract(
    path: &Path,
    output: Option<PathBuf>,
    only: Option<String>,
    existing: Existing,
) -> Outcome {
    let archive = Archive::open(path).map_err(|e| explain(e, path))?;
    let dest = match output {
        Some(folder) => without_quote(folder),
        None if path.extension().is_some() => path.with_extension(""),
        None => return Err(Failure::WrongUsage("choose a folder to extract into with -o".into())),
    };
    let full = std::path::absolute(&dest).unwrap_or_else(|_| dest.clone());
    match &only {
        None => println!("Extracting {} to {}", contents(&archive), shown(&full)),
        Some(name) => println!("Extracting {name} to {}", shown(&full)),
    }
    let only = only.map(|name| {
        let name = name.replace('\\', "/");
        name.strip_prefix("./").unwrap_or(&name).to_owned()
    });
    let bar = Bar::new();
    let report =
        extract(&archive, &dest, &ExtractOptions { only, existing, ..Default::default() }, &bar);
    bar.0.finish_and_clear();
    let report = report.map_err(|e| match e {
        Error::WouldOverwrite(files) => {
            const SHOWN: usize = 10;
            let mut message = format!("{} already there:\n", count(files.len() as u64, "file"));
            for file in files.iter().take(SHOWN) {
                message += &format!("  {}\n", shown(file));
            }
            if files.len() > SHOWN {
                message += &format!("  ... and {} more\n", files.len() - SHOWN);
            }
            message +=
                "Nothing was extracted. --overwrite replaces them, --skip-existing keeps them.";
            Failure::Failed(message)
        }
        Error::OutputExists(path) => {
            Failure::Failed(format!("{} is a file, not a folder", shown(&path)))
        }
        other => explain(other, path),
    })?;
    let mut done = format!("Extracted {}, {}", count(report.files, "file"), size(report.bytes));
    if report.kept_existing > 0 {
        done += &format!(", and kept {}", count(report.kept_existing, "existing file"));
    }
    println!("{done}");
    Ok(report.skipped)
}

fn run_list(path: &Path) -> Outcome {
    let archive = Archive::open(path).map_err(|e| explain(e, path))?;
    let list = || -> io::Result<()> {
        let mut out = BufWriter::new(io::stdout().lock());
        for entry in archive.entries() {
            let name = shown(Path::new(&entry.path));
            match &entry.kind {
                EntryKind::File { size: bytes, .. } => {
                    writeln!(out, "{:>10}  {name}", size(*bytes))?
                }
                EntryKind::Dir => writeln!(out, "{:>10}  {name}/", "")?,
                EntryKind::Link { target, .. } => {
                    writeln!(out, "{:>10}  {name} -> {}", "link", shown(Path::new(target)))?;
                }
            }
        }
        writeln!(out, "{}", contents(&archive))?;
        out.flush()
    };
    match list() {
        // The reader, for example `more`, has seen enough.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(Vec::new()),
        Err(e) => Err(Failure::Failed(e.to_string())),
        Ok(()) => Ok(Vec::new()),
    }
}

fn run_test(path: &Path) -> Outcome {
    let archive = Archive::open(path).map_err(|e| explain(e, path))?;
    let bar = Bar::new();
    let damaged = test_archive(&archive, &bar);
    bar.0.finish_and_clear();
    let damaged = damaged.map_err(|e| explain(e, path))?;
    if damaged.is_empty() {
        println!("OK: {}", contents(&archive));
    }
    Ok(damaged)
}

/// `path` is the archive the command was about.
fn explain(e: Error, path: &Path) -> Failure {
    let path = shown(path);
    Failure::Failed(match e {
        Error::NotAnArchive => format!("{path} is not a zipit archive"),
        Error::Damaged(_) | Error::NewerVersion => format!("{path}: {e}"),
        Error::NotEnoughSpace { needed, free } => {
            format!("not enough free space: {} needed, {} available", size(needed), size(free))
        }
        Error::Cancelled => "Cancelled.".to_owned(),
        other => other.to_string(),
    })
}

/// Beside the first item and named after it. A drive has no obvious name, and an archive
/// can't be packed into itself.
fn default_archive(paths: &[PathBuf]) -> Option<PathBuf> {
    let path = std::path::absolute(paths.first()?).ok()?;
    let mut name = if path.is_file() { path.file_stem() } else { path.file_name() }?.to_owned();
    name.push(".zipit");
    let archive = path.with_file_name(name);
    let is_archive = |path: &PathBuf| {
        std::path::absolute(path)
            .is_ok_and(|path| path.as_os_str().eq_ignore_ascii_case(archive.as_os_str()))
    };
    (!paths.iter().any(is_archive)).then_some(archive)
}

/// The shell turns `"C:\My Games\"` into a path that ends with a quote.
fn without_quote(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_suffix('"')) {
        Some(text) => OsString::from(text).into(),
        None => path,
    }
}

/// Names from an archive could contain codes that control the terminal.
fn shown(path: &Path) -> String {
    path.to_string_lossy().replace(char::is_control, "\u{fffd}")
}

fn contents(archive: &Archive) -> String {
    let files = archive.entries().iter().filter(|e| matches!(e.kind, EntryKind::File { .. }));
    format!("{}, {}", count(files.count() as u64, "file"), size(archive.total_size()))
}

fn count(n: u64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// In units of 1024, as Windows shows them.
fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for larger in ["KB", "MB", "GB", "TB"] {
        // 1023.95 would be rounded to 1024.0.
        if value < 1023.95 {
            break;
        }
        value /= 1024.0;
        unit = larger;
    }
    if unit == "B" { format!("{bytes} B") } else { format!("{value:.1} {unit}") }
}

fn saving(before: u64, after: u64) -> String {
    if after >= before {
        return "not smaller".to_owned();
    }
    format!("{:.0}% smaller", (before - after) as f64 / before as f64 * 100.0)
}

/// Hidden by indicatif when the output isn't a terminal.
struct Bar(ProgressBar);

impl Bar {
    fn new() -> Self {
        let style = ProgressStyle::with_template("{bar:30} {percent:>3}%  {speed}  {eta} left")
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .with_key("speed", |state: &ProgressState, w: &mut dyn std::fmt::Write| {
                // Only the bar is affected if this fails.
                let _ = write!(w, "{}/s", size(state.per_sec() as u64));
            });
        let bar = ProgressBar::new(0).with_style(style);
        bar.enable_steady_tick(Duration::from_millis(200));
        Self(bar)
    }
}

impl Progress for Bar {
    fn update(&self, done: u64, total: u64, _packed: u64) {
        self.0.set_length(total);
        self.0.set_position(done);
    }

    fn cancelled(&self) -> bool {
        CANCELLED.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_look_like_in_windows() {
        let cases = [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (1_048_575, "1.0 MB"),
            (51_754_355_917, "48.2 GB"),
            (u64::MAX, "16777216.0 TB"),
        ];
        for (bytes, want) in cases {
            assert_eq!(size(bytes), want);
        }
    }

    #[test]
    fn savings_are_rounded_and_never_negative() {
        assert_eq!(saving(482, 318), "34% smaller");
        assert_eq!(saving(10, 12), "not smaller");
        assert_eq!(saving(0, 100), "not smaller");
    }

    #[test]
    fn names_cannot_control_the_terminal() {
        assert_eq!(shown(Path::new("a\x1b[2Jb")), "a\u{fffd}[2Jb");
    }
}
