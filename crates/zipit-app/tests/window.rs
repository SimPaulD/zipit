//! Operates the real window through the browser engine's debugging connection: real
//! clicks and keys, and only what the page shows.

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Condvar, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};
use zipit_core::format::{Entry, EntryKind, Index, write_header, write_index};
use zipit_core::{Archive, Mode, PackOptions, Password, pack};
use zipit_testkit::hex_noise;

/// Every window needs several browser processes, so only a few are open at once.
struct Slot;
static OPEN: Mutex<u32> = Mutex::new(0);
static CLOSED: Condvar = Condvar::new();

impl Slot {
    fn wait() -> Self {
        let mut open = CLOSED.wait_while(OPEN.lock().unwrap(), |open| *open >= 4).unwrap();
        *open += 1;
        Slot
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut open) = OPEN.lock() {
            *open -= 1;
        }
        CLOSED.notify_one();
    }
}

struct App {
    process: Child,
    socket: RefCell<WebSocket<TcpStream>>,
    sent: Cell<u32>,
    _slot: Slot,
}

/// A PC that is busy with something else can be very slow.
const LONG: Duration = Duration::from_secs(60);

fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(start.elapsed() < LONG, "waited too long: {what}");
        sleep(Duration::from_millis(20));
    }
}

impl App {
    fn start(dir: &Path, args: &[&OsStr]) -> Self {
        Self::start_all(dir, &[args], &[])
    }

    fn start_with(dir: &Path, args: &[&OsStr], pretend: &[(&str, &str)]) -> Self {
        Self::start_all(dir, &[args], pretend)
    }

    /// Starts one process for each of `starts`, of which all but one have to end again.
    /// `dir` holds the settings and the browser's own files.
    fn start_all(dir: &Path, starts: &[&[&OsStr]], pretend: &[(&str, &str)]) -> Self {
        let slot = Slot::wait();
        let web = dir.join(format!("web{}", fs::read_dir(dir).unwrap().count()));
        let start = |args: &&[&OsStr]| {
            Command::new(env!("CARGO_BIN_EXE_zipit-app"))
                .args(*args)
                .env("ZIPIT_SETTINGS", dir.join("settings"))
                .envs(pretend.iter().copied())
                .env("ZIPIT_TEST_BROWSER_FOLDER", &web)
                .env(
                    "ZIPIT_TEST_BROWSER",
                    format!(
                        "--remote-debugging-port=0 --disable-backgrounding-occluded-windows \
                         --disable-renderer-backgrounding --log-net-log=\"{}\"",
                        dir.join("network.json").display()
                    ),
                )
                .spawn()
                .unwrap()
        };
        let mut processes: Vec<_> = starts.iter().map(start).collect();
        let begin = Instant::now();
        while processes.len() > 1 {
            processes.retain_mut(|process| process.try_wait().unwrap().is_none());
            if begin.elapsed() > LONG {
                let windows = processes.len();
                processes.iter_mut().for_each(|process| process.kill().unwrap());
                panic!("{windows} windows were opened");
            }
            sleep(Duration::from_millis(20));
        }
        let process = processes.pop().expect("no window was opened");
        let port_file = web.join("EBWebView").join("DevToolsActivePort");
        let port: u16 = until("the debugging port", || {
            fs::read_to_string(&port_file).ok()?.lines().next()?.parse().ok()
        });
        let page = until("the page", || {
            let list = get(port, "/json")?;
            let list: Vec<Value> = serde_json::from_str(&list).ok()?;
            let page = list.iter().find(|page| page["url"].as_str() != Some("about:blank"))?;
            Some(page["webSocketDebuggerUrl"].as_str()?.to_owned())
        });
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let (socket, _) = tungstenite::client(page, stream).unwrap();
        let app = Self { process, socket: RefCell::new(socket), sent: Cell::new(0), _slot: slot };
        // Behave as if the window were in front.
        app.send("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }));
        app.wait("document.readyState === 'complete' && !!document.querySelector('.screen:not([hidden])')");
        // The browser ignores keys and clicks before that.
        app.wait("performance.getEntriesByName('first-contentful-paint').length > 0");
        app
    }

    fn send(&self, method: &str, params: Value) -> Value {
        let id = self.sent.get() + 1;
        self.sent.set(id);
        let text = json!({ "id": id, "method": method, "params": params }).to_string();
        let mut socket = self.socket.borrow_mut();
        socket.send(Message::text(&*text)).unwrap();
        loop {
            let answer = socket.read().unwrap_or_else(|e| panic!("no answer to {text}: {e}"));
            let answer: Value = match answer {
                Message::Text(text) => serde_json::from_str(&text).unwrap(),
                _ => continue,
            };
            if answer["id"] == id {
                assert!(answer.get("error").is_none(), "{method}: {answer}");
                return answer["result"].clone();
            }
        }
    }

    fn eval(&self, script: &str) -> Value {
        let params = json!({ "expression": script, "returnByValue": true, "awaitPromise": true });
        let answer = self.send("Runtime.evaluate", params);
        assert!(answer.get("exceptionDetails").is_none(), "{script}: {answer}");
        answer["result"]["value"].clone()
    }

    fn string(&self, script: &str) -> String {
        let value = self.eval(script);
        value.as_str().unwrap_or_else(|| panic!("{script}: {value}")).to_owned()
    }

    fn wait(&self, condition: &str) {
        until(condition, || (self.eval(condition) == true).then_some(()));
    }

    /// Waits until this screen is shown.
    fn screen(&self, id: &str) {
        let shown = "document.querySelector('.screen:not([hidden])').id";
        let start = Instant::now();
        while self.string(shown) != id {
            assert!(start.elapsed() < LONG, "still {}: {}", self.string(shown), self.seen());
            sleep(Duration::from_millis(20));
        }
    }

    /// Everything on the current screen.
    fn seen(&self) -> String {
        self.string("document.querySelector('.screen:not([hidden])').innerText")
    }

    fn text(&self, selector: &str) -> String {
        self.string(&format!("document.querySelector({selector:?}).innerText"))
    }

    /// The name of what has the focus.
    fn focus(&self) -> String {
        self.string(
            "(({ activeElement: e }) => e.getAttribute('aria-label') ?? e.innerText)(document)",
        )
    }

    /// Clicks with the mouse, and fails if something else is in the way.
    fn click(&self, selector: &str) {
        self.click_at(self.place(selector), 1);
    }

    /// The middle of what is shown there.
    fn place(&self, selector: &str) -> (f64, f64) {
        let at = self.eval(&format!(
            "(() => {{
                const e = document.querySelector({selector:?});
                e.scrollIntoView({{ block: 'center' }});
                const r = e.getBoundingClientRect();
                const [x, y] = [r.x + r.width / 2, r.y + r.height / 2];
                const hit = document.elementFromPoint(x, y);
                return e.contains(hit) ? [x, y] : `hidden behind ${{hit?.outerHTML}}`;
            }})()"
        ));
        let (Some(x), Some(y)) = (at[0].as_f64(), at[1].as_f64()) else {
            panic!("{selector}: {at}")
        };
        (x, y)
    }

    /// `count` is 2 for the second click of a double click.
    fn click_at(&self, (x, y): (f64, f64), count: u32) {
        for kind in ["mousePressed", "mouseReleased"] {
            let event =
                json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": count });
            self.send("Input.dispatchMouseEvent", event);
        }
    }

    fn press(&self, key: &str) {
        self.press_with(key, 0);
    }

    /// `held` is 2 for Ctrl.
    fn press_with(&self, key: &str, held: u32) {
        let (code, text) = match key {
            " " => (32, " "),
            "a" => (65, ""),
            "Backspace" => (8, ""),
            "Tab" => (9, ""),
            "Enter" => (13, "\r"),
            "Escape" => (27, ""),
            "End" => (35, ""),
            "Delete" => (46, ""),
            "F2" => (113, ""),
            "z" => (90, ""),
            "ArrowDown" => (40, ""),
            _ => panic!("unknown key {key}"),
        };
        let kind = if text.is_empty() { "rawKeyDown" } else { "keyDown" };
        for kind in [kind, "keyUp"] {
            let event = json!({ "type": kind, "key": key, "code": key, "text": text,
                                "modifiers": held, "windowsVirtualKeyCode": code });
            self.send("Input.dispatchKeyEvent", event);
        }
    }

    /// Enters this text where the focus is.
    fn type_in(&self, text: &str) {
        self.send("Input.insertText", json!({ "text": text }));
    }

    /// Closes the window like Alt+F4 or the taskbar would.
    fn close(&self) {
        self.click("[data-call=close]");
    }

    fn has_ended(&mut self) -> bool {
        self.process.try_wait().unwrap().is_some()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // It may have ended already.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// The browser keeps the connection open, so the announced length has to be respected.
fn get(port: u16, path: &str) -> Option<String> {
    let mut stream = BufReader::new(TcpStream::connect(("127.0.0.1", port)).ok()?);
    stream.get_ref().set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(stream.get_mut(), "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").ok()?;
    let mut length = 0;
    for line in stream.by_ref().lines() {
        let line = line.ok()?.to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut answer = vec![0; length];
    stream.read_exact(&mut answer).ok()?;
    String::from_utf8(answer).ok()
}

/// A folder for one test. The browser may hold its files a little longer than the window.
struct Folder(Option<tempfile::TempDir>);

impl Folder {
    fn new() -> Self {
        Self(Some(tempfile::tempdir().unwrap()))
    }

    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }

    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    /// "MyGame" with three files in two folders.
    fn game(&self) -> PathBuf {
        self.write("MyGame/data/levels/1.dat", &[1; 5000]);
        self.write("MyGame/data/sound.ogg", &[2; 3000]);
        self.write("MyGame/readme.txt", b"hello");
        self.path().join("MyGame")
    }

    fn archive(&self) -> PathBuf {
        let out = self.path().join("MyGame.zipit");
        pack(&[self.game()], &out, &PackOptions::new(Mode::Fast), &()).unwrap();
        fs::remove_dir_all(self.path().join("MyGame")).unwrap();
        out
    }

    /// A copy of an archive made by another program.
    fn sample(&self, from: &str, name: &str) -> PathBuf {
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../zipit-core/tests/fixtures");
        fs::copy(samples.join(from), self.path().join(name)).unwrap();
        self.path().join(name)
    }

    fn slow(&self, megabytes: usize) -> PathBuf {
        self.write("slow.txt", &hex_noise("slow", megabytes << 20))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let path = self.0.take().unwrap().keep();
        for _ in 0..100 {
            if fs::remove_dir_all(&path).is_ok() {
                return;
            }
            sleep(Duration::from_millis(100));
        }
        eprintln!("could not delete {}", path.display());
    }
}

#[test]
fn a_folder_is_packed_with_the_mouse() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.game().as_ref()]);
    app.screen("pack");
    assert_eq!(app.text("#pack h1"), "MyGame");
    assert_eq!(app.text("#pack [data-text=about]"), "7.8 KB in 3 files");
    assert_eq!(app.text("[data-mode][aria-pressed=true] b"), "Balanced");
    let dest = app.text("#pack .path");
    assert_eq!(Path::new(&dest), dir.path().join("MyGame.zipit"));
    app.click("[data-mode=max]");
    assert_eq!(app.text("[data-mode][aria-pressed=true] b"), "Max");
    app.click("#pack .primary");
    app.screen("done");
    assert!(app.seen().contains("Checked: every file can be restored exactly."), "{}", app.seen());
    assert!(app.text("#done [data-text=about]").starts_with("was 7.8 KB, now "));
    assert!(dir.path().join("MyGame.zipit").is_file());
    app.click("#done .quiet");
    app.screen("start");
}

