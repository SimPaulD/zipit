//! Runs one job at a time beside the window, and reports about it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use std::{fs, io};

use zipit_core::checksum::{Checksums, checksums};
use zipit_core::drain::{Settings, drain_with};
use zipit_core::format::{Entry, EntryKind};
use zipit_core::names::{another_folder, default_folder, has_double_folder};
use zipit_core::{
    Archive, Changes, Error, Existing, ExtractOptions, Mode, Originals, PackOptions, Progress,
    Skipped, change, extract, pack, plan_drain, starter, test_archive, winfs,
};

use crate::options::Options;
use crate::picks::Picks;
use crate::words::{Message, cant_be_opened, explain, plain, while_draining};

pub enum Job {
    Pack {
        paths: Vec<PathBuf>,
        mode: Mode,
        options: Options,
        dest: PathBuf,
        overwrite: bool,
    },
    /// With `own_folder`, `dest` is a folder just for this archive.
    Extract {
        archive: Arc<Archive>,
        dest: PathBuf,
        picks: Picks,
        own_folder: bool,
        existing: Existing,
    },
    /// Extracts everything into the new folder `dest`, and deletes the archive on the way. Goes
    /// on with that if it was begun already.
    Drain {
        archive: Arc<Archive>,
        dest: PathBuf,
    },
    /// Replaces the archive by one with these changes.
    Change {
        archive: Arc<Archive>,
        changes: Changes,
        mode: Mode,
    },
    /// Looks for damage and writes nothing.
    Test {
        archive: Arc<Archive>,
    },
    /// Extracts one file into this empty folder, to be shown by another app.
    View {
        archive: Arc<Archive>,
        name: String,
        folder: PathBuf,
    },
    Checksums {
        paths: Vec<PathBuf>,
    },
}

#[derive(Debug)]
pub enum Event {
    Progress(Position),
    /// Files with these names exist. Nothing was changed.
    Conflict {
        count: u64,
        examples: Vec<String>,
    },
    /// There isn't enough space, but `with_deleting` would do if the archive is deleted while
    /// it is extracted into the new folder `dest`. Nothing was changed.
    Tight {
        needed: u64,
        free: u64,
        with_deleting: u64,
        dest: PathBuf,
    },
    /// The archive was checked. From now on, parts of it are deleted.
    Draining,
    /// Not to its end. This is the archive now, or why it can't be opened, and what went wrong
    /// if it wasn't the user who stopped it.
    Stopped {
        archive: Result<Archive, Message>,
        problem: Option<Message>,
    },
    Finished(Summary),
    /// This file can be shown now.
    View(PathBuf),
    /// Everything is saved, and this is the archive now. If it can't be opened, that says why.
    Changed(Result<Archive, Message>),
    /// The name of each file, and why it can't be read if so.
    Checksums {
        bytes: u64,
        files: Vec<(String, Result<Checksums, Message>)>,
    },
    Failed(Message),
    Cancelled,
}

/// How far a job is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Position {
    pub done: u64,
    pub total: u64,
    /// The archive's size so far, and how much of the original data it holds.
    pub packed: u64,
    pub packed_from: u64,
    pub seconds_left: Option<u64>,
    /// How much of the finished archive was read back, in percent.
    pub checked: Option<u64>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    /// The new archive, or the folder with the extracted files.
    pub path: PathBuf,
    /// How many archives were extracted or tested.
    pub archives: u64,
    /// They were only tested.
    pub tested: bool,
    pub files: u64,
    pub bytes: u64,
    /// The size of the new archive.
    pub packed: Option<u64>,
    /// How many files it consists of.
    pub parts: usize,
    /// The archive that the program at `path` needs.
    pub beside: Option<PathBuf>,
    pub originals: Originals,
    /// Files that stayed as they were, because the user chose that.
    pub kept: u64,
    /// The type of the archive has no checksums that would show damage.
    pub unchecked: bool,
    /// The archive was deleted on the way.
    pub deleted: bool,
    /// What was left out, and why.
    pub skipped: Vec<(String, String)>,
    /// Archives that could not be extracted at all, and why.
    pub failed: Vec<(String, String)>,
    /// The old archive, if the new one was too incomplete to replace it.
    pub not_replaced: Option<PathBuf>,
}

