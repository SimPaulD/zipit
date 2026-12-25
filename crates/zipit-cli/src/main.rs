//! The `zipit` command.
//!
//! Exit codes: 0 done, 1 failed, 2 wrong usage, 3 done, but something was skipped or
//! is damaged.

use std::io::{self, BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressState, ProgressStyle};
use zipit_core::checksum::{Checksums, Match, checksums};
use zipit_core::drain::{After, Settings, drain_with};
use zipit_core::format::{Entry, EntryKind};
use zipit_core::names::{
    another_folder, default_archive, default_folder, from_shell, has_double_folder,
};
use zipit_core::winfs::read_hidden_line;
use zipit_core::words::{count, part_size, saving, size};
use zipit_core::{
    Archive, Changes, Error, Existing, ExtractOptions, Mode, Originals, PackKind, PackOptions,
    Password, Progress, Skipped, cant_change, change, extract, pack, plan_drain, starter,
    test_archive,
};

/// Packs files and folders into small archives, and extracts archives of many types.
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
        /// Ask for a password, for .zipit, .7z and .zip. In a .zip the names stay visible
        #[arg(short, long)]
        password: bool,
        /// Split the archive into parts of this size, like 700MB or 4GB
        #[arg(short, long, value_name = "SIZE", value_parser = split_size)]
        split: Option<u64>,
        /// Move the originals to the recycle bin if everything went well
        #[arg(long)]
        recycle: bool,
        /// Create a program that extracts itself, for people without zipit
        #[arg(long)]
        exe: bool,
    },
    /// Extract an archive into a folder: .zipit, .zip, .7z, .rar, .tar, .tar.gz and more
    Extract {
        archive: PathBuf,
        /// The folder to extract into [default: named after the archive, and beside it]
        #[arg(short, long, value_name = "FOLDER")]
        output: Option<PathBuf>,
        /// Extract only this file or folder. Can be given several times
        #[arg(long, value_name = "PATH")]
        only: Vec<String>,
        /// Replace files that exist
        #[arg(long)]
        overwrite: bool,
        /// Keep files that exist and extract the others
        #[arg(long, conflicts_with = "overwrite")]
        skip_existing: bool,
        /// Delete the archive bit by bit while extracting, if there isn't enough space for both.
        /// At the end it is gone. Goes on where it was if it was stopped
        #[arg(long, conflicts_with_all = ["only", "overwrite", "skip_existing"])]
        delete_as_it_goes: bool,
    },
    /// List the contents of an archive
    List { archive: PathBuf },
    /// Check an archive for damage without extracting it
    Test { archive: PathBuf },
    /// Add files or folders to an archive
    Add {
        archive: PathBuf,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// The folder in the archive to put them into [default: the top]
        #[arg(long, value_name = "FOLDER", default_value = "", hide_default_value = true)]
        to: String,
        /// Replace files that are in the archive already
        #[arg(long)]
        overwrite: bool,
    },
    /// Delete files or folders from an archive
    Delete {
        archive: PathBuf,
        /// As `zipit list` shows them
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Show the checksums of files, or compare a file with a published one
    Checksum {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(short, long, value_enum, default_value_t)]
        kind: KindArg,
        /// Say whether this is a checksum of the file. Its kind is recognised
        #[arg(long, value_name = "CHECKSUM", conflicts_with = "kind")]
        compare: Option<String>,
    },
    /// Rename or move a file or folder in an archive
    Rename {
        archive: PathBuf,
        /// As `zipit list` shows it
        old: String,
        /// The new name, together with the folder it is in
        new: String,
    },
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

#[derive(Clone, Copy, Default, ValueEnum)]
enum KindArg {
    #[default]
    Sha256,
    Sha1,
    Md5,
    Sha512,
    Crc32,
    Blake3,
}

impl KindArg {
    fn of(self, sums: Checksums) -> String {
        match self {
            KindArg::Sha256 => sums.sha256,
            KindArg::Sha1 => sums.sha1,
            KindArg::Md5 => sums.md5,
            KindArg::Sha512 => sums.sha512,
            KindArg::Crc32 => sums.crc32,
            KindArg::Blake3 => sums.blake3,
        }
    }
}

