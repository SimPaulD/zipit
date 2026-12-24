# zipit Stage 2d: Changing Archives, Checksums and More Types Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** zipit adds, deletes and renames files inside an archive, shows and compares checksums, and opens `.iso`, `.cab`, `.wim`, `.lzh`, `.arj`, `.cpio`, `.deb`, `.rpm`, `.lz4`, `.br`, `.lz`, `.Z` and other programs' self-extracting archives.

**Architecture:** A change never touches the old archive. `change()` writes a complete new one beside it, copies what stays without compressing it again where the type allows that, checks the result and swaps the two, all with the parts of `pack()` that exist. Every new type is one more `Reader` behind `Archive`, so the safe extraction, the window and the command line need nothing new for it.

**Tech Stack:** Rust and the libraries in the project. New: `md-5`, `sha2`, `crc32fast`, `lz4_flex`, `brotli-decompressor`, `lzxd`, `delharc`, `unarj-rs`.

**Spec:** [docs/superpowers/specs/2026-12-23-zipit-design.md](../specs/2026-12-23-zipit-design.md), sections "Everything NanaZip does", "Safety", "The window" and "Windows integration"

**Before this:** stage 2c, merged into `main`. **After this:** 2e is the GitHub release, 2f opens disk images.

## Decisions in this plan

Change any you disagree with.

1. **Changes are collected and written together** ([picture](2026-12-24-zipit-stage-2d-screens.png)). Deleting, renaming and adding only mark lines in the list, each with "Undo". The archive on the disk changes when you press "Save changes". Rewriting a large archive after every click would be slow, and a wrong click would be final.
2. **The old archive stays until the new one is complete and checked.** After that it is gone, not in the recycle bin: somebody who deletes a private file from an archive doesn't want a copy left there.
3. **What is deleted is really gone.** In `.zipit` and `.7z`, files share compressed blocks. A block that holds a deleted file is packed again without it.
4. **`.zipit`, `.zip`, `.7z`, `.tar` and compressed `.tar` can be changed**, also with a password, which stays the same. These can't, and the window says why: `.rar` (only WinRAR may create them), single compressed files, split and self-extracting archives, all types that zipit only reads, and archives with things in them that zipit can't keep.
5. **Files dropped on an open archive are added to the folder that is shown.** Until now they started a new pack. An archive dropped there is still opened.
6. **Checksums:** SHA-256 first, because that is what most download pages show. SHA-1, MD5, SHA-512, CRC-32 and BLAKE3 are behind one link. The field to compare recognises the kind by its length. One new right-click entry, "Checksum", for every file.
7. **Disk images (`.dmg`, `.vhd`, `.vhdx`) move to a stage of their own after the release.** Each holds a whole file system, such as NTFS or Apple's, so they are as much work as everything else here. Windows already opens `.vhd` and `.vhdx` with a double click.
8. **zipit gets its own small readers for `.iso`, `.wim`, `.cab`, `.cpio`, `.deb`, `.rpm` and `.Z`.** The free `.iso` library can't read files stored in several places, the `.cab` one starts again from the beginning for each file, and the `.wim` ones have a licence that doesn't fit MIT.
9. **Not opened:** `.esd` files and other `.wim` files with LZMS compression, `.cab` files with Quantum compression or in several parts, and program files that aren't archives. zipit says so by name.
10. **zipit doesn't offer to become the default app for `.iso`,** because Windows opens those itself. It is in "Open with" and the right-click menu.

## Global Constraints

- Nothing is ever written over or deleted silently. An archive appears under its name only when it is complete and tested.
- A failed, cancelled or interrupted change leaves the old archive byte for byte as it was.
- No content, password or name appears in a temporary file, a log or a setting. The unfinished archive beside the old one is the only new file, and it is as encrypted as the old one.
- Format readers only supply data. Every extracted file goes through `sink.rs`.
- `zipit-core` never prints, and `unsafe` stays in `winfs.rs`, `zipit-sfx/src/dialog.rs` and tests.
- At most half of the PC's memory. Sizes in an archive are claims: nothing is reserved because of them alone.
- A damaged or hostile archive may cost an error, never a crash, an endless loop or a full memory.
- Every library has a licence from `about.toml`. No UnRAR code, no LGPL or GPL.
- Every sentence is made in Rust, short and in plain words, and also works for a screen reader.
- Tests first. `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check` pass after every task.

