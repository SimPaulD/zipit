# zipit Stage 2a: App and Installer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A zipit app you install with `zipit-setup.exe`, which packs and extracts `.zipit` archives in the approved window.

**Architecture:** A new crate, `zipit-app`, holds a Tauri 2 window. All decisions are made in plain Rust modules that know nothing about Tauri and are tested directly: what was dropped, what a job reports, settings, start arguments. The window is static HTML, CSS and JavaScript without a build step, and only shows what Rust sends it. NSIS makes the installer.

**Tech Stack:** Rust, `tauri` 2.13 with `tauri-build` 2.8, `tauri-plugin-dialog` 2.9, `tauri-plugin-opener` 2.7, `tauri-cli` 2.13, NSIS 3.13, WebView2 (part of Windows 11).

**Spec:** [docs/superpowers/specs/2026-12-23-zipit-design.md](../specs/2026-12-23-zipit-design.md), sections "The window", "Windows integration" and "Icon, installer, terms and signing". The look is [the mockup](../specs/2026-12-23-zipit-mockup.html).

**Stage 2 is three plans:** 2a, this one. 2b opens `.zip`, `.7z`, `.rar`, `.tar` and the others, registers them, and adds the question about the default app. 2c is the GitHub release. File types are registered only once zipit can open them, so 2a registers `.zipit` alone.

## Global Constraints

- "One main button per screen. No toolbars or tabs."
- Themes: Match Windows (default), Light, Dark, Midnight, Sand, Pine. "A theme is eight colours and nothing else." The values are those in the mockup.
- "Text must keep a contrast of at least 4.5 to 1."
- "Everything works by keyboard and has names for screen readers."
- "Existing files are never overwritten silently. The window asks."
- "Closing the window during work asks first."
- "If a file can't be read while packing, zipit continues, lists what it skipped, and never shows the result as fully successful."
- The app makes no network connections. The content security policy allows only the app's own files.
- Names from archives and disks reach the page only through `textContent`, never as HTML.
- Installer: current user, no administrator rights, publisher "zipit". Uninstalling never touches archives.
- `zipit-core` keeps its rules: it never prints, only `Sink` writes extracted files, and `unsafe` stays in `winfs.rs`.
- Nothing in the project names the user, their folders or this PC.

## Review Focus

1. **20 files selected in Explorer, then "Pack with zipit":** one window with 20 items, not 20 windows. Pinned in Task 7.
2. **A file name such as `<img src=x onerror=...>.txt` in an archive:** shown as text, runs nothing. Pinned in Task 6.
3. **A folder with 100,000 files:** the window stays responsive while it is read, and Cancel works. Pinned in Tasks 3 and 6.
4. **The disk fills up, or the USB stick is pulled out, halfway:** a clear message, no half archive left, and the window can be used again. Pinned in Task 4.
5. **Windows' text size at 200%, or a small laptop screen:** every button stays reachable. Pinned in Task 6.

## Files

```
assets/icon/app.svg, file.svg         the only drawings; every size is made from them
crates/zipit-core/src/names.rs        default names, moved out of the command line
crates/zipit-app/
  tauri.conf.json, build.rs           window, security policy, installer
  capabilities/main.json              what the page may ask Rust to do
  icons/                              made from assets/icon
  installer/terms.txt, hooks.nsh      Terms page; menu entries and file types
  src/main.rs                         starts Tauri, connects commands
  src/start.rs                        command line arguments, gathering several files
  src/view.rs                         what a screen shows
  src/jobs.rs                         runs one pack or extraction, reports, cancels
  src/settings.rs                     theme, remembered between starts
  src/words.rs                        sizes, times and error messages in plain words
  ui/index.html, app.css, themes.css, app.js
  tests/window.rs                     drives the real window
```

---

### Task 1: The app starts, with its icon

**Files:** Create `assets/icon/*.svg`, `crates/zipit-app/{Cargo.toml,build.rs,tauri.conf.json,capabilities/main.json,src/main.rs,ui/index.html}`, `icons/`. Modify `Cargo.toml` (dependencies, `license = "MIT"` for every crate).

**Interfaces:** Produces the binary `zipit-app.exe`, product name `zipit`, identifier `app.zipit.desktop`.

