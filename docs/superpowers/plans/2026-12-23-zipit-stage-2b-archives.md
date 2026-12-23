# zipit Stage 2b: Every Archive Type and Default App Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Double-clicking a `.zip`, `.7z`, `.rar`, `.tar`, `.gz`, `.tgz`, `.bz2`, `.xz` or `.zst` file opens it in zipit and just works, also with a password, and zipit can be chosen as Windows' default app for them.

**Architecture:** Each type gets a small reader in `zipit-core/src/other/`, which wraps a library and only supplies names and data. Everything is written by the existing `Sink`, the single checked path that keeps files inside the folder, asks before replacing and cleans up. The command line and the window keep using `Archive`, which now opens every type. The installer registers the types without taking them from other apps.

**Tech Stack:** Rust, `zip` 9.10, `sevenz-rust2` 0.30, `rars` 0.13, `tar` 0.4, `flate2` 1.1 with `zlib-rs`, `bzip2` 0.6, and the `lzma-rust2` and `zstd` already in use.

**Spec:** [docs/superpowers/specs/2026-12-23-zipit-design.md](../specs/2026-12-23-zipit-design.md), sections "Archives it opens", "Safety", "The window" and "Windows integration".

**Before this:** stage 2a, merged into `main`. **After this:** 2c creates other types and passwords, 2d changes archives and opens more types, 2e is the GitHub release.

## Decisions in this plan

Change any you disagree with.

| Decision | Why | What it costs |
|---|---|---|
| Besides `.zipit`, only files with an archive's extension are opened when dropped. `.docx`, `.jar`, `.apk` and other files that are zip files inside are packed | Whoever drops a Word document wants to pack it | Such a file is opened with the command line, or after renaming |
| If an archive holds just one folder with the archive's own name, that folder isn't made twice (`MyGame\MyGame\...`) | Most `.zip` files are made that way | None |
| `.tar.gz` and the like are read twice: once for the list, once to extract | They have no list. Size, free space and existing files must be known first | About twice the time, mostly felt with large `.tar.xz` files |
| Of several archives selected together, those with a password are listed as left out | One question per archive would interrupt all the others | Open them one by one |
| Links inside `.7z` and old `.rar` files are left out and listed | Their targets are only known after unpacking. They are rare on Windows | Some archives made on Linux miss their links |
| bzip2 keeps the usual library, although its BSD-like licence isn't on the [official open-source list](https://spdx.org/licenses/bzip2-1.0.6.html) that [SignPath asks for](https://signpath.org/terms.html) | It is free to use everywhere, and `.zip` and `.7z` use it too | If SignPath objects, `.bz2` needs another library |

**Not in this stage:** creating `.zip` or `.7z`, other types such as `.iso` and `.cab`, repairing archives, and `.zip` files split the old way (`.z01`), which the library can't read. zipit says so plainly.

## Global Constraints

- "Write every extracted file through its own single, checked code path, whatever the archive type; format libraries only supply the data and never write files themselves." No library's own extract-to-folder function is called.
- "Never write more data than the index declares, and show the total before extracting."
- "Existing files are never overwritten silently." A file that fails its checksum never replaces an older one.
- "Refuse an archive whose list of files would fill the memory." Half of the PC's memory is the limit for everything, dictionaries included.
- "Report damaged archives with a clear message and never crash." A panic inside a library counts as damage.
- "Passwords are never saved." They don't appear in messages, logs or `Debug` output, and never on a command line.
- "It must not take over other apps' file types." Nothing writes the default value of `.zip` and the others.
- "If a password is needed, the Open archive screen asks for it in place and says so if it's wrong."
- "Rules: one main button per screen. Everything works by keyboard and has names for screen readers."
- Open-source libraries only. No UnRAR code.
- `zipit-core` keeps its rules: it never prints, only `Sink` writes extracted files, and `unsafe` stays in `winfs.rs`.
- Nothing in the project names the user, their folders or this PC.

## Review Focus

1. **A wrong password, where the type can't tell at once (`.7z`, old `.rar`, classic `.zip`):** "That password is wrong", no broken files, and the files that were there before are untouched. Pinned in Tasks 1, 3, 4, 5 and 8.
2. **A `.zip` from a PC with another language, whose names carry no mark for it:** ä, ț and 日本 look as they do in Explorer. Pinned in Task 3.
3. **A project from Linux with `aux.c`, `a:b`, `Makefile` beside `makefile`:** everything else is extracted, and these are listed with the reason. Pinned in Task 2.
4. **A download that was cut short:** a clear message in every type. Files that are whole are still extracted if the list of files is readable. Pinned in Task 7.
5. **Part 3 of a split archive is double-clicked, or a part is missing:** the whole archive opens from any part. If one is missing, its name is given. Pinned in Tasks 4 and 5.