## Review Focus

1. **Another program changes or replaces the archive between opening it and "Save changes":** zipit notices, changes nothing and says so. Pinned in Task 1.
2. **The disk is almost full, or the PC is switched off during saving:** the old archive is still there and opens. Pinned in Task 1.
3. **An added file has the name of one that is there, or differs only in upper and lower case:** zipit asks, and no name is there twice. Pinned in Tasks 1 and 4.
4. **A `.zip` from Linux or a Mac with rights, comments and dates zipit doesn't show:** files that weren't changed keep all of it. Pinned in Task 1.
5. **An `.iso` made to trick programs, with folders that contain themselves, or two names for one place:** listing ends, and nothing is written outside the chosen folder. Pinned in Task 7.

## Files

```
crates/zipit-core/src/change/mod.rs    what every change does: plan, new file, check, swap
crates/zipit-core/src/change/zip.rs    copies the entries of a .zip as they are
crates/zipit-core/src/change/tar.rs    the same for .tar, alone or compressed
crates/zipit-core/src/change/seven.rs  copies whole blocks of a .7z
crates/zipit-core/src/change/zipit.rs  copies whole blocks of a .zipit
crates/zipit-core/src/checksum.rs      all six kinds in one pass, and comparing
crates/zipit-core/src/other/iso.rs     .iso: ISO 9660, Joliet, Rock Ridge and UDF
crates/zipit-core/src/other/wim.rs     .wim with XPRESS and LZX
crates/zipit-core/src/other/cab.rs     .cab
crates/zipit-core/src/other/unix.rs    .cpio, ar (.deb) and .rpm
crates/zipit-core/src/other/old.rs     .lzh, .arj and .Z
crates/zipit-app/src/changes.rs        the changes that aren't saved yet, and what the list shows
```

---

### Task 1: Changing `.zip` and `.tar`

**Files:** Create `change/mod.rs`, `change/zip.rs`, `change/tar.rs`, `tests/changing.rs`. Modify `lib.rs`, `error.rs`, `pack.rs`, `write/zip.rs`, `write/tar.rs`, `other/mod.rs`.

**Interfaces:**
- Produces, for everyone:

```rust
/// Paths are the ones in the archive, with `/`. A folder stands for everything in it.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub delete: Vec<String>,
    pub rename: Vec<(String, String)>,
    /// What to add, and the folder in the archive it goes into; "" is the top.
    pub add: Vec<(PathBuf, String)>,
    /// Added files replace those with the same name. Otherwise that is `Error::WouldOverwrite`.
    pub replace: bool,
}
pub fn change(archive: &Archive, changes: &Changes, opts: &PackOptions, progress: &dyn Progress) -> Result<PackReport>;
/// Why this archive can't be changed, or `None`.
pub fn cant_change(archive: &Archive) -> Option<CantChange>;
pub enum CantChange { Rar, SingleFile, Split, Program, ReadOnlyType, HoldsUnknown }
```

- Produces, for the types: `Plan { keep: Vec<Kept>, add: Scan }` with `Kept { entry: usize, path: String }`, and in each file `fn rewrite(old: &Archive, plan: Plan, out: &mut dyn Target, opts: &PackOptions, progress: &dyn Progress) -> Result<Written>`.
- `Error` gets `BadName(String)`, `CantChange(CantChange)` and `ChangedMeanwhile(PathBuf)`.
- Order: deletions first, then renames, then additions. `Archive` remembers the size, date and file number the archive had when it was opened.