/// What goes to the user when a command can't be carried out.
enum Failure {
    Failed(String),
    WrongUsage(String),
    /// The archive is fine, but not everything was done. The reason was shown.
    Partly,
}

impl From<ModeArg> for Mode {
    fn from(mode: ModeArg) -> Self {
        match mode {
            ModeArg::Fast => Mode::Fast,
            ModeArg::Balanced => Mode::Balanced,
            ModeArg::Max => Mode::Max,
        }
    }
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
        Command::Pack { paths, output, mode, overwrite, password, split, recycle, exe } => {
            let opts = PackOptions { overwrite, split, recycle, ..PackOptions::new(mode.into()) };
            run_pack(paths, output, opts, password, exe)
        }
        Command::Extract { archive, output, delete_as_it_goes: true, .. } => {
            run_drain(&from_shell(archive), output.map(from_shell))
        }
        Command::Extract { archive, output, only, overwrite, skip_existing, .. } => {
            let existing = match (overwrite, skip_existing) {
                (true, _) => Existing::Overwrite,
                (_, true) => Existing::Skip,
                _ => Existing::Stop,
            };
            run_extract(&from_shell(archive), output, only, existing)
        }
        Command::List { archive } => run_list(&from_shell(archive)),
        Command::Test { archive } => run_test(&from_shell(archive)),
        Command::Add { archive, paths, to, overwrite } => {
            let to = path_in_archive(&to);
            let add = paths.into_iter().map(|path| (from_shell(path), to.clone())).collect();
            let changes = Changes { add, replace: overwrite, ..Default::default() };
            run_change(&from_shell(archive), &changes)
        }
        Command::Delete { archive, paths } => {
            let delete = paths.iter().map(|path| path_in_archive(path)).collect();
            run_change(&from_shell(archive), &Changes { delete, ..Default::default() })
        }
        Command::Checksum { files, compare: Some(text), .. } => match &files[..] {
            [file] => run_compare(&from_shell(file.clone()), &text),
            _ => Err(Failure::WrongUsage("--compare needs exactly one file".into())),
        },
        Command::Checksum { files, kind, .. } => run_checksum(files, kind),
        Command::Rename { archive, old, new } => {
            let rename = vec![(path_in_archive(&old), path_in_archive(&new))];
            run_change(&from_shell(archive), &Changes { rename, ..Default::default() })
        }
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
        Err(Failure::Partly) => ExitCode::from(3),
    }
}

