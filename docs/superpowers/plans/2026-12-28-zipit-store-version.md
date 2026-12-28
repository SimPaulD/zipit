# zipit in the Microsoft Store: design and plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task, after the design in its first half is approved. Steps use checkbox (`- [ ]`) syntax for tracking.

Date: 2026-12-28. Status: approved and built up to Task 6. The Store entry is not submitted yet. It belongs to the [main design](../specs/2026-12-23-zipit-design.md), and its rules stay in force.

**Goal:** People can install zipit from the Microsoft Store, free and without Windows' warning.

**Architecture:** The same programs as on GitHub, put into an MSIX package. Windows reads from the package's manifest what the installer writes into the registry today. A small library adds the entries of the right-click menu, because a package can't do that with registry entries.

**Tech stack:** Rust, `windows` 0.62 (already used by Tauri), `makeappx`, `makepri` and `appcert` from the Windows SDK. No new libraries.

## Why

The download on GitHub isn't signed, so Windows warns before it starts. A certificate costs money, shows the author's real name or needs a project that is already known. Microsoft signs MSIX packages in the Store itself, for free.

## What people get

| | GitHub | Store |
|---|---|---|
| Windows' warning | Yes | No |
| Everything in the window, all archive types | Yes | The same |
| Right-click menu | On Windows 11 under "Show more options" | On Windows 11 directly in the menu, together under "zipit" |
| Opening archives by default | If the user chooses it | The same |
| Command line `zipit` | In zipit's folder | Works in every terminal |
| Updates | By hand | By the Store |

Both can be installed at the same time. Each then has its own menu entries, which is ugly but does no harm.

## Approaches

| | For | Against |
|---|---|---|
| **MSIX package (chosen)** | Free, signed by Microsoft, no warning | Needs the library for the menu |
| The present installer in the Store | Nothing to build | Has to be signed with a bought certificate |
| MSIX without the right-click menu | Less work | The menu is how most people use an archive app |

## What only the user can do

1. Open the free account for individual developers at storedeveloper.microsoft.com. Microsoft wants to see an identity card and a selfie. Nobody else may do this, and none of it is ever sent through this project.
2. Choose the public name. The plan assumes "SimPaulD".
3. Reserve the app's name. "zipit" may be taken. Then the Store entry is called "zipit archiver", and the app itself stays "zipit".
4. Press the last button that submits the app.

**To be checked before submitting:** whether the Store shows anything besides the public name. The Store's rules demand public contact details from companies and don't mention individuals there, but nothing says plainly that an individual's name or address stays hidden, also not under the EU's rules for traders. If a real name or address would be shown, stop and ask.

## Global constraints

- Nothing about the author becomes public except "SimPaulD" and the address of the project on GitHub.
- No mention of Claude in commits, releases or the Store entry. No comparison with NanaZip.
- Nothing is installed on the author's PC. Packages are installed and tested on GitHub's machines.
- The GitHub version keeps working exactly as before. Its tests stay as they are.
- Only open-source libraries that `about.toml` allows.
- Windows 10 version 2004 (10.0.19041.0) or newer, 64-bit.
- The version in the package is the one in `Cargo.toml` with `.0` behind it. The Store demands that last zero.

## Review focus

- 500 selected files, with names of 200 letters: the menu starts one window with all of them.
- Names with "ț", Japanese letters or half a surrogate pair arrive unchanged from the menu.
- A file viewed from an archive opens in another app. That app must see it, although Windows may put new files below `AppData` into a private folder of the package.
- A drive, a folder on the network or something without a path (such as "This PC") is selected: no entry, or it works. Explorer never hangs or crashes.
- The GitHub version is installed too: neither changes the other's settings or menu.

## Tasks

### Task 1: Know whether zipit runs from a package

**Files:** Modify `crates/zipit-app/src/defaults.rs`, `crates/zipit-app/src/main.rs`, `crates/zipit-app/Cargo.toml`.

