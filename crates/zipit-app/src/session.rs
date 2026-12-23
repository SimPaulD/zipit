//! What the window is doing. Keeps every path to itself: the page gets finished sentences
//! and sends back only choices.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{fs, slice, thread};

use serde::{Deserialize, Serialize};
use zipit_core::names::{another_name, default_folder};
use zipit_core::safe_path::fold_case;
use zipit_core::words::{count, saving, size};
use zipit_core::{Error, Existing, Mode, Progress};

use crate::jobs::{Event, Job, Position, Runner, Summary};
use crate::several::Several;
use crate::start::Start;
use crate::view::{Row, Screen, describe, rows, title, to_pack};
use crate::words::{Message, explain, left};

/// Everything the page can be told. All but the last three are screens.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "is", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ToPage {
    Start,
    Reading {
        title: String,
    },
    Pack {
        title: String,
        about: String,
        note: String,
        dest: String,
    },
    Open {
        title: String,
        about: String,
        dest: String,
    },
    Working {
        title: String,
        packing: bool,
    },
    /// Something exists already. The first choice is the safe one.
    Asking {
        title: String,
        examples: Vec<String>,
        choices: Vec<Choice>,
    },
    Done {
        big: String,
        about: String,
        percent: Option<f64>,
        lines: Vec<String>,
        left_out: Vec<(String, String)>,
    },
    Failed {
        title: String,
        detail: String,
    },
    Progress {
        read: f64,
        packed: f64,
        left: String,
        so_far: String,
    },
    /// Files are being dragged over the window.
    Hover {
        over: bool,
    },
    /// The window was closed during work.
    AskToStop {
        title: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Choice {
    /// Leave files that exist as they are.
    KeepMine,
    /// Give the new archive another name.
    KeepBoth,
    Replace,
}

/// Where a result goes.
#[derive(Debug, PartialEq)]
pub enum Dest {
    Archive(PathBuf),
    Folder(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Packing {
    Fast,
    #[default]
    Balanced,
    Max,
}

impl From<Packing> for Mode {
    fn from(packing: Packing) -> Self {
        match packing {
            Packing::Fast => Mode::Fast,
            Packing::Balanced => Mode::Balanced,
            Packing::Max => Mode::Max,
        }
    }
}

#[derive(Clone)]
pub struct Session(Arc<Shared>);

struct Shared {
    send: Box<dyn Fn(ToPage) + Send + Sync>,
    runner: Runner,
    state: Mutex<State>,
}

struct State {
    /// What was opened last. Stays while something is read, worked on or asked about, so
    /// that there is a way back.
    view: Screen,
    packing: Packing,
    /// Stops the thread that reads names and sizes now.
    reading: Option<Arc<AtomicBool>>,
    asking: bool,
    /// Set until the last of several archives is extracted.
    several: Option<Several>,
    result: Option<PathBuf>,
    /// What to do once the current job has ended.
    closing: Option<Box<dyn FnOnce() + Send>>,
}

struct Reading(Arc<AtomicBool>);

impl Progress for Reading {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl State {
    fn stop_reading(&mut self) {
        if let Some(stop) = self.reading.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

impl Session {
    pub fn new(send: impl Fn(ToPage) + Send + Sync + 'static) -> Self {
        let state = State {
            view: Screen::Start,
            packing: Packing::default(),
            reading: None,
            asking: false,
            several: None,
            result: None,
            closing: None,
        };
        let (send, runner) = (Box::new(send), Runner::default());
        Self(Arc::new(Shared { send, runner, state: Mutex::new(state) }))
    }

    pub fn begin(&self, start: Start) {
        match start {
            Start::Empty => self.home(),
            Start::Open(paths) => self.open(paths),
            Start::Pack(paths) => self.read(title(&paths), false, |stop| to_pack(paths, stop)),
            Start::ExtractHere(paths) => self.extract(paths, true),
            Start::ExtractToFolder(paths) => self.extract(paths, false),
        }
    }

    /// Like `begin`, once `collect` knows with what.
    pub fn begin_with(&self, collect: impl FnOnce() -> Start + Send + 'static) {
        let mut state = self.state();
        let stop = self.start_reading(&mut state, String::new());
        let session = self.clone();
        thread::spawn(move || {
            let start = collect();
            let mut state = session.state();
            if stop.load(Ordering::Relaxed) {
                return;
            }
            state.reading = None;
            drop(state);
            session.begin(start);
        });
    }

    fn extract(&self, mut paths: Vec<PathBuf>, here: bool) {
        if paths.len() == 1 {
            let path = paths.remove(0);
            let title = title(slice::from_ref(&path));
            return self.read(title, true, move |stop| describe_archive(path, here, stop));
        }
        let mut state = self.state();
        if !self.working(&state) {
            state.asking = false;
            state.several = Some(Several::new(paths, here));
            self.next(&mut state);
        }
    }

    /// Goes on with the next of several archives, or shows what came of all of them.
    fn next(&self, state: &mut State) {
        let Some(several) = &mut state.several else { return };
        if let Some(path) = several.next() {
            let (title, here) = (title(slice::from_ref(&path)), several.here);
            return self.look(state, title, true, move |stop| describe_archive(path, here, stop));
        }
        state.view = Screen::Start;
        match state.several.take().map(Several::finish) {
            Some(Ok(summary)) => self.finished(state, summary),
            Some(Err(message)) => self.failed(message),
            None => {}
        }
    }

    fn finished(&self, state: &mut State, summary: Summary) {
        state.result = Some(summary.path.clone());
        self.send(done(summary));
    }

    fn failed(&self, Message { title, detail }: Message) {
        self.send(ToPage::Failed { title, detail });
    }

    /// Gives up on the rest of several archives. What is extracted stays.
    fn stopped(&self, state: &mut State) -> bool {
        let Some(several) = state.several.take() else { return false };
        state.view = Screen::Start;
        self.failed(several.stopped());
        true
    }

    /// Whether something runs that must not be disturbed.
    fn working(&self, state: &State) -> bool {
        self.0.runner.busy() || state.several.is_some()
    }

    /// Reads the names and sizes of these files and shows them. Ignored during work.
    pub fn open(&self, paths: Vec<PathBuf>) {
        self.read(title(&paths), false, |stop| describe(paths, stop));
    }

    /// Runs `look` beside the window and shows what it finds. With `extract`, an archive is
    /// extracted right away.
    fn read(
        &self,
        title: String,
        extract: bool,
        look: impl FnOnce(&dyn Progress) -> Result<Screen, Message> + Send + 'static,
    ) {
        let mut state = self.state();
        if !self.working(&state) {
            state.asking = false;
            self.look(&mut state, title, extract, look);
        }
    }

    fn start_reading(&self, state: &mut State, title: String) -> Arc<AtomicBool> {
        state.stop_reading();
        let stop = Arc::new(AtomicBool::new(false));
        state.reading = Some(stop.clone());
        self.send(ToPage::Reading { title });
        stop
    }

    fn look(
        &self,
        state: &mut State,
        title: String,
        extract: bool,
        look: impl FnOnce(&dyn Progress) -> Result<Screen, Message> + Send + 'static,
    ) {
        let stop = self.start_reading(state, title);
        let session = self.clone();
        thread::spawn(move || {
            let found = look(&Reading(stop.clone()));
            let mut state = session.state();
            // The window may show something else by now.
            if stop.load(Ordering::Relaxed) {
                return;
            }
            state.reading = None;
            match found {
                Ok(screen) => {
                    state.view = screen;
                    if extract {
                        session.work(&mut state, None);
                    } else {
                        session.show(&state);
                    }
                }
                Err(message) => session.failed_one(&mut state, message),
            }
        });
    }

    /// Only one of several archives, or all there was to do.
    fn failed_one(&self, state: &mut State, message: Message) {
        match &mut state.several {
            None => self.failed(message),
            Some(several) => {
                several.failed(message);
                self.next(state);
            }
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, message: ToPage) {
        (self.0.send)(message);
    }

    fn show(&self, state: &State) {
        self.send(match &state.view {
            Screen::Start => ToPage::Start,
            Screen::Pack(view) => ToPage::Pack {
                title: view.title.clone(),
                about: format!("{} in {}", size(view.bytes), count(view.files, "file")),
                note: match view.unreadable {
                    0 => String::new(),
                    n => format!("{} can't be packed", count(n, "item")),
                },
                dest: view.dest.display().to_string(),
            },
            Screen::Open(view) => ToPage::Open {
                title: view.title.clone(),
                about: format!(
                    "{}, {} when extracted",
                    count(view.files, "file"),
                    size(view.bytes)
                ),
                dest: view.dest.display().to_string(),
            },
        });
    }

    pub fn hover(&self, over: bool) {
        if !self.working(&self.state()) {
            self.send(ToPage::Hover { over });
        }
    }

    /// What is in `folder` of the open archive, starting with line `from`.
    pub fn rows(&self, folder: &str, from: usize) -> Vec<Row> {
        let archive = match &self.state().view {
            Screen::Open(view) => view.archive.clone(),
            _ => return Vec::new(),
        };
        rows(archive.entries(), folder, from)
    }

    /// Where the result goes now, for the dialog that changes it.
    pub fn dest(&self) -> Option<Dest> {
        match &self.state().view {
            Screen::Start => None,
            Screen::Pack(view) => Some(Dest::Archive(view.dest.clone())),
            Screen::Open(view) => Some(Dest::Folder(view.dest.clone())),
        }
    }

    /// `path` is an archive's new name, or the folder to extract into.
    pub fn set_dest(&self, path: PathBuf) {
        let mut state = self.state();
        match &mut state.view {
            Screen::Start => return,
            Screen::Pack(view) => view.dest = with_extension(path),
            Screen::Open(view) => view.dest = own_folder(path, &view.title),
        }
        if !self.0.runner.busy() {
            self.show(&state);
        }
    }

    /// Packs or extracts what is shown.
    pub fn go(&self, packing: Packing) {
        let mut state = self.state();
        state.packing = packing;
        self.work(&mut state, None);
    }

    pub fn answer(&self, choice: Choice) {
        let mut state = self.state();
        if std::mem::take(&mut state.asking) {
            self.work(&mut state, Some(choice));
        }
    }

    /// `choice` is the answer if files exist already.
    fn work(&self, state: &mut State, choice: Option<Choice>) {
        if self.0.runner.busy() || state.reading.is_some() {
            return;
        }
        let (job, title, packing) = match &mut state.view {
            Screen::Start => return,
            Screen::Pack(view) => {
                if choice == Some(Choice::KeepBoth) {
                    view.dest = another_name(&view.dest);
                }
                let job = Job::Pack {
                    paths: view.paths.clone(),
                    mode: state.packing.into(),
                    dest: view.dest.clone(),
                    overwrite: choice == Some(Choice::Replace),
                };
                (job, format!("Packing {}", view.title), true)
            }
            Screen::Open(view) => {
                let job = Job::Extract {
                    archive: view.archive.clone(),
                    dest: view.dest.clone(),
                    existing: match choice {
                        Some(Choice::KeepMine) => Existing::Skip,
                        Some(Choice::Replace) => Existing::Overwrite,
                        _ => Existing::Stop,
                    },
                };
                let at = state.several.as_ref().map(|several| format!(", {}", several.at()));
                (job, format!("Extracting {}{}", view.title, at.unwrap_or_default()), false)
            }
        };
        self.send(ToPage::Working { title, packing });
        let session = self.clone();
        self.0.runner.start(job, move |event| session.heard(event, packing));
    }

    fn heard(&self, event: Event, packing: bool) {
        if let Event::Progress(at) = event {
            return self.send(progress(&at, packing));
        }
        let mut state = self.state();
        match event {
            Event::Progress(_) => {}
            Event::Conflict { count: n, examples } => {
                state.asking = true;
                let exist = if n == 1 { "exists" } else { "exist" };
                let first = if packing { Choice::KeepBoth } else { Choice::KeepMine };
                let of = match (&state.view, &state.several) {
                    (Screen::Open(view), Some(_)) => format!(" of {}", view.title),
                    _ => String::new(),
                };
                self.send(ToPage::Asking {
                    title: format!("{}{of} already {exist}", count(n, "file")),
                    examples,
                    choices: vec![first, Choice::Replace],
                });
            }
            Event::Finished(summary) => match &mut state.several {
                None => {
                    state.view = Screen::Start;
                    self.finished(&mut state, summary);
                }
                Some(several) => {
                    several.extracted(summary);
                    if state.closing.is_none() {
                        self.next(&mut state);
                    }
                }
            },
            Event::Failed(message) if state.closing.is_none() => {
                self.failed_one(&mut state, message);
            }
            Event::Failed(_) => {}
            Event::Cancelled => {
                if !self.stopped(&mut state) {
                    self.show(&state);
                }
            }
        }
        let closing = state.closing.take();
        drop(state);
        if let Some(then) = closing {
            then();
        }
    }

    /// Stops reading or working, or goes back from a question or a problem.
    pub fn back(&self) {
        let mut state = self.state();
        if self.0.runner.busy() {
            // The screen changes when the job has cleaned up.
            return self.0.runner.cancel();
        }
        state.stop_reading();
        state.asking = false;
        if !self.stopped(&mut state) {
            self.show(&state);
        }
    }

    pub fn home(&self) {
        let mut state = self.state();
        if !self.working(&state) {
            state.stop_reading();
            (state.view, state.asking) = (Screen::Start, false);
            self.show(&state);
        }
    }

    /// The result of the last job.
    pub fn result(&self) -> Option<PathBuf> {
        self.state().result.clone()
    }

    /// Whether the window may close now. If not, the page asks.
    pub fn may_close(&self) -> bool {
        let state = self.state();
        if !self.working(&state) {
            return true;
        }
        let what = if matches!(state.view, Screen::Pack(_)) { "packing" } else { "extracting" };
        self.send(ToPage::AskToStop { title: format!("Stop {what}?") });
        false
    }

    /// Stops the work, and calls `then` once everything unfinished is deleted.
    pub fn stop_and(&self, then: impl FnOnce() + Send + 'static) {
        let mut state = self.state();
        if self.0.runner.busy() {
            state.closing = Some(Box::new(then));
            self.0.runner.cancel();
        } else {
            state.stop_reading();
            state.several = None;
            drop(state);
            then();
        }
    }
}

/// An archive from the right-click menu.
fn describe_archive(path: PathBuf, here: bool, stop: &dyn Progress) -> Result<Screen, Message> {
    let folder = path.parent().map(Path::to_path_buf);
    match (describe(vec![path], stop)?, folder) {
        (Screen::Open(mut view), Some(folder)) => {
            if here {
                view.dest = folder;
            }
            Ok(Screen::Open(view))
        }
        _ => Err(explain(&Error::NotAnArchive)),
    }
}

/// Without it, a double click wouldn't open the archive.
fn with_extension(path: PathBuf) -> PathBuf {
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zipit")) {
        return path;
    }
    let mut name = path.into_os_string();
    name.push(".zipit");
    name.into()
}

/// A new folder in the chosen one, so that the files don't end up between others.
fn own_folder(chosen: PathBuf, archive: &str) -> PathBuf {
    let own = default_folder(&chosen.join(archive));
    let is_empty = || fs::read_dir(&chosen).is_ok_and(|mut items| items.next().is_none());
    let has_the_name = || {
        let names = [chosen.file_name(), own.file_name()];
        let [Some(chosen), Some(own)] = names.map(|n| Some(fold_case(n?.to_str()?))) else {
            return false;
        };
        chosen == own
    };
    if is_empty() || has_the_name() { chosen } else { own }
}

fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { (part as f64 / whole as f64 * 100.0).min(100.0) }
}

fn progress(at: &Position, packing: bool) -> ToPage {
    let read = percent(at.done, at.total);
    ToPage::Progress {
        read,
        packed: if packing { percent(at.packed, at.total) } else { read },
        left: match at.seconds_left {
            _ if at.done == at.total => "Finishing".to_owned(),
            Some(seconds) => left(seconds),
            None => String::new(),
        },
        so_far: match packing {
            true => format!("{} packed into {}", size(at.packed_from), size(at.packed)),
            false => format!("{} of {}", size(at.done), size(at.total)),
        },
    }
}

/// More would only slow the page down.
const MOST_LEFT_OUT: usize = 500;

fn done(summary: Summary) -> ToPage {
    let Summary { path, archives, files, bytes, packed, kept, mut skipped, mut failed, .. } =
        summary;
    let was = |n| if n == 1 { "was" } else { "were" };
    let numbers = [(failed.len() as u64, "archive"), (skipped.len() as u64, "file")];
    let numbers: Vec<_> =
        numbers.into_iter().filter(|(n, _)| *n > 0).map(|(n, what)| count(n, what)).collect();
    let left_out = (failed.len() + skipped.len()) as u64;
    let mut lines = Vec::new();
    if left_out > 0 {
        lines.push(format!("Finished, but {} {} left out", numbers.join(" and "), was(left_out)));
    } else if packed.is_some() {
        lines.push("Checked: every file can be restored exactly.".to_owned());
    } else if kept == 0 {
        lines.push("Checked: every file is exactly as it was packed.".to_owned());
    } else if files > 0 {
        lines.push("Checked: every extracted file is exactly as it was packed.".to_owned());
    }
    if let Some(old) = summary.not_replaced {
        let name = |path: &Path| path.file_name().unwrap_or_default().display().to_string();
        let (old, new) = (name(&old), name(&path));
        lines.push(format!("So {old} was not replaced. The new archive is called {new}."));
    }
    failed.append(&mut skipped);
    let mut skipped = failed;
    if kept > 0 {
        let they = if kept == 1 { "it" } else { "they" };
        lines.push(format!("{} stayed as {they} {}.", count(kept, "file"), was(kept)));
    }
    if skipped.len() > MOST_LEFT_OUT {
        skipped.truncate(MOST_LEFT_OUT);
        let more = count(left_out - MOST_LEFT_OUT as u64, "more item");
        skipped.push((format!("and {more}"), String::new()));
    }
    let (big, about) = match packed {
        None if archives > 1 => {
            let from = count(archives, "archive");
            (size(bytes), format!("{} extracted from {from}", count(files, "file")))
        }
        None => (size(bytes), format!("{} extracted", count(files, "file"))),
        Some(packed) if packed < bytes => {
            (size(packed), format!("was {}, now {}", size(bytes), saving(bytes, packed)))
        }
        Some(packed) => {
            (size(packed), format!("was {}. This data can't get smaller.", size(bytes)))
        }
    };
    let percent = packed.filter(|_| bytes > 0).map(|packed| percent(packed, bytes));
    ToPage::Done { big, about, percent, lines, left_out: skipped }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use zipit_core::{PackOptions, pack};
    use zipit_testkit::{hex_noise, noise};

    /// A session, and what its page is told.
    struct Page {
        session: Session,
        told: Receiver<ToPage>,
        dir: tempfile::TempDir,
    }

    impl Page {
        fn new() -> Self {
            let (tx, told) = channel();
            let session = Session::new(move |message| {
                // The page of a finished test is gone.
                let _ = tx.send(message);
            });
            Self { session, told, dir: tempfile::tempdir().unwrap() }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name.replace('/', r"\"))
        }

        fn write(&self, name: &str, data: &[u8]) -> PathBuf {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, data).unwrap();
            path
        }

        /// The next screen. Skips progress.
        fn next(&self) -> ToPage {
            loop {
                match self.told.recv_timeout(Duration::from_secs(30)).expect("nothing was shown") {
                    ToPage::Progress { .. } => {}
                    message => return message,
                }
            }
        }

        fn open(&self, paths: &[&str]) -> ToPage {
            self.session.open(paths.iter().map(|name| self.path(name)).collect());
            assert!(matches!(self.next(), ToPage::Reading { .. }));
            self.next()
        }

        /// Starts, and returns what is shown after the working screen.
        fn go(&self, packing: Packing) -> ToPage {
            self.session.go(packing);
            self.after_working()
        }

        fn after_working(&self) -> ToPage {
            let working = self.next();
            assert!(matches!(working, ToPage::Working { .. }), "{working:?}");
            self.next()
        }

        fn archive(&self, folder: &str, name: &str) {
            let options = PackOptions::new(Mode::Fast);
            pack(&[self.path(folder)], &self.path(name), &options, &()).unwrap();
        }

        /// Something that takes several seconds in Max.
        fn slow(&self) {
            self.write("slow", &hex_noise("slow", 40 << 20));
            assert!(matches!(self.open(&["slow"]), ToPage::Pack { .. }));
            self.session.go(Packing::Max);
            assert!(matches!(self.next(), ToPage::Working { .. }));
        }

        fn names(&self) -> Vec<String> {
            let names = fs::read_dir(self.dir.path()).unwrap();
            names.map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
        }
    }

    #[test]
    fn a_folder_is_packed_and_can_be_shown() {
        let page = Page::new();
        page.write("My Game/a.txt", &[b'a'; 3000]);
        page.write("My Game/b.txt", &[b'b'; 1000]);
        let ToPage::Pack { title, about, note, dest } = page.open(&["My Game"]) else { panic!() };
        assert_eq!((&*title, &*about, &*note), ("My Game", "3.9 KB in 2 files", ""));
        assert_eq!(Path::new(&dest), page.path("My Game.zipit"));
        page.session.go(Packing::Balanced);
        let working = ToPage::Working { title: "Packing My Game".into(), packing: true };
        assert_eq!(page.next(), working);
        let ToPage::Done { big, about, percent, lines, left_out } = page.next() else { panic!() };
        let packed = fs::metadata(page.path("My Game.zipit")).unwrap().len();
        assert_eq!(big, size(packed));
        assert_eq!(about, format!("was 3.9 KB, now {}", saving(4000, packed)));
        assert!((percent.unwrap() - packed as f64 / 40.0).abs() < 0.01, "{percent:?}");
        assert_eq!(lines, ["Checked: every file can be restored exactly."]);
        assert_eq!(left_out, []);
        assert_eq!(page.session.result(), Some(page.path("My Game.zipit")));
        page.session.home();
        assert_eq!(page.next(), ToPage::Start);
    }

    #[test]
    fn an_archive_is_listed_and_extracted() {
        let page = Page::new();
        page.write("src/a.txt", &[b'a'; 3000]);
        page.write("src/sub/b.txt", b"b");
        page.archive("src", "x.zipit");
        let ToPage::Open { title, about, dest } = page.open(&["x.zipit"]) else { panic!() };
        assert_eq!((&*title, &*about), ("x.zipit", "2 files, 2.9 KB when extracted"));
        assert_eq!(Path::new(&dest), page.path("x"));
        let names = |rows: Vec<Row>| rows.into_iter().map(|row| row.name).collect::<Vec<_>>();
        assert_eq!(names(page.session.rows("", 0)), ["sub", "a.txt"]);
        assert_eq!(names(page.session.rows("sub", 0)), ["b.txt"]);
        page.session.go(Packing::Balanced);
        let working = ToPage::Working { title: "Extracting x.zipit".into(), packing: false };
        assert_eq!(page.next(), working);
        let ToPage::Done { big, about, percent, lines, .. } = page.next() else { panic!() };
        assert_eq!((&*big, &*about, percent), ("2.9 KB", "2 files extracted", None));
        assert_eq!(lines, ["Checked: every file is exactly as it was packed."]);
        assert_eq!(page.session.result(), Some(page.path("x")));
        assert_eq!(fs::read(page.path("x/sub/b.txt")).unwrap(), b"b");
    }

    #[test]
    fn data_that_cant_shrink_is_no_failure() {
        let page = Page::new();
        page.write("random", &noise("random", 100_000));
        page.open(&["random"]);
        let ToPage::Done { about, percent, .. } = page.go(Packing::Fast) else { panic!() };
        assert_eq!(about, "was 97.7 KB. This data can't get smaller.");
        assert_eq!(percent, Some(100.0));
    }

    #[test]
    fn left_out_files_are_never_called_a_success() {
        use std::os::windows::fs::OpenOptionsExt;
        let page = Page::new();
        let locked = page.write("src/locked", b"1");
        page.write("src/ok", b"1");
        let ToPage::Pack { about, .. } = page.open(&["src"]) else { panic!() };
        assert_eq!(about, "2 B in 2 files");
        let _open = fs::File::options().read(true).share_mode(0).open(&locked).unwrap();
        let ToPage::Done { lines, left_out, .. } = page.go(Packing::Fast) else { panic!() };
        assert_eq!(lines, ["Finished, but 1 file was left out"]);
        assert_eq!(left_out.len(), 1);
        assert_eq!(Path::new(&left_out[0].0), locked);
    }

    #[test]
    fn items_that_cant_be_packed_are_announced() {
        let page = Page::new();
        page.write("src/ok", b"1");
        fs::create_dir(page.path("outside")).unwrap();
        zipit_testkit::junction(&page.path("src/jump"), &page.path("outside"));
        let ToPage::Pack { note, .. } = page.open(&["src"]) else { panic!() };
        assert_eq!(note, "1 item can't be packed");
    }

    #[test]
    fn an_archive_that_exists_is_kept_replaced_or_left() {
        let page = Page::new();
        page.write("a.txt", b"new");
        page.write("a.zipit", b"old");
        page.open(&["a.txt"]);
        let asking = page.go(Packing::Fast);
        let ToPage::Asking { title, examples, choices } = &asking else { panic!("{asking:?}") };
        assert_eq!((&**title, &**examples), ("1 file already exists", &["a.zipit".to_owned()][..]));
        assert_eq!(choices, &[Choice::KeepBoth, Choice::Replace]);
        // Back leads to the choices made before.
        page.session.back();
        assert!(matches!(page.next(), ToPage::Pack { .. }));
        assert_eq!(page.go(Packing::Fast), asking);
        page.session.answer(Choice::KeepBoth);
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert_eq!(page.session.result(), Some(page.path("a (2).zipit")));
        assert_eq!(fs::read(page.path("a.zipit")).unwrap(), b"old");
        page.open(&["a.txt"]);
        page.go(Packing::Fast);
        page.session.answer(Choice::Replace);
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert_eq!(page.session.result(), Some(page.path("a.zipit")));
        assert_ne!(fs::read(page.path("a.zipit")).unwrap(), b"old");
    }

    #[test]
    fn an_incomplete_archive_replaces_nothing_and_says_so() {
        use std::os::windows::fs::OpenOptionsExt;
        let page = Page::new();
        page.write("src/ok", b"1");
        let locked = page.write("src/locked", b"1");
        page.write("src.zipit", b"old");
        let _open = fs::File::options().read(true).share_mode(0).open(locked).unwrap();
        page.open(&["src"]);
        assert!(matches!(page.go(Packing::Fast), ToPage::Asking { .. }));
        page.session.answer(Choice::Replace);
        let ToPage::Done { lines, .. } = page.after_working() else { panic!() };
        assert_eq!(
            lines,
            [
                "Finished, but 1 file was left out",
                "So src.zipit was not replaced. The new archive is called src (2).zipit."
            ]
        );
        assert_eq!(fs::read(page.path("src.zipit")).unwrap(), b"old");
        assert_eq!(page.session.result(), Some(page.path("src (2).zipit")));
    }

    #[test]
    fn extracted_files_that_exist_are_kept_or_replaced() {
        let page = Page::new();
        for name in ["1", "2", "3"] {
            page.write(&format!("src/{name}"), b"new");
        }
        page.archive("src", "x.zipit");
        page.write("x/1", b"mine");
        page.write("x/2", b"mine");
        page.open(&["x.zipit"]);
        let asking = page.go(Packing::Balanced);
        let ToPage::Asking { title, choices, .. } = &asking else { panic!("{asking:?}") };
        assert_eq!(title, "2 files already exist");
        assert_eq!(choices, &[Choice::KeepMine, Choice::Replace]);
        page.session.answer(Choice::KeepMine);
        let ToPage::Done { about, lines, .. } = page.after_working() else { panic!() };
        assert_eq!(about, "1 file extracted");
        // The kept ones were not checked.
        let checked = "Checked: every extracted file is exactly as it was packed.";
        assert_eq!(lines, [checked, "2 files stayed as they were."]);
        assert_eq!(fs::read(page.path("x/1")).unwrap(), b"mine");
        page.open(&["x.zipit"]);
        page.go(Packing::Balanced);
        page.session.answer(Choice::KeepMine);
        let ToPage::Done { lines, .. } = page.after_working() else { panic!() };
        assert_eq!(lines, ["3 files stayed as they were."]);
        page.open(&["x.zipit"]);
        page.go(Packing::Balanced);
        page.session.answer(Choice::Replace);
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert_eq!(fs::read(page.path("x/1")).unwrap(), b"new");
    }

    #[test]
    fn the_destination_can_be_changed() {
        let page = Page::new();
        page.write("a.txt", b"x");
        page.open(&["a.txt"]);
        assert_eq!(page.session.dest(), Some(Dest::Archive(page.path("a.zipit"))));
        fs::create_dir(page.path("other")).unwrap();
        // The extension is needed to open it by double click.
        page.session.set_dest(page.path("other/b"));
        let ToPage::Pack { dest, .. } = page.next() else { panic!() };
        assert_eq!(Path::new(&dest), page.path("other/b.zipit"));
        assert!(matches!(page.go(Packing::Fast), ToPage::Done { .. }));
        assert!(page.path("other/b.zipit").is_file());
    }

    #[test]
    fn an_archive_gets_its_own_folder_in_the_chosen_one() {
        let page = Page::new();
        page.write("src/a", b"1");
        page.write("full/something", b"1");
        page.archive("src", "x.zipit");
        fs::create_dir(page.path("empty")).unwrap();
        fs::create_dir(page.path("X")).unwrap();
        page.write("X/something", b"1");
        page.open(&["x.zipit"]);
        for (chosen, wanted) in [("full", "full/x"), ("empty", "empty"), ("X", "X")] {
            page.session.set_dest(page.path(chosen));
            let ToPage::Open { dest, .. } = page.next() else { panic!() };
            assert_eq!(Path::new(&dest), page.path(wanted), "{chosen}");
        }
    }

    #[test]
    fn started_from_the_menu_it_begins_at_once() {
        let page = Page::new();
        page.write("src/a", b"1");
        page.archive("src", "x.zipit");
        page.session.begin(Start::ExtractHere(vec![page.path("x.zipit")]));
        assert!(matches!(page.next(), ToPage::Reading { .. }));
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert!(page.path("a").is_file());
        page.session.begin(Start::ExtractToFolder(vec![page.path("x.zipit")]));
        assert!(matches!(page.next(), ToPage::Reading { .. }));
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert!(page.path("x/a").is_file());
        // An archive is packed if that is what was asked for.
        page.session.begin(Start::Pack(vec![page.path("x.zipit")]));
        assert!(matches!(page.next(), ToPage::Reading { .. }));
        assert!(matches!(page.next(), ToPage::Pack { .. }));
        page.session.begin(Start::Empty);
        assert_eq!(page.next(), ToPage::Start);
    }

    #[test]
    fn several_archives_are_extracted_one_after_another() {
        let page = Page::new();
        page.write("src/a", b"12");
        for name in ["1.zipit", "3.zipit"] {
            page.archive("src", name);
        }
        page.write("2.zipit", b"nothing");
        let all = ["1.zipit", "2.zipit", "3.zipit"].map(|name| page.path(name));
        page.session.begin(Start::ExtractToFolder(all.to_vec()));
        for (at, name) in ["1.zipit", "2.zipit", "3.zipit"].into_iter().enumerate() {
            assert_eq!(page.next(), ToPage::Reading { title: name.into() });
            if name != "2.zipit" {
                let title = format!("Extracting {name}, {} of 3", at + 1);
                assert_eq!(page.next(), ToPage::Working { title, packing: false });
            }
        }
        let ToPage::Done { big, about, lines, left_out, .. } = page.next() else { panic!() };
        assert_eq!((&*big, &*about), ("4 B", "2 files extracted from 2 archives"));
        assert_eq!(lines, ["Finished, but 1 archive was left out"]);
        assert_eq!((left_out.len(), &*left_out[0].0), (1, "2.zipit"));
        assert!(left_out[0].1.starts_with("This isn't an archive zipit can open"), "{left_out:?}");
        assert_eq!(page.session.result(), Some(page.path("1")));
        assert_eq!(fs::read(page.path("3/a")).unwrap(), b"12");
        assert!(page.session.may_close());
        page.session.home();
        assert_eq!(page.next(), ToPage::Start);
    }

    #[test]
    fn if_none_of_several_archives_is_good_that_is_said() {
        let page = Page::new();
        let all = ["1.zipit", "2.zipit"].map(|name| page.write(name, b"nothing"));
        page.session.begin(Start::ExtractHere(all.to_vec()));
        page.next();
        page.next();
        let ToPage::Failed { title, detail } = page.next() else { panic!() };
        assert_eq!(title, "Nothing was extracted");
        for name in ["1.zipit: This isn't", "2.zipit: This isn't"] {
            assert!(detail.contains(name), "{detail}");
        }
        page.session.back();
        assert_eq!(page.next(), ToPage::Start);
    }

    /// Both contain a file with the same name.
    #[test]
    fn a_question_about_one_of_several_archives_says_which() {
        let page = Page::new();
        page.write("src/a", b"12");
        page.archive("src", "1.zipit");
        page.archive("src", "2.zipit");
        let begin = || {
            let all = ["1.zipit", "2.zipit"].map(|name| page.path(name));
            page.session.begin(Start::ExtractHere(all.to_vec()));
            page.next();
            assert!(matches!(page.after_working(), ToPage::Reading { .. }));
            let ToPage::Asking { title, .. } = page.after_working() else { panic!() };
            assert_eq!(title, "1 file of 2.zipit already exists");
        };
        begin();
        // It isn't finished yet, and dropped files can't get in between.
        assert!(!page.session.may_close());
        assert_eq!(page.next(), ToPage::AskToStop { title: "Stop extracting?".into() });
        page.session.open(vec![page.path("src")]);
        page.session.answer(Choice::KeepMine);
        let ToPage::Done { about, lines, .. } = page.after_working() else { panic!() };
        assert_eq!(about, "1 file extracted from 2 archives");
        assert_eq!(lines[1..], ["1 file stayed as it was."]);

        fs::remove_file(page.path("a")).unwrap();
        begin();
        page.session.back();
        let ToPage::Failed { title, detail } = page.next() else { panic!() };
        assert_eq!((&*title, &*detail), ("Stopped", "1 of 2 archives was extracted completely."));
        page.session.back();
        assert_eq!(page.next(), ToPage::Start);

        fs::remove_file(page.path("a")).unwrap();
        begin();
        let (tx, rx) = channel();
        page.session.stop_and(move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(page.session.may_close());
    }

    #[test]
    fn cancelling_stops_all_of_several_archives() {
        let page = Page::new();
        for i in 0..3000 {
            page.write(&format!("many/{i}"), b"1");
        }
        page.archive("many", "1.zipit");
        for closing in [false, true] {
            fs::copy(page.path("1.zipit"), page.path("2.zipit")).unwrap();
            let all = ["1.zipit", "2.zipit"].map(|name| page.path(name));
            page.session.begin(Start::ExtractToFolder(all.to_vec()));
            page.next();
            assert!(matches!(page.next(), ToPage::Working { .. }));
            let (tx, rx) = channel();
            if closing {
                page.session.stop_and(move || tx.send(()).unwrap());
                rx.recv_timeout(Duration::from_secs(20)).unwrap();
            } else {
                page.session.back();
            }
            let ToPage::Failed { detail, .. } = page.next() else { panic!() };
            assert_eq!(detail, "0 of 2 archives were extracted completely.");
            assert!(page.told.recv_timeout(Duration::from_millis(300)).is_err());
            let mut names = page.names();
            names.sort();
            assert_eq!(names, ["1.zipit", "2.zipit", "many"]);
        }
    }

    #[test]
    fn waiting_for_what_was_selected_can_be_cancelled() {
        let page = Page::new();
        let paths = vec![page.write("a.txt", b"x")];
        for cancel in [true, false] {
            let (tx, rx) = channel();
            page.session.begin_with(move || rx.recv().unwrap());
            assert_eq!(page.next(), ToPage::Reading { title: String::new() });
            if cancel {
                page.session.back();
                assert_eq!(page.next(), ToPage::Start);
            }
            tx.send(Start::Pack(paths.clone())).unwrap();
            if cancel {
                assert!(page.told.recv_timeout(Duration::from_millis(300)).is_err());
            } else {
                assert_eq!(page.next(), ToPage::Reading { title: "a.txt".into() });
                assert!(matches!(page.next(), ToPage::Pack { .. }));
            }
        }
    }

    #[test]
    fn problems_lead_back_to_where_they_happened() {
        let page = Page::new();
        page.write("bad.zipit", b"nothing");
        let ToPage::Failed { title, .. } = page.open(&["bad.zipit"]) else { panic!() };
        assert_eq!(title, "This isn't an archive zipit can open");
        page.session.back();
        assert_eq!(page.next(), ToPage::Start);
        page.write("a.txt", b"x");
        page.open(&["a.txt"]);
        page.session.set_dest(page.path("missing folder/a.zipit"));
        page.next();
        let ToPage::Failed { title, .. } = page.go(Packing::Fast) else { panic!() };
        assert_eq!(title, "Something wasn't found");
        page.session.back();
        assert!(matches!(page.next(), ToPage::Pack { .. }));
    }

    #[test]
    fn cancelled_work_leads_back_to_the_choice() {
        let page = Page::new();
        page.slow();
        // Nothing else can be opened meanwhile.
        page.session.open(vec![page.path("slow")]);
        page.session.home();
        page.session.go(Packing::Fast);
        page.session.back();
        assert!(matches!(page.next(), ToPage::Pack { .. }));
        assert_eq!(page.names(), ["slow"]);
        assert!(matches!(page.go(Packing::Fast), ToPage::Done { .. }));
    }

    #[test]
    fn closing_during_work_asks_first() {
        let page = Page::new();
        assert!(page.session.may_close());
        page.slow();
        assert!(!page.session.may_close());
        assert_eq!(page.next(), ToPage::AskToStop { title: "Stop packing?".into() });
        let (tx, rx) = channel();
        page.session.stop_and(move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(page.names(), ["slow"]);
        assert!(page.session.may_close());
    }

    #[test]
    fn reading_can_be_stopped() {
        let page = Page::new();
        for i in 0..3000 {
            page.write(&format!("many/{i}"), b"");
        }
        page.session.open(vec![page.path("many")]);
        assert_eq!(page.next(), ToPage::Reading { title: "many".into() });
        assert!(page.session.may_close());
        page.session.back();
        assert_eq!(page.next(), ToPage::Start);
        // Whatever the stopped reading finds is no longer shown.
        assert!(page.told.recv_timeout(Duration::from_millis(500)).is_err());
        assert!(matches!(page.open(&["many/1"]), ToPage::Pack { .. }));
    }

    #[test]
    fn progress_is_put_in_words() {
        let at = Position {
            done: 24 << 30,
            total: 48 << 30,
            packed: 12 << 30,
            packed_from: 22 << 30,
            seconds_left: Some(180),
        };
        let shown = progress(&at, true);
        assert_eq!(
            shown,
            ToPage::Progress {
                read: 50.0,
                packed: 25.0,
                left: "About 3 min left".into(),
                so_far: "22.0 GB packed into 12.0 GB".into(),
            }
        );
        let ToPage::Progress { packed, so_far, .. } = progress(&at, false) else { panic!() };
        assert_eq!((packed, &*so_far), (50.0, "24.0 GB of 48.0 GB"));
        let finishing = Position { done: 5, total: 5, seconds_left: None, ..at };
        let ToPage::Progress { left, .. } = progress(&finishing, false) else { panic!() };
        assert_eq!(left, "Finishing");
    }
}