/// What the button with this selector is, and whether it is the chosen one.
fn pressed(app: &App, selector: &str) -> bool {
    app.string(&format!("document.querySelector({selector:?}).ariaPressed")) == "true"
}

#[test]
fn options_are_chosen_with_the_mouse() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.game().as_ref()]);
    app.screen("pack");
    assert_eq!(app.text("#pack [data-text=chosen]"), "");
    app.click("#show-options");
    app.screen("options");
    assert!(pressed(&app, "[data-kind=zipit]") && pressed(&app, "[data-split='']"));
    app.wait("document.querySelector('#about-type').innerText.startsWith('Smallest')");
    app.click("[data-kind=zip]");
    app.wait("document.querySelector('#about-type').innerText.includes('every PC')");
    assert!(app.text("#about-password").contains("Explorer"), "{}", app.seen());
    app.click("#new-password");
    app.type_in("correct horse");
    app.click("#options .primary");
    let problem = |text: &str| {
        app.wait(&format!("document.querySelector('#password-problem').innerText === {text:?}"));
        assert_eq!(app.eval("document.activeElement.id"), "again");
        app.screen("options");
    };
    problem("Type the password again");
    app.type_in("correct house");
    app.press("Enter");
    problem("The two passwords are different");
    app.eval("document.activeElement.select()");
    app.type_in("correct horse");
    app.click("[data-split=other]");
    assert_eq!(app.eval("document.activeElement.id"), "part-size");
    app.press("Enter");
    app.wait("document.querySelector('#split-problem').innerText !== ''");
    assert_eq!(app.text("#split-problem"), "Enter a size, such as 700 MB");
    app.type_in("2 kb");
    app.press("Enter");
    app.screen("pack");
    assert_eq!(app.text("#pack [data-text=chosen]"), "With a password, in parts of 2 KB");
    assert_eq!(Path::new(&app.text("#pack .path")), dir.path().join("MyGame.zip"));
    // Nothing is lost by looking again.
    app.click("#show-options");
    app.screen("options");
    assert!(pressed(&app, "[data-kind=zip]"));
    assert_eq!(app.eval("document.querySelector('#new-password').value"), "correct horse");
    app.click("[data-split='']");
    app.click("#options .primary");
    app.screen("pack");
    assert_eq!(app.text("#pack [data-text=chosen]"), "With a password");
    app.click("#pack .primary");
    app.screen("done");
    let archive = Archive::open(&dir.path().join("MyGame.zip")).unwrap();
    assert!(archive.locked());
    archive.unlock(&Password::new("correct horse".to_owned())).unwrap();
    // For the next archive, all is forgotten.
    let left =
        "[...document.querySelectorAll('#options input')].map((e) => e.value + e.checked).join()";
    assert_eq!(app.string(left), "false,false,false,onfalse,onfalse");
    assert!(pressed(&app, "[data-kind=zipit]"));
}

#[test]
fn options_are_chosen_with_the_keyboard() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &["--pack-zip".as_ref(), dir.game().as_ref()]);
    app.screen("pack");
    assert_eq!(Path::new(&app.text("#pack .path")), dir.path().join("MyGame.zip"));
    app.eval("document.querySelector('#show-options').focus()");
    app.press("Enter");
    app.screen("options");
    assert_eq!(app.focus(), ".zip");
    let mut names = vec![app.focus()];
    let labels = "(({ activeElement: e }) => (e.labels?.[0]?.innerText ?? e.ariaLabel ?? e.innerText).trim())(document)";
    for _ in 0..12 {
        app.press("Tab");
        names.push(app.string(labels));
    }
    assert_eq!(
        names,
        [
            ".zip",
            ".7z",
            ".tar.gz",
            "Password",
            "Password again",
            "Show the password",
            "No",
            "25 MB",
            "4 GB",
            "Other",
            "Self-extracting (.exe), for people without zipit",
            "Move the originals to the recycle bin afterwards",
            "Done"
        ]
    );
    // Looking at it is as good as typing it twice.
    app.click("#new-password");
    app.type_in("pä55");
    app.click("#show-new");
    assert_eq!(app.eval("!!document.querySelector('#again').offsetParent"), false);
    app.press("Escape");
    app.screen("pack");
    assert_eq!(app.text("#pack [data-text=chosen]"), "With a password");
    assert_eq!(app.focus(), "Options");
    // This type can't have one.
    app.press("Enter");
    app.screen("options");
    app.click("[data-kind=tarGz]");
    app.wait("document.querySelector('#new-password').disabled");
    assert_eq!(app.text("#about-password"), "A .tar.gz can't have a password.");
    assert_eq!(app.eval("document.querySelector('#new-password').value"), "");
    app.press("Escape");
    app.screen("pack");
    assert_eq!(app.text("#pack [data-text=chosen]"), "");
    assert_eq!(Path::new(&app.text("#pack .path")), dir.path().join("MyGame.tar.gz"));
    // Going back to the start forgets everything.
    app.press("Escape");
    app.screen("start");
    assert!(pressed(&app, "[data-kind=zipit]"));
    assert_eq!(app.eval("document.querySelector('#new-password').type"), "password");
}

#[test]
fn an_archive_can_extract_itself() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &["--pack-zip".as_ref(), dir.game().as_ref()]);
    app.screen("pack");
    let options = |click: &str| {
        app.click("#show-options");
        app.screen("options");
        app.click(click);
        app.click("#options .primary");
        app.screen("pack");
        app.text("#pack .path")
    };
    assert_eq!(Path::new(&options("#exe")), dir.path().join("MyGame.exe"));
    // Other types can't.
    assert_eq!(Path::new(&options("[data-kind=sevenZip]")), dir.path().join("MyGame.7z"));
    assert_eq!(Path::new(&options("#exe")), dir.path().join("MyGame.exe"));
    app.click("#pack .primary");
    app.screen("done");
    drop(app);
    let program = dir.path().join("MyGame.exe");
    assert_eq!(Archive::open(&program).unwrap().entries().len(), 5);
    // zipit opens it like any archive.
    let app = App::start(dir.path(), &[program.as_ref()]);
    app.screen("open");
    assert_eq!(app.text("#open h1"), "MyGame.exe");
    app.click("#open [data-call=home]");
    drop(app);
    let app = App::start(dir.path(), &[dir.path().join("MyGame").as_ref()]);
    app.screen("pack");
    app.click("#show-options");
    app.click("#exe");
    app.click("[data-split=other]");
    app.type_in("1 KB");
    app.press("Enter");
    app.screen("pack");
    app.click("#pack .primary");
    app.screen("asking");
    app.click("[data-answer=replace]");
    app.screen("done");
    let beside = "It needs MyGame.zipit. Keep them in the same folder.";
    assert!(app.seen().contains(beside), "{}", app.seen());
}

#[test]
fn what_happens_to_the_originals_is_said() {
    let dir = Folder::new();
    let game = dir.game();
    // In use by a program, so Windows can't move it.
    let hold = File::options().read(true).share_mode(1).open(game.join("readme.txt")).unwrap();
    let app = App::start(dir.path(), &[game.as_ref()]);
    app.screen("pack");
    app.click("#show-options");
    app.screen("options");
    app.click("#recycle");
    app.click("#options .primary");
    app.screen("pack");
    assert_eq!(app.text("#pack [data-text=chosen]"), "The originals go to the recycle bin");
    app.click("#pack .primary");
    app.screen("done");
    let working = "document.querySelector('#working [data-text=note]').textContent";
    assert_eq!(app.string(working), "If everything is fine, the originals go to the recycle bin.");
    assert!(app.seen().contains("The originals stay where they are, because"), "{}", app.seen());
    drop(hold);
    assert!(game.join("readme.txt").exists() && game.join("data/sound.ogg").exists());
}