- [ ] **Step 1:** Tests of the plan, without files: a folder is deleted and renamed with everything in it; `a` to `A` is a rename; a rename onto an existing name, into itself, to `..`, `CON` or an empty name is `Error::BadName`; `Photo.jpg` added beside `photo.JPG` is `WouldOverwrite`, and with `replace` one of them is left.
- [ ] **Step 2:** Tests for `.zip`, `.tar`, `.tar.gz`, `.tar.bz2`, `.tar.xz` and `.tar.zst`: delete, rename and add at once, then NanaZip and `tar.exe` list and test the result. In a `.zip`, the compressed bytes, the extra fields, the comment and the Unix rights of a kept file are the same as before. A kept entry of a `.tar` keeps its owner and rights. A name with `ä` that was stored the old way stays readable. A `.zip` with a password keeps it, and a file added to it is encrypted.
- [ ] **Step 3:** Tests of safety: with each of cancelled in the middle, a full disk (a `Target` that fails), a damaged kept file, an unreadable added file and an archive replaced by another program since it was opened, `change` fails, the old archive has the same SHA-256, and the folder has no new file. Deleting everything leaves an empty archive that opens.
- [ ] **Step 4:** Run `cargo test -p zipit-core --test changing`. Expected: FAIL, `change` doesn't exist. Move what `pack_up_to` does after writing into a function both use, implement, run. Expected: pass.
- [ ] **Step 5:** Commit "change .zip and .tar archives".

### Task 2: Changing `.7z` and `.zipit`

**Files:** Create `change/seven.rs`, `change/zipit.rs`. Modify `write/seven.rs`, `write/zipit.rs`, `format.rs`, `builder.rs`, `tests/changing.rs`.

**Approach:** A block without deleted files is copied as it is, with `ArchiveWriter::push_raw_block` for `.7z`. That library writes the names in clear unless the content methods with the password are set again, so they always are if the old names were hidden. A block with some is unpacked in memory, and what stays is packed again. In a `.zipit`, unused chunks are dropped with their block's repacking, and an added file reuses chunks that are there. With a password, a `.zipit` gets a new salt, so every block is encrypted again. Files, folders and dates that aren't changed stay as they are.

- [ ] **Step 1:** Run the tests of Task 1 for `.7z`, `.7z` with hidden names, `.zipit` and `.zipit` with a password too.
- [ ] **Step 2:** Test `what_is_deleted_is_gone`: a file of 200 KB of noise is packed with others that don't shrink, then deleted. No 64-byte piece of it is in the new archive, for all types without a password.
- [ ] **Step 3:** Test `hidden_names_stay_hidden`: after a change, a `.7z` with hidden names doesn't open without the password, and no name is found in its bytes. Tests: deleting one of 100 files from an archive with several blocks leaves the packed bytes of all other blocks the same; two files that share all chunks, one deleted, the other still extracts; adding a copy of a file that is there makes a `.zipit` less than 1 KB larger; an archive made by the self-extracting `.exe` stays unchangeable.
- [ ] **Step 4:** Run, see them fail, implement, run. Expected: pass. Add a changed archive to `hostile.rs`.
- [ ] **Step 5:** Commit "change .7z and .zipit archives".

### Task 3: Changing on the command line

**Files:** Modify `zipit-cli/src/main.rs`, `tests/cli.rs`.

- [ ] **Step 1:** Tests: `zipit add <archive> <paths>... [--to <folder>] [--overwrite]`, `zipit delete <archive> <path>...` and `zipit rename <archive> <old> <new>` work and print one line, such as "Deleted 2 files. Notes.zip is now 1.2 MB."; a path that isn't in the archive gives exit code 1 and changes nothing; a `.rar` gives "zipit can't change .rar files, because only WinRAR may create them."
- [ ] **Step 2:** Run, see them fail, implement, run. Expected: pass. Commit "add, delete and rename from the command line".

### Task 4: Changing in the window

**Files:** Create `zipit-app/src/changes.rs`. Modify `ui/*`, `session.rs`, `view.rs`, `picks.rs`, `jobs.rs`, `words.rs`, `main.rs`.

