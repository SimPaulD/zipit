//! What the window is doing. Keeps every path to itself: the page gets finished sentences
//! and sends back only choices.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{fs, mem, slice, thread};

use serde::{Deserialize, Serialize};
use zipit_core::checksum::Checksums;
use zipit_core::format::Entry;
use zipit_core::names::{another_name, default_folder};
use zipit_core::safe_path::fold_case;
use zipit_core::scan::list_into;
use zipit_core::words::{count, saving, size};
use zipit_core::{Error, Existing, Mode, Originals, Password, Progress};

use crate::changes::{Content, IfTaken, ToAdd, Unsaved};
use crate::jobs::{Event, Job, Position, Pretend, Runner, Summary};
use crate::looks::{Looks, is_harmless, origin};
use crate::options::{Choices, Options, Problems, Type};
use crate::picks::Picks;
use crate::several::Several;
use crate::start::Start;
use crate::view::{self, ArchiveView, ChecksumView, Row, Screen, describe, title, to_pack};
use crate::words::{Message, cant_be_opened, compared, explain, left, plain, refused};

/// Everything the page can be told. All but `Progress` and what follows it are screens.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "is", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ToPage {
    Start {
        /// Whether to ask if zipit should open archives by default.
        ask: bool,
    },
    Reading {
        title: String,
    },
    Pack {
        title: String,
        about: String,
        note: String,
        dest: String,
        kind: Type,
        /// The options in one line, or nothing.
        chosen: String,
        /// Other files than before. Nothing was chosen for them yet.
        fresh: bool,
    },
    Open {
        title: String,
        about: String,
        dest: String,
        /// What the main button does.
        action: String,
        lock: Lock,
        /// The password that was entered.
        wrong: bool,
        /// Not only the same archive again.
        fresh: bool,
        /// Why nothing can be added, deleted or renamed.
        can_change: Option<String>,
        /// How many changes aren't saved yet.
        changes: u64,
        /// It was stopped halfway, and can only be continued.
        partly: bool,
        #[serde(flatten)]
        picked: PickedLines,
        /// Which folder in it is shown.
        folder: String,
        /// Another number if the list has changed.
        list: u64,
    },
    Working {
        title: String,
        packing: bool,
        /// This may only take a moment.
        quick: bool,
        note: String,
        /// What the button says that ends it.
        stop: String,
    },
    /// There is only enough space if the archive is deleted while it is extracted.
    Tight {
        title: String,
        detail: String,
        warning: String,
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
    /// Of one file all kinds, or of several each one's SHA-256 or why it can't be read.
    Checksum {
        title: String,
        about: String,
        sums: Vec<(String, String)>,
        files: Vec<(String, String)>,
    },
    /// What came of looking for damage.
    Tested {
        title: String,
        about: String,
        note: String,
        problems: Vec<(String, String)>,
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
        /// What becomes of what is done.
        detail: String,
    },
    /// Something else is wanted, but there are changes that aren't saved.
    AskToSave {
        title: String,
    },
}

/// What can be done with the lines that are picked.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PickedLines {
    pub delete: bool,
    /// The only one.
    pub rename: Option<String>,
}

/// What the page has to know after something was picked.
#[derive(Debug, PartialEq, Serialize)]
pub struct Pick {
    /// What the main button does.
    pub action: String,
    #[serde(flatten)]
    pub picked: PickedLines,
}

/// What a password is needed for.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Lock {
    None,
    /// To extract. The names are known.
    Files,
    /// To see what is inside.
    Names,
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

/// What to do with the archive that is open.
#[derive(Clone, Debug, Default, PartialEq)]
enum Task {
    #[default]
    Extract,
    /// Extract into this new folder and delete the archive on the way.
    Drain(PathBuf),
    Test,
    /// Save the changes.
    Save,
    /// Show this file in the app it belongs to.
    View(String),
    /// Of any files, not of an archive.
    Checksum,
}

/// What the user wants to do instead of going on with the open archive.
enum Leaving {
    Home,
    Open(Vec<PathBuf>),
    Close,
}

type Then = Box<dyn FnOnce() + Send>;

type ShowFile = dyn Fn(&Path) -> Result<(), String> + Send + Sync;

struct Shared {
    send: Box<dyn Fn(ToPage) + Send + Sync>,
    /// Opens a file in the app it belongs to.
    show_file: Box<ShowFile>,
    runner: Runner,
    state: Mutex<State>,
}

struct State {
    /// What was opened last. Stays while something is read, worked on or asked about, so
    /// that there is a way back.
    view: Screen,
    packing: Packing,
    task: Task,
    /// What zipit was started for, until that begins.
    then: Option<Task>,
    looks: Looks,
    /// Whether the Start screen should ask about the default app.
    ask: bool,
    /// Stops the thread that reads names and sizes now.
    reading: Option<Arc<AtomicBool>>,
    asking: bool,
    /// Files with names that are taken, until it is clear what to do with them, and how many
    /// items are left out anyway.
    adding: Option<(ToAdd, u64)>,
    /// The new folder that was offered when there wasn't enough space.
    tight: Option<PathBuf>,
    /// Parts of the archive are being deleted.
    deleting: bool,
    /// What the question about unsaved changes is about.
    leaving: Option<Leaving>,
    /// What to do after saving, and how to close the window. Counts only for the saving that
    /// began with it.
    after: Option<(Leaving, Then)>,
    /// Set until the last of several archives is extracted.
    several: Option<Several>,
    result: Option<PathBuf>,
    /// What to do once the current job has ended.
    closing: Option<Then>,
}

struct Reading(Arc<AtomicBool>);

impl Progress for Reading {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl State {
    /// What the main button does.
    fn action(&self) -> String {
        match (&self.view, &self.then) {
            (Screen::Open(view), _) if view.unsaved.count() > 0 => "Save changes".to_owned(),
            (_, Some(Task::Test)) => "Test".to_owned(),
            (Screen::Locked(_), None) => "Open".to_owned(),
            _ if self.is_partly() => "Continue".to_owned(),
            (Screen::Open(view), _) => view.picks.label(view.archive.entries()),
            _ => "Extract all".to_owned(),
        }
    }

    fn lock(&self) -> Lock {
        match &self.view {
            Screen::Locked(_) => Lock::Names,
            Screen::Open(ArchiveView { archive, .. }) if archive.locked() => Lock::Files,
            _ => Lock::None,
        }
    }

    fn picked(&self) -> PickedLines {
        match &self.view {
            Screen::Open(view) if view.fixed.is_none() => PickedLines {
                delete: !view.picks.is_empty(),
                rename: view.picks.single().map(str::to_owned),
            },
            _ => PickedLines::default(),
        }
    }

    /// The archive if it has changes that aren't saved.
    fn unsaved(&self) -> Option<&ArchiveView> {
        match &self.view {
            Screen::Open(view) if view.unsaved.count() > 0 => Some(view),
            _ => None,
        }
    }

    /// Whether the open archive was stopped halfway.
    fn is_partly(&self) -> bool {
        matches!(&self.view, Screen::Open(view) if view.archive.rest().is_some())
    }

    /// It can only be continued, and only if the user has seen that.
    fn forget_task_if_partly(&mut self) {
        if self.several.is_none() && self.is_partly() {
            self.then = None;
        }
    }

