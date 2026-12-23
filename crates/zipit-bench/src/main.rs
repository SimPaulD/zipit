//! Compares zipit with NanaZip on real folders, which are only read.
//!
//! Every extracted folder is compared with the original. A difference ends the
//! benchmark: a fast tool that loses data has no speed.

use std::error::Error;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{fs, io};

use clap::Parser;
use walkdir::WalkDir;
use zipit_core::winfs::free_space;
use zipit_testkit::compare_trees;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Compares zipit with NanaZip and prints Markdown tables.
#[derive(Parser)]
struct Args {
    #[arg(required = true)]
    folders: Vec<PathBuf>,
    /// Where archives and extracted files go; they are deleted afterwards
    #[arg(long)]
    work: PathBuf,
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..))]
    runs: u32,
    #[arg(long, default_value = "7z")]
    seven_zip: PathBuf,
    /// [default: the zipit.exe beside this program]
    #[arg(long)]
    zipit: Option<PathBuf>,
    /// Only the tools whose name contains this, like "balanced" or "NanaZip 5"
    #[arg(long)]
    only: Vec<String>,
}

enum Tool {
    Zipit { mode: &'static str },
    NanaZip { level: u8 },
}

/// The times of one tool, one per run.
#[derive(Default)]
struct Times {
    pack: Vec<Duration>,
    extract: Vec<Duration>,
    test: Vec<Duration>,
    size: u64,
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<()> {
    let zipit = match &args.zipit {
        Some(path) => path.clone(),
        None => std::env::current_exe()?.with_file_name("zipit.exe"),
    };
    let tools: Vec<Tool> = ["fast", "balanced", "max"]
        .map(|mode| Tool::Zipit { mode })
        .into_iter()
        .chain([1, 5, 9].map(|level| Tool::NanaZip { level }))
        .filter(|t| args.only.is_empty() || args.only.iter().any(|only| t.name().contains(only)))
        .collect();
    for folder in &args.folders {
        println!("{}", bench_folder(folder, args, &zipit, &tools)?);
    }
    Ok(())
}

fn bench_folder(folder: &Path, args: &Args, zipit: &Path, tools: &[Tool]) -> Result<String> {
    let folder = fs::canonicalize(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    // Without the `\\?\` that some versions of 7z don't understand.
    let folder = PathBuf::from(folder.to_str().ok_or("not Unicode")?.trim_start_matches(r"\\?\"));
    let name = folder.file_name().ok_or("a drive can't be measured")?.to_owned();
    let (files, bytes) = read_everything(&folder)?;
    let free = free_space(&args.work)?;
    if free / 5 < bytes / 2 {
        return Err(
            format!("{}: not enough free space for the work files", folder.display()).into()
        );
    }

    let mut times: Vec<_> = tools.iter().map(|_| Times::default()).collect();
    for run in 0..args.runs as usize {
        for i in 0..tools.len() {
            // Another tool goes first in each run, so caching favours nobody.
            let at = (i + run) % tools.len();
            let (tool, times) = (&tools[at], &mut times[at]);
            eprintln!("{}: run {} of {}, {}", name.display(), run + 1, args.runs, tool.name());
            let work = tempfile::Builder::new().prefix("zipit-bench-").tempdir_in(&args.work)?;
            let archive = work.path().join(if tool.is_zipit() { "a.zipit" } else { "a.7z" });
            let out = work.path().join("out");
            times.pack.push(time(tool.pack(args, zipit, &folder, &archive))?);
            times.size = fs::metadata(&archive)?.len();
            times.test.push(time(tool.test(args, zipit, &archive))?);
            times.extract.push(time(tool.extract(args, zipit, &archive, &out))?);
            // 7z stores the folder itself, zipit what is in it.
            let result = if tool.is_zipit() { out } else { out.join(&name) };
            compare_trees(&folder, &result).map_err(|e| format!("{}: {e}", tool.name()))?;
            work.close()?;
        }
    }

    let mut table = format!("### {}: {}, {files} files\n\n", name.display(), size(bytes));
    table += "| Tool | Size | Of original | Pack | Extract | Test |\n|---|---|---|---|---|---|\n";
    for (tool, times) in tools.iter().zip(times) {
        let share = times.size as f64 / bytes.max(1) as f64 * 100.0;
        let speed = |mut times: Vec<Duration>| {
            times.sort();
            let median = times[times.len() / 2].as_secs_f64();
            format!("{median:.2} s, {:.0} MB/s", bytes as f64 / 1_048_576.0 / median)
        };
        writeln!(
            table,
            "| {} | {} | {share:.1}% | {} | {} | {} |",
            tool.name(),
            size(times.size),
            speed(times.pack),
            speed(times.extract),
            speed(times.test)
        )?;
    }
    Ok(table)
}

impl Tool {
    fn name(&self) -> String {
        match self {
            Tool::Zipit { mode } => format!("zipit {mode}"),
            Tool::NanaZip { level } => format!("NanaZip {level}"),
        }
    }

    fn is_zipit(&self) -> bool {
        matches!(self, Tool::Zipit { .. })
    }

    fn pack(&self, args: &Args, zipit: &Path, folder: &Path, archive: &Path) -> Command {
        let mut command;
        match self {
            Tool::Zipit { mode } => {
                command = Command::new(zipit);
                command.arg("pack").arg(folder).arg("-o").arg(archive).args(["--mode", mode]);
            }
            Tool::NanaZip { level } => {
                command = Command::new(&args.seven_zip);
                command.arg("a").arg(format!("-mx={level}")).arg(archive).arg(folder);
            }
        }
        command
    }

    fn extract(&self, args: &Args, zipit: &Path, archive: &Path, out: &Path) -> Command {
        let mut command;
        if self.is_zipit() {
            command = Command::new(zipit);
            command.arg("extract").arg(archive).arg("-o").arg(out);
        } else {
            let mut to = std::ffi::OsString::from("-o");
            to.push(out);
            command = Command::new(&args.seven_zip);
            command.arg("x").arg(archive).arg(to);
        }
        command
    }

    fn test(&self, args: &Args, zipit: &Path, archive: &Path) -> Command {
        let mut command;
        if self.is_zipit() {
            command = Command::new(zipit);
            command.arg("test");
        } else {
            command = Command::new(&args.seven_zip);
            command.arg("t");
        }
        command.arg(archive);
        command
    }
}

/// Runs the command, which must succeed without skipping anything.
fn time(mut command: Command) -> Result<Duration> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let start = Instant::now();
    let done = command.output().map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    let time = start.elapsed();
    if done.status.success() {
        return Ok(time);
    }
    let errors = String::from_utf8_lossy(&done.stderr);
    Err(format!("{command:?} failed with {}: {errors}", done.status).into())
}

/// Counts files and bytes, and brings the files into Windows' cache.
fn read_everything(folder: &Path) -> Result<(u64, u64)> {
    let (mut files, mut bytes) = (0, 0);
    for entry in WalkDir::new(folder) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let mut file = fs::File::open(entry.path())
                .map_err(|e| format!("{}: {e}", entry.path().display()))?;
            files += 1;
            bytes += io::copy(&mut file, &mut io::sink())?;
        }
    }
    Ok((files, bytes))
}

fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb < 1024.0 { format!("{mb:.1} MB") } else { format!("{:.2} GB", mb / 1024.0) }
}