- [ ] **Step 1:** Save icon 1 from [the icon page](../specs/2026-12-23-zipit-icons.html) as `app.svg` and `file.svg`, 256 by 256.
- [ ] **Step 2:** `cargo tauri icon assets/icon/app.svg -o crates/zipit-app/icons`, and the same for `file.svg` into `icons/file`. Expected: `icon.ico` with 16, 24, 32, 48, 64 and 256 pixels in both. Look at the 16 pixel image: the Z is readable.
- [ ] **Step 3:** Window settings: 720 by 500, smallest 560 by 420, centered, no Windows title bar, with shadow, not maximizable. Policy: `default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:`. Capabilities: `core:default`, window minimize, close and drag, dialog open and save, nothing else.
- [ ] **Step 4:** `cargo run -p zipit-app` opens a window titled zipit with the icon in the taskbar. The engine's tests still pass.
- [ ] **Step 5:** Check that `zipit-app.exe` needs no `VCRUNTIME140.dll`.
- [ ] **Step 6:** Commit "start the app window".

### Task 2: Shared names and plain words

**Files:** Create `crates/zipit-core/src/names.rs`, `crates/zipit-app/src/words.rs`. Modify `crates/zipit-cli/src/main.rs` to use `names`.

**Interfaces:** Produces
- `zipit_core::names::default_archive(paths: &[PathBuf]) -> Option<PathBuf>`, `default_folder(archive: &Path) -> PathBuf`
- `words::size(u64) -> String`, `words::count(u64) -> String` ("12,418 files"), `words::left(seconds: u64) -> String`, `words::explain(&Error) -> Message`, `struct Message { title: String, detail: String }`

- [ ] **Step 1:** Move the command line's tests for default names to `names.rs`. Add: `default_folder("D:\\a.tar.gz")` is `D:\a`, `default_folder("D:\\noext")` is `D:\noext (extracted)`.
- [ ] **Step 2:** Tests for `words`: `left(40)` is "Less than a minute left", `left(61)` "About 1 min left", `left(7300)` "About 2 h left". `explain` gives every `Error` variant a title without technical words, such as "This archive is damaged" and "There isn't enough space". A `match` without a catch-all makes a new variant a compile error.
- [ ] **Step 3:** Run, see them fail, implement, run `cargo test -p zipit-core -p zipit-cli -p zipit-app`. Expected: pass.
- [ ] **Step 4:** Commit "share default names and wording".

### Task 3: What a dropped or opened file shows

**Files:** Create `crates/zipit-app/src/view.rs`.

**Interfaces:** Produces
```rust
pub enum Screen { Start, Pack(PackView), Open(ArchiveView) }
pub struct PackView { pub title: String, pub files: u64, pub bytes: u64, pub unreadable: u64, pub paths: Vec<PathBuf>, pub dest: PathBuf }
pub struct ArchiveView { pub title: String, pub path: PathBuf, pub files: u64, pub bytes: u64, pub dest: PathBuf }
pub struct Row { pub name: String, pub path: String, pub bytes: u64, pub folder: bool }
pub fn describe(paths: Vec<PathBuf>, progress: &dyn Progress) -> Result<Screen, Message>
pub fn rows(entries: &[Entry], folder: &str, from: usize) -> Vec<Row>   // at most 500
```
Consumes `scan`, `Archive::open`, `names`, `words`. `scan` asks `progress.cancelled()` for every item and then returns `Error::Cancelled`. `format::looks_like_archive` recognises an archive.

- [ ] **Step 1:** Tests:
  - one `.zipit` file gives `Open`; it is recognised by content, so a renamed archive opens too
  - an archive together with another file gives `Pack`, and so does one folder
  - two inputs: the title is "2 items"; one input: its name
  - a damaged archive gives the message "This archive is damaged"
  - `rows` lists folders first, then files, each by name, with folder sizes added up; `from: 500` continues the list
  - cancelling before a scan returns within 100 ms for a tree of 20,000 files
- [ ] **Step 2:** Run, see them fail, implement, pass, commit "describe what was dropped".

### Task 4: Jobs

**Files:** Create `crates/zipit-app/src/jobs.rs`. Modify `winfs.rs`: `keep_awake() -> impl Drop`, so that the PC doesn't fall asleep during work.