#[test]
fn many_selected_files_open_one_window() {
    let dir = Folder::new();
    let files: Vec<_> = (0..20).map(|i| dir.write(&format!("ü {i:02}.txt"), b"12")).collect();
    let starts: Vec<[&OsStr; 2]> = files.iter().map(|f| ["--pack".as_ref(), f.as_ref()]).collect();
    let starts: Vec<&[&OsStr]> = starts.iter().map(|args| &args[..]).collect();
    let app = App::start_all(dir.path(), &starts, &[]);
    app.screen("pack");
    assert_eq!(app.text("#pack h1"), "20 items");
    assert_eq!(app.text("#pack [data-text=about]"), "40 B in 20 files");
    assert_eq!(Path::new(&app.text("#pack .path")), dir.path().join("ü 00.zipit"));
}

#[test]
fn many_selected_archives_are_extracted_in_one_window() {
    let dir = Folder::new();
    let archive = dir.archive();
    let archives: Vec<_> = (0..5)
        .map(|i| {
            let copy = dir.path().join(format!("ü {i}.zipit"));
            fs::copy(&archive, &copy).unwrap();
            copy
        })
        .collect();
    let starts: Vec<[&OsStr; 2]> =
        archives.iter().map(|path| ["--extract-to-folder".as_ref(), path.as_ref()]).collect();
    let starts: Vec<&[&OsStr]> = starts.iter().map(|args| &args[..]).collect();
    let app = App::start_all(dir.path(), &starts, &[]);
    app.screen("done");
    assert_eq!(app.text("#done [data-text=about]"), "15 files extracted from 5 archives");
    for i in 0..5 {
        assert_eq!(fs::read(dir.path().join(format!("ü {i}/readme.txt"))).unwrap(), b"hello");
    }
}

/// What a click hits may have changed by the time of the second one.
#[test]
fn a_double_click_is_not_two_choices() {
    let dir = Folder::new();
    {
        let app = App::start(dir.path(), &[dir.slow(3).as_ref()]);
        app.screen("pack");
        let pack = app.place("#pack .primary");
        app.click_at(pack, 1);
        app.screen("working");
        app.click_at(pack, 2);
        app.wait("document.querySelector('#working').hidden");
        app.screen("done");
    }
    let app = App::start(dir.path(), &[dir.archive().as_ref()]);
    let folder = || app.string("document.querySelector('#folder').textContent");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let first = app.place("#files > .folder");
    app.click_at(first, 1);
    app.wait("document.querySelector('#files .folder .name')?.textContent === 'levels'");
    app.click_at(first, 2);
    assert_eq!(folder(), "data");
    // The same button may be clicked as fast as one likes.
    app.click("#files > .folder");
    assert_eq!(folder(), "data › levels");
    let up = app.place("#up");
    app.click_at(up, 1);
    app.click_at(up, 2);
    assert_eq!(folder(), "");
}

#[test]
fn a_theme_that_cant_be_saved_does_not_disturb_the_work() {
    let dir = Folder::new();
    // The folder for the settings can't be created.
    dir.write("settings", b"");
    let app = App::start(dir.path(), &[dir.slow(3).as_ref()]);
    app.screen("pack");
    app.click("#pack .primary");
    app.screen("working");
    app.click("#settings");
    app.click("[data-pick=pine]");
    app.wait(
        "document.querySelector('#themes').innerText.includes(\"The theme couldn't be saved\")",
    );
    assert_eq!(app.string("document.documentElement.dataset.theme"), "pine");
    app.wait("document.querySelector('#working').hidden");
    app.screen("done");
}

#[test]
fn an_archive_is_extracted_with_the_keyboard() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.archive().as_ref()]);
    app.screen("open");
    assert_eq!(app.text("#open h1"), "MyGame.zipit");
    assert_eq!(app.text("#open [data-text=about]"), "3 files, 7.8 KB when extracted");
    app.press("Enter");
    app.screen("done");
    assert_eq!(app.focus(), "Show in folder");
    assert_eq!(app.text("#done [data-text=about]"), "3 files extracted");
    assert_eq!(fs::read(dir.path().join("MyGame/readme.txt")).unwrap(), b"hello");
}

#[test]
fn folders_in_an_archive_can_be_opened() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.archive().as_ref()]);
    app.screen("open");
    let names = || {
        app.string(
            "[...document.querySelectorAll('#files .name')].map((e) => e.textContent).join()",
        )
    };
    app.wait("document.querySelectorAll('#files > *').length === 2");
    assert_eq!(names(), "data,readme.txt");
    assert_eq!(app.text("#files .size"), "7.8 KB");
    app.click("#files > .folder");
    app.wait("document.querySelector('#folder').textContent === 'data'");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    assert_eq!(names(), "levels,sound.ogg");
    app.press("Backspace");
    app.wait("document.querySelector('#files .name')?.textContent === 'data'");
    // The same with the keyboard alone.
    app.eval("document.querySelector('#files').focus()");
    app.press("Enter");
    app.wait("document.querySelector('#files .name')?.textContent === 'levels'");
    app.press("ArrowDown");
    assert_eq!(app.text("[aria-selected=true] .name"), "sound.ogg");
    app.click("#up");
    app.wait("document.querySelector('#files .name')?.textContent === 'data'");
}

/// The ticks of the lines that are shown, by name.
const TICKS: &str = "[...document.querySelectorAll('#files > *')].map((row) => \
                     `${row.querySelector('.name').textContent}:${row.ariaChecked}`).join()";

#[test]
fn files_are_picked_with_the_mouse_and_the_keyboard() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.archive().as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let action = |text: &str| {
        app.wait(&format!("document.querySelector('#open .primary').innerText === '{text}'"));
    };
    assert_eq!(app.eval("document.querySelector('#files').ariaMultiSelectable"), "true");
    assert_eq!(app.string(TICKS), "data:false,readme.txt:false");
    // The box of a folder picks it, and doesn't open it.
    app.click("#files > .folder .tick");
    action("Extract 2 files");
    assert_eq!(app.string(TICKS), "data:true,readme.txt:false");
    app.click("#files > .folder .name");
    app.wait("document.querySelector('#folder').textContent === 'data'");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    assert_eq!(app.string(TICKS), "levels:true,sound.ogg:true");
    // With the keyboard alone.
    app.eval("document.querySelector('#files').focus()");
    app.press("ArrowDown");
    app.press(" ");
    action("Extract 1 file");
    assert_eq!(app.string(TICKS), "levels:true,sound.ogg:false");
    app.press("Backspace");
    app.wait("document.querySelector('#files .name')?.textContent === 'data'");
    assert_eq!(app.string(TICKS), "data:mixed,readme.txt:false");
    app.press_with("a", 2);
    action("Extract all");
    assert_eq!(app.string(TICKS), "data:true,readme.txt:true");
    app.press_with("a", 2);
    action("Extract all");
    assert_eq!(app.string(TICKS), "data:false,readme.txt:false");
    // A click with Ctrl anywhere on the line.
    let (x, y) = app.place("#files > :last-child .name");
    for kind in ["mousePressed", "mouseReleased"] {
        let event = json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1,
                            "modifiers": 2 });
        app.send("Input.dispatchMouseEvent", event);
    }
    action("Extract 1 file");
    app.click("#open .primary");
    app.screen("done");
    assert_eq!(app.text("#done [data-text=about]"), "1 file extracted");
    assert!(dir.path().join("MyGame/readme.txt").is_file());
    assert!(!dir.path().join("MyGame/data").exists());
}

#[test]
fn a_file_is_opened_with_a_double_click() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.archive().as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let shown = dir.path().join("settings/shown");
    let opened = || until("the file", || fs::read_to_string(&shown).ok().filter(|t| !t.is_empty()));
    let file = app.place("#files > :last-child .name");
    app.click_at(file, 1);
    assert_eq!(app.text("[aria-selected=true] .name"), "readme.txt");
    app.click_at(file, 2);
    let path = PathBuf::from(opened());
    assert!(path.ends_with("readme.txt") && path.starts_with(dir.path().join("settings")));
    assert_eq!(fs::read(&path).unwrap(), b"hello");
    assert!(!dir.path().join("MyGame").exists());
    fs::remove_file(&shown).unwrap();
    // In a folder, with the keyboard. The place in the list isn't lost.
    app.click("#files > .folder .name");
    app.wait("document.querySelector('#folder').textContent === 'data'");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    // The second click of a double click on a folder opens nothing.
    assert!(!shown.exists());
    app.eval("document.querySelector('#files').focus()");
    app.press("ArrowDown");
    app.press("Enter");
    assert!(PathBuf::from(opened()).ends_with("sound.ogg"));
    app.wait("document.querySelector('#folder').textContent === 'data'");
    assert_eq!(app.eval("document.activeElement.id"), "files");
    assert_eq!(app.text("[aria-selected=true] .name"), "sound.ogg");
    app.screen("open");
    zipit_testkit::clear_readonly(&dir.path().join("settings"));
}

/// What the list says about its lines.
const LINES: &str = "[...document.querySelectorAll('#files > *')].map((row) => \
                     row.innerText.replaceAll('\\n', ' ')).join('; ')";