/// What tests pretend, because no real drive is that full.
#[derive(Clone, Copy, Default)]
pub struct Pretend {
    /// What extracting would need, and what is free.
    pub space: Option<(u64, u64)>,
    /// How much is extracted before the archive is freed again.
    pub round: Option<u64>,
}

impl Pretend {
    /// Nothing in the program that people get.
    pub fn from_environment() -> Self {
        let number = |name: &str| std::env::var(format!("ZIPIT_TEST_{name}")).ok()?.parse().ok();
        match cfg!(debug_assertions) {
            true => Self { space: number("NEEDED").zip(number("FREE")), round: number("ROUND") },
            false => Self::default(),
        }
    }
}

impl Job {
    /// `next` is called when `Draining` begins.
    fn run(self, progress: &dyn Progress, pretend: Pretend, next: &(dyn Fn() + Sync)) -> Event {
        match self {
            Job::Pack { paths, mode, options, dest, overwrite } => {
                let Options { kind, password, split, recycle, exe } = options;
                let kind = kind.into();
                let exe = match exe.then(starter).transpose() {
                    Ok(exe) => exe,
                    Err(error) => return Error::from(error).into(),
                };
                let options = PackOptions {
                    kind,
                    password,
                    split,
                    recycle,
                    overwrite,
                    exe,
                    ..PackOptions::new(mode)
                };
                match pack(&paths, &dest, &options, progress) {
                    Ok(report) => Event::Finished(Summary {
                        not_replaced: report.kept_old.then_some(dest),
                        parts: report.parts,
                        beside: report.beside,
                        originals: report.originals,
                        path: report.path,
                        files: report.files,
                        bytes: report.raw_bytes,
                        packed: Some(report.packed_bytes),
                        skipped: in_words(report.skipped),
                        ..Summary::default()
                    }),
                    Err(Error::OutputExists(path)) if !overwrite && path.is_file() => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        Event::Conflict { count: 1, examples: vec![name.into_owned()] }
                    }
                    Err(Error::WouldOverwrite(files)) if !overwrite => {
                        let name = |file: &PathBuf| {
                            file.file_name().unwrap_or_default().display().to_string()
                        };
                        Event::Conflict {
                            count: files.len() as u64,
                            examples: files.iter().take(5).map(name).collect(),
                        }
                    }
                    Err(error) => error.into(),
                }
            }
            Job::Extract { archive, picks, dest, own_folder, existing } => {
                let only = picks.names(archive.entries());
                let without_top = own_folder && has_double_folder(archive.entries(), &dest);
                let options =
                    ExtractOptions { only, without_top, existing, ..ExtractOptions::default() };
                let extracted = match pretend.space {
                    Some((needed, free)) => Err(Error::NotEnoughSpace { needed, free }),
                    None => extract(&archive, &dest, &options, progress),
                };
                match extracted {
                    Err(Error::NotEnoughSpace { needed, free })
                        if picks.is_empty() && existing == Existing::Stop =>
                    {
                        let dest = new_folder(&dest, archive.path(), own_folder);
                        let without_top = has_double_folder(archive.entries(), &dest);
                        match plan_drain(&archive, &dest, without_top) {
                            Ok(plan) if plan.needed <= free => {
                                Event::Tight { needed, free, with_deleting: plan.needed, dest }
                            }
                            // Then there is nothing to say about it.
                            _ => Error::NotEnoughSpace { needed, free }.into(),
                        }
                    }
                    Ok(report) => Event::Finished(Summary {
                        path: dest,
                        archives: 1,
                        files: report.files,
                        bytes: report.bytes,
                        kept: report.kept_existing,
                        unchecked: !archive.kind().has_checksums(),
                        skipped: in_words(report.skipped),
                        ..Summary::default()
                    }),
                    Err(Error::WouldOverwrite(files)) => {
                        let inside = |file: &PathBuf| {
                            file.strip_prefix(&dest).unwrap_or(file).display().to_string()
                        };
                        Event::Conflict {
                            count: files.len() as u64,
                            examples: files.iter().take(5).map(inside).collect(),
                        }
                    }
                    Err(error) => error.into(),
                }
            }
            Job::Drain { archive, dest } => {
                let is_checked = AtomicBool::new(archive.rest().is_some());
                let progress = Draining { all: progress, is_checked, next };
                let without_top = has_double_folder(archive.entries(), &dest);
                let mut settings = Settings::default();
                settings.round = pretend.round.unwrap_or(settings.round);
                match drain_with(&archive, &dest, without_top, &progress, &settings) {
                    Ok(drained) => Event::Finished(Summary {
                        path: drained.dest,
                        archives: 1,
                        files: drained.report.files,
                        bytes: drained.report.bytes,
                        unchecked: !archive.kind().has_checksums(),
                        deleted: true,
                        skipped: in_words(drained.report.skipped),
                        ..Summary::default()
                    }),
                    Err(error) => Event::Stopped {
                        archive: archive.reopen().map_err(|error| explain(&error)),
                        problem: match error {
                            Error::Cancelled => None,
                            error => Some(while_draining(&error)),
                        },
                    },
                }
            }
            Job::Change { archive, changes, mode } => {
                match change(&archive, &changes, &PackOptions::new(mode), progress) {
                    Ok(_) => Event::Changed(archive.reopen().map_err(|error| explain(&error))),
                    Err(error) => error.into(),
                }
            }
            Job::Test { archive } => match test_archive(&archive, progress) {
                Ok(damaged) => {
                    let entries = archive.entries().iter();
                    let is_file = |entry: &&Entry| matches!(entry.kind, EntryKind::File { .. });
                    Event::Finished(Summary {
                        tested: true,
                        archives: 1,
                        files: entries.filter(is_file).count() as u64,
                        bytes: archive.total_size(),
                        unchecked: !archive.kind().has_checksums(),
                        skipped: in_words(damaged),
                        ..Summary::default()
                    })
                }
                Err(error) => error.into(),
            },
            Job::View { archive, name, folder } => match view(&archive, name, &folder, progress) {
                Ok(Ok(path)) => Event::View(path),
                Ok(Err(why)) => Event::Failed(cant_be_opened(why)),
                Err(error) => error.into(),
            },
            Job::Checksums { paths } => {
                let size = |path: &PathBuf| fs::metadata(path).map_or(0, |about| about.len());
                let total = paths.iter().map(size).sum();
                let mut before = 0;
                let mut found = Vec::new();
                for path in paths {
                    let name = path.file_name().unwrap_or(path.as_os_str()).display().to_string();
                    let sums = match checksums(&path, &OneOf { all: progress, before, total }) {
                        Err(Error::Cancelled) => return Event::Cancelled,
                        sums => sums.map_err(|error| explain(&error)),
                    };
                    before += size(&path);
                    found.push((name, sums));
                }
                Event::Checksums { bytes: total, files: found }
            }
        }
    }
}

