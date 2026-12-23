//! What the window is doing. Keeps every path to itself: the page gets finished sentences
//! and sends back only choices.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{fs, slice, thread};

use serde::{Deserialize, Serialize};
use zipit_core::names::{another_name, default_folder};
use zipit_core::safe_path::fold_case;
use zipit_core::words::{count, saving, size};
use zipit_core::{Existing, Mode, Progress};

use crate::jobs::{Event, Job, Position, Runner, Summary};
use crate::start::Start;
use crate::view::{Row, Screen, describe, rows, title, to_pack};
use crate::words::{Message, left};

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
            Start::ExtractHere(path) => {
                self.read(title(slice::from_ref(&path)), true, move |stop| {
                    let mut screen = describe(vec![path.clone()], stop)?;
                    if let (Screen::Open(view), Some(folder)) = (&mut screen, path.parent()) {
                        view.dest = folder.to_path_buf();
                    }
                    Ok(screen)
                })
            }
            Start::ExtractToFolder(path) => {
                self.read(title(slice::from_ref(&path)), true, |stop| describe(vec![path], stop));
            }
        }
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
        if self.0.runner.busy() {
            return;
        }
        state.stop_reading();
        state.asking = false;
        let stop = Arc::new(AtomicBool::new(false));
        state.reading = Some(stop.clone());
        self.send(ToPage::Reading { title });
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
                    if extract && matches!(state.view, Screen::Open(_)) {
                        session.work(&mut state, None);
                    } else {
                        session.show(&state);
                    }
                }
                Err(Message { title, detail }) => session.send(ToPage::Failed { title, detail }),
            }
        });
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
        if !self.0.runner.busy() {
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
                (job, format!("Extracting {}", view.title), false)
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
                self.send(ToPage::Asking {
                    title: format!("{} already {exist}", count(n, "file")),
                    examples,
                    choices: vec![first, Choice::Replace],
                });
            }
            Event::Finished(summary) => {
                state.view = Screen::Start;
                state.result = Some(summary.path.clone());
                self.send(done(summary));
            }
            Event::Failed(Message { title, detail }) => {
                self.send(ToPage::Failed { title, detail });
            }
            Event::Cancelled => self.show(&state),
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
        self.show(&state);
    }

    pub fn home(&self) {
        let mut state = self.state();
        if !self.0.runner.busy() {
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
        if !self.0.runner.busy() {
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
            drop(state);
            then();
        }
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
    let Summary { files, bytes, packed, kept, mut skipped, .. } = summary;
    let was = |n| if n == 1 { "was" } else { "were" };
    let left_out = skipped.len() as u64;
    let mut lines = vec![if left_out > 0 {
        format!("Finished, but {} {} left out", count(left_out, "file"), was(left_out))
    } else if packed.is_some() {
        "Checked: every file can be restored exactly.".to_owned()
    } else {
        "Checked: every file is exactly as it was packed.".to_owned()
    }];
    if kept > 0 {
        let they = if kept == 1 { "it" } else { "they" };
        lines.push(format!("{} stayed as {they} {}.", count(kept, "file"), was(kept)));
    }
    if skipped.len() > MOST_LEFT_OUT {
        skipped.truncate(MOST_LEFT_OUT);
        let more = count(left_out - MOST_LEFT_OUT as u64, "more file");
        skipped.push((format!("and {more}"), String::new()));
    }
    let (big, about) = match packed {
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
    use std::path::Path;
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
        assert_eq!(lines[1..], ["2 files stayed as they were."]);
        assert_eq!(fs::read(page.path("x/1")).unwrap(), b"mine");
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
        page.session.begin(Start::ExtractHere(page.path("x.zipit")));
        assert!(matches!(page.next(), ToPage::Reading { .. }));
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert!(page.path("a").is_file());
        page.session.begin(Start::ExtractToFolder(page.path("x.zipit")));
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
    fn problems_lead_back_to_where_they_happened() {
        let page = Page::new();
        page.write("bad.zipit", b"nothing");
        let ToPage::Failed { title, .. } = page.open(&["bad.zipit"]) else { panic!() };
        assert_eq!(title, "This isn't a zipit archive");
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