#[test]
fn a_file_gets_another_name_in_the_list() {
    let dir = Folder::new();
    let archive = dir.archive();
    let app = App::start(dir.path(), &[archive.as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let shown = |id: &str| app.eval(&format!("!!document.querySelector('{id}').offsetParent"));
    assert_eq!((shown("#rename"), shown("#delete")), (false.into(), false.into()));
    app.eval("document.querySelector('#files').focus()");
    app.press("End");
    app.press("F2");
    assert_eq!(app.focus(), "New name");
    let chosen =
        "(({ activeElement: e }) => e.value.slice(e.selectionStart, e.selectionEnd))(document)";
    assert_eq!(app.string(chosen), "readme");
    // These belong to the text now, not to the list.
    app.press(" ");
    app.press("Backspace");
    app.type_in("other");
    app.press("Escape");
    app.screen("open");
    assert_eq!(app.eval("document.activeElement.id"), "files");
    assert_eq!(app.string(LINES), "data 7.8 KB; readme.txt 5 B");
    app.press("F2");
    app.type_in("data");
    app.eval("document.activeElement.value = 'DATA'");
    app.press("Enter");
    app.wait("document.querySelector('#refused').innerText !== ''");
    assert_eq!(app.text("#refused"), "There is something called DATA already.");
    assert_eq!(app.focus(), "New name");
    app.eval("document.activeElement.select()");
    app.type_in("notes.txt");
    app.press("Enter");
    app.wait("document.querySelector('#open .primary').innerText === 'Save changes'");
    app.wait("document.querySelector('.undo') !== null");
    assert_eq!(app.text("#refused"), "");
    assert_eq!(app.string(LINES), "data 7.8 KB; notes.txt was readme.txt Undo");
    assert_eq!(app.eval("document.activeElement.id"), "files");
    let label = "document.querySelector('[aria-selected=true]').ariaLabel";
    assert_eq!(app.string(label), "notes.txt, was readme.txt");
    // A folder, with the button. It has no ending.
    app.click("#files > .folder .tick");
    app.wait("!document.querySelector('#rename').hidden");
    app.click("#rename");
    assert_eq!(app.string(chosen), "data");
    app.type_in("v1.2");
    // Clicking somewhere else keeps it too.
    app.click("#open h1");
    app.wait("document.querySelectorAll('.undo').length === 2");
    assert_eq!(app.string(LINES), "v1.2 was data Undo; notes.txt was readme.txt Undo");
    app.click("#files > .folder .name");
    app.wait("document.querySelector('#folder').textContent === 'v1.2'");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    app.click("#open .primary");
    app.wait("document.querySelector('#open .primary').innerText === 'Extract all'");
    // The same folder is still shown.
    assert_eq!(app.text("#folder"), "v1.2");
    assert_eq!(app.text("#open [data-text=about]"), "Saved. 3 files, 7.8 KB when extracted");
    let archive = Archive::open(&archive).unwrap();
    let mut names: Vec<_> = archive.entries().iter().map(|e| &*e.path).collect();
    names.sort_unstable();
    assert_eq!(names, ["notes.txt", "v1.2", "v1.2/levels", "v1.2/levels/1.dat", "v1.2/sound.ogg"]);
}

#[test]
fn files_are_deleted_and_that_can_be_undone() {
    let dir = Folder::new();
    let archive = dir.archive();
    let before = fs::read(&archive).unwrap();
    let app = App::start(dir.path(), &[archive.as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let undos = |n: u32| app.wait(&format!("document.querySelectorAll('.undo').length === {n}"));
    let shown = |id: &str| app.eval(&format!("!!document.querySelector('{id}').offsetParent"));
    app.eval("document.querySelector('#files').focus()");
    app.press("End");
    app.press("Delete");
    undos(1);
    assert_eq!(app.string(LINES), "data 7.8 KB; readme.txt Undo will be deleted");
    let label = "document.querySelector('[aria-selected=true]').ariaLabel";
    assert_eq!(app.string(label), "readme.txt, will be deleted");
    assert_eq!(app.text("#open [data-text=about]"), "1 change, not saved yet");
    assert!(app.text("#said").contains("1 change, not saved yet"));
    assert_eq!((shown("#extract-to"), shown("#test")), (false.into(), false.into()));
    app.press_with("z", 2);
    undos(0);
    assert_eq!((shown("#extract-to"), shown("#discard")), (true.into(), false.into()));
    // What is picked, not the line that has the focus.
    app.click("#files > .folder .tick");
    app.wait("!document.querySelector('#delete').hidden");
    app.click("#delete");
    undos(1);
    assert_eq!(app.string(LINES), "data Undo will be deleted; readme.txt 5 B");
    assert_eq!(app.eval("document.activeElement.id"), "files");
    // Its content is still there to be seen, and one of it can stay.
    app.click("#files > .folder .name");
    app.wait("document.querySelector('#folder').textContent === 'data'");
    undos(2);
    assert_eq!(
        app.string("document.querySelector('.folder').ariaLabel"),
        "levels, folder, will be deleted"
    );
    app.click("#files > :last-child .undo");
    undos(1);
    assert_eq!(app.string(LINES), "levels Undo will be deleted; sound.ogg 2.9 KB");
    // Escape loses nothing.
    app.press("Escape");
    app.wait("document.querySelector('#save').open");
    assert_eq!(app.text("#save-title"), "Save the changes to MyGame.zipit?");
    assert_eq!(app.focus(), "Save changes");
    app.press("Escape");
    app.wait("!document.querySelector('#save').open");
    undos(1);
    app.click("#discard");
    undos(0);
    assert_eq!(app.text("#open .primary"), "Extract all");
    assert!(fs::read(&archive).unwrap() == before);
}

#[test]
fn closing_with_changes_asks_first() {
    let dir = Folder::new();
    let archive = dir.archive();
    let mut app = App::start(dir.path(), &[archive.as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    app.eval("document.querySelector('#files').focus()");
    app.press("Delete");
    app.wait("document.querySelector('.undo') !== null");
    app.close();
    app.wait("document.querySelector('#save').open");
    app.click("#save .quiet.aside");
    app.wait("!document.querySelector('#save').open");
    assert!(!app.has_ended());
    app.close();
    app.wait("document.querySelector('#save').open");
    app.click("#save .primary");
    until("the window to close", || app.has_ended().then_some(()));
    assert_eq!(Archive::open(&archive).unwrap().entries().len(), 1);
}

#[test]
fn an_archive_that_cant_be_changed_says_why() {
    let dir = Folder::new();
    let path = dir.sample("rar/rar5_win32.rar", "a.rar");
    let app = App::start(dir.path(), &[path.as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length > 2");
    let why = "Zipit can't change .rar files, because only WinRAR may create them.";
    assert_eq!(app.text("#fixed"), why);
    app.click("#files .tick");
    app.wait("document.querySelector('#open .primary').innerText !== 'Extract all'");
    app.eval("document.querySelector('#files').focus()");
    app.press("F2");
    app.press("Delete");
    let tools = "[...document.querySelectorAll('#tools button')].some((b) => b.offsetParent)";
    assert_eq!(app.eval(tools), false);
    assert_eq!(app.eval("document.querySelectorAll('.undo, .new-name').length"), 0);
}

const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn a_checksum_is_shown_copied_and_compared() {
    let dir = Folder::new();
    let file = dir.path().join("setup.exe");
    fs::write(&file, "abc").unwrap();
    let app = App::start(dir.path(), &["--checksum".as_ref(), file.as_ref()]);
    app.screen("checksum");
    assert_eq!(app.text("#checksum h1"), "Checksum");
    assert_eq!(app.text("#checksum [data-text=about]"), "setup.exe, 3 B");
    let sums = "[...document.querySelectorAll('#sums .sum')].filter((e) => e.offsetParent).map((e) => e.innerText).join()";
    assert_eq!(app.string(sums), SHA256);
    assert_eq!(app.eval("document.activeElement.id"), "compare");
    // The clipboard belongs to the user of this PC. A page may only use it if it is secure.
    app.eval("navigator.clipboard.writeText = async (text) => { window.copied = text; }");
    assert_eq!(app.eval("window.isSecureContext"), true);
    app.click("#sums button");
    app.wait("window.copied !== undefined");
    assert_eq!(app.string("window.copied"), SHA256);
    app.wait("document.querySelector('#said').textContent === 'Copied'");

    app.eval("document.querySelector('#compare').focus()");
    app.type_in(&SHA256[..63]);
    app.wait("document.querySelector('#match').textContent !== ''");
    assert_eq!(app.text("#match"), "This isn't a complete checksum.");
    app.type_in(&SHA256[63..]);
    app.wait("document.querySelector('#match').textContent.includes('The same')");
    assert_eq!(app.text("#match"), "✓ The same. This is exactly the file it should be.");
    assert_eq!(app.eval("document.querySelector('#match').getAttribute('role')"), "status");
    app.eval("document.querySelector('#compare').select()");
    app.type_in("900150983cd24fb0d6963f7d28e17f73");
    app.wait("document.querySelector('#match').textContent.includes('Different')");
    assert_eq!(app.text("#match"), "✗ Different MD5. The file is damaged, or it is another one.");
    app.eval("document.querySelector('#compare').select()");
    app.type_in("900150983cd24fb0d6963f7d28e17f72");
    app.wait("document.querySelector('#match').textContent.includes('same')");
    let weak = "✓ The same MD5. The file isn't damaged, but MD5 can't show if someone changed it on purpose.";
    assert_eq!(app.text("#match"), weak);

    assert_eq!(app.text("#more-sums"), "Show SHA-1, MD5, SHA-512, CRC-32 and BLAKE3");
    app.click("#more-sums");
    assert_eq!(app.eval(&format!("{sums}.split(',').length")), 6);
    assert_eq!(app.focus(), "Copy SHA-1");
    app.press("Escape");
    app.screen("start");
}

#[test]
fn several_checksums_are_a_list() {
    let dir = Folder::new();
    let files = ["a.txt", "b.txt"].map(|name| dir.path().join(name));
    fs::write(&files[0], "abc").unwrap();
    let app =
        App::start(dir.path(), &["--checksum".as_ref(), files[0].as_ref(), files[1].as_ref()]);
    app.screen("checksum");
    assert_eq!(app.text("#checksum [data-text=about]"), "2 files, 3 B");
    let list = app.text("#sum-list");
    assert!(list.starts_with(&format!("a.txt\n{SHA256}\nb.txt\n")), "{list}");
    assert_eq!(app.eval("!!document.querySelector('#compare').offsetParent"), false);
    app.click("#checksum .primary");
    app.screen("start");
}

/// Real files can't be dropped here, so this only pretends that the question came.
#[test]
fn the_safe_answer_is_the_main_button() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[]);
    app.screen("start");
    let ask = |choices: &str| {
        app.eval(&format!(
            "hear({{ is: 'asking', title: 'x', examples: ['a'], choices: {choices} }})"
        ));
        app.screen("asking");
        app.string("[...document.querySelectorAll('#asking button')].filter((b) => b.offsetParent).map((b) => b.innerText + (b.className === 'primary' ? '!' : '')).join()")
    };
    assert_eq!(ask("['keepBoth', 'keepMine', 'replace']"), "Cancel,Replace,Keep mine,Keep both!");
    assert_eq!(app.focus(), "Keep both");
    assert_eq!(ask("['keepMine', 'replace']"), "Cancel,Replace,Keep mine!");
}

/// As if it had been there for an hour.
fn make_old(folder: &Path) {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000; // for folders
    let hour = std::time::SystemTime::now() - Duration::from_secs(3600);
    let folder =
        File::options().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(folder).unwrap();
    folder.set_times(fs::FileTimes::new().set_created(hour)).unwrap();
}

#[test]
fn files_that_were_looked_at_are_deleted() {
    let dir = Folder::new();
    let archive = dir.archive();
    let looks = dir.path().join("settings/zipit-looks");
    // Left by a window that crashed.
    let old = dir.write("settings/zipit-looks/1/1/old.txt", b"old");
    let mut permissions = fs::metadata(&old).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&old, permissions).unwrap();
    dir.write("settings/zipit-looks/1/1.note", br#"{"file":"a/old.txt","from":"D:\\"}"#);
    dir.write("settings/zipit-looks/1/in-use", b"");
    make_old(&looks.join("1/1"));
    make_old(&looks.join("1"));
    let mut app = App::start(dir.path(), &[archive.as_ref()]);
    app.screen("open");
    until("the old file to be deleted", || (!looks.join("1").exists()).then_some(()));
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let file = app.place("#files > :last-child .name");
    app.click_at(file, 1);
    app.click_at(file, 2);
    let shown = dir.path().join("settings/shown");
    let shown = until("the file", || fs::read_to_string(&shown).ok().filter(|t| !t.is_empty()));
    let folder = Path::new(&shown).parent().unwrap();
    make_old(folder);
    make_old(folder.parent().unwrap());
    app.wait("!document.querySelector('#open').hidden");
    app.close();
    until("the window to close", || app.has_ended().then_some(()));
    assert!(!looks.exists());
}

#[test]
fn an_archive_is_tested() {
    let dir = Folder::new();
    let archive = dir.archive();
    let app = App::start(dir.path(), &[archive.as_ref()]);
    app.screen("open");
    app.click("#test");
    app.screen("tested");
    assert_eq!(app.text("#tested h1"), "Everything in this archive is fine");
    assert_eq!(app.text("#tested [data-text=about]"), "3 files, 7.8 KB tested");
    assert_eq!(app.focus(), "Back");
    app.press("Enter");
    app.screen("open");
    drop(app);
    let mut data = fs::read(&archive).unwrap();
    data[40] ^= 1;
    fs::write(&archive, data).unwrap();
    let app = App::start(dir.path(), &["--test".as_ref(), archive.as_ref()]);
    app.screen("tested");
    assert!(app.text("#tested h1").ends_with(" a problem"), "{}", app.seen());
    assert!(app.text("#problems").contains("damaged"), "{}", app.seen());
    assert!(!dir.path().join("MyGame").exists());
}

#[test]
fn a_password_is_asked_for() {
    let dir = Folder::new();
    let path = dir.sample("zip/nanazip-password-aes.zip", "a.zip");
    let app = App::start(dir.path(), &[path.as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length > 2");
    assert_eq!(app.eval("document.activeElement.id"), "password");
    assert_eq!(app.string("document.activeElement.labels[0].innerText"), "Password");
    assert_eq!(app.text("#open .primary"), "Extract all");
    let kind = || app.string("document.querySelector('#password').type");
    let problem = || app.text("#wrong");
    assert_eq!((kind(), problem()), ("password".into(), String::new()));
    app.press("Enter");
    app.wait("document.querySelector('#wrong').innerText !== ''");
    assert_eq!(problem(), "Enter the password first");
    app.type_in("wrong one");
    app.press("Enter");
    app.wait("document.querySelector('#wrong').innerText === 'That password is wrong'");
    // It can be typed again right away, or be looked at.
    assert_eq!(app.eval("document.activeElement.id"), "password");
    assert_eq!(app.string("document.activeElement.getAttribute('aria-describedby')"), "wrong");
    assert!(!dir.path().join("a").exists());
    app.click("#reveal");
    assert_eq!((kind(), app.text("#reveal")), ("text".into(), "Hide".into()));
    app.click("#reveal");
    assert_eq!((kind(), app.text("#reveal")), ("password".into(), "Show".into()));
    app.eval("document.querySelector('#password').focus()");
    app.eval("document.querySelector('#password').select()");
    app.type_in("correct horsee");
    // Another folder was chosen meanwhile.
    app.eval("hear({ is: 'open', title: 'a.zip', about: '', dest: 'D:\\\\x', action: 'Extract all', lock: 'files', wrong: false })");
    assert_eq!(app.text("#extract-to .path"), r"D:\x");
    assert_eq!(app.eval("document.querySelector('#password').value"), "correct horsee");
    app.press("End");
    // This belongs to the text, not to the list.
    app.press("Backspace");
    app.press("Enter");
    app.screen("done");
    assert!(dir.path().join("a/notes.txt").is_file());
    // The page forgets it.
    assert_eq!(app.eval("document.querySelector('#password').value"), "");
}

#[test]
fn an_archive_with_hidden_names_is_opened_with_its_password() {
    let dir = Folder::new();
    let path = dir.sample("7z/nanazip-password-hidden.7z", "a.7z");
    let app = App::start(dir.path(), &[path.as_ref()]);
    app.screen("open");
    assert_eq!(app.text("#open [data-text=about]"), "Enter its password to see what is inside.");
    assert_eq!(app.text("#open .primary"), "Open");
    let shown =
        |id: &str| app.eval(&format!("!!document.querySelector('#open {id}').offsetParent"));
    assert_eq!(
        (shown("#files"), shown(".dest"), shown("#password")),
        (false.into(), false.into(), true.into())
    );
    app.type_in("wrong one");
    app.press("Enter");
    app.wait("document.querySelector('#wrong').innerText === 'That password is wrong'");
    // What is typed now replaces the wrong one.
    app.type_in("correct horse");
    app.press("Enter");
    app.wait("document.querySelectorAll('#files > *').length > 2");
    assert_eq!(
        (shown("#files"), shown(".dest"), shown("#password")),
        (true.into(), true.into(), false.into())
    );
    assert_eq!(app.text("#open .primary"), "Extract all");
    assert_eq!(app.focus(), "Extract all");
    app.press("Enter");
    app.screen("done");
    assert!(dir.path().join("a/notes.txt").is_file());
}

#[test]
fn long_lists_continue_while_scrolling() {
    let dir = Folder::new();
    let entry = |i: u32| Entry {
        path: format!("{i:05}"),
        kind: EntryKind::File { size: 0, runs: vec![] },
        modified_ns: 0,
        readonly: false,
        hidden: false,
    };
    let path = handmade(&dir, (0..1100).map(entry).collect());
    let app = App::start(dir.path(), &[path.as_ref()]);
    app.wait("document.querySelectorAll('#files > *').length === 500");
    app.eval("document.querySelector('#files').focus()");
    for shown in [1000, 1100] {
        app.press("End");
        app.wait(&format!("document.querySelectorAll('#files > *').length === {shown}"));
    }
    app.press("End");
    app.wait("document.querySelector('[aria-selected=true] .name').textContent === '01099'");
}

/// An archive that Windows itself couldn't have the files for.
fn handmade(dir: &Folder, entries: Vec<Entry>) -> PathBuf {
    let path = dir.path().join("handmade.zipit");
    let mut file = File::create(&path).unwrap();
    write_header(&mut file).unwrap();
    write_index(&mut file, &Index { blocks: vec![], chunks: vec![], entries }, 16).unwrap();
    path
}

#[test]
fn hostile_names_are_only_text() {
    let dir = Folder::new();
    let name = "<img src=x onerror=document.title='hacked'>.txt";
    let kind = EntryKind::File { size: 0, runs: vec![] };
    let entry = Entry { path: name.into(), kind, modified_ns: 0, readonly: false, hidden: false };
    let app = App::start(dir.path(), &[handmade(&dir, vec![entry]).as_ref()]);
    app.screen("open");
    app.wait("document.querySelector('#files .name') !== null");
    assert_eq!(app.string("document.querySelector('#files .name').textContent"), name);
    app.press("Enter");
    app.screen("done");
    assert!(app.seen().contains("Finished, but 1 file was left out"), "{}", app.seen());
    assert!(app.seen().contains(name), "{}", app.seen());
    assert_eq!(app.eval("document.querySelectorAll('img').length"), 0);
    assert_eq!(app.eval("document.title"), "zipit");
    // Even if such a name became part of the page, it couldn't run anything.
    app.eval("document.querySelector('#lines').innerHTML = `<img src=x onerror=\"document.title='hacked'\">`");
    sleep(Duration::from_millis(300));
    assert_eq!(app.eval("document.title"), "zipit");
}

#[test]
fn left_out_files_are_listed() {
    let dir = Folder::new();
    let folder = dir.game();
    let locked = folder.join("readme.txt");
    let _open = File::options().read(true).share_mode(0).open(&locked).unwrap();
    let app = App::start(dir.path(), &[folder.as_ref()]);
    app.screen("pack");
    app.press("Enter");
    app.screen("done");
    let seen = app.seen();
    assert!(seen.contains("Finished, but 1 file was left out"), "{seen}");
    assert!(seen.contains(locked.to_str().unwrap()), "{seen}");
    assert!(!seen.contains("Checked"), "{seen}");
}

#[test]
fn existing_files_are_asked_about() {
    let dir = Folder::new();
    let archive = dir.archive();
    dir.write("MyGame/data/levels/1.dat", b"mine");
    dir.write("MyGame/data/sound.ogg", b"mine");
    dir.write("MyGame/readme.txt", b"mine");
    let app = App::start(dir.path(), &[archive.as_ref()]);
    app.screen("open");
    app.press("Enter");
    app.screen("asking");
    assert_eq!(app.text("#asking h1"), "3 files already exist");
    assert!(app.text("#examples").contains(r"data\levels\1.dat"), "{}", app.text("#examples"));
    let buttons = "[...document.querySelectorAll('#asking button')].filter((b) => b.offsetParent).map((b) => b.innerText).join()";
    assert_eq!(app.string(buttons), "Cancel,Replace,Keep mine");
    assert_eq!(app.focus(), "Keep mine");
    app.press("Escape");
    app.screen("open");
    app.press("Enter");
    app.screen("asking");
    app.press("Enter");
    app.screen("done");
    assert!(app.seen().contains("3 files stayed as they were."), "{}", app.seen());
    assert_eq!(fs::read(dir.path().join("MyGame/readme.txt")).unwrap(), b"mine");
}

#[test]
fn closing_during_work_asks_first() {
    let dir = Folder::new();
    let mut app = App::start(dir.path(), &[dir.slow(60).as_ref()]);
    app.screen("pack");
    app.click("[data-mode=max]");
    app.click("#pack .primary");
    app.screen("working");
    assert_eq!(app.text("#working h1"), "Packing slow.txt");
    app.close();
    app.wait("document.querySelector('#stop').open");
    assert_eq!(app.text("#stop-title"), "Stop packing?");
    assert_eq!(app.focus(), "Keep going");
    app.press("Escape");
    app.wait("!document.querySelector('#stop').open");
    app.wait("document.querySelector('#bar').getAttribute('aria-valuenow') >= 3");
    assert!(!app.has_ended());
    // Escape alone never throws work away.
    app.press("Escape");
    app.close();
    app.wait("document.querySelector('#stop').open");
    app.click("[data-call=stop_and_close]");
    until("the window to close", || app.has_ended().then_some(()));
    assert!(!dir.path().join("slow.zipit").exists());
    let left = |name: &OsStr| name.to_string_lossy().contains("zipit-part");
    assert!(!fs::read_dir(dir.path()).unwrap().any(|e| left(&e.unwrap().file_name())));
}

#[test]
fn an_archive_is_deleted_on_the_way_if_the_user_wants_it() {
    let dir = Folder::new();
    let archive = dir.archive();
    let pretend = [("ZIPIT_TEST_NEEDED", "9000000000"), ("ZIPIT_TEST_FREE", "400000000")];
    let app = App::start_with(dir.path(), &[archive.as_ref()], &pretend);
    app.screen("open");
    app.click("#open .primary");
    app.screen("tight");
    assert_eq!(app.focus(), "Cancel");
    let said = app.string("document.querySelector('#said').textContent");
    assert!(said.contains("There isn't enough space") && said.contains("is gone"), "{said}");
    app.press("Escape");
    app.screen("open");
    assert!(archive.exists());
    app.click("#open .primary");
    app.screen("tight");
    // The smallest window with everything twice as large.
    let size = json!({ "width": 280, "height": 210, "deviceScaleFactor": 2, "mobile": false });
    app.send("Emulation.setDeviceMetricsOverride", size);
    let wide = "document.querySelector('#tight').scrollWidth <= innerWidth";
    assert_eq!(app.eval(wide), true);
    app.press("Tab");
    app.eval("document.querySelector('[data-call=tight]').focus()");
    assert_eq!(app.focus(), "Extract and delete the archive as it goes");
    app.press("Enter");
    app.screen("done");
    assert!(app.seen().contains("The archive is deleted."), "{}", app.seen());
    assert!(!archive.exists());
    assert_eq!(fs::read(dir.path().join("MyGame/readme.txt")).unwrap(), b"hello");
}

#[test]
fn a_partly_extracted_archive_shows_only_what_is_possible() {
    use zipit_core::drain::{After, Settings, drain_with};
    let dir = Folder::new();
    let archive = dir.archive();
    let opened = Archive::open(&archive).unwrap();
    let stop_at = Some((0, After::Note));
    let settings = Settings { round: 1, stop_at, ..Settings::default() };
    drain_with(&opened, &dir.path().join("MyGame"), false, &(), &settings).unwrap_err();
    drop(opened);
    let app = App::start(dir.path(), &[archive.as_ref()]);
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let seen = app.seen();
    assert!(seen.contains("Partly extracted, "), "{seen}");
    for gone in ["Test", "Change", "Add files"] {
        assert!(!seen.contains(gone), "{gone}: {seen}");
    }
    assert_eq!(app.focus(), "Continue");
    app.eval("document.querySelector('#files').focus()");
    app.press(" ");
    app.press_with("a", 2);
    assert_eq!(app.eval("document.querySelectorAll('[aria-checked=true]').length"), 0);
    app.click("#open .primary");
    app.screen("done");
    assert!(!archive.exists());
}

#[test]
fn progress_moves_and_can_be_heard() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.slow(3).as_ref()]);
    app.screen("pack");
    // Notes everything the page says, and how the bar moves.
    app.eval(
        "window.heard = []; window.moved = [];
         new MutationObserver(() => heard.push(document.querySelector('#said').textContent))
             .observe(document.querySelector('#said'), { childList: true });
         new MutationObserver(() => moved.push(+document.querySelector('#bar').ariaValueNow))
             .observe(document.querySelector('#bar'), { attributeFilter: ['aria-valuenow'] });",
    );
    app.click("#pack .primary");
    app.screen("done");
    assert_eq!(app.string("document.querySelector('#bar').getAttribute('role')"), "progressbar");
    let numbers = |list: &str| -> Vec<f64> { serde_json::from_value(app.eval(list)).unwrap() };
    let moved = numbers("moved");
    assert!(moved.is_sorted() && moved.len() > 5 && moved.last() == Some(&100.0), "{moved:?}");
    let heard = numbers("heard.filter((s) => s.endsWith('%')).map(parseFloat)");
    assert!(heard.len() >= 2 && heard.windows(2).all(|two| two[1] >= two[0] + 10.0), "{heard:?}");
}

#[test]
fn every_button_can_be_reached_and_has_a_name() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[dir.archive().as_ref()]);
    // The names of the next buttons after the settings button.
    let after_settings = |n: usize| -> Vec<String> {
        app.eval("document.querySelector('#settings').focus()");
        let next = |_| {
            app.press("Tab");
            app.focus()
        };
        (0..n).map(next).collect()
    };
    app.screen("open");
    app.wait("document.querySelectorAll('#files > *').length === 2");
    let names = after_settings(8);
    assert_eq!(names[..4], ["Minimize", "Close", "Add files", "Contents"]);
    assert_eq!(names[4..], ["Change where to extract", "Test", "Cancel", "Extract all"]);
    // Also in a line of the list.
    app.eval("document.querySelector('#files').focus()");
    app.press("Delete");
    app.wait("document.querySelectorAll('.undo').length === 1");
    let names = after_settings(7);
    assert_eq!(
        names[2..],
        ["Add files", "Contents", "Undo data", "Discard changes", "Save changes"]
    );
    app.click("#discard");
    app.wait("document.querySelectorAll('.undo').length === 0");
    app.click("#open [data-call=home]");
    app.screen("start");
    let names = after_settings(4);
    assert!(names[2].starts_with("Drop files or a folder"), "{names:?}");
    assert_eq!(names[3], "Choose a folder");
    let unnamed = "[...document.querySelectorAll('button')].filter((b) => !(b.ariaLabel || b.textContent.trim())).length";
    assert_eq!(app.eval(unnamed), 0);
}

#[test]
fn themes_are_chosen_and_remembered() {
    let dir = Folder::new();
    {
        let app = App::start(dir.path(), &[]);
        app.screen("start");
        app.click("#settings");
        app.wait("!document.querySelector('#themes').hidden");
        assert_eq!(app.text("[data-pick][aria-pressed=true]"), "Match Windows");
        app.press("Escape");
        app.wait("document.querySelector('#themes').hidden");
        app.click("#settings");
        app.click("[data-pick=pine]");
        app.wait("document.documentElement.dataset.theme === 'pine'");
        until("the settings", || {
            let text = fs::read_to_string(dir.path().join("settings/settings.json")).ok()?;
            text.contains("pine").then_some(())
        });
    }
    let app = App::start(dir.path(), &[]);
    assert_eq!(app.string("document.documentElement.dataset.theme"), "pine");
    let colour = "getComputedStyle(document.body).backgroundColor";
    assert_eq!(app.string(colour), "rgb(18, 32, 27)");
}

/// Windows' settings aren't opened in tests, only noted.
#[test]
fn being_the_default_app_is_offered_once() {
    let page = "ms-settings:defaultapps?registeredAppUser=zipit";
    let question = "Open .zip, .7z, .rar and other archives with zipit?";
    for (answer, said) in
        [("#choose-default", "Pick zipit for each type you want."), ("#no-default", "")]
    {
        let dir = Folder::new();
        let shown = dir.path().join("settings/shown");
        {
            // Not before it is installed.
            let app = App::start(dir.path(), &[]);
            app.screen("start");
            assert!(!app.seen().contains(question), "{}", app.seen());
        }
        dir.write("settings/installed", b"");
        {
            let app = App::start(dir.path(), &[]);
            app.screen("start");
            assert!(app.seen().contains(question), "{}", app.seen());
            app.click(answer);
            app.wait(&format!(
                "!document.querySelector('#start').innerText.includes('{question}')"
            ));
            app.wait(&format!("document.querySelector('#ask-text').textContent === '{said}'"));
            // The keyboard goes on from there.
            app.wait("document.activeElement.matches('.drop')");
            assert_eq!(
                app.eval("document.querySelector('#choose-default')?.offsetParent"),
                Value::Null
            );
            until("the settings", || {
                let text = fs::read_to_string(dir.path().join("settings/settings.json")).ok()?;
                text.contains("true").then_some(())
            });
            let opened = fs::read_to_string(&shown).unwrap_or_default();
            assert_eq!(opened, if said.is_empty() { "" } else { page });
            // Choosing a theme doesn't forget it.
            app.click("#settings");
            app.click("[data-pick=pine]");
            until("the theme", || {
                let text = fs::read_to_string(dir.path().join("settings/settings.json")).ok()?;
                text.contains("pine").then_some(())
            });
        }
        let _ = fs::remove_file(&shown);
        let app = App::start(dir.path(), &[]);
        app.screen("start");
        assert!(!app.seen().contains(question), "{}", app.seen());
        // It stays in the menu.
        app.click("#settings");
        app.click("#default-app");
        until("Windows' settings", || (fs::read_to_string(&shown).ok()? == page).then_some(()));
        app.wait("document.querySelector('#menu-note').innerText === 'Pick zipit for each type you want.'");
    }
}

#[test]
fn if_windows_settings_dont_open_the_question_comes_again() {
    let dir = Folder::new();
    dir.write("settings/installed", b"");
    // What would be opened can't be noted here.
    dir.write("settings/shown/in-the-way", b"");
    for _ in 0..2 {
        let app = App::start(dir.path(), &[]);
        app.screen("start");
        assert!(app.seen().contains("other archives with zipit?"), "{}", app.seen());
        app.click("#choose-default");
        app.wait("document.querySelector('#ask-text').textContent.includes('denied')");
    }
}

#[test]
fn the_name_in_the_corner_starts_with_the_logo() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[]);
    let logo = "document.querySelector('.bar .logo')";
    let at = |side: &str| {
        app.eval(&format!("{logo}.querySelector('svg').getBoundingClientRect().{side}")).as_f64()
    };
    assert_eq!(["left", "top", "width", "height"].map(at), [16.0, 10.0, 20.0, 20.0].map(Some));
    // The drawing is the Z.
    assert_eq!(app.text(".bar .logo"), "ipit");
    assert_eq!(app.string(&format!("{logo}.getAttribute('role') + {logo}.ariaLabel")), "imgzipit");
    // The same drawing as the icon in the taskbar.
    let icon = include_str!("../../../assets/icon/app.svg");
    for part in ["path", "rect"] {
        let html = app.string(&format!("{logo}.querySelector('{part}').outerHTML"));
        for value in html.split('"').skip(1).step_by(2) {
            assert!(icon.contains(&format!("\"{value}\"")), "{value} of {html}");
        }
    }
    // The window can still be moved there.
    let hit = "document.elementFromPoint(26, 20).hasAttribute('data-tauri-drag-region')";
    assert_eq!(app.eval(hit), true);
}

#[test]
fn about_shows_the_version_and_the_licences() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[]);
    app.screen("start");
    app.click("#settings");
    app.click("#about-zipit");
    app.wait("document.querySelector('#about').open");
    assert!(app.text("#about").contains(env!("CARGO_PKG_VERSION")));
    // This build isn't installed, so the files beside it are missing.
    for link in ["licence", "notices"] {
        app.click(&format!("[data-show={link}]"));
        app.wait("document.querySelector('#about-problem').textContent.includes('is missing')");
        app.eval("document.querySelector('#about-problem').textContent = ''");
    }
    app.press("Escape");
    app.wait("!document.querySelector('#about').open");
    app.screen("start");
}