fn run_pack(
    paths: Vec<PathBuf>,
    output: Option<PathBuf>,
    mut opts: PackOptions,
    with_password: bool,
    exe: bool,
) -> Outcome {
    let paths: Vec<_> = paths.into_iter().map(from_shell).collect();
    let is_named = output.is_some();
    let mut out = match output {
        Some(out) => from_shell(out),
        None => default_archive(&paths).ok_or_else(|| {
            Failure::WrongUsage(
                "choose a name for the archive with -o, like -o backup.zipit".into(),
            )
        })?,
    };
    if exe && !is_named {
        out.set_extension("exe");
    }
    let ends_in_exe = out.extension().is_some_and(|ending| ending.eq_ignore_ascii_case("exe"));
    if exe && !ends_in_exe {
        return Err(Failure::WrongUsage("the name has to end in .exe, like -o backup.exe".into()));
    }
    if ends_in_exe {
        opts.exe = Some(starter().map_err(|e| Failure::Failed(e.to_string()))?);
    }
    let ending = out.extension().map(|ending| ending.to_string_lossy().into_owned());
    opts.kind = match (PackKind::from_name(&out), ending) {
        _ if ends_in_exe => PackKind::Zipit,
        (Some(kind), _) => kind,
        (None, None) => PackKind::Zipit,
        (None, Some(ending)) => {
            return Err(Failure::WrongUsage(Error::CantCreate(ending).to_string()));
        }
    };
    if with_password {
        if !opts.kind.can_have_password() {
            return Err(Failure::WrongUsage(Error::NoPasswordPossible.to_string()));
        }
        opts.password = Some(new_password()?);
    }
    let bar = Bar::new();
    let report = pack(&paths, &out, &opts, &bar);
    bar.0.finish_and_clear();
    let report = report.map_err(|e| match e {
        Error::OutputExists(path) if path.is_dir() => {
            Failure::Failed(format!("{} is a folder", shown(&path)))
        }
        Error::OutputExists(path) => {
            Failure::Failed(format!("{} already exists. --overwrite replaces it.", shown(&path)))
        }
        Error::WouldOverwrite(files) => {
            let head = format!("{} already exist", count(files.len() as u64, "file"));
            Failure::Failed(listed(&head, &files, "--overwrite replaces them."))
        }
        other => explain(other, &out),
    })?;
    let name_of = |path: &Path| shown(path.file_name().map_or(path, Path::new));
    let name = name_of(&report.path);
    println!(
        "{name}: {}, was {} ({})",
        size(report.packed_bytes),
        size(report.raw_bytes),
        saving(report.raw_bytes, report.packed_bytes)
    );
    if let Some(archive) = &report.beside {
        let what = match report.parts {
            1 => name_of(archive),
            parts => format!(
                "the {} of {}",
                count(parts as u64, "part"),
                name_of(&archive.with_extension(""))
            ),
        };
        println!("It needs {what}. Keep them in the same folder.");
    } else if report.parts > 1 {
        let parts = count(report.parts as u64, "part");
        println!("In {parts}. All of them are needed to open it.");
    }
    if report.kept_old {
        eprintln!("{} was not replaced, because the new archive is incomplete.", name_of(&out));
    }
    match report.originals {
        Originals::Kept => {}
        Originals::Moved => println!("The originals are in the recycle bin."),
        Originals::KeptBecause(why) => {
            eprintln!("The originals stay where they are, because {why}.");
            if report.skipped.is_empty() {
                return Err(Failure::Partly);
            }
        }
        Originals::PartlyMoved { left, reason } => {
            eprintln!("Only a part of the originals is in the recycle bin, because {reason}.");
            eprintln!("Not completely moved:");
            left.iter().for_each(|path| eprintln!("  {}", shown(path)));
            return Err(Failure::Partly);
        }
    }
    Ok(report.skipped)
}

fn listed(head: &str, files: &[PathBuf], end: &str) -> String {
    const SHOWN: usize = 10;
    let mut message = format!("{head}:\n");
    for file in files.iter().take(SHOWN) {
        message += &format!("  {}\n", shown(file));
    }
    if files.len() > SHOWN {
        message += &format!("  ... and {} more\n", files.len() - SHOWN);
    }
    message + end
}

fn split_size(text: &str) -> Result<u64, String> {
    part_size(text).ok_or_else(|| "enter a size like 700MB or 4GB".to_owned())
}

/// Asks twice, because nobody could open the archive after a typing mistake.
fn new_password() -> Result<Password, Failure> {
    let failed = |e: Error| match e {
        Error::PasswordNeeded => Failure::Failed("Nothing was typed.".to_owned()),
        Error::Cancelled => Failure::Failed("Cancelled.".to_owned()),
        e => Failure::Failed(e.to_string()),
    };
    let password = read_password("Password: ").map_err(failed)?;
    let same = match read_password("Again: ") {
        Ok(again) => again == password,
        Err(Error::PasswordNeeded) => false,
        Err(e) => return Err(failed(e)),
    };
    if same {
        Ok(password)
    } else {
        Err(Failure::Failed("The two passwords are different.".to_owned()))
    }
}

/// Asks for the password if the names need one, or the content and that is what `for_content` says.
fn open(path: &Path, for_content: bool) -> Result<Archive, Failure> {
    let open = |password: Option<&Password>| {
        let bar = Bar::new();
        let archive = Archive::open_with(path, password, &bar);
        bar.0.finish_and_clear();
        archive
    };
    let archive = match open(None) {
        Err(Error::PasswordNeeded) => {
            read_password("Password: ").and_then(|password| open(Some(&password)))
        }
        Ok(archive) if for_content && archive.locked() => read_password("Password: ")
            .and_then(|password| archive.unlock(&password))
            .map(|()| archive),
        archive => archive,
    };
    archive.map_err(|e| explain(e, path))
}