/// Where to extract to if the folder has to be a new one. `dest` is what was chosen for
/// extracting as usual.
fn new_folder(dest: &Path, archive: &Path, own_folder: bool) -> PathBuf {
    let is_there = |path: &Path| path.symlink_metadata().is_ok();
    if !is_there(dest) {
        return dest.to_path_buf();
    }
    let is_empty = fs::read_dir(dest).is_ok_and(|mut items| items.next().is_none());
    let folder = match own_folder && !is_empty {
        true => dest.to_path_buf(),
        false => default_folder(&dest.join(archive.file_name().unwrap_or_default())),
    };
    if is_there(&folder) { another_folder(&folder) } else { folder }
}

/// The progress of extracting and deleting. Checking the archive first counts on its own.
struct Draining<'a> {
    all: &'a dyn Progress,
    is_checked: AtomicBool,
    next: &'a (dyn Fn() + Sync),
}

impl Progress for Draining<'_> {
    fn update(&self, done: u64, total: u64, _packed: u64) {
        if !self.is_checked.swap(true, Ordering::Relaxed) {
            (self.next)();
        }
        self.all.update(done, total, 0);
    }

    fn checking(&self, done: u64, total: u64) {
        self.all.update(done, total, 0);
    }

    fn cancelled(&self) -> bool {
        self.all.cancelled()
    }
}