/// By itself, the browser component asks Microsoft for settings, the internet for DNS
/// servers and the local network for a proxy, all of it in the first moment.
#[test]
fn nothing_is_sent_anywhere() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[]);
    app.screen("start");
    sleep(Duration::from_secs(2));
    assert_eq!(asked_for(app, &dir), Vec::<String>::new());
}

#[test]
fn opening_and_extracting_sends_nothing_anywhere() {
    std::thread::scope(|threads| {
        for (from, name) in [
            ("v1-balanced.zipit", "a.zipit"),
            ("zip/explorer.zip", "a.zip"),
            ("7z/nanazip-lzma2.7z", "a.7z"),
            ("rar/rar5_win32.rar", "a.rar"),
            ("tar/windows.tar.gz", "a.tar.gz"),
        ] {
            threads.spawn(move || {
                let dir = Folder::new();
                let app = App::start(dir.path(), &[dir.sample(from, name).as_ref()]);
                app.screen("open");
                app.press("Enter");
                app.screen("done");
                assert_eq!(asked_for(app, &dir), Vec::<String>::new(), "{name}");
            });
        }
    });
}

/// Closes the window and lists every address it asked for that isn't its own.
fn asked_for(mut app: App, dir: &Folder) -> Vec<String> {
    app.click("[data-call=close]");
    until("the window to close", || app.process.try_wait().unwrap());
    // The browser component ends a moment later and completes its log.
    let log: Value = until("the network log", || {
        serde_json::from_slice(&fs::read(dir.path().join("network.json")).ok()?).ok()
    });
    let mut asked = Vec::new();
    for event in log["events"].as_array().unwrap() {
        let text = event.to_string();
        let host = event["params"]["host"].as_str().filter(|host| !host.contains("://"));
        for address in text.split("://").skip(1).chain(host) {
            let end = |c: char| !c.is_alphanumeric() && !"-.~".contains(c);
            let host = address.split(end).next().unwrap();
            // Names under localhost are answered by the app itself, and "~notfound" is what
            // every name that is looked up turns into.
            if !host.is_empty() && !host.ends_with("localhost") && host != "~notfound" {
                asked.push(format!("{host} in {text}"));
            }
        }
    }
    assert!(log["events"].to_string().contains("http://tauri.localhost/app.js"));
    asked
}