fn read_password(prompt: &str) -> zipit_core::Result<Password> {
    eprint!("{prompt}");
    let password = read_hidden_line();
    // Nobody saw the end of the line either.
    eprintln!();
    if CANCELLED.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    match password? {
        password if password.is_empty() => Err(Error::PasswordNeeded),
        password => Ok(Password::new(password)),
    }
}

fn run_extract(
    path: &Path,
    output: Option<PathBuf>,
    only: Vec<String>,
    existing: Existing,
) -> Outcome {
    let archive = open(path, true)?;
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    // Into a folder that was named, everything goes as it is.
    let is_named = output.is_some();
    let dest = output.map_or_else(|| absolute(&default_folder(path)), from_shell);
    let without_top = !is_named && has_double_folder(archive.entries(), &dest);
    let what = if only.is_empty() { contents(&archive) } else { only.join(", ") };
    println!("Extracting {what} to {}", shown(&absolute(&dest)));
    let is_all = only.is_empty() && existing == Existing::Stop;
    let only = only.iter().map(|path| path_in_archive(path)).collect();
    let bar = Bar::new();
    let options = ExtractOptions { only, without_top, existing, ..Default::default() };
    let report = match (testing::number("NEEDED"), testing::number("FREE")) {
        (Some(needed), Some(free)) => Err(Error::NotEnoughSpace { needed, free }),
        _ => extract(&archive, &dest, &options, &bar),
    };
    bar.0.finish_and_clear();
    let report = report.map_err(|e| match e {
        Error::WouldOverwrite(files) => {
            let head = format!("{} already there", count(files.len() as u64, "file"));
            let end =
                "Nothing was extracted. --overwrite replaces them, --skip-existing keeps them.";
            Failure::Failed(listed(&head, &files, end))
        }
        Error::OutputExists(path) => {
            Failure::Failed(format!("{} is a file, not a folder", shown(&path)))
        }
        Error::NotEnoughSpace { needed, free } if is_all => {
            let mut message = no_space(needed, free);
            // If this isn't possible, there is nothing to say about it.
            if let Ok(plan) = plan_drain(&archive, &dest, without_top)
                && plan.needed <= free
            {
                let needed = size(plan.needed);
                message += &format!(
                    "\n--delete-as-it-goes needs only {needed}. It deletes the archive while it extracts."
                );
            }
            Failure::Failed(message)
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

/// Extracts an archive that doesn't fit beside its files, and deletes it on the way.
fn run_drain(path: &Path, output: Option<PathBuf>) -> Outcome {
    let archive = open(path, true)?;
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let is_named = output.is_some();
    let mut dest = output.unwrap_or_else(|| absolute(&default_folder(path)));
    let without_top = !is_named && has_double_folder(archive.entries(), &dest);
    if let Some(rest) = archive.rest() {
        let percent = rest.done.saturating_mul(100) / rest.total.max(1);
        println!("Going on at {percent}%, extracting to {}", shown(&rest.dest));
    } else {
        if !is_named && dest.symlink_metadata().is_ok() {
            dest = another_folder(&dest);
        }
        let to = shown(&absolute(&dest));
        println!("Testing {}, then extracting to {to}", contents(&archive));
    }
    let bar = Bar::new();
    let free = testing::number("FREE");
    let free = free.map(|free| move |_| free);
    let mut settings = Settings {
        free: free.as_ref().map(|free| free as _),
        stop_at: testing::number("STOP").map(|round| (round as usize, After::Free)),
        ..Default::default()
    };
    settings.round = testing::number("ROUND").unwrap_or(settings.round);
    let drained = drain_with(&archive, &dest, without_top, &bar, &settings);
    bar.0.finish_and_clear();
    let drained = drained.map_err(|e| {
        let is_started = archive.reopen().is_ok_and(|archive| archive.rest().is_some());
        let go_on = how_to_go_on(path);
        let go_on = go_on.trim_start_matches("Go on with: ");
        let failure = match e {
            Error::Gone(folder) if is_started => {
                return Failure::Failed(format!(
                    "{} is no longer there. It holds what is extracted already. Once it is back, \
                     go on with: {go_on}",
                    shown(&folder)
                ));
            }
            e @ Error::RestChanged(_) => {
                return Failure::Failed(format!("{e}. Put it back, then go on with: {go_on}"));
            }
            e @ Error::Damaged(_) => return explain(e, path),
            Error::OutputExists(_) => Failure::Failed(format!(
                "{} already exists. --delete-as-it-goes needs a new folder.",
                shown(&dest)
            )),
            Error::CantDrain(why) => {
                Failure::Failed(format!("{} can't be deleted on the way: {why}", shown(path)))
            }
            e => explain(e, path),
        };
        match failure {
            Failure::Failed(message) if is_started => Failure::Failed(format!(
                "{}. What is extracted is safe.\n{}",
                message.trim_end_matches('.'),
                how_to_go_on(path)
            )),
            failure => failure,
        }
    })?;
    let name = shown(path.file_name().map_or(path, Path::new));
    let report = drained.report;
    let files = count(report.files, "file");
    println!("Extracted {files}, {}, and deleted {name}", size(report.bytes));
    Ok(report.skipped)
}

fn how_to_go_on(path: &Path) -> String {
    let name = shown(path);
    let name = if name.contains(' ') { format!("\"{name}\"") } else { name };
    format!("Go on with: zipit extract {name} --delete-as-it-goes")
}

fn no_space(needed: u64, free: u64) -> String {
    format!("not enough free space: {} needed, {} available", size(needed), size(free))
}

/// What the tests of this program pretend. Not in the program that people get.
mod testing {
    pub fn number(name: &str) -> Option<u64> {
        if !cfg!(debug_assertions) {
            return None;
        }
        std::env::var(format!("ZIPIT_TEST_{name}")).ok()?.parse().ok()
    }
}

/// The way archives write it, from the way people type it.
fn path_in_archive(typed: &str) -> String {
    let path = typed.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    path.trim_end_matches('/').to_owned()
}

fn run_change(path: &Path, changes: &Changes) -> Outcome {
    // Nobody should have to type a password for nothing.
    let archive = open(path, false)?;
    if let Some(why) = cant_change(&archive) {
        return Err(explain(Error::CantChange(why), path));
    }
    if archive.locked() {
        let unlocked = read_password("Password: ").and_then(|password| archive.unlock(&password));
        unlocked.map_err(|e| explain(e, path))?;
    }
    let is_file = |entry: &&Entry| entry.file_size().is_some();
    let before = archive.entries().iter().filter(is_file).count() as u64;
    let bar = Bar::new();
    let report = change(&archive, changes, &PackOptions::new(Mode::Balanced), &bar);
    bar.0.finish_and_clear();
    let report = report.map_err(|e| match e {
        Error::WouldOverwrite(files) => {
            let head = format!("{} already in the archive", count(files.len() as u64, "file"));
            Failure::Failed(listed(
                &head,
                &files,
                "Nothing was changed. --overwrite replaces them.",
            ))
        }
        Error::OutputIsInput(_) => Failure::Failed("An archive can't be put into itself.".into()),
        e => explain(e, path),
    })?;
    // Folders may hold no files.
    let number = |files: u64, items: usize| match files {
        0 => count(items as u64, "item"),
        files => count(files, "file"),
    };
    let done = if let Some((old, new)) = changes.rename.first() {
        format!("Renamed {} to {}", shown(Path::new(old)), shown(Path::new(new)))
    } else if changes.delete.is_empty() {
        format!("Added {}", number(report.added, changes.add.len()))
    } else {
        format!("Deleted {}", number(before.saturating_sub(report.files), changes.delete.len()))
    };
    let name = shown(path.file_name().map_or(path, Path::new));
    println!("{done}. {name} is now {}.", size(report.packed_bytes));
    Ok(report.skipped)
}

fn run_list(path: &Path) -> Outcome {
    let archive = open(path, false)?;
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
        Ok(()) => Ok(archive.left_out().to_vec()),
    }
}

fn run_test(path: &Path) -> Outcome {
    let archive = open(path, true)?;
    let bar = Bar::new();
    let damaged = test_archive(&archive, &bar);
    bar.0.finish_and_clear();
    let damaged = damaged.map_err(|e| explain(e, path))?;
    if damaged.is_empty() {
        println!("OK: {}", contents(&archive));
    }
    Ok(damaged)
}

/// Prints lines that `sha256sum -c` and similar programs understand.
fn run_checksum(files: Vec<PathBuf>, kind: KindArg) -> Outcome {
    let mut skipped = Vec::new();
    let all = files.len();
    for file in files.into_iter().map(from_shell) {
        match read_checksums(&file) {
            Ok(sums) => {
                // They take \ for a part of the name.
                let name = shown(&file).replace('\\', "/");
                let written = writeln!(io::stdout(), "{}  {name}", kind.of(sums));
                match written {
                    Err(e) if e.kind() == ErrorKind::BrokenPipe => return Ok(Vec::new()),
                    written => written.map_err(|e| Failure::Failed(e.to_string()))?,
                }
            }
            Err(Error::Io { path, source }) if all > 1 => {
                skipped.push(Skipped { path, reason: source.to_string() });
            }
            Err(error) => return Err(explain(error, &file)),
        }
    }
    if skipped.len() == all { Err(nothing_read(&skipped)) } else { Ok(skipped) }
}

fn nothing_read(skipped: &[Skipped]) -> Failure {
    let line = |item: &Skipped| format!("{}: {}", shown(&item.path), item.reason);
    Failure::Failed(skipped.iter().map(line).collect::<Vec<_>>().join("\n"))
}

fn run_compare(file: &Path, text: &str) -> Outcome {
    let sums = read_checksums(file).map_err(|e| explain(e, file))?;
    match sums.compare(text) {
        Match::Same(kind) => {
            println!("The same {kind}.");
            Ok(Vec::new())
        }
        Match::Different(kind) => {
            let own = sums.all().into_iter().find(|(name, _)| *name == kind);
            let own = own.map_or("", |(_, sum)| sum);
            Err(Failure::Failed(format!("Different: the {kind} of this file is {own}.")))
        }
        Match::NotAChecksum => {
            Err(Failure::WrongUsage(format!("{text:?} isn't a complete checksum")))
        }
    }
}

fn read_checksums(file: &Path) -> zipit_core::Result<Checksums> {
    let bar = Bar::new();
    let sums = checksums(file, &bar);
    bar.0.finish_and_clear();
    sums
}

/// `path` is the archive the command was about.
fn explain(e: Error, path: &Path) -> Failure {
    let path = shown(path);
    Failure::Failed(match e {
        Error::NotAnArchive => format!("{path} is not an archive zipit can open"),
        Error::Damaged(_) | Error::NewerVersion | Error::NotEnoughMemory => format!("{path}: {e}"),
        Error::NotEnoughSpace { needed, free } => no_space(needed, free),
        Error::PartlyExtracted(_) => {
            format!("{path} is partly extracted.\n{}", how_to_go_on(Path::new(&path)))
        }
        Error::PasswordNeeded => "This archive needs a password.".to_owned(),
        Error::WrongPassword => "That password is wrong.".to_owned(),
        Error::Cancelled => "Cancelled.".to_owned(),
        other => other.to_string(),
    })
}

/// Names from an archive could contain codes that control the terminal.
fn shown(path: &Path) -> String {
    path.to_string_lossy().replace(char::is_control, "\u{fffd}")
}

fn contents(archive: &Archive) -> String {
    let files = archive.entries().iter().filter(|e| matches!(e.kind, EntryKind::File { .. }));
    format!("{}, {}", count(files.count() as u64, "file"), size(archive.total_size()))
}

/// Hidden by indicatif when the output isn't a terminal.
struct Bar(ProgressBar);

impl Bar {
    fn new() -> Self {
        let style =
            ProgressStyle::with_template("{msg}{bar:30} {percent:>3}%  {speed}  {eta} left")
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
        if !self.0.message().is_empty() {
            // The archive was checked first.
            self.0.set_message("");
            self.0.reset();
        }
        self.working(done, total);
    }

    fn working(&self, done: u64, total: u64) {
        self.0.set_length(total);
        // The threads may report in a different order than they counted.
        self.0.set_position(done.max(self.0.position()));
    }

    fn checking(&self, done: u64, total: u64) {
        // Only the first time.
        if self.0.message().is_empty() {
            self.0.set_message("Checking ");
            self.0.reset();
        }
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
    fn names_cannot_control_the_terminal() {
        assert_eq!(shown(Path::new("a\x1b[2Jb")), "a\u{fffd}[2Jb");
    }
}