## Files

```
crates/zipit-core/src/other/mod.rs      which type a file is; Reader; delivery of data to the Sink
crates/zipit-core/src/other/parts.rs    a file, or .001 .002 ... read as one
crates/zipit-core/src/other/tar.rs      .tar, plain or compressed, and single compressed files
crates/zipit-core/src/other/zip.rs, seven.rs, rar.rs
crates/zipit-core/src/extract.rs        Archive opens every type
crates/zipit-core/src/names.rs          known extensions, default folders for the new types
crates/zipit-core/src/winfs.rs          the PC's old text encoding, local time, hidden input
crates/zipit-core/tests/others.rs       samples from other programs
crates/zipit-core/tests/fixtures/       zip/, 7z/, rar/, tar/: small files, and where each is from
crates/zipit-app/src/defaults.rs        is zipit registered; opens Windows' page for it
```

---

### Task 1: One door for every type

**Files:** Create `other/mod.rs`, `other/parts.rs`. Modify `extract.rs`, `error.rs`, `lib.rs`, the app's `words.rs`.

**Interfaces:** Produces
- `pub enum Kind { Zipit, Zip, SevenZip, Rar, Tar, Gz, Bz2, Xz, Zst }`, `Kind::of(path: &Path) -> io::Result<Option<Kind>>`, which looks at the content only
- `pub struct Password`, made with `Password::new(String)`; its `Debug` shows nothing
- `Archive::open(path)` as before; `Archive::open_with(path: &Path, password: Option<&Password>, progress: &dyn Progress) -> Result<Archive>`
- `Archive::kind() -> Kind`, `locked() -> bool` (some files need a password that hasn't been given), `unlock(&self, &Password) -> Result<()>`, `left_out() -> &[Skipped]`, which `extract` and `test_archive` add to their reports
- `Error::PasswordNeeded` (even the names are hidden), `Error::WrongPassword`, `Error::NotSupported(String)`
- Inside the crate: `trait Reader: Send + Sync { fn check(&self, password: &Password) -> Result<()>; fn read(&self, wanted: &[usize], run: &Run) -> Result<()>; }`, `struct Opened { entries: Vec<Entry>, left_out: Vec<Skipped>, locked: bool, reader: Box<dyn Reader> }`, and `Run::deliver(&self, entry: usize, data: &mut dyn Read) -> Result<()>`
- `Parts: Read + Seek + Clone + Send`, `Parts::open(path: &Path) -> Result<Parts>`

`deliver` hands data to the existing `Piece` handler and holds the last piece back until the reader has reported the end without an error. Libraries check a file's checksum only there, and the `Sink` gives a file its real name with its last byte.

- [ ] **Step 1:** Tests with a made-up `Reader`, in `other/mod.rs`:
  - a file whose reader fails after the last byte: the old file with that name keeps its content, the report lists it, and no `.zipit-part` is left
  - more data than declared, and less: only this file is listed as left out, the others are extracted
  - a reader that panics: `Error::Damaged`, and nothing is left behind
  - `format!("{:?}", Password::new("secret".into()))` doesn't contain "secret"
- [ ] **Step 2:** Tests for `Kind::of`: each type by its first bytes, whatever the name; a `.tar` without a signature by its header checksum; a text file and an empty file give `None`. Tests for `Parts`: three parts read and seek like one file; with `.002` missing the error names it; one plain file is one part.
- [ ] **Step 3:** Run `cargo test -p zipit-core`. Expected: the new tests fail.
- [ ] **Step 4:** Implement. `.zipit` keeps its own code in `extract.rs`. `words::explain` gets texts for the new errors: "This archive needs a password", "That password is wrong", "zipit can't open this kind yet". `Error::NotAnArchive` becomes "This isn't an archive zipit can open".
- [ ] **Step 5:** Run `cargo test --workspace`. Expected: all pass, the 219 from before included.
- [ ] **Step 6:** Commit "give every archive type the same door".

### Task 2: `.tar` and compressed files

**Files:** Create `other/tar.rs`, `tests/others.rs`, `tests/fixtures/tar/`. Modify `names.rs`, `zipit-testkit/src/lib.rs`, `Cargo.toml` (`tar`, `flate2`, `bzip2`).

**Interfaces:** Consumes `Reader`, `Opened`, `Parts`, `Run::deliver`. Produces `other::tar::open(parts: Parts, kind: Kind, progress: &dyn Progress) -> Result<Opened>`; `zipit_testkit::small_tree() -> BTreeMap<String, Vec<u8>>`, about 60 KB with a folder, an empty file, an empty folder, text, noise, `ünï.txt` and `日本語.txt`; an ignored test `make_samples`, which writes `small_tree` to disk and lets NanaZip and Windows' own `tar.exe` make the samples of Tasks 2 to 4.

- [ ] **Step 1:** Make the samples: `.tar` from both programs, `.tar.gz`, `.tar.bz2`, `.tar.xz`, `.tar.zst`, `notes.txt.gz`. `fixtures/README.md` lists the program and command for each.
- [ ] **Step 2:** Tests: each sample extracts to exactly `small_tree`, with its dates. `notes.txt.gz` gives one file `notes.txt` with its true size. Handmade archives:
  - `aux.c`, `a:b`, `Makefile` and `makefile`, `ok.txt`: `ok.txt` and `Makefile` are extracted, three items are listed with a reason
  - `./a/b` and `/a/c` end up in `a`; `../x` is listed and written nowhere
  - a name stored twice: the later one counts, as `tar` does
  - a symbolic link inside the folder is a link, one that leads outside is listed; a hard link becomes a file with the same content
  - a name of 300 characters in folders, and one in the newer PAX style
  - reading 200 MB of zeros from a `.tar.gz` can be cancelled within a second
- [ ] **Step 3:** Tests for `default_folder`: `a.tgz` gives `a`, `notes.txt.gz` gives `notes.txt`, `a.tar.zst` gives `a`.
- [ ] **Step 4:** Run, see them fail, implement, run `cargo test -p zipit-core`. Expected: pass. The first pass collects names, sizes and dates and shows its progress; the second delivers data. A dictionary larger than the memory limit is `NotEnoughMemory`.
- [ ] **Step 5:** Commit "open tar and compressed files".

### Task 3: `.zip`

**Files:** Create `other/zip.rs`, `tests/fixtures/zip/`. Modify `winfs.rs`, `Cargo.toml` (`zip` without its default features, with `aes-crypto`, `bzip2`, `deflate-flate2`, `deflate64`, `legacy-zip`, `lzma`, `ppmd`, `xz`, `zstd`).

**Interfaces:** Produces `other::zip::open(parts: Parts, password: Option<&Password>, progress: &dyn Progress) -> Result<Opened>`; `winfs::from_oem(&[u8]) -> String`, which reads text in the PC's old encoding; `winfs::local_to_utc_ns(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Option<i64>`, with the summer time of that date.

- [ ] **Step 1:** Samples: from NanaZip with Deflate, Deflate64, BZip2, LZMA, PPMd, zstd and stored; from `tar.exe`; from Explorer's own "Compress to"; with a password in both kinds, classic and AES-256; cut into `.zip.001`, `.002`. Nothing here can make the methods from before 1993, so they are noted as untested.
- [ ] **Step 2:** Tests: every sample extracts to exactly `small_tree`. Handmade ones:
  - names without a language mark: valid UTF-8 is read as that, anything else with `from_oem`; the Unicode name in the extra field wins over both
  - `folder\file.txt`, as old programs wrote it, ends up in `folder`
  - times: the exact one from the extra fields if there is one; otherwise the local time, right in January and in July
  - an archive with Windows' "downloaded from the internet" mark passes it on to its files
  - 5,000 files are read by several threads at once, and the result is the same with one
  - without a password `locked()` is true and `extract` gives `PasswordNeeded`. `unlock` with a wrong one gives `WrongPassword`. With one that only passes the classic one-byte check, no file is written and the old ones stay
  - two files that share the same data, and a file that claims 10 bytes but holds 10 MB: only what is declared is written
  - the last part of an old split archive (`.zip` beside `.z01`): `NotSupported` with "zipit can't open archives that are split this way"
- [ ] **Step 3:** Run, see them fail, implement, run `cargo test -p zipit-core`. Expected: pass. Each worker has its own copy of the reader and takes the next file from a shared list in stored order. `check` reads the smallest protected file, at most 16 MB of it.
- [ ] **Step 4:** Commit "open zip files".

### Task 4: `.7z`

**Files:** Create `other/seven.rs`, `tests/fixtures/7z/`. Modify `Cargo.toml` (`sevenz-rust2` with `aes256`, `bzip2`, `ppmd`, `deflate`, `zstd`, `brotli`, `lz4`, without `compress`).

**Interfaces:** Produces `other::seven::open(parts: Parts, password: Option<&Password>, progress: &dyn Progress) -> Result<Opened>`.

- [ ] **Step 1:** Samples from NanaZip: LZMA2, LZMA, PPMd, BZip2, zstd; solid and not; with the filters for programs (an `.exe` made of repeated x86 calls); with a password, with hidden names; cut into `.7z.001` to `.003`.
- [ ] **Step 2:** Tests: every sample extracts to exactly `small_tree`. Also:
  - hidden names: `open` gives `PasswordNeeded`, and `WrongPassword` with a wrong one
  - a wrong password for a protected solid archive: `unlock` gives `WrongPassword`
  - one file from the end of a solid archive with `only`: only that file is written, and cancelling before it is reached takes less than a second
  - opening part `.002` opens the whole archive; with `.003` missing its name is in the message
  - a header that asks for a 3 GB dictionary, with a memory limit of 1 GB: `NotEnoughMemory`
  - an entry that marks a file as deleted ("anti-item") is left out
- [ ] **Step 3:** Run, see them fail, implement, run `cargo test -p zipit-core`. Expected: pass. Independent blocks are read at the same time as far as the memory allows. A damaged block costs only its own files.
- [ ] **Step 4:** Commit "open 7z files".

### Task 5: `.rar`

**Files:** Create `other/rar.rs`, `tests/fixtures/rar/`. Modify `Cargo.toml` (`rars` without its default features, with `encryption`, `parallel`, `cjk-names`; for tests also `write`).

**Interfaces:** Produces `other::rar::open(path: &Path, password: Option<&Password>, progress: &dyn Progress) -> Result<Opened>`. It finds the other parts by itself.

- [ ] **Step 1: The gate.** Get libarchive's 107 `.rar` samples (BSD licence, 3 MB, made with real RAR versions, a third of them broken on purpose) into the scratch folder. Run each through a small test program with `rars`, and through NanaZip. Expected: for every sample NanaZip can open, `rars` gives the same names and bytes; for every broken one it gives an error or fewer files, without a crash, and within 10 seconds. **If a sample that isn't broken fails, stop and show the list to the user.** The fallback is `libarchive`, a C library, which can't open protected `.rar` files.
- [ ] **Step 2:** Keep those under 25 KB that cover: old and new versions, solid, protected, hidden names, split into parts, links, copies, non-English names. Note source, licence and expected SHA-256 of every file in `fixtures/README.md`.
- [ ] **Step 3:** Tests: the kept samples extract to the expected files. With archives written by `rars`: split and protected at once; a wrong password for a new archive, which can tell, and for an old one, which can't; opening `.part3.rar` or `.r01` opens the whole archive; a missing part is named; a file stored as a copy of another is a full file; cancelling inside a large solid archive takes less than a second.
- [ ] **Step 4:** Tests for `default_folder`: `a.part1.rar`, `a.part01.rar`, `a.r00` and `a.7z.001` give `a`.
- [ ] **Step 5:** Run, see them fail, implement, run `cargo test -p zipit-core`. Expected: pass. `rars` wants writers it can own, so it runs on its own thread and hands pieces of at most 1 MB through a short queue to `deliver`. Its flush, which comes after the checksum, releases the last piece. Its limits for headers, dictionaries and output are set from the memory limit and the declared sizes; programs inside old archives (RARVM) stay off.
- [ ] **Step 6:** Commit "open rar files".

### Task 6: The command line

**Files:** Modify `crates/zipit-cli/src/main.rs`, `winfs.rs`.

**Interfaces:** Produces `winfs::read_hidden_line() -> io::Result<String>`, which shows nothing while typing in a console and reads one line from a pipe.

- [ ] **Step 1:** Tests in `cli.rs`: `list`, `test` and `extract` work for a sample of each type. For a protected one, the password comes from standard input; a wrong one ends with exit code 1 and "That password is wrong"; an empty input ends with "This archive needs a password". No help text or message contains the password. `extract report.docx` works, because here the type was named on purpose.
- [ ] **Step 2:** Run, see them fail, implement, run `cargo test -p zipit-cli`. Expected: pass.
- [ ] **Step 3:** Commit "open every type from the command line".

### Task 7: Damaged and hostile archives

**Files:** Modify `crates/zipit-core/tests/hostile.rs`.

- [ ] **Step 1:** For one sample of each type, the test that exists for `.zipit`: 256 random cases of cut, changed and inserted bytes. Each is opened, tested and extracted. Expected: an error or a list of files left out; every file that was extracted without a complaint has the right content; nothing appears outside the destination; no crash.
- [ ] **Step 2:** Archives cut to half their length: `.tar.gz` and `.rar` give the whole files before the cut, list the one that was cut, and say that the archive isn't complete. `.zip` and `.7z`, whose list is at the end, give "This archive is damaged. The file is cut short or incomplete".
- [ ] **Step 3:** Names that lead outside (`..\..\x`, `C:\x`, `\\server\x`, `a/../../x`, `x:stream`) in each type: nothing appears outside, all are listed.
- [ ] **Step 4:** One minute of random damage per type at once, with a seed that is printed. Watch the memory: it stays under the limit. Fix what is found; each find becomes a test.
- [ ] **Step 5:** Commit "stay safe with damaged and hostile archives".

### Task 8: The window

**Files:** Modify `extract.rs`, `names.rs`, and in the app `view.rs`, `session.rs`, `jobs.rs`, `several.rs`, `main.rs`, `ui/index.html`, `ui/app.js`, `ui/app.css`.

**Interfaces:** Consumes `Archive::open_with`, `locked`, `unlock`. Produces `names::has_archive_name(path: &Path) -> bool`; `ExtractOptions::without_top: bool`; `ToPage::Open` gets `lock: Lock` (`none`, `files`, `names`) and `wrong: bool`; the command `go` gets `password: Option<String>`.

- [ ] **Step 1:** Tests for opening: a `.zip` that is really a `.rar` opens; `report.docx`, `game.jar` and `photo.jpg` are packed; a damaged `.zip` says so instead of being packed; a large `.tar.gz` shows "Reading" with a Cancel button that works.
- [ ] **Step 2:** `names::has_archive_name` also knows the short names `.tbz`, `.tbz2`, `.txz`, `.tzst`, `.zipx`, the comic books `.cbz`, `.cbr`, `.cb7`, and numbered parts. Tests for the double folder: `MyGame.zip` with only `MyGame/` inside gives `MyGame\data`, not `MyGame\MyGame\data`. With another file beside the folder, with another folder name, and with "Extract here", nothing changes.
- [ ] **Step 3:** Tests in `session.rs` and in the real window:
  - a protected archive shows its files and a password field with a name and a "Show" button; Enter extracts
  - a wrong password: the same screen says "That password is wrong", the field is focused and selected, nothing was extracted
  - hidden names: no list, the main button says "Open", and the list appears after the right password
  - "Extract to folder" from the menu shows the Open screen for a protected archive, and goes on after the password
  - several archives, one of them protected: it is listed with "It needs a password. Open it on its own", the others are extracted
  - no message to the page ever contains the password
  - with very large text and in the smallest window everything can still be reached
- [ ] **Step 4:** Run, see them fail, implement, run `cargo test -p zipit-app`. Expected: pass. Look at pictures of the new screens in every theme.
- [ ] **Step 5:** Commit "open every type in the window".

### Task 9: Do more with an open archive

Added after approval, on the user's wish for "all the features NanaZip has": what it can do with an open archive.

**Files:** Modify `extract.rs`, `zipit-cli/src/main.rs`, and in the app `session.rs`, `jobs.rs`, `view.rs`, `main.rs`, `start.rs`, `ui/*`.

**Interfaces:** `ExtractOptions::only` becomes `Vec<String>`, where empty means everything. Produces `Job::Test { archive: Arc<Archive> }`, `Job::View { archive: Arc<Archive>, name: String }`, the start option `--test`.

- [ ] **Step 1:** Tests for picking: files and folders are picked with the mouse, with Space and with Ctrl+A. The main button then says "Extract 3 items", and only those are extracted, with their folders. Picked items stay picked while another folder is opened. The command line takes `--only` several times.
- [ ] **Step 2:** Tests for looking inside: double-clicking a file, or Enter on it, extracts only this file into a folder of its own under the temporary folder and opens it with its usual app. It is read-only there and has the archive's web mark. Programs and scripts (`.exe`, `.bat`, `.ps1` and the others Windows runs) aren't started; the window says "Extract it first to run it". Closing the window deletes what is no longer in use, and the next start deletes the rest.
- [ ] **Step 3:** Tests for "Test" on the Open screen and `--test`: the Done screen says "Everything in this archive is fine", or lists what isn't. Nothing is written. A protected archive asks for its password first.
- [ ] **Step 4:** Run, see them fail, implement, run `cargo test --workspace`. Expected: pass. Look at pictures of the screens in every theme.
- [ ] **Step 5:** Commit "pick, look at and test what is in an archive".

### Task 10: File types and default app

**Files:** Create `crates/zipit-app/src/defaults.rs`. Modify `installer/hooks.nsh`, `settings.rs`, `session.rs`, `main.rs`, `ui/*`, `scripts/check-install.ps1`.

**Interfaces:** Produces `defaults::registered() -> bool`, `defaults::open_windows_settings() -> io::Result<()>`; `Settings` gets `asked: bool`; `ToPage::Start` gets `ask: bool`.

- [ ] **Step 1:** Installer, for each of `zip 7z rar tar gz tgz bz2 xz zst`, all under `HKCU`: a type `zipit.<type>` with the name ("ZIP archive"), icon and open command; an entry in `.<type>\OpenWithProgids`; "Extract here", "Extract to folder" and "Test" under `SystemFileAssociations\.<type>`; a line in `Software\zipit\Capabilities\FileAssociations`. The default value of `.<type>` is never written. The uninstaller removes exactly these.
- [ ] **Step 2:** Extend `check-install.ps1`, and see it fail with the installer from 2a:
  - "Open with" offers zipit for each type, and the app that opened it before still does
  - the menu entries work for a `.zip`, a `.7z` and a `.rar`
  - updating from 2a adds the types and keeps the theme
  - after uninstalling, everything is as before
- [ ] **Step 3:** Tests: the Start screen asks "Open .zip, .7z, .rar and other archives with zipit?" with "Choose in Windows" and "No thanks", once, and only if zipit is installed. Either answer is remembered, also after choosing a theme. The settings menu always has "Default app". Both open `ms-settings:defaultapps?registeredAppUser=zipit`, the page [Microsoft documents](https://learn.microsoft.com/en-us/windows/apps/develop/launch/launch-default-apps-settings) for this, and the screen then says "Pick zipit for each type you want."
- [ ] **Step 4:** Run, see them fail, implement, run `cargo test -p zipit-app` and the install check. Expected: pass.
- [ ] **Step 5:** By hand, with the user's OK: zipit's page in Windows' settings lists the types; after choosing zipit for `.zip`, a double click opens zipit. Choose the old app again afterwards.
- [ ] **Step 6:** Commit "offer to be the default app".

### Task 11: Speed, notices and final check

**Files:** Modify `crates/zipit-bench/src/main.rs`, `about.toml`, the spec. Create `docs/benchmarks/2026-12-stage-2b.md`, `docs/decisions-stage-2b.md`.

- [ ] **Step 1:** `zipit-bench --open zip,7z,tar.zst`: NanaZip packs a folder in each type, both programs extract and test it, median of three, and the results are compared byte for byte. Use the folders from stage 1. Target from the spec: `.zip` "extracts at least as fast as NanaZip". If it isn't met, find out whether the disk, Windows Defender or zipit is the limit, improve what is zipit's, and write down the rest. For solid `.7z` files, writing small files from several threads is the first thing to try.
- [ ] **Step 2:** `about.toml` accepts `bzip2-1.0.6`, with a note why. `build-release.ps1` runs through. Note how much the installer grew; more than 3 MB needs a reason.
- [ ] **Step 3:** The window makes no connections while it opens a sample of each type.
- [ ] **Step 4:** Real archives: any the user names, opened in zipit and in NanaZip, with the same result.
- [ ] **Step 5:** Update the spec where something was decided differently, and write the decisions and known gaps down.
- [ ] **Step 6:** `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, the install check, and commit "finish stage 2b".

## Downloads

Only after the user's OK:

- From crates.io: `zip`, `sevenz-rust2`, `rars`, `tar`, `bzip2`, `encoding_rs` and what they need themselves. All have permissive licences.
- From libarchive's project on GitHub: its 107 `.rar` test files, 3 MB. They are only opened, never run.