/// If the browser component crashes, it would send a report to Microsoft.
#[test]
fn crashes_are_not_reported_to_anyone() {
    let dir = Folder::new();
    let _app = App::start(dir.path(), &[]);
    let list = "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | \
                ForEach-Object CommandLine";
    let list = Command::new("powershell.exe").args(["-NoProfile", "-Command", list]).output();
    let list = String::from_utf8_lossy(&list.unwrap().stdout).into_owned();
    let folder = dir.path().file_name().unwrap().to_str().unwrap();
    let mine: Vec<_> = list.lines().filter(|line| line.contains(folder)).collect();
    assert!(!mine.is_empty(), "{list}");
    let off = |line: &&str| line.contains("--edge-webview-disable-crash-reporting=1");
    assert!(mine.iter().any(off), "{mine:#?}");
}

#[test]
fn everything_fits_with_very_large_text() {
    let dir = Folder::new();
    let archive = dir.archive();
    dir.write("MyGame/readme.txt", b"mine");
    let app = App::start(dir.path(), &[archive.as_ref()]);
    // The smallest window, with everything twice as large.
    let size = json!({ "width": 280, "height": 210, "deviceScaleFactor": 2, "mobile": false });
    app.send("Emulation.setDeviceMetricsOverride", size);
    app.screen("open");
    app.click("#open .primary");
    app.screen("asking");
    app.click("#asking [data-answer=replace]");
    app.screen("done");
    app.click("#done .quiet");
    app.screen("start");
    app.click("#settings");
    app.click("[data-pick=pine]");
    let wide = "document.querySelector('.screen:not([hidden])').scrollWidth <= innerWidth";
    assert_eq!(app.eval(wide), true);
    drop(app);
    let app = App::start(dir.path(), &["--pack".as_ref(), archive.as_ref()]);
    app.send(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 280, "height": 210, "deviceScaleFactor": 2, "mobile": false }),
    );
    app.screen("pack");
    assert_eq!(app.eval(wide), true);
    app.click("#show-options");
    app.screen("options");
    app.click("[data-kind=sevenZip]");
    app.click("[data-split=other]");
    app.type_in("1 GB");
    app.click("#recycle");
    app.click("#recycle");
    assert_eq!(app.eval(wide), true);
    app.click("#options .primary");
    app.screen("pack");
    assert_eq!(app.eval(wide), true);
    app.click("[data-mode=fast]");
    app.click("#pack .primary");
    app.screen("done");
    drop(app);
    let locked = dir.sample("zip/nanazip-password-aes.zip", "locked.zip");
    let app = App::start(dir.path(), &[locked.as_ref()]);
    app.send(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 280, "height": 210, "deviceScaleFactor": 2, "mobile": false }),
    );
    app.screen("open");
    // The page stays where it is when the list appears. Otherwise, a click could miss.
    app.eval("openFolder('')");
    app.wait("document.querySelector('#files > *') !== null");
    assert_eq!(app.eval("document.querySelector('#open').scrollTop"), 0);
    app.click("#open .primary");
    app.wait("document.querySelector('#wrong').innerText !== ''");
    assert_eq!(app.eval(wide), true);
    app.click("#reveal");
    app.click("#password");
    app.type_in("correct horse");
    app.click("#open .primary");
    app.screen("done");
}

