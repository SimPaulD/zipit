//! Compares zipit with NanaZip on real folders, which are only read.
//!
//! Every extracted folder is compared with the original. A difference ends the
//! benchmark: a fast tool that loses data has no speed.

use std::error::Error;
use std::ffi::OsString;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{fs, io};

use clap::Parser;
use walkdir::WalkDir;
use zipit_core::winfs::free_space;
use zipit_testkit::{clear_readonly, compare_trees};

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
    /// Only measure how fast both open archives of these types, like zip,7z,tar.zst
    #[arg(long, value_delimiter = ',')]
    open: Vec<String>,
    /// Only measure how fast both create archives of these types, like zip,7z,tar.zst
    #[arg(long, value_delimiter = ',', conflicts_with = "open")]
    create: Vec<String>,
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
        let table = match (&args.open[..], &args.create[..]) {
            ([], []) => bench_folder(folder, args, &zipit, &tools)?,
            ([], types) => bench_creating(folder, args, &zipit, &tools, types)?,
            (types, _) => bench_opening(folder, args, &zipit, types)?,
        };
        println!("{table}");
    }
    Ok(())
}

/// NanaZip packs the folder, and both programs open it.
fn bench_opening(folder: &Path, args: &Args, zipit: &Path, types: &[String]) -> Result<String> {
    let (folder, name, files, bytes) = prepare(folder, args)?;
    let mut table = format!("### {}: {}, {files} files\n\n", name.display(), size(bytes));
    table += "| Type | Size | zipit extracts | NanaZip extracts | zipit tests | NanaZip tests |\n";
    table += "|---|---|---|---|---|---|\n";
    let tools = [Tool::Zipit { mode: "" }, Tool::NanaZip { level: 5 }];
    for kind in types {
        let work = tempfile::Builder::new().prefix("zipit-bench-").tempdir_in(&args.work)?;
        let archive = work.path().join(format!("a.{kind}"));
        if let Some(outer) = kind.strip_prefix("tar.") {
            let tar = work.path().join("a.tar");
            time(tools[1].pack(args, zipit, &folder, &tar))?;
            // NanaZip knows this type by another name.
            let outer = if outer == "zst" { "zstd" } else { outer };
            let mut pack = tools[1].pack(args, zipit, &tar, &archive);
            pack.arg(format!("-t{outer}"));
            time(pack)?;
            fs::remove_file(tar)?;
        } else {
            time(tools[1].pack(args, zipit, &folder, &archive))?;
        }
        let extract = |tool: &Tool, out: &Path| {
            let command = tool.extract(args, zipit, &archive, out);
            // By itself, NanaZip would only unpack the .tar file.
            let two = kind.starts_with("tar.") && !tool.is_zipit();
            if two { time_two(command, args, out) } else { time(command) }
        };
        // Not compared with the folder, because some types can't keep exact dates.
        let expected = work.path().join("expected");
        extract(&tools[1], &expected)?;
        let mut times = [Times::default(), Times::default()];
        for run in 0..args.runs as usize {
            for at in [run % 2, (run + 1) % 2] {
                eprintln!("{}, {kind}: run {} of {}", name.display(), run + 1, args.runs);
                let (tool, out) = (&tools[at], work.path().join("out"));
                times[at].test.push(time(tool.test(args, zipit, &archive))?);
                times[at].extract.push(extract(tool, &out)?);
                compare_trees(&expected, &out)
                    .map_err(|e| format!("{kind}, {}: {e}", tool.name()))?;
                clear_readonly(&out);
                fs::remove_dir_all(out)?;
            }
        }
        clear_readonly(&expected);
        let [ours, theirs] = times;
        let size = size(fs::metadata(&archive)?.len());
        let columns = [ours.extract, theirs.extract, ours.test, theirs.test];
        writeln!(table, "| .{kind} | {size} | {} |", columns.map(|t| speed(t, bytes)).join(" | "))?;
        work.close()?;
    }
    Ok(table)
}

/// Both programs pack the folder, and NanaZip tests what zipit made.
fn bench_creating(
    folder: &Path,
    args: &Args,
    zipit: &Path,
    tools: &[Tool],
    types: &[String],
) -> Result<String> {
    let (folder, name, files, bytes) = prepare(folder, args)?;
    let mut table = format!("### {}: {}, {files} files\n\n", name.display(), size(bytes));
    table += "| Type | Tool | Size | Pack |\n|---|---|---|---|\n";
    for kind in types {
        let mut times: Vec<_> = tools.iter().map(|_| Times::default()).collect();
        for run in 0..args.runs as usize {
            for i in 0..tools.len() {
                let at = (i + run) % tools.len();
                let (tool, times) = (&tools[at], &mut times[at]);
                let of = args.runs;
                eprintln!("{}, {kind}: run {} of {of}, {}", name.display(), run + 1, tool.name());
                let work =
                    tempfile::Builder::new().prefix("zipit-bench-").tempdir_in(&args.work)?;
                let archive = work.path().join(format!("a.{kind}"));
                let outer = kind.strip_prefix("tar.").filter(|_| !tool.is_zipit());
                let mut pack = tool.pack(args, zipit, &folder, &archive);
                let mut first = Duration::ZERO;
                if let Some(outer) = outer {
                    let tar = work.path().join("a.tar");
                    first = time(tool.pack(args, zipit, &folder, &tar))?;
                    let outer = if outer == "zst" { "zstd" } else { outer };
                    pack = tool.pack(args, zipit, &tar, &archive);
                    pack.arg(format!("-t{outer}"));
                }
                times.pack.push(first + time(pack)?);
                times.size = fs::metadata(&archive)?.len();
                if tool.is_zipit() {
                    time(Tool::NanaZip { level: 5 }.test(args, zipit, &archive))?;
                }
                work.close()?;
            }
        }
        for (tool, times) in tools.iter().zip(times) {
            let (name, size, pack) = (tool.name(), size(times.size), speed(times.pack, bytes));
            writeln!(table, "| .{kind} | {name} | {size} | {pack} |")?;
        }
    }
    Ok(table)
}

/// Checks and reads the folder: its path, name, and number of files and bytes.
fn prepare(folder: &Path, args: &Args) -> Result<(PathBuf, OsString, u64, u64)> {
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

    Ok((folder, name, files, bytes))
}

fn bench_folder(folder: &Path, args: &Args, zipit: &Path, tools: &[Tool]) -> Result<String> {
    let (folder, name, files, bytes) = prepare(folder, args)?;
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
        let speed = |times| speed(times, bytes);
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
            let mut to = OsString::from("-o");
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

/// The median.
fn speed(mut times: Vec<Duration>, bytes: u64) -> String {
    times.sort();
    let median = times[times.len() / 2].as_secs_f64();
    format!("{median:.2} s, {:.0} MB/s", bytes as f64 / 1_048_576.0 / median)
}

/// NanaZip takes the .tar file out with `extract`, and what is in it at the same time.
fn time_two(mut extract: Command, args: &Args, out: &Path) -> Result<Duration> {
    let start = Instant::now();
    let mut first = extract.arg("-so").stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut to = OsString::from("-o");
    to.push(out);
    let second = Command::new(&args.seven_zip)
        .args(["x", "-ttar", "-si"])
        .arg(to)
        .stdin(first.stdout.take().ok_or("no output")?)
        .stdout(Stdio::null())
        .status()?;
    if !first.wait()?.success() || !second.success() {
        return Err("NanaZip failed".into());
    }
    Ok(start.elapsed())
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