    fn stop_reading(&mut self) {
        if let Some(stop) = self.reading.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

impl Session {
    pub fn new(
        send: impl Fn(ToPage) + Send + Sync + 'static,
        show_file: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static,
        looks: Looks,
        ask: bool,
        pretend: Pretend,
    ) -> Self {
        let state = State {
            view: Screen::Start,
            packing: Packing::default(),
            task: Task::default(),
            then: None,
            looks,
            ask,
            reading: None,
            asking: false,
            adding: None,
            tight: None,
            deleting: false,
            leaving: None,
            after: None,
            several: None,
            result: None,
            closing: None,
        };
        Self(Arc::new(Shared {
            send: Box::new(send),
            show_file: Box::new(show_file),
            runner: Runner::new(pretend),
            state: Mutex::new(state),
        }))
    }

    pub fn begin(&self, start: Start) {
        match start {
            Start::Empty => self.home(),
            Start::Open(paths) => self.open(paths),
            Start::Pack(paths) => {
                self.read(title(&paths), None, |stop| to_pack(paths, Type::default(), stop))
            }
            Start::PackZip(paths) => {
                self.read(title(&paths), None, |stop| to_pack(paths, Type::Zip, stop));
            }
            Start::ExtractHere(paths) => self.start_with(paths, Task::Extract, true),
            Start::ExtractToFolder(paths) => self.start_with(paths, Task::Extract, false),
            Start::Test(paths) => self.start_with(paths, Task::Test, false),
            Start::Checksum(paths) => self.checksum(paths),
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

    fn start_with(&self, mut paths: Vec<PathBuf>, task: Task, here: bool) {
        if paths.len() == 1 {
            let path = paths.remove(0);
            let title = title(slice::from_ref(&path));
            return self.read(title, Some(task), move |stop| view::open(&path, here, stop));
        }
        let mut state = self.state();
        if !self.working(&state) {
            state.asking = false;
            state.several = Some(Several::new(paths, here, task == Task::Test));
            state.task = task;
            self.next(&mut state);
        }
    }

    /// Shows the checksums of these files.
    fn checksum(&self, paths: Vec<PathBuf>) {
        let mut state = self.state();
        if self.working(&state) {
            return;
        }
        state.task = Task::Checksum;
        let title = format!("Reading {}", title(&paths));
        // Files that aren't large take only a moment.
        let (note, stop) = (String::new(), "Cancel".to_owned());
        self.send(ToPage::Working { title, packing: false, quick: true, note, stop });
        let session = self.clone();
        self.0.runner.start(Job::Checksums { paths }, move |event| session.heard(event, false));
    }

    /// Compares the file whose checksums are shown with a published one.
    pub fn compare(&self, text: &str) -> String {
        match &self.state().view {
            Screen::Checksum(ChecksumView { files, .. }) => match &files[..] {
                [(_, Ok(sums))] => compared(text, sums.compare(text)),
                _ => String::new(),
            },
            _ => String::new(),
        }
    }

    /// Goes on with the next of several archives, or shows what came of all of them.
    fn next(&self, state: &mut State) {
        let Some(several) = &mut state.several else { return };
        if let Some(path) = several.next() {
            let (title, here) = (title(slice::from_ref(&path)), several.here);
            let task = Some(state.task.clone());
            return self.look(state, title, task, move |stop| view::open(&path, here, stop));
        }
        state.view = Screen::Start;
        match state.several.take().map(Several::finish) {
            Some(Ok(summary)) => self.finished(state, summary),
            Some(Err(message)) => self.failed(message),
            None => {}
        }
    }

    fn finished(&self, state: &mut State, summary: Summary) {
        if summary.tested {
            return self.send(tested(summary));
        }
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
        self.read(title(&paths), None, |stop| describe(paths, stop));
    }

    /// Runs `look` beside the window and shows what it finds, or does `then` right away.
    fn read(
        &self,
        title: String,
        then: Option<Task>,
        look: impl FnOnce(&dyn Progress) -> Result<Screen, Message> + Send + 'static,
    ) {
        let mut state = self.state();
        if !self.working(&state) {
            state.asking = false;
            self.look(&mut state, title, then, look);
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
        then: Option<Task>,
        look: impl FnOnce(&dyn Progress) -> Result<Screen, Message> + Send + 'static,
    ) {
        self.beside(state, title, look, move |session, state, found| match found {
            Ok(screen) => {
                (state.view, state.then) = (screen, then);
                state.forget_task_if_partly();
                if state.lock() == Lock::None {
                    session.go_on(state);
                } else if state.several.is_some() {
                    let title = "It needs a password. Open it on its own.".to_owned();
                    session.failed_one(state, Message { title, detail: String::new() });
                } else {
                    session.show_as(state, true, false);
                }
            }
            Err(message) => session.failed_one(state, message),
        });
    }

    /// Does what zipit was started for, or shows the archive.
    fn go_on(&self, state: &mut State) {
        state.forget_task_if_partly();
        match state.then.take() {
            Some(task) => {
                state.task = task;
                self.work(state, None);
            }
            None => self.show_as(state, true, false),
        }
    }

    /// Runs `look` beside the window, and `then` unless it was cancelled meanwhile.
    fn beside<T>(
        &self,
        state: &mut State,
        title: String,
        look: impl FnOnce(&dyn Progress) -> T + Send + 'static,
        then: impl FnOnce(&Self, &mut State, T) + Send + 'static,
    ) {
        let stop = self.start_reading(state, title);
        let session = self.clone();
        thread::spawn(move || {
            let found = look(&Reading(stop.clone()));
            let mut state = session.state();
            // The window may show something else by now.
            if !stop.load(Ordering::Relaxed) {
                state.reading = None;
                then(&session, &mut state, found);
            }
        });
    }

    /// Tries the password, and goes on with `task` if it is right.
    fn unlock(&self, state: &mut State, password: String, task: Task) {
        let password = Password::new(password);
        match &state.view {
            Screen::Locked(view) => {
                let (view, title) = (view.clone(), view.title.clone());
                let look = move |stop: &dyn Progress| view.open(Some(&password), stop);
                self.beside(state, title, look, |session, state, found| {
                    session.unlocked(state, found, |session, state, view| {
                        state.view = Screen::Open(view);
                        session.go_on(state);
                    });
                });
            }
            Screen::Open(view) => {
                let archive = view.archive.clone();
                let look = move |_: &dyn Progress| archive.unlock(&password);
                self.beside(state, view.title.clone(), look, |session, state, found| {
                    session.unlocked(state, found, |session, state, ()| {
                        (state.task, state.then) = (task, None);
                        session.work(state, None);
                    });
                });
            }
            Screen::Start | Screen::Pack(_) | Screen::Checksum(_) => {}
        }
    }

    fn unlocked<T>(
        &self,
        state: &mut State,
        found: zipit_core::Result<T>,
        then: impl FnOnce(&Self, &mut State, T),
    ) {
        match found {
            Ok(found) => then(self, state, found),
            Err(Error::WrongPassword) => self.show_as(state, false, true),
            Err(error) => self.failed(explain(&error)),
        }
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
        self.show_as(state, false, false);
    }

    fn show_as(&self, state: &State, fresh: bool, wrong: bool) {
        self.send(match &state.view {
            Screen::Start => ToPage::Start { ask: state.ask },
            Screen::Checksum(view) => checksum(view),
            Screen::Pack(view) => ToPage::Pack {
                title: view.title.clone(),
                about: format!("{} in {}", size(view.bytes), count(view.files, "file")),
                note: match view.unreadable {
                    0 => String::new(),
                    n => format!("{} can't be packed", count(n, "item")),
                },
                dest: view.dest.display().to_string(),
                kind: view.options.kind,
                chosen: view.options.in_words(),
                fresh,
            },
            Screen::Open(view) => ToPage::Open {
                title: view.title.clone(),
                about: match view.unsaved.count() {
                    _ if let Some(percent) = view.percent() => {
                        format!("Partly extracted, {percent}%")
                    }
                    0 => format!(
                        "{}{}, {} when extracted",
                        view.news,
                        count(view.files, "file"),
                        size(view.bytes)
                    ),
                    n => format!("{}{}, not saved yet", view.news, count(n, "change")),
                },
                dest: view.dest.display().to_string(),
                action: state.action(),
                lock: state.lock(),
                wrong,
                fresh,
                can_change: view.fixed.clone(),
                changes: view.unsaved.count(),
                partly: state.is_partly(),
                picked: state.picked(),
                folder: view.folder.clone(),
                list: view.list,
            },
            Screen::Locked(view) => ToPage::Open {
                title: view.title.clone(),
                about: "Enter its password to see what is inside.".to_owned(),
                dest: String::new(),
                action: state.action(),
                lock: Lock::Names,
                wrong,
                fresh,
                can_change: None,
                changes: 0,
                partly: false,
                picked: PickedLines::default(),
                folder: String::new(),
                list: 0,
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
        match &mut self.state().view {
            Screen::Open(view) => {
                if view.folder != folder {
                    folder.clone_into(&mut view.folder);
                }
                view.rows(from)
            }
            _ => Vec::new(),
        }
    }

    /// Picks a file or a folder to extract, or puts it back. "" is everything.
    pub fn pick(&self, path: &str, on: bool) -> Pick {
        let mut state = self.state();
        let is_partly = state.is_partly();
        if !is_partly && let Screen::Open(view) = &mut state.view {
            view.picks.set(path, on);
        }
        Pick { action: state.action(), picked: state.picked() }
    }

    /// Makes a change to the open archive that isn't saved yet. Returns why that isn't
    /// possible, or nothing.
    fn change(
        &self,
        change: impl FnOnce(&mut Unsaved, &[Entry], &mut Picks) -> zipit_core::Result<()>,
    ) -> String {
        let mut state = self.state();
        if self.working(&state) || state.reading.is_some() {
            return String::new();
        }
        let Screen::Open(view) = &mut state.view else { return String::new() };
        if view.fixed.is_some() {
            return String::new();
        }
        if let Err(error) = change(&mut view.unsaved, view.archive.entries(), &mut view.picks) {
            return refused(&error);
        }
        view.changed();
        self.show(&state);
        String::new()
    }

    /// Marks what is picked, or this if nothing is.
    pub fn delete(&self, path: Option<&str>) -> String {
        self.change(|unsaved, entries, picks| {
            unsaved.delete(entries, picks, path)?;
            *picks = Picks::default();
            Ok(())
        })
    }

    /// Gives a file or folder another name in the same folder.
    pub fn rename(&self, path: &str, name: &str) -> String {
        self.change(|unsaved, entries, picks| {
            unsaved.rename(entries, path, name)?;
            // They have other names now.
            *picks = Picks::default();
            Ok(())
        })
    }

    /// Takes back what will happen to this line, or the last change.
    pub fn undo(&self, path: Option<&str>) -> String {
        self.change(|unsaved, entries, picks| {
            match path {
                Some(path) => unsaved.undo(entries, path)?,
                None => unsaved.undo_last(entries),
            }
            *picks = Picks::default();
            Ok(())
        })
    }

    /// Takes back all changes.
    pub fn discard(&self) {
        self.change(|unsaved, entries, picks| {
            *picks = Picks::default();
            unsaved.discard(entries)
        });
    }

    /// Files were dropped on the window.
    pub fn dropped(&self, paths: Vec<PathBuf>) {
        let mut state = self.state();
        if self.working(&state) {
            return;
        }
        let is_archive = matches!(&*paths, [path] if view::is_archive(path));
        if !is_archive && matches!(&state.view, Screen::Open(view) if view.fixed.is_none()) {
            drop(state);
            return self.add(paths);
        }
        if state.unsaved().is_some() {
            return self.ask_to_save(&mut state, Leaving::Open(paths));
        }
        drop(state);
        self.open(paths);
    }

    /// Adds these to the folder of the open archive that is shown.
    pub fn add(&self, paths: Vec<PathBuf>) {
        let mut state = self.state();
        // What was dropped just before has to find its place first.
        if self.working(&state) || state.reading.is_some() {
            return;
        }
        let Screen::Open(view) = &state.view else { return };
        if view.fixed.is_some() {
            return;
        }
        let (archive, folder) = (view.archive.path().to_path_buf(), view.folder.clone());
        (state.asking, state.adding) = (false, None);
        let title = title(&paths);
        let look = move |stop: &dyn Progress| {
            let inputs: Vec<_> = paths.into_iter().map(|path| (path, folder.clone())).collect();
            list_into(&inputs, &[archive], stop)
        };
        self.beside(&mut state, title, look, |session, state, found| {
            let Screen::Open(view) = &mut state.view else { return };
            let mut left_out = 0;
            let placed = found.and_then(|scan| {
                left_out = scan.skipped.len() as u64;
                match scan.skipped.first() {
                    Some(item) if scan.items.is_empty() => {
                        let source = std::io::Error::other(item.reason.clone());
                        Err(Error::Io { path: item.path.clone(), source })
                    }
                    _ if scan.items.is_empty() && !scan.excluded.is_empty() => {
                        Err(Error::OutputIsInput(view.archive.path().to_path_buf()))
                    }
                    _ => view.unsaved.place(view.archive.entries(), scan.items),
                }
            });
            match placed {
                Err(Error::Cancelled) => session.show(state),
                Err(error) => session.failed(cant_be_added(&error)),
                Ok(to_add) if to_add.taken().len() == 0 => {
                    session.place(state, to_add, left_out, IfTaken::Skip);
                }
                Ok(to_add) => {
                    let examples = to_add.taken().take(5).map(|path| path.replace('/', r"\"));
                    session.send(ToPage::Asking {
                        title: already_exist(to_add.taken().len() as u64, ""),
                        examples: examples.collect(),
                        choices: vec![Choice::KeepBoth, Choice::KeepMine, Choice::Replace],
                    });
                    (state.asking, state.adding) = (true, Some((to_add, left_out)));
                }
            }
        });
    }

    fn place(&self, state: &mut State, to_add: ToAdd, left_out: u64, if_taken: IfTaken) {
        let Screen::Open(view) = &mut state.view else { return };
        match view.unsaved.add(view.archive.entries(), to_add, if_taken) {
            Ok(()) => {
                view.changed();
                if left_out > 0 {
                    view.news = format!("{} can't be added. ", count(left_out, "item"));
                }
                self.show(state);
            }
            Err(error) => self.failed(cant_be_added(&error)),
        }
    }

    fn ask_to_save(&self, state: &mut State, leaving: Leaving) {
        let Some(view) = state.unsaved() else { return };
        self.send(ToPage::AskToSave { title: format!("Save the changes to {}?", view.title) });
        state.leaving = Some(leaving);
    }

    /// The answer to that question. `close` closes the window, if that was wanted.
    pub fn leave(
        &self,
        save: bool,
        password: Option<String>,
        close: impl FnOnce() + Send + 'static,
    ) {
        let mut state = self.state();
        let Some(leaving) = state.leaving.take() else { return };
        if save {
            state.after = Some((leaving, Box::new(close)));
            return self.start(&mut state, Task::Save, password);
        }
        if let Screen::Open(view) = &mut state.view {
            view.unsaved = Unsaved::default();
            view.changed();
        }
        let close = self.go_away(&mut state, leaving, Box::new(close));
        drop(state);
        if let Some(close) = close {
            close();
        }
    }

    /// Returns what closes the window, if that is to be done.
    fn go_away(&self, state: &mut State, leaving: Leaving, close: Then) -> Option<Then> {
        match leaving {
            Leaving::Close => return Some(close),
            Leaving::Home => {
                state.view = Screen::Start;
                self.show(state);
            }
            Leaving::Open(paths) => {
                self.look(state, title(&paths), None, |stop| describe(paths, stop));
            }
        }
        None
    }

    /// Where the result goes now, for the dialog that changes it.
    pub fn dest(&self) -> Option<Dest> {
        match &self.state().view {
            Screen::Start | Screen::Locked(_) | Screen::Checksum(_) => None,
            Screen::Pack(view) => Some(Dest::Archive(view.dest.clone())),
            Screen::Open(view) if view.archive.rest().is_some() => None,
            Screen::Open(view) => Some(Dest::Folder(view.dest.clone())),
        }
    }

    /// `path` is an archive's new name, or the folder to extract into.
    pub fn set_dest(&self, path: PathBuf) {
        let mut state = self.state();
        match &mut state.view {
            Screen::Start | Screen::Locked(_) | Screen::Checksum(_) => return,
            Screen::Pack(view) => view.dest = view.options.use_name(path),
            Screen::Open(view) if view.archive.rest().is_some() => return,
            Screen::Open(view) => {
                (view.dest, view.here) = (own_folder(path, &view.title), false);
            }
        }
        if !self.0.runner.busy() {
            self.show(&state);
        }
    }

    /// Uses these options for what is going to be packed, unless something is wrong with them.
    pub fn use_options(&self, choices: Choices) -> Problems {
        let mut state = self.state();
        if self.0.runner.busy() {
            return Problems::default();
        }
        let Screen::Pack(view) = &mut state.view else { return Problems::default() };
        match Options::try_from(choices) {
            Err(problems) => problems,
            Ok(options) => {
                view.dest = options.rename(&view.options, &view.dest, &view.paths);
                view.options = options;
                self.show(&state);
                Problems::default()
            }
        }
    }

    /// Packs or extracts what is shown. If it is locked, the password is tried first.
    pub fn go(&self, packing: Packing, password: Option<String>) {
        let mut state = self.state();
        (state.packing, state.after) = (packing, None);
        let task = match state.unsaved() {
            Some(_) => Task::Save,
            None => state.then.clone().unwrap_or_default(),
        };
        self.start(&mut state, task, password);
    }

    /// Looks for damage in the open archive.
    pub fn test(&self, password: Option<String>) {
        self.start(&mut self.state(), Task::Test, password);
    }

    /// Shows a file of the open archive in the app it belongs to.
    pub fn view(&self, name: String, password: Option<String>) {
        self.start(&mut self.state(), Task::View(name), password);
    }

    fn start(&self, state: &mut State, task: Task, password: Option<String>) {
        if self.0.runner.busy() || state.reading.is_some() {
            return;
        }
        match password.filter(|password| !password.is_empty()) {
            _ if state.lock() == Lock::None => {
                (state.task, state.then) = (task, None);
                self.work(state, None);
            }
            Some(password) => self.unlock(state, password, task),
            None => self.show(state),
        }
    }

    pub fn answer(&self, choice: Choice) {
        let mut state = self.state();
        if let Some((to_add, left_out)) = state.adding.take() {
            state.asking = false;
            let if_taken = match choice {
                Choice::KeepMine => IfTaken::Skip,
                Choice::KeepBoth => IfTaken::Rename,
                Choice::Replace => IfTaken::Replace,
            };
            self.place(&mut state, to_add, left_out, if_taken);
        } else if mem::take(&mut state.asking) {
            self.work(&mut state, Some(choice));
        }
    }

    /// Extracts and deletes the archive on the way, as it was offered.
    pub fn tight(&self) {
        let mut state = self.state();
        if state.asking
            && let Some(dest) = state.tight.take()
        {
            (state.asking, state.task) = (false, Task::Drain(dest));
            self.work(&mut state, None);
        }
    }

    /// `choice` is the answer if files exist already.
    fn work(&self, state: &mut State, choice: Option<Choice>) {
        if self.0.runner.busy() || state.reading.is_some() {
            return;
        }
        (state.tight, state.deleting) = (None, false);
        if let (Task::Extract, None, Screen::Open(view)) =
            (&state.task, &state.several, &state.view)
            && let Some(rest) = view.archive.rest()
        {
            (state.task, state.deleting) = (Task::Drain(rest.dest.clone()), true);
        }
        let (mut quick, mut note, mut stop) = (false, "", "Cancel");
        let (job, title, packing) = match &mut state.view {
            Screen::Start | Screen::Locked(_) | Screen::Checksum(_) => return,
            Screen::Pack(view) => {
                if choice == Some(Choice::KeepBoth) {
                    view.dest = another_name(&view.dest);
                }
                let job = Job::Pack {
                    paths: view.paths.clone(),
                    mode: state.packing.into(),
                    options: view.options.clone(),
                    dest: view.dest.clone(),
                    overwrite: choice == Some(Choice::Replace),
                };
                if view.options.recycle {
                    note = "If everything is fine, the originals go to the recycle bin.";
                }
                (job, format!("Packing {}", view.title), true)
            }
            Screen::Open(view) => {
                let archive = view.archive.clone();
                let at = state.several.as_ref().map(|several| format!(", {}", several.at()));
                let title = format!("{}{}", view.title, at.unwrap_or_default());
                let picks = view.picks.clone();
                let extract = Job::Extract {
                    archive: archive.clone(),
                    picks,
                    dest: view.dest.clone(),
                    own_folder: !view.here,
                    existing: match choice {
                        Some(Choice::KeepMine) => Existing::Skip,
                        Some(Choice::Replace) => Existing::Overwrite,
                        _ => Existing::Stop,
                    },
                };
                match &state.task {
                    Task::Checksum => return,
                    Task::Extract => (extract, format!("Extracting {title}"), false),
                    Task::Drain(dest) => {
                        stop = "Stop";
                        let job = Job::Drain { archive, dest: dest.clone() };
                        if state.deleting {
                            note = DELETED;
                            (job, format!("Extracting {title}"), false)
                        } else {
                            note = "Nothing is deleted before everything in it has been checked.";
                            (job, format!("Checking {title}"), false)
                        }
                    }
                    Task::Test => (Job::Test { archive }, format!("Testing {title}"), false),
                    Task::Save => {
                        // Small archives take only a moment.
                        quick = true;
                        let changes = view.unsaved.to_save(archive.entries());
                        let mode = state.packing.into();
                        (Job::Change { archive, changes, mode }, format!("Saving {title}"), false)
                    }
                    Task::View(_) if archive.rest().is_some() => {
                        return self.failed(Message {
                            title: "Continue extracting first to open it".to_owned(),
                            detail: "Its data may be gone from the archive already.".to_owned(),
                        });
                    }
                    Task::View(path) => {
                        let path = match view.unsaved.content(archive.entries(), path) {
                            Some(Content::Archive(path)) => path,
                            Some(Content::Disk(_)) | None => {
                                return self.failed(Message {
                                    title: "Save the changes first to open it".to_owned(),
                                    detail: String::new(),
                                });
                            }
                        };
                        let name = path.rsplit('/').next().unwrap_or(&path);
                        if !is_harmless(name) {
                            return self.failed(Message {
                                title: "Extract it first to open it".to_owned(),
                                detail: format!(
                                    "{name} could start a program. From here, zipit only opens \
                                     pictures, videos, documents and other types that can't."
                                ),
                            });
                        }
                        let place = archive.path();
                        let from = origin(place).or_else(|| Some(place.parent()?.to_path_buf()));
                        let folder = match state.looks.folder(&path, &from.unwrap_or_default()) {
                            Ok(folder) => folder,
                            Err(source) => {
                                let path = std::env::temp_dir();
                                return self.failed(explain(&Error::Io { path, source }));
                            }
                        };
                        quick = true;
                        let title = format!("Opening {name}");
                        (Job::View { archive, name: path.clone(), folder }, title, false)
                    }
                }
            }
        };
        let (note, stop) = (note.to_owned(), stop.to_owned());
        self.send(ToPage::Working { title, packing, quick, note, stop });
        let session = self.clone();
        self.0.runner.start(job, move |event| session.heard(event, packing));
    }

    fn heard(&self, event: Event, packing: bool) {
        if let Event::Progress(at) = event {
            return self.send(progress(&at, packing));
        }
        let mut state = self.state();
        let mut to_show = None;
        match event {
            Event::Progress(_) => {}
            Event::Draining => {
                // The job goes on.
                state.deleting = true;
                let Screen::Open(view) = &state.view else { return };
                return self.send(ToPage::Working {
                    title: format!("Extracting {}", view.title),
                    packing: false,
                    quick: false,
                    note: DELETED.to_owned(),
                    stop: "Stop".to_owned(),
                });
            }
            Event::Tight { .. } if state.closing.is_some() => {}
            Event::Tight { needed, free, .. } if state.several.is_some() => {
                self.failed_one(&mut state, explain(&Error::NotEnoughSpace { needed, free }));
            }
            Event::Tight { needed, free, with_deleting, dest } => {
                (state.asking, state.tight) = (true, Some(dest));
                self.send(tight(needed, free, with_deleting));
            }
            Event::Stopped { archive, mut problem } => {
                match (archive, &mut state.view) {
                    (Ok(archive), Screen::Open(view)) => view.stopped(archive),
                    (Err(message), _) => {
                        state.view = Screen::Start;
                        problem = problem.or(Some(message));
                    }
                    _ => {}
                }
                match problem {
                    _ if state.closing.is_some() => {}
                    Some(problem) => self.failed(problem),
                    None => self.show(&state),
                }
            }
            Event::View(path) => {
                self.show(&state);
                to_show = Some(path);
            }
            Event::Changed(Ok(archive)) => {
                if let Screen::Open(view) = &mut state.view {
                    view.saved(archive);
                }
                match state.after.take() {
                    _ if state.closing.is_some() => {}
                    Some((leaving, close)) => {
                        state.closing = self.go_away(&mut state, leaving, close);
                    }
                    None => self.show(&state),
                }
            }
            Event::Checksums { bytes, mut files } => match &mut files[..] {
                [(name, Err(message))] => {
                    let detail = format!("{name}\n{}", message.detail);
                    self.failed(Message { title: mem::take(&mut message.title), detail });
                }
                _ => {
                    state.view = Screen::Checksum(ChecksumView { bytes, files });
                    self.show(&state);
                }
            },
            Event::Changed(Err(message)) => {
                state.view = Screen::Start;
                self.failed(message);
            }
            Event::Conflict { count: n, examples } => {
                state.asking = true;
                let first = if packing { Choice::KeepBoth } else { Choice::KeepMine };
                let of = match (&state.view, &state.several) {
                    (Screen::Open(view), Some(_)) => format!(" of {}", view.title),
                    _ => String::new(),
                };
                self.send(ToPage::Asking {
                    title: already_exist(n, &of),
                    examples,
                    choices: vec![first, Choice::Replace],
                });
            }
            Event::Finished(summary) => match &mut state.several {
                None => {
                    // After testing, it can still be extracted.
                    if !summary.tested {
                        state.view = Screen::Start;
                    }
                    self.finished(&mut state, summary);
                }
                Some(several) => {
                    several.finished(summary);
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
        match (closing, to_show) {
            (Some(then), _) => then(),
            // Windows may ask with which app, and the window has to work meanwhile.
            (None, Some(path)) => {
                if let Err(problem) = (self.0.show_file)(&path) {
                    self.failed(cant_be_opened(plain(&problem)));
                }
            }
            (None, None) => {}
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
        (state.asking, state.adding) = (false, None);
        if !self.stopped(&mut state) {
            self.show(&state);
        }
    }

    pub fn home(&self) {
        let mut state = self.state();
        if state.unsaved().is_some() && !self.working(&state) {
            return self.ask_to_save(&mut state, Leaving::Home);
        }
        if !self.working(&state) {
            state.stop_reading();
            (state.view, state.asking) = (Screen::Start, false);
            self.show(&state);
        }
    }

    /// The question about the default app is answered.
    pub fn asked(&self) {
        self.state().ask = false;
    }

    /// The result of the last job.
    pub fn result(&self) -> Option<PathBuf> {
        self.state().result.clone()
    }

    /// Whether the window may close now. If not, the page asks.
    pub fn may_close(&self) -> bool {
        let mut state = self.state();
        if !self.working(&state) {
            let may_close = state.unsaved().is_none();
            self.ask_to_save(&mut state, Leaving::Close);
            return may_close;
        }
        let what = match (&state.view, &state.task) {
            // Nothing is lost.
            (_, Task::Checksum) => return true,
            (Screen::Pack(_), _) => "packing",
            (_, Task::Extract | Task::Drain(_)) => "extracting",
            (_, Task::Test) => "testing",
            (_, Task::Save) => "saving",
            (_, Task::View(_)) => "opening",
        };
        let detail = match state.task {
            Task::Drain(_) if state.deleting => {
                "You can continue later. Keep the archive and the folder that ends in .zipit-part."
            }
            Task::Drain(_) => "Nothing of the archive is deleted yet.",
            _ => "What is unfinished will be deleted.",
        };
        let title = format!("Stop {what}?");
        self.send(ToPage::AskToStop { title, detail: detail.to_owned() });
        false
    }

    /// Deletes the files that were only looked at.
    pub fn clean_up(&self) {
        self.state().looks.clean();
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

const DELETED: &str = "The archive is deleted as it goes.";

fn tight(needed: u64, free: u64, with_deleting: u64) -> ToPage {
    let [needed, free, less] = [needed, free, with_deleting].map(size);
    ToPage::Tight {
        title: "There isn't enough space".to_owned(),
        detail: format!(
            "{needed} needed, {free} free. zipit can delete the archive bit by bit while it \
             extracts. Then {less} is enough."
        ),
        warning: "At the end the archive is gone, and not in the recycle bin. If you stop \
                  halfway, you can continue later."
            .to_owned(),
    }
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

fn already_exist(files: u64, of: &str) -> String {
    let exist = if files == 1 { "exists" } else { "exist" };
    format!("{}{of} already {exist}", count(files, "file"))
}

fn cant_be_added(error: &Error) -> Message {
    let title = "This can't be added".to_owned();
    match error {
        Error::BadName(_) => Message { title, detail: refused(error) },
        Error::OutputIsInput(_) => {
            Message { title, detail: "An archive can't be put into itself.".to_owned() }
        }
        error => {
            let Message { title: why, detail } = explain(error);
            Message { title, detail: format!("{why}\n{detail}") }
        }
    }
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
            _ if at.checked.is_some() => {
                format!("Checking the archive, {}%", at.checked.unwrap_or_default())
            }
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

/// "1 archive and 2 files"
fn archives_and_files(archives: usize, files: usize) -> String {
    let numbers = [(archives as u64, "archive"), (files as u64, "file")];
    let numbers = numbers.into_iter().filter(|(n, _)| *n > 0).map(|(n, what)| count(n, what));
    numbers.collect::<Vec<_>>().join(" and ")
}

/// Puts everything with a reason in one list.
fn reasons(
    mut archives: Vec<(String, String)>,
    files: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let all = archives.len() + files.len();
    archives.extend(files);
    if all > MOST_LEFT_OUT {
        archives.truncate(MOST_LEFT_OUT);
        let more = count((all - MOST_LEFT_OUT) as u64, "more item");
        archives.push((format!("and {more}"), String::new()));
    }
    archives
}

fn tested(summary: Summary) -> ToPage {
    let Summary { archives, files, bytes, unchecked, skipped, failed, .. } = summary;
    let problems = failed.len() + skipped.len();
    let what = match archives {
        1 => "Everything in this archive".to_owned(),
        n => format!("Everything in these {}", count(n, "archive")),
    };
    let title = match problems {
        0 if unchecked => format!("{what} can be read"),
        0 => format!("{what} is fine"),
        1 => format!("{} has a problem", archives_and_files(failed.len(), skipped.len())),
        _ => format!("{} have a problem", archives_and_files(failed.len(), skipped.len())),
    };
    let note = match unchecked {
        true => {
            "Not every kind of damage can be seen, because files of this type don't always \
             have checksums."
        }
        false => "",
    };
    ToPage::Tested {
        title,
        about: format!("{}, {} tested", count(files, "file"), size(bytes)),
        note: note.to_owned(),
        problems: reasons(failed, skipped),
    }
}

fn checksum(ChecksumView { bytes, files }: &ChecksumView) -> ToPage {
    if let [(name, Ok(sums))] = &files[..] {
        let sums = sums.all().map(|(kind, sum)| (kind.to_owned(), sum.to_owned())).to_vec();
        let about = format!("{name}, {}", size(*bytes));
        return ToPage::Checksum { title: "Checksum".to_owned(), about, sums, files: Vec::new() };
    }
    let result = |(name, sums): &(String, Result<Checksums, Message>)| {
        let result = match sums {
            Ok(sums) => sums.sha256.clone(),
            Err(message) => message.title.clone(),
        };
        (name.clone(), result)
    };
    ToPage::Checksum {
        title: "SHA-256 checksums".to_owned(),
        about: format!("{}, {}", count(files.len() as u64, "file"), size(*bytes)),
        sums: Vec::new(),
        files: files.iter().map(result).collect(),
    }
}

/// More would only slow the page down.
const MOST_LEFT_OUT: usize = 500;

fn done(summary: Summary) -> ToPage {
    let Summary { path, archives, files, bytes, packed, kept, unchecked, .. } = summary;
    let (skipped, failed) = (summary.skipped, summary.failed);
    let was = |n| if n == 1 { "was" } else { "were" };
    let left_out = (failed.len() + skipped.len()) as u64;
    let mut lines = Vec::new();
    if left_out > 0 {
        let what = archives_and_files(failed.len(), skipped.len());
        lines.push(format!("Finished, but {what} {} left out", was(left_out)));
    } else if packed.is_some() {
        lines.push("Checked: every file can be restored exactly.".to_owned());
    } else if unchecked {
        // Nobody could tell.
    } else if files > 0 {
        lines.push("Checked: every extracted file is exactly as it was packed.".to_owned());
    }
    if summary.deleted {
        lines.push("The archive is deleted.".to_owned());
    }
    if let Some(old) = summary.not_replaced {
        let name = |path: &Path| path.file_name().unwrap_or_default().display().to_string();
        let (old, new) = (name(&old), name(&path));
        lines.push(format!("So {old} was not replaced. The new archive is called {new}."));
    }
    if let Some(archive) = summary.beside {
        // With the number of the first part, if there are several.
        let what = match summary.parts {
            1 => archive.file_name().unwrap_or_default().display().to_string(),
            parts => format!(
                "the {} of {}",
                count(parts as u64, "part"),
                archive.file_stem().unwrap_or_default().display()
            ),
        };
        lines.push(format!("It needs {what}. Keep them in the same folder."));
    } else if summary.parts > 1 {
        let parts = count(summary.parts as u64, "part");
        lines.push(format!("In {parts}. All of them are needed to open it."));
    }
    match summary.originals {
        Originals::Kept => {}
        Originals::Moved => lines.push("The originals are in the recycle bin.".to_owned()),
        Originals::KeptBecause(why) => {
            let why = plain(&why);
            lines.push(format!("The originals stay where they are, because {why}."));
        }
        Originals::PartlyMoved { left, reason } => {
            let left = match &left[..] {
                [path] => path.file_name().unwrap_or_default().display().to_string(),
                _ => count(left.len() as u64, "original"),
            };
            let why = plain(&reason);
            lines.push(format!(
                "Only a part of the originals is in the recycle bin, because {why}. Not \
                 completely moved: {left}."
            ));
        }
    }
    if kept > 0 {
        let they = if kept == 1 { "it" } else { "they" };
        lines.push(format!("{} stayed as {they} {}.", count(kept, "file"), was(kept)));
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
    ToPage::Done { big, about, percent, lines, left_out: reasons(failed, skipped) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use zipit_core::{Archive, PackOptions, pack};
    use zipit_testkit::{hex_noise, noise};

    use crate::picks::Picked;
    use crate::view::State;

    /// The page must never hear them.
    const PASSWORDS: [&str; 2] = ["correct horse", "another one"];

    /// A session, and what its page is told.
    struct Page {
        session: Session,
        told: Receiver<ToPage>,
        /// What was opened in other apps.
        shown: Receiver<PathBuf>,
        dir: tempfile::TempDir,
        looks: tempfile::TempDir,
    }

    impl Page {
        fn new() -> Self {
            Self::with(Pretend::default())
        }

        fn with(pretend: Pretend) -> Self {
            let (tx, told) = channel();
            let (show, shown) = channel();
            let looks = tempfile::tempdir().unwrap();
            // The page of a finished test is gone.
            let send = move |message| drop(tx.send(message));
            let show = move |path: &Path| {
                drop(show.send(path.to_path_buf()));
                let is_known = path.extension().is_some_and(|ending| ending != "psd");
                is_known.then_some(()).ok_or("no app (os error 1155)".to_owned())
            };
            let session = Session::new(send, show, Looks::new(looks.path().into()), false, pretend);
            Self { session, told, shown, dir: tempfile::tempdir().unwrap(), looks }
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
                    message => {
                        let text = format!("{message:?}");
                        assert!(
                            !PASSWORDS.iter().any(|password| text.contains(password)),
                            "{text}"
                        );
                        return message;
                    }
                }
            }
        }

        fn open(&self, paths: &[&str]) -> ToPage {
            self.session.open(paths.iter().map(|name| self.path(name)).collect());
            assert!(matches!(self.next(), ToPage::Reading { .. }));
            self.next()
        }

        /// A copy of an archive made by another program.
        fn sample(&self, from: &str, name: &str) -> PathBuf {
            let samples =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../zipit-core/tests/fixtures");
            fs::copy(samples.join(from), self.path(name)).unwrap();
            self.path(name)
        }

        /// What is shown after a password was entered.
        fn unlock(&self, password: &str) -> ToPage {
            self.session.go(Packing::Balanced, Some(password.to_owned()));
            assert!(matches!(self.next(), ToPage::Reading { .. }));
            self.next()
        }

        /// Starts, and returns what is shown after the working screen.
        fn go(&self, packing: Packing) -> ToPage {
            self.session.go(packing, None);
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
            self.session.go(Packing::Max, None);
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
        let ToPage::Pack { title, about, note, dest, kind, chosen, fresh } =
            page.open(&["My Game"])
        else {
            panic!()
        };
        assert_eq!((&*title, &*about, &*note), ("My Game", "3.9 KB in 2 files", ""));
        assert_eq!((kind, &*chosen, fresh), (Type::Zipit, "", true));
        assert_eq!(Path::new(&dest), page.path("My Game.zipit"));
        page.session.go(Packing::Balanced, None);
        let working = ToPage::Working {
            title: "Packing My Game".into(),
            packing: true,
            quick: false,
            note: String::new(),
            stop: "Cancel".into(),
        };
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
        assert_eq!(page.next(), ToPage::Start { ask: false });
    }

    #[test]
    fn an_archive_is_listed_and_extracted() {
        let page = Page::new();
        page.write("src/a.txt", &[b'a'; 3000]);
        page.write("src/sub/b.txt", b"b");
        page.archive("src", "x.zipit");
        let ToPage::Open { title, about, dest, lock, wrong, action, fresh, can_change, .. } =
            page.open(&["x.zipit"])
        else {
            panic!()
        };
        assert_eq!((&*action, lock, wrong, fresh), ("Extract all", Lock::None, false, true));
        assert_eq!(can_change, None);
        assert_eq!((&*title, &*about), ("x.zipit", "2 files, 2.9 KB when extracted"));
        assert_eq!(Path::new(&dest), page.path("x"));
        let names = |rows: Vec<Row>| rows.into_iter().map(|row| row.name).collect::<Vec<_>>();
        assert_eq!(names(page.session.rows("", 0)), ["sub", "a.txt"]);
        assert_eq!(names(page.session.rows("sub", 0)), ["b.txt"]);
        page.session.go(Packing::Balanced, None);
        let working = ToPage::Working {
            title: "Extracting x.zipit".into(),
            packing: false,
            quick: false,
            note: String::new(),
            stop: "Cancel".into(),
        };
        assert_eq!(page.next(), working);
        let ToPage::Done { big, about, percent, lines, .. } = page.next() else { panic!() };
        assert_eq!((&*big, &*about, percent), ("2.9 KB", "2 files extracted", None));
        assert_eq!(lines, ["Checked: every extracted file is exactly as it was packed."]);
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
        assert_eq!(page.next(), ToPage::Start { ask: false });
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
                assert_eq!(
                    page.next(),
                    ToPage::Working {
                        title,
                        packing: false,
                        quick: false,
                        note: String::new(),
                        stop: "Cancel".into()
                    }
                );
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
        assert_eq!(page.next(), ToPage::Start { ask: false });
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
        assert_eq!(page.next(), ToPage::Start { ask: false });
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
        assert_eq!(
            page.next(),
            ToPage::AskToStop {
                title: "Stop extracting?".into(),
                detail: "What is unfinished will be deleted.".into()
            }
        );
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
        assert_eq!(page.next(), ToPage::Start { ask: false });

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
                assert_eq!(page.next(), ToPage::Start { ask: false });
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
        assert_eq!(page.next(), ToPage::Start { ask: false });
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
        page.session.go(Packing::Fast, None);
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
        assert_eq!(
            page.next(),
            ToPage::AskToStop {
                title: "Stop packing?".into(),
                detail: "What is unfinished will be deleted.".into()
            }
        );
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
        assert_eq!(page.next(), ToPage::Start { ask: false });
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
            checked: None,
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
        let checking = Position { checked: Some(45), ..finishing };
        let ToPage::Progress { left, read, .. } = progress(&checking, true) else { panic!() };
        assert_eq!((&*left, read), ("Checking the archive, 45%", 100.0));
    }

    /// Options for one archive never reach the next one.
    #[test]
    fn options_belong_to_what_is_packed() {
        let page = Page::new();
        page.write("src/a", &noise("options", 5000));
        page.write("b", b"b");
        let choices = |again: &str| Choices {
            kind: Type::SevenZip,
            password: "correct horse".into(),
            again: Some(again.into()),
            split: Some("2 KB".into()),
            recycle: false,
            exe: false,
        };
        // Nothing is packed yet.
        assert_eq!(page.session.use_options(choices("correct horse")), Problems::default());
        page.open(&["src"]);
        let problems = page.session.use_options(choices("another one"));
        assert_eq!(problems.password, "The two passwords are different");
        assert_eq!(page.session.use_options(choices("correct horse")), Problems::default());
        let ToPage::Pack { chosen, dest, kind, fresh, .. } = page.next() else { panic!() };
        assert_eq!(chosen, "With a password, in parts of 2 KB");
        assert_eq!((Path::new(&dest), kind, fresh), (&*page.path("src.7z"), Type::SevenZip, false));
        // They stay after a question.
        page.write("src.7z.001", b"mine");
        assert!(matches!(page.go(Packing::Fast), ToPage::Asking { .. }));
        page.session.back();
        assert!(matches!(page.next(), ToPage::Pack { fresh: false, .. }));
        page.go(Packing::Fast);
        page.session.answer(Choice::KeepBoth);
        let ToPage::Done { lines, .. } = page.after_working() else { panic!() };
        assert_eq!(
            lines,
            [
                "Checked: every file can be restored exactly.",
                "In 3 parts. All of them are needed to open it."
            ]
        );
        assert_eq!(page.session.result(), Some(page.path("src (2).7z.001")));
        assert!(matches!(page.open(&["src (2).7z.001"]), ToPage::Open { lock: Lock::Names, .. }));
        let ToPage::Pack { chosen, kind, .. } = page.open(&["b"]) else { panic!() };
        assert_eq!((&*chosen, kind), ("", Type::Zipit));
        assert!(matches!(page.go(Packing::Fast), ToPage::Done { .. }));
        assert!(!Archive::open(&page.path("b.zipit")).unwrap().locked());
    }

    #[test]
    fn a_locked_archive_shows_its_files_and_asks_for_the_password() {
        let page = Page::new();
        page.sample("zip/nanazip-password-aes.zip", "a.zip");
        let locked = page.open(&["a.zip"]);
        let ToPage::Open { about, lock, wrong, .. } = &locked else { panic!("{locked:?}") };
        assert_eq!(
            (&**about, *lock, *wrong),
            ("5 files, 55.8 KB when extracted", Lock::Files, false)
        );
        assert!(!page.session.rows("", 0).is_empty());
        // Without a password nothing happens.
        for nothing in [None, Some(String::new())] {
            page.session.go(Packing::Balanced, nothing);
            assert!(matches!(page.next(), ToPage::Open { lock: Lock::Files, fresh: false, .. }));
        }
        let ToPage::Open { lock, wrong, .. } = page.unlock("another one") else { panic!() };
        assert_eq!((lock, wrong), (Lock::Files, true));
        assert_eq!(page.names(), ["a.zip"]);
        assert!(matches!(page.unlock("correct horse"), ToPage::Working { .. }));
        assert!(matches!(page.next(), ToPage::Done { .. }));
        zipit_testkit::check_small_tree(&page.path("a"), Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn hidden_names_appear_after_the_password() {
        let page = Page::new();
        page.sample("7z/nanazip-password-hidden.7z", "a.7z");
        let hidden = page.open(&["a.7z"]);
        let ToPage::Open { title, about, lock, wrong, .. } = hidden else { panic!("{hidden:?}") };
        assert_eq!((&*title, &*about), ("a.7z", "Enter its password to see what is inside."));
        assert_eq!((lock, wrong), (Lock::Names, false));
        assert_eq!((page.session.rows("", 0), page.session.dest()), (vec![], None));
        let ToPage::Open { lock, wrong, .. } = page.unlock("another one") else { panic!() };
        assert_eq!((lock, wrong), (Lock::Names, true));
        let ToPage::Open { about, dest, lock, wrong, .. } = page.unlock("correct horse") else {
            panic!()
        };
        assert_eq!((&*about, lock, wrong), ("5 files, 55.8 KB when extracted", Lock::None, false));
        assert_eq!(Path::new(&dest), page.path("a"));
        assert!(matches!(page.go(Packing::Balanced), ToPage::Done { .. }));
    }

    #[test]
    fn from_the_menu_a_locked_archive_asks_and_then_goes_on() {
        for (from, name, wanted) in [
            ("zip/nanazip-password-aes.zip", "a.zip", Lock::Files),
            ("7z/nanazip-password-hidden.7z", "a.7z", Lock::Names),
        ] {
            for here in [false, true] {
                let page = Page::new();
                let path = vec![page.sample(from, name)];
                page.session.begin(match here {
                    true => Start::ExtractHere(path),
                    false => Start::ExtractToFolder(path),
                });
                page.next();
                let ToPage::Open { lock, .. } = page.next() else { panic!() };
                assert_eq!(lock, wanted);
                assert!(matches!(page.unlock("another one"), ToPage::Open { wrong: true, .. }));
                let working = page.unlock("correct horse");
                assert!(matches!(working, ToPage::Working { .. }), "{working:?}");
                assert!(matches!(page.next(), ToPage::Done { .. }));
                assert!(page.path(if here { "notes.txt" } else { "a/notes.txt" }).is_file());
            }
        }
    }

    #[test]
    fn a_locked_archive_among_several_is_left_out() {
        let page = Page::new();
        let all = [
            page.sample("zip/nanazip-password-aes.zip", "1.zip"),
            page.sample("7z/nanazip-password-hidden.7z", "2.7z"),
            page.sample("zip/nanazip-deflate.zip", "3.zip"),
        ];
        page.session.begin(Start::ExtractToFolder(all.to_vec()));
        for _ in 0..3 {
            assert!(matches!(page.next(), ToPage::Reading { .. }));
        }
        let ToPage::Done { lines, left_out, .. } = page.after_working() else { panic!() };
        assert_eq!(lines, ["Finished, but 2 archives were left out"]);
        let reason = "It needs a password. Open it on its own.".to_owned();
        assert_eq!(left_out, [("1.zip".into(), reason.clone()), ("2.7z".into(), reason)]);
        assert!(page.path("3/notes.txt").is_file());
    }

    #[test]
    fn entering_the_password_can_be_cancelled() {
        let page = Page::new();
        page.sample("7z/nanazip-password-hidden.7z", "a.7z");
        page.open(&["a.7z"]);
        page.session.go(Packing::Balanced, Some("correct horse".into()));
        page.session.back();
        assert!(matches!(page.next(), ToPage::Reading { .. }));
        assert!(matches!(page.next(), ToPage::Open { lock: Lock::Names, wrong: false, .. }));
        assert!(page.told.recv_timeout(Duration::from_millis(1500)).is_err());
    }

    #[test]
    fn a_folder_with_the_archives_name_is_not_doubled() {
        let page = Page::new();
        page.write("MyGame/data/a", b"1");
        page.write("MyGame/b", b"1");
        let tar = std::process::Command::new(r"C:\Windows\System32\tar.exe")
            .args(["-cf", "MyGame.tar", "MyGame"])
            .current_dir(page.dir.path())
            .status();
        assert!(tar.unwrap().success());
        fs::remove_dir_all(page.path("MyGame")).unwrap();
        page.open(&["MyGame.tar"]);
        let ToPage::Done { lines, .. } = page.go(Packing::Balanced) else { panic!() };
        // Such a file has no checksums.
        assert_eq!(lines, Vec::<String>::new());
        assert_eq!(fs::read(page.path("MyGame/data/a")).unwrap(), b"1");
        assert!(!page.path("MyGame/MyGame").exists());
        assert_eq!(page.session.result(), Some(page.path("MyGame")));
        // What exists is still noticed, and named as before.
        page.open(&["MyGame.tar"]);
        let ToPage::Asking { examples, .. } = page.go(Packing::Balanced) else { panic!() };
        assert_eq!(examples, [r"b", r"data\a"]);
        page.session.back();
        page.next();
        // In a folder that only happens to have this name, it is one of many.
        fs::create_dir(page.path("other")).unwrap();
        fs::create_dir(page.path("other/MyGame")).unwrap();
        fs::copy(page.path("MyGame.tar"), page.path("other/MyGame/x.tar")).unwrap();
        page.session.begin(Start::ExtractHere(vec![page.path("other/MyGame/x.tar")]));
        page.next();
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert!(page.path("other/MyGame/MyGame/b").is_file());
    }

    #[test]
    fn only_what_is_picked_is_extracted() {
        let page = Page::new();
        for name in ["data/1", "data/2", "data/deep/3", "data/deep/4", "other/5", "6"] {
            page.write(&format!("src/{name}"), b"1");
        }
        page.archive("src", "x.zipit");
        page.open(&["x.zipit"]);
        assert_eq!(page.session.pick("data", true).action, "Extract 4 files");
        assert_eq!(page.session.pick("data/deep/3", false).action, "Extract 3 files");
        assert_eq!(page.session.pick("6", true).action, "Extract 4 files");
        let picked = |folder| {
            let rows = page.session.rows(folder, 0).into_iter();
            rows.map(|row| (row.name, row.picked)).collect::<Vec<_>>()
        };
        let some = |list: &[(&str, Picked)]| {
            list.iter().map(|(name, picked)| (name.to_string(), *picked)).collect::<Vec<_>>()
        };
        assert_eq!(
            picked(""),
            some(&[("data", Picked::Some), ("other", Picked::None), ("6", Picked::All)])
        );
        assert_eq!(
            picked("data"),
            some(&[("deep", Picked::Some), ("1", Picked::All), ("2", Picked::All)])
        );
        assert_eq!(picked("data/deep"), some(&[("3", Picked::None), ("4", Picked::All)]));
        // It is still picked after a question.
        page.write("x/6", b"mine");
        assert!(matches!(page.go(Packing::Balanced), ToPage::Asking { .. }));
        page.session.back();
        let ToPage::Open { action, fresh, .. } = page.next() else { panic!() };
        assert_eq!((&*action, fresh), ("Extract 4 files", false));
        page.go(Packing::Balanced);
        page.session.answer(Choice::Replace);
        let ToPage::Done { about, .. } = page.after_working() else { panic!() };
        assert_eq!(about, "4 files extracted");
        for (name, wanted) in [("data/1", true), ("data/deep/3", false), ("data/deep/4", true)] {
            assert_eq!(page.path("x").join(name).exists(), wanted, "{name}");
        }
        assert!(!page.path("x/other").exists());
        // The next archive starts without.
        let ToPage::Open { action, .. } = page.open(&["x.zipit"]) else { panic!() };
        assert_eq!(action, "Extract all");
        assert_eq!(page.session.pick("", true).action, "Extract all");
        assert!(picked("").iter().all(|(_, picked)| *picked == Picked::All));
        assert_eq!(page.session.pick("other", false).action, "Extract 5 files");
        assert_eq!(page.session.pick("", false).action, "Extract all");
        assert!(picked("").iter().all(|(_, picked)| *picked == Picked::None));
        // A folder whose files were picked one by one is picked too.
        page.session.pick("data/deep/3", true);
        page.session.pick("data/deep/4", true);
        assert_eq!(picked("data")[0], ("deep".into(), Picked::All));
    }

    #[test]
    fn a_file_can_be_looked_at() {
        let page = Page::new();
        page.write("src/data/deep/ü.txt", b"look");
        page.write("src/setup.exe", b"MZ");
        page.write("src/x.psd", b"1");
        page.archive("src", "x.zipit");
        let mark = "[ZoneTransfer]\r\nZoneId=3\r\n";
        fs::write(page.path("x.zipit:Zone.Identifier"), mark).unwrap();
        page.open(&["x.zipit"]);
        page.session.view("data/deep/ü.txt".into(), None);
        let working = ToPage::Working {
            title: "Opening ü.txt".into(),
            packing: false,
            quick: true,
            note: String::new(),
            stop: "Cancel".into(),
        };
        assert_eq!(page.next(), working);
        assert!(matches!(page.next(), ToPage::Open { fresh: false, .. }));
        let shown = page.shown.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(shown.starts_with(page.looks.path()) && shown.ends_with("ü.txt"), "{shown:?}");
        assert!(!shown.display().to_string().contains("deep"), "{shown:?}");
        assert_eq!(fs::read(&shown).unwrap(), b"look");
        assert!(fs::metadata(&shown).unwrap().permissions().readonly());
        let zone = shown.with_file_name("ü.txt:Zone.Identifier");
        assert_eq!(fs::read_to_string(zone).unwrap(), mark);
        assert!(!page.path("x").exists());
        // Programs aren't started.
        page.session.view("setup.exe".into(), None);
        let ToPage::Failed { title, detail } = page.next() else { panic!() };
        assert_eq!(title, "Extract it first to open it");
        assert!(detail.starts_with("setup.exe could start a program."), "{detail}");
        assert!(page.shown.try_recv().is_err());
        page.session.back();
        assert!(matches!(page.next(), ToPage::Open { fresh: false, .. }));
        // Nothing on this PC can open this one.
        page.session.view("x.psd".into(), None);
        page.next();
        page.next();
        let ToPage::Failed { title, detail } = page.next() else { panic!() };
        assert_eq!((&*title, &*detail), ("This file can't be opened", "no app"));
        page.session.back();
        page.next();
        assert!(matches!(page.go(Packing::Balanced), ToPage::Done { .. }));
        zipit_testkit::clear_readonly(page.looks.path());
    }

    #[test]
    fn only_harmless_types_are_opened_from_an_archive() {
        let page = Page::new();
        let refused =
            ["build.sh", "tool.application", "x.pyz", "x.PY", "x.docm", "x.blend", ".bat"];
        let opened = ["LICENSE", "a.TXT", "b.jpg", "c.zip"];
        for name in refused.iter().chain(&opened) {
            page.write(&format!("src/{name}"), b"1");
        }
        page.archive("src", "x.zipit");
        page.open(&["x.zipit"]);
        for name in refused {
            page.session.view(name.into(), None);
            let ToPage::Failed { title, detail } = page.next() else { panic!("{name}") };
            assert_eq!(title, "Extract it first to open it");
            assert!(detail.starts_with(name), "{detail}");
            assert!(page.shown.try_recv().is_err(), "{name}");
            page.session.back();
            page.next();
        }
        for name in opened {
            page.session.view(name.into(), None);
            page.next();
            page.next();
            assert!(page.shown.recv_timeout(Duration::from_secs(5)).unwrap().ends_with(name));
        }
        zipit_testkit::clear_readonly(page.looks.path());
    }

    /// Its copy lies in a folder that nobody would find again.
    #[test]
    fn an_archive_in_an_archive_is_extracted_beside_the_outer_one() {
        let page = Page::new();
        page.write("deepest/a.txt", b"1");
        page.archive("deepest", "deepest.zipit");
        fs::create_dir(page.path("inner")).unwrap();
        fs::rename(page.path("deepest.zipit"), page.path("inner/deepest.zipit")).unwrap();
        page.archive("inner", "inner.zipit");
        fs::create_dir(page.path("outer")).unwrap();
        fs::rename(page.path("inner.zipit"), page.path("outer/inner.zipit")).unwrap();
        page.archive("outer", "outer.zipit");
        page.open(&["outer.zipit"]);
        for name in ["inner.zipit", "deepest.zipit"] {
            page.session.view(name.into(), None);
            page.next();
            page.next();
            let shown = page.shown.recv_timeout(Duration::from_secs(5)).unwrap();
            page.session.open(vec![shown]);
            assert!(matches!(page.next(), ToPage::Reading { .. }));
            let ToPage::Open { dest, .. } = page.next() else { panic!() };
            assert_eq!(Path::new(&dest), page.path(name.strip_suffix(".zipit").unwrap()));
        }
        zipit_testkit::clear_readonly(page.looks.path());
    }

    #[test]
    fn looking_at_a_locked_or_damaged_file() {
        let page = Page::new();
        page.sample("zip/nanazip-password-aes.zip", "a.zip");
        page.open(&["a.zip"]);
        page.session.view("notes.txt".into(), None);
        assert!(matches!(page.next(), ToPage::Open { lock: Lock::Files, .. }));
        page.session.view("notes.txt".into(), Some("correct horse".into()));
        page.next();
        assert!(matches!(page.next(), ToPage::Working { .. }));
        let ToPage::Open { lock, .. } = page.next() else { panic!() };
        assert_eq!(lock, Lock::None);
        assert!(page.shown.recv_timeout(Duration::from_secs(5)).is_ok());
        page.write("src/a", &noise("a", 3000));
        page.archive("src", "x.zipit");
        let mut data = fs::read(page.path("x.zipit")).unwrap();
        data[1000] ^= 1;
        page.write("x.zipit", &data);
        page.open(&["x.zipit"]);
        page.session.view("a".into(), None);
        page.next();
        let ToPage::Failed { title, detail } = page.next() else { panic!() };
        assert_eq!(title, "This file can't be opened");
        assert!(detail.contains("damaged"), "{detail}");
        assert!(page.shown.try_recv().is_err());
        zipit_testkit::clear_readonly(page.looks.path());
    }

    fn all_fine(page: &Page, name: &str) -> ToPage {
        page.session.test(None);
        let title = format!("Testing {name}");
        assert_eq!(
            page.next(),
            ToPage::Working {
                title,
                packing: false,
                quick: false,
                note: String::new(),
                stop: "Cancel".into()
            }
        );
        page.next()
    }

    #[test]
    fn an_archive_is_tested_without_writing_anything() {
        let page = Page::new();
        page.write("src/a", &noise("a", 3000));
        page.write("src/b", b"1");
        page.archive("src", "x.zipit");
        page.open(&["x.zipit"]);
        let before = page.names();
        let fine = ToPage::Tested {
            title: "Everything in this archive is fine".into(),
            about: "2 files, 2.9 KB tested".into(),
            note: String::new(),
            problems: vec![],
        };
        assert_eq!(all_fine(&page, "x.zipit"), fine);
        assert_eq!(page.names(), before);
        page.session.back();
        assert!(matches!(page.next(), ToPage::Open { .. }));
        assert!(matches!(page.go(Packing::Balanced), ToPage::Done { .. }));
        let mut data = fs::read(page.path("x.zipit")).unwrap();
        data[1000] ^= 1;
        page.write("x.zipit", &data);
        page.open(&["x.zipit"]);
        let ToPage::Tested { title, problems, .. } = all_fine(&page, "x.zipit") else { panic!() };
        assert!(title.ends_with(" a problem"), "{title}");
        assert!(problems.iter().any(|(name, reason)| name == "a" && reason.contains("damaged")));
        // Without checksums, nobody can promise that.
        page.sample("tar/windows.tar", "a.tar");
        page.open(&["a.tar"]);
        let ToPage::Tested { title, note, .. } = all_fine(&page, "a.tar") else { panic!() };
        assert_eq!(title, "Everything in this archive can be read");
        assert!(note.starts_with("Not every kind of damage can be seen"), "{note}");
    }

    #[test]
    fn testing_from_the_menu() {
        let page = Page::new();
        let good = page.sample("zip/nanazip-deflate.zip", "1.zip");
        let locked = page.sample("zip/nanazip-password-aes.zip", "2.zip");
        page.session.begin(Start::Test(vec![good.clone()]));
        page.next();
        assert!(matches!(page.after_working(), ToPage::Tested { .. }));
        // It asks for the password, and then does what it was started for.
        page.session.begin(Start::Test(vec![locked.clone()]));
        page.next();
        let ToPage::Open { action, lock, .. } = page.next() else { panic!() };
        assert_eq!((&*action, lock), ("Test", Lock::Files));
        assert!(matches!(page.unlock("correct horse"), ToPage::Working { .. }));
        let ToPage::Tested { title, .. } = page.next() else { panic!() };
        assert_eq!(title, "Everything in this archive is fine");
        page.session.back();
        let ToPage::Open { action, .. } = page.next() else { panic!() };
        assert_eq!(action, "Extract all");
        // Several at once.
        let bad = page.write("3.zip", b"nothing");
        let begin = |paths: &[&PathBuf]| {
            page.session.begin(Start::Test(paths.iter().map(|path| path.to_path_buf()).collect()));
            loop {
                if let message @ (ToPage::Tested { .. } | ToPage::Failed { .. }) = page.next() {
                    return message;
                }
            }
        };
        let ToPage::Tested { title, about, problems, .. } = begin(&[&good, &good]) else {
            panic!()
        };
        assert_eq!(title, "Everything in these 2 archives is fine");
        assert_eq!((&*about, problems.len()), ("10 files, 111.5 KB tested", 0));
        let ToPage::Tested { title, problems, .. } = begin(&[&good, &locked, &bad]) else {
            panic!()
        };
        assert_eq!(title, "2 archives have a problem");
        assert_eq!(problems[0].1, "It needs a password. Open it on its own.");
        assert_eq!(problems[1].0, "3.zip");
        let ToPage::Tested { title, .. } = begin(&[&bad, &bad]) else { panic!() };
        assert_eq!(title, "2 archives have a problem");
        page.session.back();
        assert_eq!(page.next(), ToPage::Start { ask: false });
    }

    #[test]
    fn the_start_screen_asks_until_there_is_an_answer() {
        let (tx, told) = channel();
        let looks = Looks::new(PathBuf::new());
        let session = Session::new(
            move |message| tx.send(message).unwrap(),
            |_| Ok(()),
            looks,
            true,
            Pretend::default(),
        );
        session.begin(Start::Empty);
        assert_eq!(told.recv(), Ok(ToPage::Start { ask: true }));
        session.home();
        assert_eq!(told.recv(), Ok(ToPage::Start { ask: true }));
        session.asked();
        session.home();
        assert_eq!(told.recv(), Ok(ToPage::Start { ask: false }));
    }

    impl Page {
        /// "x.zip" with `notes.txt`, `map.pdf` and a folder, opened.
        fn changeable(&self) {
            self.write("src/notes.txt", b"notes");
            self.write("src/map.pdf", b"map");
            self.write("src/Photos/1.jpg", b"one");
            self.write("src/Photos/2.jpg", b"two");
            let kind = zipit_core::PackKind::Zip;
            let options = PackOptions { kind, ..PackOptions::new(Mode::Fast) };
            pack(&[self.path("src")], &self.path("x.zip"), &options, &()).unwrap();
            assert!(matches!(self.open(&["x.zip"]), ToPage::Open { changes: 0, .. }));
        }

        /// The open archive after a change: how many there are, and what the button does.
        fn changed(&self) -> (u64, String) {
            match self.next() {
                ToPage::Open { changes, action, .. } => (changes, action),
                other => panic!("{other:?}"),
            }
        }

        /// What is shown in this folder, with marks for what will happen to it.
        fn list(&self, folder: &str) -> String {
            let text = |row: Row| match row.state {
                State::Same => row.name,
                State::Deleted => format!("-{}", row.name),
                State::Added => format!("+{}", row.name),
                State::Renamed { was } => format!("{was}>{}", row.name),
            };
            self.session.rows(folder, 0).into_iter().map(text).collect::<Vec<_>>().join(" ")
        }

        fn drop_on(&self, names: &[&str]) -> ToPage {
            self.session.dropped(names.iter().map(|name| self.path(name)).collect());
            assert!(matches!(self.next(), ToPage::Reading { .. }));
            self.next()
        }

        /// What is in the archive on the disk.
        fn saved(&self) -> String {
            let archive = Archive::open(&self.path("x.zip")).unwrap();
            let mut names: Vec<_> = archive.entries().iter().map(|e| &*e.path).collect();
            names.sort_unstable();
            names.join(" ")
        }
    }

    const SAVED: &str = "Photos Photos/1.jpg Photos/2.jpg map.pdf notes.txt";

    #[test]
    fn changes_are_collected_and_saved_together() {
        let page = Page::new();
        page.changeable();
        let save = |changes| (changes, "Save changes".to_owned());
        assert_eq!(page.list(""), "Photos map.pdf notes.txt");
        assert_eq!(page.session.delete(Some("map.pdf")), "");
        assert_eq!(page.changed(), save(1));
        assert_eq!(page.session.rename("Photos", "Alps"), "");
        assert_eq!(page.changed(), save(2));
        assert_eq!(page.list(""), "Photos>Alps -map.pdf notes.txt");
        assert_eq!(page.session.undo(None), "");
        assert_eq!(page.changed(), save(1));
        assert_eq!(page.session.undo(Some("map.pdf")), "");
        assert_eq!(page.changed(), (0, "Extract all".into()));
        // Nothing of it is written before that is asked for.
        assert_eq!(page.saved(), SAVED);
        page.session.rename("Photos", "Alps");
        page.next();
        assert_eq!(page.list("Alps"), "1.jpg 2.jpg");
        page.session.delete(Some("Alps/2.jpg"));
        page.next();
        page.write("new.txt", b"new");
        let ToPage::Open { about, folder, .. } = page.drop_on(&["new.txt"]) else { panic!() };
        assert_eq!((&*about, &*folder), ("3 changes, not saved yet", "Alps"));
        assert_eq!(page.list("Alps"), "1.jpg -2.jpg +new.txt");
        let done = page.go(Packing::Balanced);
        // The same folder is still shown, and it can go on.
        let ToPage::Open { about, folder, changes: 0, action, fresh: false, .. } = done else {
            panic!("{done:?}")
        };
        assert_eq!((&*folder, &*action), ("Alps", "Extract all"));
        assert_eq!(about, "Saved. 4 files, 14 B when extracted");
        assert_eq!(page.list("Alps"), "1.jpg new.txt");
        assert_eq!(page.saved(), "Alps Alps/1.jpg Alps/new.txt map.pdf notes.txt");
        page.session.delete(Some("Alps/new.txt"));
        assert_eq!(page.changed(), save(1));
        assert!(matches!(page.go(Packing::Balanced), ToPage::Open { changes: 0, .. }));
        assert_eq!(page.saved(), "Alps Alps/1.jpg map.pdf notes.txt");
    }

    #[test]
    fn a_deleted_folder_shows_its_content_as_deleted() {
        let page = Page::new();
        page.changeable();
        page.session.delete(Some("Photos"));
        assert_eq!(page.changed().0, 1);
        assert_eq!(
            (&*page.list(""), &*page.list("Photos")),
            ("-Photos map.pdf notes.txt", "-1.jpg -2.jpg")
        );
        page.session.undo(Some("Photos/1.jpg"));
        assert_eq!(page.changed().0, 1);
        assert_eq!(
            (&*page.list(""), &*page.list("Photos")),
            ("Photos map.pdf notes.txt", "1.jpg -2.jpg")
        );
        page.session.discard();
        assert_eq!(page.changed(), (0, "Extract all".into()));
        // Even that can be undone.
        page.session.undo(None);
        assert_eq!(page.changed().0, 1);
    }

    #[test]
    fn what_is_picked_can_be_deleted_or_one_line_renamed() {
        let page = Page::new();
        page.changeable();
        let picked = |path: &str| page.session.pick(path, true).picked;
        assert_eq!(picked("map.pdf"), PickedLines { delete: true, rename: Some("map.pdf".into()) });
        assert_eq!(picked("Photos/1.jpg"), PickedLines { delete: true, rename: None });
        // The line with the focus isn't picked, and stays.
        page.session.delete(Some("notes.txt"));
        let ToPage::Open { changes: 2, picked, .. } = page.next() else { panic!() };
        assert_eq!(picked, PickedLines::default());
        assert_eq!(page.list(""), "Photos -map.pdf notes.txt");
    }

    #[test]
    fn impossible_changes_are_refused_with_a_reason() {
        let page = Page::new();
        page.changeable();
        for (name, why) in [
            ("map.pdf", "There is something called map.pdf already."),
            ("a:b", "Windows doesn't allow this name."),
            ("a/b", "Windows doesn't allow this name."),
        ] {
            assert_eq!(page.session.rename("notes.txt", name), why);
        }
        assert_eq!(page.list(""), "Photos map.pdf notes.txt");
        page.write("Photos", b"a file");
        let ToPage::Failed { title, detail } = page.drop_on(&["Photos"]) else { panic!() };
        assert_eq!(
            (&*title, &*detail),
            ("This can't be added", "There is something called Photos already.")
        );
        page.session.back();
        assert_eq!(page.changed().0, 0);
        page.session.add(vec![page.path("x.zip")]);
        page.next();
        let ToPage::Failed { detail, .. } = page.next() else { panic!() };
        assert_eq!(detail, "An archive can't be put into itself.");
    }

    #[test]
    fn an_added_file_with_a_taken_name_is_asked_about() {
        let page = Page::new();
        page.changeable();
        page.write("new/map.pdf", b"new map");
        page.write("new/more.txt", b"more");
        for (choice, list) in [
            (Choice::KeepMine, "Photos map.pdf +more.txt notes.txt"),
            (Choice::KeepBoth, "Photos +map (2).pdf map.pdf +more.txt notes.txt"),
            (Choice::Replace, "Photos +map.pdf +more.txt notes.txt"),
        ] {
            let ToPage::Asking { title, examples, choices } =
                page.drop_on(&["new/map.pdf", "new/more.txt"])
            else {
                panic!()
            };
            assert_eq!(
                (&*title, &*examples),
                ("1 file already exists", &["map.pdf".to_owned()][..])
            );
            assert_eq!(choices, [Choice::KeepBoth, Choice::KeepMine, Choice::Replace]);
            page.session.answer(choice);
            page.next();
            assert_eq!(page.list(""), list);
            // The same files again are nothing new.
            if choice == Choice::Replace {
                let again = page.drop_on(&["new/map.pdf"]);
                assert!(matches!(again, ToPage::Open { changes: 2, .. }), "{again:?}");
            }
            page.session.discard();
            page.next();
        }
        // Without an answer, nothing is added.
        page.drop_on(&["new/map.pdf"]);
        page.session.back();
        assert_eq!(page.changed().0, 0);
        page.session.answer(Choice::Replace);
        assert_eq!(page.list(""), "Photos map.pdf notes.txt");
    }

    #[test]
    fn items_that_cant_be_added_are_announced() {
        let page = Page::new();
        page.changeable();
        page.write("new/a.txt", b"a");
        fs::create_dir(page.path("outside")).unwrap();
        zipit_testkit::junction(&page.path("new/jump"), &page.path("outside"));
        let ToPage::Open { about, .. } = page.drop_on(&["new"]) else { panic!() };
        assert_eq!(about, "1 item can't be added. 1 change, not saved yet");
        assert_eq!(page.list("new"), "+a.txt");
    }

    #[test]
    fn nothing_is_lost_without_asking() {
        let page = Page::new();
        page.changeable();
        page.archive("src", "other.zipit");
        page.session.delete(Some("map.pdf"));
        page.next();
        let asked = ToPage::AskToSave { title: "Save the changes to x.zip?".into() };
        page.session.home();
        assert_eq!(page.next(), asked);
        assert!(!page.session.may_close());
        assert_eq!(page.next(), asked);
        // An archive that is dropped isn't added, but opened.
        page.session.dropped(vec![page.path("other.zipit")]);
        assert_eq!(page.next(), asked);
        assert_eq!(page.list(""), "Photos -map.pdf notes.txt");
        page.session.leave(true, None, || panic!("closed"));
        assert!(matches!(page.next(), ToPage::Working { .. }));
        assert_eq!(page.next(), ToPage::Reading { title: "other.zipit".into() });
        let ToPage::Open { title, fresh: true, .. } = page.next() else { panic!() };
        assert_eq!(title, "other.zipit");
        assert_eq!(page.saved(), "Photos Photos/1.jpg Photos/2.jpg notes.txt");
        // Without changes there is no question.
        assert!(page.session.may_close());
        page.session.delete(Some("notes.txt"));
        page.next();
        page.session.home();
        page.next();
        page.session.leave(false, None, || panic!("closed"));
        assert_eq!(page.next(), ToPage::Start { ask: false });
        let other = Archive::open(&page.path("other.zipit")).unwrap();
        assert_eq!(other.entries().len(), 5);
    }

    #[test]
    fn the_window_closes_after_saving() {
        for save in [true, false] {
            let page = Page::new();
            page.changeable();
            page.session.delete(Some("Photos"));
            page.next();
            assert!(!page.session.may_close());
            page.next();
            let (tx, closed) = channel();
            page.session.leave(save, None, move || tx.send(()).unwrap());
            closed.recv_timeout(Duration::from_secs(30)).unwrap();
            assert_eq!(page.saved(), if save { "map.pdf notes.txt" } else { SAVED });
        }
    }

    #[test]
    fn if_saving_fails_the_changes_are_still_there() {
        let page = Page::new();
        page.changeable();
        page.write("new.txt", b"new");
        page.drop_on(&["new.txt"]);
        page.session.delete(Some("map.pdf"));
        page.next();
        fs::remove_file(page.path("new.txt")).unwrap();
        // Not even closing goes on then.
        assert!(!page.session.may_close());
        page.next();
        page.session.leave(true, None, || panic!("closed"));
        let ToPage::Failed { title, detail } = page.after_working() else { panic!() };
        assert_eq!(title, "Something wasn't found");
        assert!(detail.contains("new.txt"), "{detail}");
        page.session.back();
        assert_eq!(page.changed().0, 2);
        assert_eq!(page.saved(), SAVED);
        page.session.undo(Some("new.txt"));
        page.next();
        assert!(matches!(page.go(Packing::Fast), ToPage::Open { changes: 0, .. }));
        assert_eq!(page.saved(), "Photos Photos/1.jpg Photos/2.jpg notes.txt");
    }

    #[test]
    fn an_archive_that_cant_be_changed_says_why() {
        let page = Page::new();
        page.sample("rar/rar5_win32.rar", "a.rar");
        let ToPage::Open { can_change, .. } = page.open(&["a.rar"]) else { panic!() };
        let why = "Zipit can't change .rar files, because only WinRAR may create them.";
        assert_eq!(can_change.as_deref(), Some(why));
        let name = page.session.rows("", 0)[0].path.clone();
        assert_eq!(page.session.delete(Some(&name)), "");
        assert!(!page.session.pick(&name, true).picked.delete);
        // Files that are dropped then are packed, as they always were.
        page.write("new.txt", b"new");
        assert!(matches!(page.drop_on(&["new.txt"]), ToPage::Pack { .. }));
    }

    /// It stays the same, and is asked for only once.
    #[test]
    fn a_password_is_needed_only_to_save() {
        let page = Page::new();
        page.write("src/a.txt", b"a");
        page.write("src/b.txt", b"b");
        let kind = zipit_core::PackKind::Zip;
        let password = Some(Password::new(PASSWORDS[0].into()));
        let options = PackOptions { kind, password, ..PackOptions::new(Mode::Fast) };
        pack(&[page.path("src")], &page.path("x.zip"), &options, &()).unwrap();
        page.open(&["x.zip"]);
        page.session.delete(Some("a.txt"));
        let ToPage::Open { lock: Lock::Files, changes: 1, .. } = page.next() else { panic!() };
        assert!(matches!(page.unlock(PASSWORDS[1]), ToPage::Open { wrong: true, changes: 1, .. }));
        assert!(matches!(page.unlock(PASSWORDS[0]), ToPage::Working { .. }));
        let ToPage::Open { lock: Lock::None, changes: 0, .. } = page.next() else { panic!() };
        assert_eq!(page.saved(), "b.txt");
        assert!(Archive::open(&page.path("x.zip")).unwrap().locked());
        assert!(matches!(page.go(Packing::Fast), ToPage::Done { .. }));
        assert_eq!(fs::read(page.path("x/b.txt")).unwrap(), b"b");
    }

    #[test]
    fn a_renamed_file_can_be_opened_before_saving() {
        let page = Page::new();
        page.changeable();
        page.session.rename("Photos", "Alps");
        page.next();
        page.session.view("Alps/1.jpg".into(), None);
        assert!(matches!(page.after_working(), ToPage::Open { changes: 1, .. }));
        let shown = page.shown.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(fs::read(&shown).unwrap(), b"one");
        zipit_testkit::clear_readonly(page.looks.path());
    }

    #[test]
    fn checksums_are_shown_and_compared() {
        let page = Page::new();
        let (a, b) = (page.write("a.txt", b"abc"), page.write("b.txt", b""));
        let show = |paths: Vec<PathBuf>| {
            page.session.begin(Start::Checksum(paths));
            page.after_working()
        };
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        match show(vec![a.clone()]) {
            ToPage::Checksum { title, about, sums, files } => {
                assert_eq!((&*title, &*about, files.len()), ("Checksum", "a.txt, 3 B", 0));
                assert_eq!((sums.len(), &*sums[0].0, &*sums[0].1), (6, "SHA-256", sha256));
            }
            other => panic!("{other:?}"),
        }
        assert!(page.session.compare(sha256).starts_with("✓ The same."));
        assert!(page.session.compare("352441c3").starts_with("✗ Different CRC-32."));
        assert_eq!(page.session.compare(" "), "");
        let gone = page.path("gone");
        match show(vec![a, gone.clone(), b]) {
            ToPage::Checksum { about, sums, files, .. } => {
                assert_eq!((&*about, sums.len()), ("3 files, 3 B", 0));
                assert_eq!(files[0], ("a.txt".into(), sha256.into()));
                assert_eq!(files[1], ("gone".into(), "Something wasn't found".into()));
            }
            other => panic!("{other:?}"),
        }
        // It can be closed, and the next thing opened.
        assert!(page.session.may_close());
        page.session.home();
        assert!(matches!(page.next(), ToPage::Start { .. }));
        assert!(matches!(show(vec![gone]), ToPage::Failed { .. }));
        page.session.back();
        assert!(matches!(page.next(), ToPage::Start { .. }));
    }

    #[test]
    fn reading_for_a_checksum_can_be_stopped() {
        let page = Page::new();
        let file = fs::File::create(page.path("huge")).unwrap();
        file.set_len(2 << 30).unwrap();
        page.session.begin(Start::Checksum(vec![page.path("huge")]));
        assert!(matches!(page.next(), ToPage::Working { .. }));
        assert!(page.session.may_close());
        page.session.back();
        assert!(matches!(page.next(), ToPage::Start { .. }));
    }

    /// What Windows does if the PC is switched off can't be tested here, but stopping can.
    #[test]
    fn saving_can_be_stopped() {
        let page = Page::new();
        page.write("src/slow", &hex_noise("slow", 60 << 20));
        page.write("src/other", b"1");
        page.archive("src", "x.zipit");
        page.open(&["x.zipit"]);
        // In one block with something that is deleted, all has to be packed again.
        page.session.delete(Some("other"));
        page.next();
        let before = fs::read(page.path("x.zipit")).unwrap();
        page.session.go(Packing::Max, None);
        assert!(matches!(page.next(), ToPage::Working { .. }));
        assert!(!page.session.may_close());
        assert_eq!(
            page.next(),
            ToPage::AskToStop {
                title: "Stop saving?".into(),
                detail: "What is unfinished will be deleted.".into()
            }
        );
        page.session.back();
        assert_eq!(page.changed().0, 1);
        assert!(fs::read(page.path("x.zipit")).unwrap() == before);
        assert_eq!(page.names().len(), 2);
    }

    const PLENTY: u64 = 400_000_000;

    /// Extracting seems to need 9 GB, and this much is free.
    fn full(free: u64) -> Pretend {
        Pretend { space: Some((9_000_000_000, free)), round: Some(1) }
    }

    fn no_space(free: &str) -> ToPage {
        let detail = format!("8.4 GB needed, {free} free.");
        ToPage::Failed { title: "There isn't enough space".into(), detail }
    }

    fn working(title: &str, note: &str, stop: &str) -> ToPage {
        let [title, note, stop] = [title, note, stop].map(str::to_owned);
        ToPage::Working { title, packing: false, quick: false, note, stop }
    }

    const UNTOUCHED: &str = "Nothing is deleted before everything in it has been checked.";

    /// Stops extracting and deleting after one file, like a power cut.
    fn stop_halfway(archive: &Path, password: Option<&str>, dest: &Path) {
        use zipit_core::drain::{After, Settings, drain_with};
        let archive = Archive::open(archive).unwrap();
        if let Some(password) = password {
            archive.unlock(&Password::new(password.to_owned())).unwrap();
        }
        let stop_at = Some((0, After::Free));
        let settings = Settings { round: 1, stop_at, ..Settings::default() };
        drain_with(&archive, dest, false, &(), &settings).unwrap_err();
    }

    #[test]
    fn with_too_little_space_it_offers_to_delete_on_the_way() {
        let page = Page::with(full(PLENTY));
        page.write("src/a.txt", &[b'a'; 3000]);
        page.write("src/b.txt", b"b");
        page.archive("src", "x.zipit");
        page.open(&["x.zipit"]);
        let offer = page.go(Packing::Balanced);
        let ToPage::Tight { title, detail, warning } = &offer else { panic!("{offer:?}") };
        assert_eq!(title, "There isn't enough space");
        assert_eq!(
            detail,
            "8.4 GB needed, 381.5 MB free. zipit can delete the archive bit by bit while it \
             extracts. Then 256.0 MB is enough."
        );
        assert_eq!(
            warning,
            "At the end the archive is gone, and not in the recycle bin. If you stop halfway, \
             you can continue later."
        );
        page.session.back();
        assert!(matches!(page.next(), ToPage::Open { partly: false, .. }));
        // Too late.
        page.session.tight();
        assert!(!page.session.0.runner.busy());
        let mut names = page.names();
        names.sort();
        assert_eq!(names, ["src", "x.zipit"]);

        assert_eq!(page.go(Packing::Balanced), offer);
        page.session.tight();
        assert_eq!(page.next(), working("Checking x.zipit", UNTOUCHED, "Stop"));
        assert_eq!(page.next(), working("Extracting x.zipit", DELETED, "Stop"));
        let ToPage::Done { big, about, percent, lines, left_out } = page.next() else { panic!() };
        assert_eq!((&*big, &*about, percent), ("2.9 KB", "2 files extracted", None));
        let checked = "Checked: every extracted file is exactly as it was packed.";
        assert_eq!(lines, [checked, "The archive is deleted."]);
        assert_eq!(left_out, []);
        assert_eq!(page.session.result(), Some(page.path("x")));
        assert_eq!(fs::read(page.path("x/b.txt")).unwrap(), b"b");
        assert!(!page.path("x.zipit").exists());
    }

    #[test]
    fn it_isnt_offered_when_it_cant_work() {
        let page = Page::with(full(PLENTY));
        page.write("src/a.txt", b"12");
        page.write("src/b.txt", b"b");
        page.archive("src", "x.zipit");
        page.archive("src", "y.zipit");
        let options =
            PackOptions { kind: zipit_core::PackKind::TarGz, ..PackOptions::new(Mode::Fast) };
        pack(&[page.path("src")], &page.path("x.tar.gz"), &options, &()).unwrap();
        page.open(&["x.tar.gz"]);
        assert_eq!(page.go(Packing::Balanced), no_space("381.5 MB"));
        page.open(&["x.zipit"]);
        page.session.pick("a.txt", true);
        assert_eq!(page.go(Packing::Balanced), no_space("381.5 MB"));
        let all = ["x.zipit", "y.zipit"].map(|name| page.path(name));
        page.session.begin(Start::ExtractToFolder(all.to_vec()));
        page.next();
        assert!(matches!(page.after_working(), ToPage::Reading { .. }));
        let ToPage::Failed { title, detail } = page.after_working() else { panic!() };
        assert_eq!(title, "Nothing was extracted");
        assert_eq!(detail.matches("There isn't enough space").count(), 2, "{detail}");
        assert!(!detail.contains("delete"), "{detail}");

        let page = Page::with(full(1000));
        page.write("src/a.txt", b"12");
        page.archive("src", "x.zipit");
        page.open(&["x.zipit"]);
        assert_eq!(page.go(Packing::Balanced), no_space("1000 B"));
    }

    #[test]
    fn a_taken_folder_name_gets_a_number() {
        let page = Page::with(full(PLENTY));
        page.write("src/a.txt", b"a");
        page.write("Game v1.2/mine.txt", b"mine");
        page.archive("src", "Game v1.2.zipit");
        page.open(&["Game v1.2.zipit"]);
        assert!(matches!(page.go(Packing::Balanced), ToPage::Tight { .. }));
        page.session.tight();
        page.next();
        assert!(matches!(page.after_working(), ToPage::Done { .. }));
        assert_eq!(page.session.result(), Some(page.path("Game v1.2 (2)")));
        assert!(page.path("Game v1.2 (2)/a.txt").is_file());
        assert_eq!(fs::read_dir(page.path("Game v1.2")).unwrap().count(), 1);

        // It never goes between other files, and a chosen empty folder is used.
        page.archive("src", "x.zipit");
        page.session.begin(Start::ExtractHere(vec![page.path("x.zipit")]));
        page.next();
        assert!(matches!(page.after_working(), ToPage::Tight { .. }));
        page.session.back();
        page.next();
        fs::create_dir(page.path("empty")).unwrap();
        fs::remove_file(page.path("x.zipit")).unwrap();
        for (chosen, wanted) in [(None, "x"), (Some("empty"), "empty/x")] {
            page.archive("src", "x.zipit");
            match chosen {
                None => {
                    page.session.begin(Start::ExtractHere(vec![page.path("x.zipit")]));
                    page.next();
                }
                Some(folder) => {
                    page.open(&["x.zipit"]);
                    page.session.set_dest(page.path(folder));
                    page.next();
                    page.session.go(Packing::Balanced, None);
                }
            }
            assert!(matches!(page.after_working(), ToPage::Tight { .. }));
            page.session.tight();
            page.next();
            assert!(matches!(page.after_working(), ToPage::Done { .. }));
            assert_eq!(page.session.result(), Some(page.path(wanted)));
            assert!(page.path(wanted).join("a.txt").is_file());
        }
    }

    #[test]
    fn a_partly_extracted_archive_can_only_be_continued() {
        let page = Page::new();
        page.write("src/a.txt", &noise("a", 3_000_000));
        page.write("src/b.txt", &noise("b", 3_000_000));
        page.archive("src", "x.zipit");
        fs::copy(page.path("x.zipit"), page.path("whole.zipit")).unwrap();
        stop_halfway(&page.path("x.zipit"), None, &page.path("new"));
        let all = [Start::ExtractHere, Start::ExtractToFolder, Start::Test, Start::Open];
        for start in all {
            page.session.begin(start(vec![page.path("x.zipit")]));
            page.next();
            let ToPage::Open { about, dest, action, can_change, partly, changes, .. } = page.next()
            else {
                panic!()
            };
            let percent = about.strip_prefix("Partly extracted, ").unwrap();
            let percent: u32 = percent.strip_suffix('%').unwrap().parse().unwrap();
            assert!((1..100).contains(&percent), "{about}");
            assert_eq!((&*action, partly, changes), ("Continue", true, 0));
            assert_eq!(Path::new(&dest), page.path("new"));
            let reason = "What is extracted already is gone from this archive. Continue to get \
                          the rest.";
            assert_eq!(can_change.unwrap(), reason);
        }
        // Its list can still be looked at, and that is all.
        assert_eq!(page.session.rows("", 0).len(), 2);
        assert_eq!(page.session.pick("a.txt", true).action, "Continue");
        assert_eq!(page.session.rows("", 0)[0].picked, Picked::None);
        assert_eq!(page.session.delete(Some("a.txt")), "");
        assert_eq!(page.session.dest(), None);
        page.session.set_dest(page.path("other"));
        page.session.view("a.txt".to_owned(), None);
        let ToPage::Failed { title, .. } = page.next() else { panic!() };
        assert_eq!(title, "Continue extracting first to open it");
        page.session.back();
        assert!(matches!(page.next(), ToPage::Open { changes: 0, .. }));
        page.session.test(None);
        let ToPage::Failed { title, detail } = page.after_working() else { panic!() };
        assert_eq!(title, "This archive is partly extracted");
        assert!(detail.contains("new.zipit-part"), "{detail}");

        // It isn't one of many, because the others go into folders of their own.
        let both = ["x.zipit", "whole.zipit"].map(|name| page.path(name));
        page.session.begin(Start::ExtractToFolder(both.to_vec()));
        page.next();
        assert!(matches!(page.after_working(), ToPage::Reading { .. }));
        let ToPage::Done { left_out, .. } = page.after_working() else { panic!() };
        assert_eq!(left_out.len(), 1);
        assert!(left_out[0].1.contains("partly extracted"), "{left_out:?}");

        page.open(&["x.zipit"]);
        page.session.go(Packing::Balanced, None);
        assert_eq!(page.next(), working("Extracting x.zipit", DELETED, "Stop"));
        let done = page.next();
        assert!(matches!(done, ToPage::Done { .. }), "{done:?}");
        assert_eq!(page.session.result(), Some(page.path("new")));
        zipit_testkit::compare_trees(&page.path("src"), &page.path("new")).unwrap();
        assert!(!page.path("x.zipit").exists());
    }

    #[test]
    fn stopping_keeps_what_is_done() {
        let page = Page::with(Pretend { round: Some(4 << 20), ..full(2 * PLENTY) });
        page.write("src/large", &noise("large", 200 << 20));
        page.archive("src", "x.zipit");
        page.open(&["x.zipit"]);
        assert!(matches!(page.go(Packing::Balanced), ToPage::Tight { .. }));
        // Nothing is lost while it is only checked.
        page.session.tight();
        assert_eq!(page.next(), working("Checking x.zipit", UNTOUCHED, "Stop"));
        while !matches!(page.told.recv().unwrap(), ToPage::Working { .. }) {}
        let ask = |deleting: bool| {
            assert!(!page.session.may_close());
            loop {
                match page.told.recv().unwrap() {
                    ToPage::AskToStop { title, detail } => {
                        assert_eq!(title, "Stop extracting?");
                        let part = "Keep the archive and the folder that ends in .zipit-part.";
                        assert_eq!(detail.contains(part), deleting, "{detail}");
                        return;
                    }
                    ToPage::Progress { .. } => {}
                    other => panic!("{other:?}"),
                }
            }
        };
        ask(true);
        // A few rounds are done.
        let is_far = |message| matches!(message, ToPage::Progress { read, .. } if read > 15.0);
        while !is_far(page.told.recv().unwrap()) {}
        page.session.back();
        let ToPage::Open { about, action, partly, .. } = page.next() else { panic!() };
        assert_eq!((&*action, partly), ("Continue", true), "{about}");
        assert!(page.path("x.zipit-part").is_dir());

        // Closing waits until everything is safe.
        page.session.go(Packing::Balanced, None);
        assert_eq!(page.next(), working("Extracting x.zipit", DELETED, "Stop"));
        ask(true);
        let (tx, rx) = channel();
        page.session.stop_and(move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(!page.session.0.runner.busy());
        assert!(page.told.try_iter().all(|message| matches!(message, ToPage::Progress { .. })));

        assert!(matches!(page.open(&["x.zipit"]), ToPage::Open { partly: true, .. }));
        assert!(matches!(page.go(Packing::Balanced), ToPage::Done { .. }));
        zipit_testkit::compare_trees(&page.path("src"), &page.path("x")).unwrap();
        assert!(!page.path("x.zipit").exists());
    }

    #[test]
    fn a_locked_rest_asks_for_its_password() {
        let page = Page::new();
        page.write("src/a.txt", &noise("a", 3_000_000));
        page.write("src/b.txt", &noise("b", 3_000_000));
        let options = PackOptions {
            kind: zipit_core::PackKind::Zip,
            password: Some(Password::new(PASSWORDS[0].to_owned())),
            ..PackOptions::new(Mode::Fast)
        };
        pack(&[page.path("src")], &page.path("x.zip"), &options, &()).unwrap();
        stop_halfway(&page.path("x.zip"), Some(PASSWORDS[0]), &page.path("x"));
        page.session.begin(Start::Test(vec![page.path("x.zip")]));
        page.next();
        let ToPage::Open { lock, action, partly, .. } = page.next() else { panic!() };
        assert_eq!((lock, &*action, partly), (Lock::Files, "Continue", true));
        assert!(matches!(page.unlock(PASSWORDS[1]), ToPage::Open { wrong: true, .. }));
        assert_eq!(page.unlock(PASSWORDS[0]), working("Extracting x.zip", DELETED, "Stop"));
        assert!(matches!(page.next(), ToPage::Done { .. }));
        zipit_testkit::compare_trees(&page.path("src"), &page.path("x")).unwrap();
    }

    #[test]
    fn a_missing_folder_is_never_called_useless() {
        let page = Page::new();
        page.write("src/a.txt", &noise("a", 3_000_000));
        page.write("src/b.txt", &noise("b", 3_000_000));
        page.archive("src", "x.zipit");
        stop_halfway(&page.path("x.zipit"), None, &page.path("x"));
        fs::rename(page.path("x.zipit-part"), page.path("moved")).unwrap();
        page.open(&["x.zipit"]);
        let ToPage::Failed { title, detail } = page.go(Packing::Balanced) else { panic!() };
        assert_eq!(title, "The drive or folder disappeared");
        assert!(detail.ends_with("Once it is back, open the archive to continue."), "{detail}");
        assert!(!detail.contains("can be deleted"), "{detail}");
        page.session.back();
        assert!(matches!(page.next(), ToPage::Open { partly: true, .. }));
        fs::rename(page.path("moved"), page.path("x.zipit-part")).unwrap();
        assert!(matches!(page.go(Packing::Balanced), ToPage::Done { .. }));
    }
}