#[test]
fn reading_can_be_cancelled() {
    let dir = Folder::new();
    let app = App::start(dir.path(), &[]);
    app.screen("start");
    // Real folders are read faster than this test can look, so it only pretends.
    app.eval("hear({ is: 'reading', title: 'many' })");
    assert_eq!(app.string("document.querySelector('.screen:not([hidden])').id"), "start");
    app.screen("reading");
    assert_eq!(app.text("#reading [data-text=title]"), "many");
    app.click("#reading button");
    app.screen("start");
}

/// Run with `cargo test -p zipit-app --test window pictures -- --ignored`, and with
/// ZIPIT_PICTURES set to a folder.
#[test]
#[ignore = "only makes pictures of every screen in every theme"]
fn pictures() {
    let out = PathBuf::from(std::env::var_os("ZIPIT_PICTURES").expect("ZIPIT_PICTURES is not set"));
    fs::create_dir_all(&out).unwrap();
    let dir = Folder::new();
    dir.write("MyGame/Engine.dll", &[1; 64 << 20]);
    dir.write("MyGame/Audio/a.ogg", &[2; 61 << 20]);
    let app = App::start(dir.path(), &[dir.archive().as_ref()]);
    app.wait("document.querySelectorAll('#files > *').length === 4");
    let screens = [
        // Not where this test really is, because the pictures are shown to others.
        ("open", r"hear({ is: 'open', title: 'MyGame.zipit', about: '5 files, 125 MB when extracted', dest: 'D:\\Games\\MyGame', action: 'Extract all', lock: 'none', wrong: false })"),
        ("picked", "files.children[0].querySelector('.tick').click(); files.children[2].querySelector('.tick').click();
                    files.children[1].ariaChecked = 'mixed'"),
        ("renaming", "files.children[3].querySelector('.tick').click(); editName(files.children[3])"),
        ("changes", "(async () => { await call('pick', { path: '', on: false }); await call('rename', { path: 'Audio', name: 'Music' }); await call('delete', { path: 'data' }); await call('delete', { path: 'readme.txt' }); await new Promise((r) => setTimeout(r, 500)); })()"),
        ("save", "hear({ is: 'askToSave', title: 'Save the changes to MyGame.zipit?' })"),
        ("fixed", r"$('save').close(); hear({ is: 'open', title: 'MyGame.rar', about: '3 files, 125 MB when extracted', dest: 'D:\\Games\\MyGame', action: 'Extract all', lock: 'none', wrong: false,
                        canChange: 'Zipit can\'t change .rar files, because only WinRAR may create them.' })"),
        ("refused", "$('refused').textContent = 'There is something called data already.'; $('fixed').textContent = ''; $('tools').hidden = false"),
        ("password", r"hear({ is: 'open', title: 'MyGame.7z', about: '3 files, 125 MB when extracted', dest: 'D:\\Games\\MyGame', action: 'Extract all', lock: 'files', wrong: false })"),
        ("wrong", r"hear({ is: 'open', title: 'MyGame.7z', about: '3 files, 125 MB when extracted', dest: 'D:\\Games\\MyGame', action: 'Extract all', lock: 'files', wrong: true })"),
        ("hidden", "hear({ is: 'open', title: 'MyGame.7z', about: 'Enter its password to see what is inside.', dest: '', action: 'Open', lock: 'names', wrong: false })"),
        ("start", "hear({ is: 'start', ask: false })"),
        ("ask", "hear({ is: 'start', ask: true })"),
        ("pack", r"hear({ is: 'pack', title: 'MyGame', about: '48.2 GB in 12,418 files', note: '', chosen: '', dest: 'D:\\Archives\\MyGame.zipit' })"),
        ("chosen", r"hear({ is: 'pack', title: 'MyGame', about: '48.2 GB in 12,418 files', note: '', dest: 'D:\\Archives\\MyGame.zipit',
                        chosen: 'With a password, in parts of 4 GB. The originals go to the recycle bin' })"),
        ("options", "openOptions(); $('new-password').value = $('again').value = 'correct horse'; document.querySelector('[data-split=\"4 GB\"]').click()"),
        ("options-problem", "$('again').value = 'x'; $('recycle').click(); document.querySelector('[data-split=other]').click(); $('done-options').click()"),
        ("options-tar", "document.querySelector('[data-kind=tarGz]').click()"),
        ("tight", r"hear({ is: 'tight', title: 'There isn\'t enough space', detail: '250 GB needed, 90 GB free. zipit can delete the archive bit by bit while it extracts. Then 71 GB is enough.',
                        warning: 'At the end the archive is gone, and not in the recycle bin. If you stop halfway, you can continue later.' })"),
        ("checking", "hear({ is: 'working', title: 'Checking MyGame.zipit', packing: false, note: 'Nothing is deleted before everything in it has been checked.', stop: 'Stop' });
                     hear({ is: 'progress', read: 38, packed: 38, left: 'About 5 min left', soFar: '95.0 GB of 250 GB' })"),
        ("draining", "hear({ is: 'working', title: 'Extracting MyGame.zipit', packing: false, note: 'The archive is deleted as it goes.', stop: 'Stop' });
                     hear({ is: 'progress', read: 43, packed: 43, left: 'About 50 min left', soFar: '108 GB of 250 GB' })"),
        ("stop-draining", "hear({ is: 'askToStop', title: 'Stop extracting?', detail: 'You can continue later. Keep the archive and the folder that ends in .zipit-part.' })"),
        ("partly", r"$('stop').close(); hear({ is: 'open', title: 'MyGame.zipit', about: 'Partly extracted, 43%', dest: 'D:\\Games\\MyGame', action: 'Continue', lock: 'none', wrong: false, partly: true,
                        canChange: 'What is extracted already is gone from this archive. Continue to get the rest.' })"),
        ("deleted", "hear({ is: 'done', big: '250 GB', about: '1,204 files extracted', percent: null,
                        lines: ['Checked: every extracted file is exactly as it was packed.', 'The archive is deleted.'], leftOut: [] })"),
        ("working", "hear({ is: 'working', stop: 'Cancel', title: 'Packing MyGame', packing: true, note: 'If everything is fine, the originals go to the recycle bin.' });
                     hear({ is: 'progress', read: 58, packed: 38, left: 'About 5 min left', soFar: '28.0 GB packed into 18.5 GB' })"),
        ("done", "hear({ is: 'done', big: '31.8 GB', about: 'was 48.2 GB, now 34% smaller', percent: 66,
                        lines: ['Checked: every file can be restored exactly.'], leftOut: [] })"),
        ("left-out", r"hear({ is: 'done', big: '31.8 GB', about: 'was 48.2 GB, now 34% smaller', percent: 66,
                        lines: ['Finished, but 1 file was left out'],
                        leftOut: [['D:\\Games\\MyGame\\save.lock', 'The process cannot access the file because it is being used by another process.']] })"),
        ("checksum", r"hear({ is: 'checksum', title: 'Checksum', about: 'zipit-setup.exe, 5.3 MB', files: [],
                         sums: [['SHA-256', 'fc90764f7d554604f0ae1332f887c57de20dc74d439e7eec597fab833b66a52f'], ['SHA-1', 'a9993e364706816aba3e25717850c26c9cd0d89d'],
                                ['MD5', '900150983cd24fb0d6963f7d28e17f72'], ['SHA-512', 'ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f'],
                                ['CRC-32', '352441c2'], ['BLAKE3', '6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85']] });
                         $('compare').value = 'FC90764F 7D554604 F0AE1332 F887C57D E20DC74D 439E7EEC'; $('match').textContent = '✓ The same. This is exactly the file it should be.'"),
        ("all sums", "$('more-sums').click()"),
        ("sum list", r"hear({ is: 'checksum', title: 'SHA-256 checksums', about: '2 files, 5.3 MB', sums: [],
                         files: [['zipit-setup.exe', 'fc90764f7d554604f0ae1332f887c57de20dc74d439e7eec597fab833b66a52f'], ['notes.txt', 'Windows doesn\'t allow this']] })"),
        ("asking", r"hear({ is: 'asking', title: '3 files already exist', choices: ['keepMine', 'replace'],
                        examples: ['data\\levels\\1.dat', 'data\\sound.ogg', 'readme.txt'] })"),
        ("tested", "hear({ is: 'tested', title: 'Everything in this archive is fine', about: '12,418 files, 48.2 GB tested', note: '', problems: [] })"),
        ("problems", r"hear({ is: 'tested', title: '2 files have a problem', about: '12,418 files, 48.2 GB tested',
                        note: 'Not every kind of damage can be seen, because files of this type don\'t always have checksums.',
                        problems: [['data/levels/1.dat', 'it is damaged'], ['data/sound.ogg', 'part of its data is missing']] })"),
        ("failed", r"hear({ is: 'failed', title: 'There isn\'t enough space', detail: '48.2 GB needed, 12.0 GB free.' })"),
        ("settings", "hear({ is: 'start', ask: false }); menu(true)"),
        ("about", "hear({ is: 'start', ask: false }); about()"),
        ("stop", "$('about').close(); hear({ is: 'working', title: 'Packing MyGame', packing: true, note: '', stop: 'Cancel' }); hear({ is: 'askToStop', title: 'Stop packing?', detail: 'What is unfinished will be deleted.' })"),
    ];
    for (name, script) in screens {
        app.eval(script);
        for theme in ["light", "dark", "midnight", "sand", "pine"] {
            app.eval(&format!("document.documentElement.dataset.theme = '{theme}'"));
            // Colours change over a moment.
            sleep(Duration::from_millis(200));
            let picture = app.send("Page.captureScreenshot", json!({ "format": "png" }));
            let picture = base64(picture["data"].as_str().unwrap());
            fs::write(out.join(format!("{name}-{theme}.png")), picture).unwrap();
        }
    }
}

fn base64(text: &str) -> Vec<u8> {
    let digit = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let text = text.trim_end_matches('=').as_bytes();
    let group = |four: &[u8]| {
        let bits = four.iter().fold(0u32, |bits, c| bits << 6 | u32::from(digit(*c)));
        let bits = bits << (6 * (4 - four.len()));
        bits.to_be_bytes()[1..four.len()].to_vec()
    };
    text.chunks(4).flat_map(group).collect()
}

/// Windows 10 may not have the browser component, and the version from the Store can't fetch it.
#[test]
fn without_the_browser_component_it_says_what_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let said = dir.path().join("said");
    let result = Command::new(env!("CARGO_BIN_EXE_zipit-app"))
        .env("ZIPIT_SETTINGS", dir.path().join("settings"))
        .env("ZIPIT_TEST_NO_BROWSER", &said)
        .status()
        .unwrap();
    assert!(result.success());
    let said = fs::read_to_string(said).unwrap();
    assert!(said.contains("needs Microsoft Edge WebView2"), "{said}");
    assert!(said.contains("https://go.microsoft.com/"), "{said}");
}