**Interfaces:** `Row` gets `state: Same | Deleted | Added | Renamed { was: String }`. `ToPage::Open` gets `can_change: Option<String>` (the reason if not) and `changes: u64`. New calls from the page: `delete()`, `rename(path, name)`, `add()`, `undo(path)`, `discard()`, `save()`.

- [ ] **Step 1:** Session tests: with changes, the main button is "Save changes" and the other one "Discard changes"; "Undo" on the last change brings "Extract all" back; a deleted folder shows its content as deleted; a file added twice is there once; an added file with a taken name asks Replace, Keep mine or Keep both; files dropped on the list go into the shown folder, and an archive dropped there is opened after asking if there are changes; after saving, the same folder is shown again; closing the window or Back with changes asks first; if saving fails, the changes are still there.
- [ ] **Step 2:** Page tests: F2 renames in place with only the part before the ending selected, Enter keeps and Escape leaves it; Delete marks what is picked, or the current line; Ctrl+Z undoes the last change; a screen reader hears "map.pdf, will be deleted"; "Rename" is there for exactly one picked line; for an archive that can't be changed, the reason stands in place of the three buttons.
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. Look at pictures in every theme.
- [ ] **Step 4:** Commit "change archives in the window".

### Task 5: Checksums

**Files:** Create `checksum.rs`. Modify `ui/*`, `session.rs`, `start.rs`, `gather.rs`, `installer/hooks.nsh`, `zipit-cli/src/main.rs`, `check-install.ps1`.

**Interfaces:** Produces `Checksums { sha256, sha1, md5, sha512, crc32, blake3 }` as lower-case hex strings, `checksums(path: &Path, progress: &dyn Progress) -> Result<Checksums>` and `Checksums::compare(&self, text: &str) -> Match::{Same(&'static str), Different(&'static str), NotAChecksum}`.

- [ ] **Step 1:** Tests with published numbers: the empty file and `abc` for all six kinds. `compare` ignores spaces, upper case, dashes, a leading `sha256:` and a file name after it. 64 characters are compared with SHA-256 and BLAKE3, and "Different" names the kind that was expected. A file is read once for all six, on several cores.
- [ ] **Step 2:** Tests: `--checksum <files>` opens the new screen; several files show a list of names with their SHA-256; "Copy" copies only the checksum; the result appears while typing and is read aloud; `zipit checksum <files>` prints lines that `sha256sum -c` accepts, `--kind md5` changes the kind, and `--compare <text>` gives exit code 1 if it is different.
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. Commit "show and compare checksums".

### Task 6: Compressed files: `.lz4`, `.br`, `.lz` and `.Z`

**Files:** Modify `other/mod.rs`, `other/tar.rs`. Create `other/old.rs` with the reader for `.Z`.

- [ ] **Step 1:** Tests with files from NanaZip (`.lz4`, `.br`) and `tar.exe` (`.tar.lz`, `.tar.Z`): each opens alone and with a `.tar` in it; `.br` has no signature, so it is recognised only by its name, and another file called `.br` gives "This isn't an archive zipit can open"; a cut file is damaged; `.lz` with several members is read to the end; `.Z` with 9 to 16 bits per code works.
- [ ] **Step 2:** Run, see them fail, implement, run. Expected: pass. Add all four to `hostile.rs`. Commit "open .lz4, .br, .lz and .Z files".

### Task 7: `.iso`

**Files:** Create `other/iso.rs`.

- [ ] **Step 1:** Tests with images from `tar.exe --format iso9660` (Rock Ridge and Joliet) and from Windows' own `IMAPI2FS` (UDF): names such as `ăîșț 日本.txt`, dates, empty folders and links are the same as in NanaZip's list. UDF is preferred, then Rock Ridge, then Joliet, then the short names.
- [ ] **Step 2:** Tests with images built in the test: a file in three places, a file over 4 GB (sparse, never written whole), a folder that contains itself, folders 2,000 deep, a file that starts after the end, a file with a size of 2^63. Each ends within a second with files or with "damaged", and never reads outside the image.
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. Add to `hostile.rs`. Commit "open .iso files".