/// The progress of one of several files.
struct OneOf<'a> {
    all: &'a dyn Progress,
    before: u64,
    total: u64,
}

impl Progress for OneOf<'_> {
    fn update(&self, done: u64, _total: u64, _packed: u64) {
        let done = self.before + done;
        self.all.update(done, self.total.max(done), 0);
    }

    fn cancelled(&self) -> bool {
        self.all.cancelled()
    }
}

/// Returns where the file is, or why it can't be had. Its folders in the archive are left
/// out, because many apps can't open long paths.
fn view(
    archive: &Archive,
    name: String,
    folder: &Path,
    progress: &dyn Progress,
) -> zipit_core::Result<Result<PathBuf, String>> {
    let path = folder.join(name.replace('/', r"\"));
    let options = ExtractOptions { only: vec![name], ..ExtractOptions::default() };
    let report = extract(archive, folder, &options, progress)?;
    if let Some(item) = report.skipped.first() {
        return Ok(Err(plain(&item.reason)));
    }
    let short = folder.join(path.file_name().unwrap_or_default());
    let path = if fs::rename(&path, &short).is_ok() { short } else { path };
    Ok(protect(&path).map(|()| path).map_err(|e| plain(&e.to_string())))
}

/// What is changed there would be lost, so other apps should say that it can't be.
fn protect(path: &Path) -> io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)
}

fn in_words(skipped: Vec<Skipped>) -> Vec<(String, String)> {
    let words = |item: Skipped| (item.path.display().to_string(), plain(&item.reason));
    skipped.into_iter().map(words).collect()
}