**Interfaces:** Produces
```rust
pub enum Job { Pack { paths: Vec<PathBuf>, mode: Mode, dest: PathBuf, overwrite: bool },
               Extract { archive: PathBuf, dest: PathBuf, only: Option<String>, existing: Existing } }
pub enum Event { Progress { done: u64, total: u64, packed: u64, seconds_left: Option<u64> },
                 Conflict { count: u64, examples: Vec<String> },   // at most 5
                 Finished(Summary), Failed(Message), Cancelled }
pub struct Summary { pub path: PathBuf, pub files: u64, pub before: u64, pub after: u64, pub kept: u64, pub skipped: Vec<(String, String)> }
impl Runner { pub fn start(&self, job: Job, send: impl Fn(Event) + Send + 'static) -> bool; pub fn cancel(&self); pub fn busy(&self) -> bool }
```

- [ ] **Step 1:** Tests:
  - pack, then extract: the trees are equal, and the last event is `Finished`
  - progress events come at most 10 times a second, `done` never goes down, and the last one reaches `total`
  - in Max, `done` moves at least every 2 seconds. The engine only reports whole blocks of 64 MB so far, so `codec::feed` must also report what it has passed on
  - `seconds_left` is `None` until 3 seconds and 2% have passed
  - an existing destination file gives `Conflict`, changes nothing, and works again with `Overwrite` or `Skip`
  - an archive that already exists gives `Conflict` for packing too, but `Error::OutputIsInput` gives `Failed`, because replacing would lose a file
  - a locked source file ends in `Finished` with one entry in `skipped`
  - `cancel` ends in `Cancelled` within a second and leaves no files
  - a second `start` while busy returns `false`
  - a panic in the engine becomes `Failed`, and `busy` is false afterwards
  - a destination that can't be created (a drive that doesn't exist) gives `Failed` with a plain message
- [ ] **Step 2:** Run, see them fail, implement, pass, commit "run jobs for the window".

### Task 5: Settings and start arguments

**Files:** Create `crates/zipit-app/src/{settings.rs,start.rs}`.

**Interfaces:** Produces
- `Settings { theme: Theme }`, `Settings::load(dir: &Path) -> Settings`, `save(&self, dir: &Path) -> io::Result<()>`; stored in `%APPDATA%\zipit\settings.json`
- `enum Start { Empty, Open(Vec<PathBuf>), Pack(Vec<PathBuf>), ExtractHere(PathBuf), ExtractToFolder(PathBuf) }`, `parse(args: impl Iterator<Item = OsString>) -> Start` for `[paths]`, `--pack`, `--extract-here`, `--extract-to-folder`

- [ ] **Step 1:** Tests: a missing, damaged or newer settings file gives the defaults and is not an error; every theme survives saving and loading; saving goes through a temporary file; names with spaces, Unicode and a leading `-` arrive unchanged; an unknown option gives `Empty`.
- [ ] **Step 2:** Run, see them fail, implement, pass, commit "remember the theme and read start arguments".

### Task 6: The five screens

**Files:** Create `crates/zipit-app/ui/*`, `tests/window.rs`. Modify `src/main.rs`.

**Interfaces:** Commands: `startup`, `describe(paths)`, `stop_describing`, `rows(folder, from)`, `start(job, channel)`, `cancel`, `set_theme(theme)`, `reveal(path)`. `reveal` accepts only the path of the last `Summary`.