### Task 8: `.cab` and `.wim`

**Files:** Create `other/cab.rs`, `other/wim.rs`.

- [ ] **Step 1:** Tests for `.cab` with files from `makecab.exe`: stored, MSZIP, LZX with 15 and 21 bits, 500 files in one folder read in one pass, names with `ä`. Quantum and a set of several files say that zipit can't open them.
- [ ] **Step 2:** Tests for `.wim`: NanaZip makes an uncompressed one. Making XPRESS and LZX ones needs `dism.exe` as administrator, so ask the user for that one click, and keep two files under 100 KB as fixtures. Without them, both methods are tested only against Microsoft's published examples, and `docs/decisions-stage-2d.md` says so. Several images appear as folders `1`, `2` and so on, as in NanaZip. Every file is compared with its SHA-1.
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. Add both to `hostile.rs`. Commit "open .cab and .wim files".

### Task 9: `.cpio`, `.deb`, `.rpm`, `.lzh` and `.arj`

**Files:** Create `other/unix.rs`. Modify `other/old.rs`.

- [ ] **Step 1:** Tests for `.cpio` from `tar.exe` (`cpio` and `newc`), `.deb` and `.rpm` built in the test from it. A `.deb` shows the files of its `data.tar`, not the three parts inside it, and an `.rpm` those of its `.cpio`. Links that lead out of the folder are skipped with the reason.
- [ ] **Step 2:** Tests for `.lzh` (methods 0, 1, 4, 5, 6, 7) and `.arj` (0 to 4) with the sample files of the `delharc` and `unarj-rs` projects. An `.arj` entry that claims to be larger than the memory limit is left out with a reason, because that library unpacks a file in one go.
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. Add all to `hostile.rs`. Commit "open .cpio, .deb, .rpm, .lzh and .arj files".

### Task 10: Self-extracting archives of other programs

**Files:** Modify `other/mod.rs`, `other/seven.rs`, `other/rar.rs`, `other/zip.rs`.

- [ ] **Step 1:** Tests: an `.exe` from NanaZip's `-sfx`, and a small program followed by a `.zip` and by a `.rar`, open as what they hold. The program itself is never started. An ordinary program, such as `notepad.exe`, is no archive, also if a signature appears somewhere in it by chance. A search ends after the first 4 MB behind the program's own sections.
- [ ] **Step 2:** Run, see them fail, implement, run. Expected: pass. Commit "open self-extracting archives of other programs".

### Task 11: Installer, notices and final check

**Files:** Modify `installer/hooks.nsh`, `zipit-app` file filters, `check-install.ps1`, the spec, `docs/decisions-stage-2d.md`.

- [ ] **Step 1:** Each new type gets a name in Explorer, "Open with" and the right-click entries. `.deb`, `.rpm` and `.arj` are registered too, `.br` and `.Z` as well. `.iso` keeps Windows' own double click. The install check covers "Checksum", changing a `.zip`, and one file of each new type. It removes and reinstalls zipit, so ask the user first.
- [ ] **Step 2:** Time one run each: deleting a small file from a 1 GB `.zip` and `.zipit` takes at most 3 times as long as copying the file, and is compared with NanaZip.
- [ ] **Step 3:** `build-release.ps1` runs through with the new licence notices. The spec's table gets decision 7, and known gaps go into `docs/decisions-stage-2d.md`.
- [ ] **Step 4:** `cargo test --workspace`, clippy, and commit "finish stage 2d".

## Downloads

Only after the user's OK, from crates.io: `md-5`, `lzxd`, `delharc`, `unarj-rs` and what they need themselves (`bitstream-io`, `bytemuck` and an older `delharc`). All are MIT or Apache-2.0. `sha2`, `crc32fast`, `lz4_flex` and `brotli-decompressor` are already on this PC, because the window's framework or its tools use them.