**Interfaces:** Produces `defaults::app_id() -> Option<String>` (Windows' name for the packaged app, from `GetCurrentApplicationUserModelId`), `defaults::page(app_id: Option<&str>) -> String`. `defaults::registered()` is also true in a package.

- [ ] Write the failing tests: `page(None) == "ms-settings:defaultapps?registeredAppUser=zipit"`, `page(Some("a.b_c!zipit")) == "ms-settings:defaultapps?registeredAUMID=a.b_c%21zipit"`, and `app_id() == None` in a normal test run.
- [ ] Run `cargo test -p zipit-app defaults`. Expected: they don't compile.
- [ ] Implement both functions, and use `page` where `PAGE` was used in `default_app`.
- [ ] Without WebView2, the app shows a plain Windows message with the address of Microsoft's download instead of ending silently. Test the text and the decision with a pretended missing WebView2.
- [ ] Run the same again. Expected: all pass. Commit.

### Task 2: Many files from one entry

**Files:** Modify `crates/zipit-app/src/start.rs`. Create `crates/zipit-shell/src/list.rs` (used by both).

**Interfaces:** Produces `list::write(folder: &Path, paths: &[PathBuf]) -> io::Result<PathBuf>` and `list::take(file: &Path) -> io::Result<Vec<PathBuf>>`, which deletes the file after reading. The app accepts `--pack --list <file>`, and the same after every other option of the menu. The format is the one of the notes in `gather.rs`: UTF-16 with a zero behind each path.

- [ ] Write the failing tests: 500 paths of 200 letters come back in the same order; a name with a half surrogate pair comes back unchanged; the list is gone after `take`; `--pack --list` with a file that doesn't exist gives `Start::Empty`; `--list` alone gives `Start::Empty`.
- [ ] Run `cargo test -p zipit-shell` and `cargo test -p zipit-app start`. Expected: FAIL.
- [ ] Implement. `gather.rs` uses the same functions for its notes, so that the format exists once.
- [ ] Run both again, and `cargo test -p zipit-app gather`. Expected: all pass. Commit.

### Task 3: The entries of the right-click menu

**Files:** Create `crates/zipit-shell` (`cdylib` and `rlib`): `src/lib.rs` (`DllGetClassObject`, `DllCanUnloadNow`), `src/menu.rs`.

**Interfaces:** Consumes `list::write`. Produces `zipit_shell.dll` with one class, its CLSID in `zipit_shell::MENU`, and `menu::entries(selection: &[Item]) -> Vec<Entry>`, where `Item { path: PathBuf, is_folder: bool }` and `Entry { label: &'static str, option: &'static str }`.

- [ ] Write the failing tests for `entries`: one `.zip` gives "Extract here", "Extract to folder", "Test", "Pack with zipit", "Pack as .zip", "Checksum", in this order; a `.txt` gives the last three; a folder gives the two for packing; an archive and a folder together give the two for packing; nothing gives nothing; `.ZIP` counts as `.zip`. The known types are compared with those in `installer/hooks.nsh`, so that the two lists can't differ.
- [ ] Run `cargo test -p zipit-shell menu`. Expected: FAIL.
- [ ] Implement `entries`. Then `IExplorerCommand`: the title is "zipit", `EnumSubCommands` gives the entries, and `GetState` hides everything if a selected thing has no path. Only names are looked at, no file is opened, because Explorer waits for the answer.
- [ ] `Invoke` writes the list and starts `zipit-app.exe` from the library's own folder. Every function that Explorer calls catches panics and returns `E_FAIL`.
- [ ] Write a test that loads the finished library, makes the class through `DllGetClassObject`, gives it real files and checks the titles and the started command (`ZIPIT_SHELL_PROGRAM` names a stand-in program, debug builds only).
- [ ] Run all tests of the crate. Expected: all pass. Commit.

### Task 4: The package

**Files:** Create `store/AppxManifest.xml`, `store/pictures/*.png` (made from the logo), `scripts/build-store.ps1`. Modify `scripts/build-release.ps1` only if a step has to be shared.

**Interfaces:** Consumes the CLSID and the programs. Produces `dist/zipit.msix`, unsigned. The identity (`Name`, `Publisher`) comes from parameters, with values for tests as the default. The real ones come from the Store after the name is reserved.

- [ ] Write the manifest: full trust, the 24 file types with `file.ico`'s picture, the class and its menu for `*` and `Directory`, and the alias `zipit.exe` for the command line. The only capability is `runFullTrust`.
- [ ] Write a check in the script that the file types in the manifest and in `hooks.nsh` are the same, that the version fits `Cargo.toml`, and that no file tells who built it (`Test-Private`).
- [ ] Run `scripts\build-store.ps1`. Expected: `dist\zipit.msix`, and `makeappx` reports no error. Commit.

### Task 5: Install and use it on GitHub's machines

**Files:** Create `.github/workflows/store.yml` (by hand and with every tag), `scripts/check-store.ps1`.

- [ ] The workflow builds the package, signs a copy with a certificate that exists only on that machine, installs it, and runs the check.
- [ ] The check: Windows lists zipit for all 24 types; `zipit pack` and `zipit extract` work through the alias, also for a self-extracting archive; the window opens an archive; the theme is remembered; the menu's class can be made from outside the package and packs 500 files in one window; another program can read a file viewed from an archive; after uninstalling, nothing is left.
- [ ] If the viewed file can't be read, put viewed files into the package's own temporary folder, which other programs can read. Asking Microsoft to turn the private folders off is the last choice, because it needs a permission of its own.
- [ ] Run Microsoft's own check (`appcert.exe`). Expected: PASS. It also shows whether one of the file types is reserved. A reserved one is left out of the package and noted in the decisions.
- [ ] Both versions together: install the one from GitHub first, then the package, uninstall the package, and run the menu entries of the first again. Commit.

### Task 6: The Store entry

**Files:** Create `store/entry.md`, `store/screenshots/*.png`, `docs/privacy.md`, `docs/decisions-stage-3-store.md`. Modify `README.md`.

- [ ] Write the description, the reason for `runFullTrust` ("zipit reads and writes the files that the user chooses, wherever they are"), notes for the testers, and the privacy page: zipit sends nothing anywhere.
- [ ] Make the pictures. Look at each one: no user name, no real folder.
- [ ] Keep `zipit.msix` as a result of the workflow, not among the downloads of a release, because without the Store's signature it can't be installed.
- [ ] After the Store has accepted it, and not before: a "Get it from the Microsoft Store" link on the project page. Commit.

### Task 7: Submit

- [ ] Walk the user through "What only the user can do", one step at a time.
- [ ] Build with the real identity, run Task 5 once more, and hand over `zipit.msix`.
- [ ] Check what the Store will show about the author. Ask before going on.
- [ ] The user submits. If Microsoft refuses it, fix what they name and submit again.

## What could go wrong

| Risk | Then |
|---|---|
| Microsoft refuses the app or `runFullTrust` | Fix what they name. The GitHub version isn't affected |
| The real name or address would be public | Stop. Stay on GitHub and apply to SignPath later |
| The menu doesn't work reliably in Explorer | Offer the Store version without it and say so in its description |
| A PC with Windows 10 lacks WebView2, which draws the window. The installer from GitHub fetches it, a package can't | The app says plainly what is missing and where Microsoft offers it, and the Store entry names it first, as the Store demands |
| GitHub's machines run Windows Server, not Windows 11 | The look of the menu in Windows 11 has to be seen once on a real PC, the author's or a tester's, and only with their OK |

## Sources

[Signing options](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/code-signing-options), [menu entries of packaged apps](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/integrate-packaged-app-with-file-explorer), [how packaged apps run](https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-behind-the-scenes), [default apps](https://learn.microsoft.com/en-us/windows/apps/develop/launch/launch-default-apps-settings), [free accounts for individuals](https://learn.microsoft.com/en-us/windows/apps/publish/whats-new-individual-developer), [Store policies](https://learn.microsoft.com/en-us/windows/apps/publish/store-policies)