- [ ] **Step 1:** Move the mockup's look into `index.html`, `app.css` and `themes.css`, without the review bar. Test in Rust: parse `themes.css` and require 4.5 to 1 for `text`, `muted` and `accent` on `bg` and `surface`, and `on-accent` on `accent`, in all five colour sets, each with exactly eight values.
- [ ] **Step 2:** Test driver in `tests/window.rs`: start `zipit-app.exe` with its own settings folder (`ZIPIT_SETTINGS`, debug builds only) and `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<free port>`, connect with `tungstenite` (test dependency), and offer `click(selector)`, `text(selector)`, `press(key)`, `wait_for(selector)`.
- [ ] **Step 3:** Failing tests:
  - started with a folder: Pack screen with name, size and count; Balanced is chosen; Pack leads to Working, then Done with "Checked: every file can be restored exactly."
  - started with an archive: Open screen; Enter extracts it; Done shows "Show in folder"
  - opening a folder in the list shows its content, and Backspace goes back
  - a skipped file: Done says "Finished, but 1 file was left out" and lists it, without the "Checked" line
  - a conflict: "3 files already exist" with Keep mine (first, focused), Replace, Cancel
  - closing during work asks "Stop packing?"; Escape continues
  - an archive holding a file named `<img src=x onerror=document.title='hacked'>.txt` (made with the engine's test helpers): the name is shown, the title stays zipit
  - Tab reaches every button in reading order; every button has a name; progress has a `progressbar` role and is announced at most every 10%
  - at 560 by 420 and 200% zoom, the main button of every screen can be scrolled to and clicked
  - reading a folder of 100,000 files shows "Reading…" with a Cancel button that works
- [ ] **Step 4:** Implement `app.js` and the commands. Dropping uses Tauri's drag events. The page keeps no paths of its own beyond what Rust sent.
- [ ] **Step 5:** Run `cargo test -p zipit-app`. Expected: pass. Take a screenshot of each screen in each theme and compare with the mockup by eye.
- [ ] **Step 6:** Commit "add the five screens".

### Task 7: Installer, terms, file type and right-click menu

**Files:** Create `installer/{terms.txt,hooks.nsh}`. Modify `tauri.conf.json`, `src/start.rs`.

**Interfaces:** Produces `zipit-setup.exe`; `start::gather(paths, window: Duration) -> Option<Vec<PathBuf>>`, which returns every path that processes started at the same moment were given to the first of them, and `None` to the others.

- [ ] **Step 1:** `terms.txt`: the four paragraphs from the spec, then the text of `LICENSE`. A test compares both with their source.
- [ ] **Step 2:** Bundle settings: target `nsis`, `installMode` `currentUser`, `licenseFile`, installer icon, the command line `zipit.exe` as an extra file, `.zipit` as the only `fileAssociations` entry with `icons/file/icon.ico`.
- [ ] **Step 3:** `hooks.nsh` after installing, all under `HKCU`:
  - "Pack with zipit" for files and folders, with `MultiSelectModel` `Player`
  - "Extract here" and "Extract to folder" for `.zipit`
  - `Software\zipit\Capabilities` and `RegisteredApplications`, so that zipit appears in Windows' default apps
  - before uninstalling: remove exactly these keys, and `%APPDATA%\zipit`
- [ ] **Step 4:** Test for `gather`: 20 processes started together with one path each give one list of 20 and 19 times `None`; two starts 2 seconds apart give two lists.
- [ ] **Step 5:** `cargo tauri build`. Expected: `zipit_0.1.0_x64-setup.exe`.
- [ ] **Step 6:** Check on this PC, with a script that lists the registry keys and files before, after installing and after uninstalling. Expected: the Terms page must be accepted; the app starts from the Start menu; double-clicking an archive opens it and Enter extracts it; both right-click entries work; 20 selected files open one window; the handlers of `.zip`, `.7z` and `.rar` are unchanged; after uninstalling the lists are equal and test archives still exist. Installing over an older version keeps the theme.
- [ ] **Step 7:** Commit "add the installer".

### Task 8: Notices, signing step and final check

**Files:** Create `about.toml`, `scripts/build-release.ps1`. Modify the settings menu ("About"), spec if anything changed.

- [ ] **Step 1:** `cargo about generate` makes `THIRD-PARTY-NOTICES.html` with MIT, Apache-2.0, BSD, ISC, Zlib, CC0, Unicode and MPL-2.0 allowed. Any other licence stops the build. About shows version, licence and notices from the installed files.
- [ ] **Step 2:** `build-release.ps1`: tests, clippy, notices, installer, SHA-256 list. If `ZIPIT_SIGN_COMMAND` is set, Tauri's `signCommand` signs the app, the command line, the installer and the uninstaller. Otherwise the last line is "NOT SIGNED". Test both ways, using a stand-in command that only records the file names it was given.
- [ ] **Step 3:** Watch the app's connections during packing and extracting, with `Get-NetTCPConnection` for `zipit-app.exe`. Expected: none.
- [ ] **Step 4:** Pack and extract a real folder of at least 5 GB in the app. Expected: the window responds throughout, `zipit test` accepts the archive, and the time is within 10% of the command line.
- [ ] **Step 5:** `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, commit "build a release".