/// Runs one job at a time.
#[derive(Clone, Default)]
pub struct Runner {
    pretend: Pretend,
    /// Tells the running job to stop. Empty when there is none.
    stop: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl Runner {
    pub fn new(pretend: Pretend) -> Self {
        Self { pretend, ..Self::default() }
    }

    /// Starts `job` on its own thread, unless another one is running. `send` gets progress
    /// at most 10 times a second and then exactly one other event.
    pub fn start(&self, job: Job, send: impl Fn(Event) + Send + 'static) -> bool {
        let safe = match job {
            Job::Drain { .. } => "What is extracted is safe. Open the archive again to continue.",
            _ => "The original files are unchanged.",
        };
        let pretend = self.pretend;
        self.launch(send, safe, move |report| job.run(report, pretend, &|| report.next()))
    }

    /// `safe` says what is still there if this program has a mistake.
    fn launch<S: Fn(Event) + Send + 'static>(
        &self,
        send: S,
        safe: &'static str,
        work: impl FnOnce(&Report<S>) -> Event + Send + 'static,
    ) -> bool {
        let mut current = self.current();
        if current.is_some() {
            return false;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (runner, asked_to_stop) = (self.clone(), stop.clone());
        let thread = move || {
            let _awake = winfs::keep_awake();
            let report = Report { stop: asked_to_stop, shown: Mutex::new(Shown::new(send)) };
            let last = catch_unwind(AssertUnwindSafe(|| work(&report)));
            let last = last.unwrap_or_else(|_| {
                let title = "Something went wrong in zipit".to_owned();
                Event::Failed(Message { title, detail: safe.to_owned() })
            });
            let mut shown = report.shown();
            if matches!(last, Event::Finished(_) | Event::Changed(_) | Event::Checksums { .. }) {
                shown.finish();
            }
            // First, so that the next job can start as soon as the window hears of it.
            *runner.current() = None;
            (shown.send)(last);
        };
        let started = thread::Builder::new().name("zipit job".to_owned()).spawn(thread).is_ok();
        *current = started.then_some(stop);
        started
    }

    pub fn cancel(&self) {
        if let Some(stop) = &*self.current() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn busy(&self) -> bool {
        self.current().is_some()
    }

    fn current(&self) -> MutexGuard<'_, Option<Arc<AtomicBool>>> {
        self.stop.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

const PAUSE: Duration = Duration::from_millis(100);

/// Passes on what the engine reports, but not more often than anyone can read.
struct Report<S> {
    stop: Arc<AtomicBool>,
    shown: Mutex<Shown<S>>,
}

struct Shown<S> {
    send: S,
    /// When, and how much was done already.
    started: Option<(Instant, u64)>,
    last: Option<Instant>,
    at: Position,
}

impl<S: Fn(Event)> Report<S> {
    fn shown(&self) -> MutexGuard<'_, Shown<S>> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<S: Fn(Event) + Send> Progress for Report<S> {
    fn update(&self, done: u64, total: u64, packed: u64) {
        let mut shown = self.shown();
        // Threads don't always report in the order in which they counted.
        if done >= shown.at.packed_from {
            (shown.at.packed_from, shown.at.packed) = (done, packed);
        }
        shown.moved(done, total);
    }

    fn working(&self, done: u64, total: u64) {
        self.shown().moved(done, total);
    }

    fn checking(&self, done: u64, total: u64) {
        let mut shown = self.shown();
        let percent = (done as f64 / total.max(1) as f64 * 100.0) as u64;
        shown.at.checked = Some(percent.min(100).max(shown.at.checked.unwrap_or(0)));
        (shown.at.done, shown.at.seconds_left) = (shown.at.total, None);
        shown.send_sometimes();
    }

    fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl<S: Fn(Event)> Report<S> {
    /// Counts from 0 again.
    fn next(&self) {
        let mut shown = self.shown();
        (shown.started, shown.last, shown.at) = (None, None, Position::default());
        (shown.send)(Event::Draining);
    }
}

impl<S: Fn(Event)> Shown<S> {
    fn new(send: S) -> Self {
        Self { send, started: None, last: None, at: Position::default() }
    }

    fn moved(&mut self, done: u64, total: u64) {
        let now = Instant::now();
        let (started, before) = *self.started.get_or_insert((now, done));
        (self.at.done, self.at.total) = (done.max(self.at.done), total);
        let done = self.at.done.saturating_sub(before);
        let total = total.saturating_sub(before);
        self.at.seconds_left = seconds_left(done, total, (now - started).as_secs_f64());
        self.send_sometimes();
    }

    fn send_sometimes(&mut self) {
        let now = Instant::now();
        if self.last.is_none_or(|last| now - last >= PAUSE) {
            self.last = Some(now);
            (self.send)(Event::Progress(self.at));
        }
    }

    fn finish(&mut self) {
        (self.at.done, self.at.seconds_left, self.at.checked) = (self.at.total, None, None);
        (self.send)(Event::Progress(self.at));
    }
}

impl From<Error> for Event {
    fn from(error: Error) -> Self {
        match error {
            Error::Cancelled => Event::Cancelled,
            error => Event::Failed(explain(&error)),
        }
    }
}

/// Assumes that the rest is as fast as what is done. That says nothing at the start.
fn seconds_left(done: u64, total: u64, seconds: f64) -> Option<u64> {
    let known = seconds >= 3.0 && done > 0 && done as f64 >= total as f64 * 0.02;
    known.then(|| (seconds * (total.saturating_sub(done)) as f64 / done as f64).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::sync::mpsc;

    use zipit_testkit::{compare_trees, hex_noise, noise, sample_tree};

    fn pack_job(path: PathBuf, dest: &Path) -> Job {
        let options = Options::default();
        Job::Pack {
            paths: vec![path],
            mode: Mode::Fast,
            options,
            dest: dest.into(),
            overwrite: false,
        }
    }

    fn extract_job(archive: &Path, dest: &Path, existing: Existing) -> Job {
        let archive = Arc::new(Archive::open(archive).unwrap());
        let picks = Picks::default();
        Job::Extract { archive, picks, dest: dest.into(), own_folder: true, existing }
    }

    /// Whatever is stopped, a new folder has its name only when everything is in it.
    #[test]
    fn a_folder_like_the_archive_is_complete_or_not_there() {
        /// Counts down to the moment when the user cancels.
        struct Stop(std::sync::atomic::AtomicU32);
        impl Progress for Stop {
            fn cancelled(&self) -> bool {
                let count = |n: u32| n.checked_sub(1);
                self.0.try_update(Ordering::Relaxed, Ordering::Relaxed, count).is_err()
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("MyGame");
        fs::create_dir(&game).unwrap();
        for i in 0..20 {
            fs::write(game.join(format!("{i}.txt")), noise(&i.to_string(), 2000)).unwrap();
        }
        let archive = dir.path().join("MyGame.zip");
        let tar = std::process::Command::new(r"C:\Windows\System32\tar.exe")
            .args(["-a", "-cf", "MyGame.zip", "MyGame"])
            .current_dir(dir.path())
            .status();
        assert!(tar.unwrap().success());
        fs::remove_dir_all(&game).unwrap();
        for steps in (0..).step_by(5) {
            let job = extract_job(&archive, &game, Existing::Stop);
            match job.run(&Stop(steps.into()), Pretend::default(), &|| ()) {
                Event::Cancelled => {
                    let left = fs::read_dir(dir.path()).unwrap().count();
                    assert_eq!(left, 1, "after {steps} steps");
                }
                Event::Finished(summary) => {
                    assert_eq!((summary.files, summary.path), (20, game.clone()));
                    assert_eq!(fs::read_dir(&game).unwrap().count(), 20);
                    assert!(steps > 20);
                    return;
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// Runs a job and returns its progress and its last event.
    fn run(runner: &Runner, job: Job) -> (Vec<Position>, Event) {
        let (tx, rx) = mpsc::channel();
        assert!(runner.start(job, move |event| tx.send(event).unwrap()));
        let mut positions = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(60)).expect("the job never ended") {
                Event::Progress(position) => positions.push(position),
                last => {
                    assert!(!runner.busy());
                    assert!(rx.recv().is_err(), "more events after the last one");
                    return (positions, last);
                }
            }
        }
    }

    fn finished(job: Job) -> Summary {
        match run(&Runner::default(), job).1 {
            Event::Finished(summary) => summary,
            other => panic!("{other:?}"),
        }
    }

    fn failed(job: Job) -> Message {
        match run(&Runner::default(), job).1 {
            Event::Failed(message) => message,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn packing_and_extracting_restores_everything() {
        let dir = tempfile::tempdir().unwrap();
        let [src, archive, back] = ["src", "a.zipit", "back"].map(|name| dir.path().join(name));
        sample_tree(&src);
        let packed = finished(pack_job(src.clone(), &archive));
        assert_eq!((&packed.path, packed.kept, &*packed.skipped), (&archive, 0, &[][..]));
        assert_eq!(packed.packed, Some(fs::metadata(&archive).unwrap().len()));
        let extracted = finished(extract_job(&archive, &back, Existing::Stop));
        assert_eq!((&extracted.path, extracted.packed), (&back, None));
        assert_eq!((extracted.files, extracted.bytes), (packed.files, packed.bytes));
        compare_trees(&src, &back).unwrap();
        zipit_testkit::clear_readonly(dir.path());
    }

    #[test]
    fn progress_is_calm_and_never_goes_back() {
        let dir = tempfile::tempdir().unwrap();
        let (src, archive) = (dir.path().join("data"), dir.path().join("a.zipit"));
        fs::write(&src, noise("progress", 300_000_000)).unwrap();
        let back = dir.path().join("back");
        for extract in [false, true] {
            let start = Instant::now();
            let job = match extract {
                false => pack_job(src.clone(), &archive),
                true => extract_job(&archive, &back, Existing::Stop),
            };
            let (positions, last) = run(&Runner::default(), job);
            assert!(matches!(last, Event::Finished(_)), "{last:?}");
            // One more at the start and one at the end.
            let most = start.elapsed().as_millis() as usize / 100 + 2;
            assert!((2..=most).contains(&positions.len()), "{} of {most}", positions.len());
            assert!(positions.is_sorted_by_key(|p| p.done));
            assert!(positions.iter().all(|p| p.total == 300_000_000 && p.packed_from <= p.done));
            assert_eq!(positions.last().unwrap().done, 300_000_000);
        }
    }

    #[test]
    fn the_time_left_is_shown_once_it_can_be_known() {
        assert_eq!(seconds_left(50, 100, 2.9), None);
        assert_eq!(seconds_left(1, 100, 60.0), None);
        assert_eq!(seconds_left(2, 100, 3.0), Some(147));
        assert_eq!(seconds_left(75, 100, 30.0), Some(10));
        assert_eq!(seconds_left(0, 0, 30.0), None);
    }

    #[test]
    fn existing_files_are_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let [src, archive, dest] = ["src", "a.zipit", "dest"].map(|name| dir.path().join(name));
        fs::create_dir_all(src.join("sub")).unwrap();
        for i in 0..7 {
            fs::write(src.join(format!("sub/{i}")), "new").unwrap();
        }
        finished(pack_job(src, &archive));
        fs::create_dir_all(dest.join("sub")).unwrap();
        for i in 1..7 {
            fs::write(dest.join(format!("sub/{i}")), "old").unwrap();
        }
        let old = || (1..7).filter(|i| fs::read(dest.join(format!("sub/{i}"))).unwrap() == b"old");
        let runner = Runner::default();
        let (_, last) = run(&runner, extract_job(&archive, &dest, Existing::Stop));
        let Event::Conflict { count, examples } = last else { panic!("{last:?}") };
        assert_eq!((count, examples.len(), &*examples[0]), (6, 5, r"sub\1"));
        assert_eq!((old().count(), dest.join("sub/0").exists()), (6, false));

        let (_, last) = run(&runner, extract_job(&archive, &dest, Existing::Skip));
        let Event::Finished(summary) = last else { panic!("{last:?}") };
        assert_eq!((summary.kept, summary.files), (6, 1));
        assert_eq!((old().count(), dest.join("sub/0").exists()), (6, true));

        finished(extract_job(&archive, &dest, Existing::Overwrite));
        assert_eq!(old().count(), 0);
    }

    #[test]
    fn an_existing_archive_is_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let (src, archive) = (dir.path().join("a.txt"), dir.path().join("a.zipit"));
        fs::write(&src, "new").unwrap();
        fs::write(&archive, "old").unwrap();
        let (_, last) = run(&Runner::default(), pack_job(src.clone(), &archive));
        let Event::Conflict { count, examples } = last else { panic!("{last:?}") };
        assert_eq!((count, examples), (1, vec!["a.zipit".to_owned()]));
        assert_eq!(fs::read(&archive).unwrap(), b"old");
        let overwrite = |paths| Job::Pack {
            paths,
            mode: Mode::Fast,
            options: Options::default(),
            dest: archive.clone(),
            overwrite: true,
        };
        finished(overwrite(vec![src.clone()]));
        assert!(Archive::open(&archive).is_ok());
        // Replacing it would lose one of the files to pack.
        let message = failed(overwrite(vec![src, archive.clone()]));
        assert_eq!(message.title, "Choose another name");
    }

    #[test]
    fn a_folder_with_the_archives_name_cant_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (src, archive) = (dir.path().join("a.txt"), dir.path().join("a.zipit"));
        fs::write(&src, "new").unwrap();
        fs::create_dir(&archive).unwrap();
        assert_eq!(failed(pack_job(src, &archive)).title, "This name is already taken");
    }

    #[test]
    fn a_file_in_use_is_left_out_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("ok"), "1").unwrap();
        let locked = src.join("locked");
        let _open = File::options().write(true).create_new(true).share_mode(0).open(&locked);
        let summary = finished(pack_job(src, &dir.path().join("a.zipit")));
        assert_eq!(summary.files, 1);
        let [(name, reason)] = &*summary.skipped else { panic!("{:?}", summary.skipped) };
        assert_eq!(Path::new(name), locked);
        assert!(reason.contains("used by another process"), "{reason}");
        assert!(!reason.contains("os error"), "{reason}");
    }

    #[test]
    fn cancelling_is_quick_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (src, archive) = (dir.path().join("data"), dir.path().join("a.zipit"));
        fs::write(&src, hex_noise("slow", 40_000_000)).unwrap();
        let (tx, rx) = mpsc::channel();
        let runner = Runner::default();
        let mut job = pack_job(src.clone(), &archive);
        if let Job::Pack { mode, .. } = &mut job {
            *mode = Mode::Max;
        }
        assert!(runner.start(job, move |event| tx.send(event).unwrap()));
        assert!(matches!(rx.recv(), Ok(Event::Progress(_))));
        assert!(runner.busy());
        assert!(!runner.start(pack_job(src, &archive), |_| panic!("a second job was started")));
        let start = Instant::now();
        runner.cancel();
        let last = rx.iter().find(|event| !matches!(event, Event::Progress(_)));
        assert!(matches!(last, Some(Event::Cancelled)), "{last:?}");
        // Well under a second, unless every core is busy with other tests.
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        // The next job isn't cancelled too.
        fs::write(dir.path().join("small"), "x").unwrap();
        let (_, last) = run(&runner, pack_job(dir.path().join("small"), &archive));
        assert!(matches!(last, Event::Finished(_)), "{last:?}");
    }

    #[test]
    fn a_crash_or_a_full_drive_leaves_the_window_usable() {
        let runner = Runner::default();
        let ends_with = |work: fn(&dyn Progress) -> Event| {
            let (tx, rx) = mpsc::channel();
            assert!(runner.launch(
                move |event| tx.send(event).unwrap(),
                "It is safe.",
                move |report| work(report)
            ));
            let last = rx.recv().unwrap();
            assert!(!runner.busy());
            match last {
                Event::Failed(message) => message.title,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(ends_with(|_| panic!("a bug")), "Something went wrong in zipit");
        let full = |_: &dyn Progress| {
            let source = std::io::Error::from_raw_os_error(112);
            Event::from(Error::Io { path: r"E:\a.zipit".into(), source })
        };
        assert_eq!(ends_with(full), "There isn't enough space");
    }

    #[test]
    fn a_missing_drive_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let (src, archive) = (dir.path().join("a.txt"), dir.path().join("a.zipit"));
        fs::write(&src, "x").unwrap();
        finished(pack_job(src.clone(), &archive));
        let missing = ('D'..='Z').map(|c| PathBuf::from(format!(r"{c}:\"))).find(|d| !d.exists());
        let missing = missing.unwrap();
        for job in [
            pack_job(src, &missing.join("a.zipit")),
            extract_job(&archive, &missing.join("a"), Existing::Stop),
        ] {
            let message = failed(job);
            assert_eq!(message.title, "Something wasn't found");
            assert!(message.detail.starts_with(missing.to_str().unwrap()), "{}", message.detail);
        }
    }
}
