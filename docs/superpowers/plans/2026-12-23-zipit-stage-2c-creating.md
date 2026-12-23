# zipit Stage 2c: Creating Every Type, Passwords, Parts and Self-Extracting Archives Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** zipit creates `.zip`, `.7z` and `.tar` files besides its own, protects archives with a password, splits them into parts, makes self-extracting ones, and can move the originals to the recycle bin afterwards.

**Architecture:** `pack()` keeps everything that is the same for all types: scanning, the unfinished file, the check, the final name and the report. Behind it, one small writer per type turns scanned files into bytes. Every finished archive is opened again with zipit's own reader and tested before it gets its name.

**Tech Stack:** Rust, the `zip`, `sevenz-rust2`, `tar`, `flate2`, `bzip2`, `lzma-rust2` and `zstd` libraries already in the project, plus `argon2` and `chacha20poly1305` for passwords in `.zipit` files.

**Spec:** [docs/superpowers/specs/2026-12-23-zipit-design.md](../specs/2026-12-23-zipit-design.md), sections "Everything NanaZip does", "How packing works", "Safety", "The window" and "Windows integration"

**Before this:** stage 2b, merged into `main`. **After this:** 2d changes archives, shows checksums and opens more types; 2e is the GitHub release.

## Decisions in this plan

Change any you disagree with.

1. **The Pack screen stays as it is** ([picture](2026-12-23-zipit-stage-2c-options.png)). One quiet button, "Options", stands where "Test" is on the Open screen. What is chosen there appears as one line under "Save to", such as "With a password, in parts of 4 GB".
2. **Only modern encryption.** `.zipit`: Argon2id and XChaCha20-Poly1305. `.7z` and `.zip`: AES-256. The old `.zip` encryption can be broken in minutes, so zipit opens it but never writes it. The price: Explorer can't open a `.zip` with a password, and the Options window says so.
3. **With a password, names are hidden too** in `.zipit` and `.7z`. A `.zip` can't do that, and the Options window says so.
4. **A password is typed twice**, unless "Show" is on. A typing mistake would lock the files forever.
5. **Nothing of this is remembered** for the next archive. A password or "Move the originals" from last time would be a bad surprise.
6. **Originals go to the recycle bin only if everything went well:** the archive was read back from the disk and is fine, no file was left out, and no file changed since it was packed. Where Windows has no recycle bin, such as on USB sticks and network drives, they stay, and the Done screen says so.
7. **The three modes count for every type.** A `.zip` always uses Deflate, because every program can read that. The window offers `.zipit`, `.zip`, `.7z` and `.tar.gz`. The command line can also create `.tar`, `.tar.bz2`, `.tar.xz`, `.tar.zst` and, from a single file, `.gz`, `.bz2`, `.xz` and `.zst`.
8. **The right-click menu gets one more entry, "Pack as .zip"**, because that is what others can open.
9. **Self-extracting archives always hold a `.zipit`.** They show one plain Windows dialog. Above 4 GB, which is Windows' limit for programs, there is a small `.exe` next to the `.zipit` file. Without a signature, Windows warns about them as about the installer.

## Global Constraints

- Nothing is ever written over or deleted silently. An archive appears under its name only when it is complete and tested.
- zipit reads original files and never changes them. Only decision 6 moves them.
- No file, password or name appears in a temporary file, a log or a setting. Passwords are wiped from memory after use, and the page never gets one back.
- `zipit-core` never prints, and `unsafe` stays in `winfs.rs` and the small program of Task 9.
- At most half of the PC's memory, as before.
- A damaged or hostile archive may cost an error, never a crash. That includes made-up settings for Argon2id: at most 1 GB and 16 passes are accepted.
- Every library has a licence from `about.toml`. No UnRAR code.
- Every sentence is made in Rust, short and in plain words, and also works for a screen reader.
- Tests first. `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check` pass after every task.

## Review Focus

1. **"Move the originals" is on and the disk fills up, a file is locked, or the PC is switched off in the middle:** all originals are still where they were. Pinned in Task 7.
2. **A file changes while it is being packed:** it isn't moved to the recycle bin, and the Done screen names it. Pinned in Task 7.
3. **An older set of parts with the same name has more parts than the new one:** old and new parts never mix. Pinned in Task 6.
4. **A `.zip` with 70,000 files, a file over 4 GB, or names like `日本.txt`:** Explorer, NanaZip and Windows' `tar.exe` read it. Pinned in Task 2.
5. **A password with `ä`, `ț` or an emoji:** NanaZip opens the `.7z` and `.zip` with it, and zipit opens its own on another PC. Pinned in Tasks 2, 3 and 5.

## Files

```
crates/zipit-core/src/write/mod.rs     what all writers share; which type a name asks for
crates/zipit-core/src/write/zipit.rs   the pipeline of today's pack.rs, moved
crates/zipit-core/src/write/zip.rs     .zip
crates/zipit-core/src/write/seven.rs   .7z
crates/zipit-core/src/write/tar.rs     .tar, alone or compressed
crates/zipit-core/src/write/split.rs   a file that is written as numbered parts
crates/zipit-core/src/crypt.rs         the password of a .zipit file
crates/zipit-core/src/pack.rs          scanning, the unfinished file, the check, the name, the report
crates/zipit-sfx/                      the small program in front of a self-extracting archive
```

---

### Task 1: One door for writing

**Files:** Create `write/mod.rs`, `write/zipit.rs`. Modify `pack.rs`, `lib.rs`, `zipit-cli/src/main.rs`.

**Interfaces:**
- Produces, for everyone: `PackOptions` gets `kind: PackKind`, `password: Option<Password>`, `split: Option<u64>`. `PackKind::{Zipit, Zip, SevenZip, Tar, TarGz, TarBz2, TarXz, TarZst, Gz, Bz2, Xz, Zst}` with `from_name(&Path) -> Option<PackKind>` and `ending() -> &'static str`.
- Produces, for writers: `pub(crate) trait Writer { fn write(&self, scan: Scan, out: &mut dyn Target, opts: &PackOptions, progress: &dyn Progress) -> Result<Written>; }`, `pub(crate) trait Target: Write + Seek + Send {}`, `Written { files: u64, raw_bytes: u64, skipped: Vec<Skipped>, unreadable: bool }`.

- [ ] **Step 1:** Tests: `from_name` knows `a.zipit`, `a.ZIP`, `a.tar.gz`, `a.tgz`, `a.tar.zst`, `a.txt.gz` and nothing else; `zipit pack x -o a.rar` says "zipit can't create .rar files. Choose .zipit, .zip, .7z or .tar"; every existing test of packing still passes.
- [ ] **Step 2:** Run, see the new ones fail, move the pipeline behind `Writer`, run `cargo test --workspace`. Expected: pass.
- [ ] **Step 3:** After writing and before the final name, `pack()` opens the unfinished file with `Archive` and runs `test_archive`. Test: a writer that writes one wrong byte gives `Error::Damaged`, and nothing is left at the destination. For `.zipit` this is skipped, because every block is already checked while packing. Task 7 adds it there.
- [ ] **Step 4:** Commit "make room for writing other types".

### Task 2: `.zip`

**Files:** Create `write/zip.rs`. Test: `tests/creating.rs`.

- [ ] **Step 1:** Tests, each read back by zipit, NanaZip (`7z t` and `7z x`) and Python's `zipfile`, with every byte, name and date compared: the sample tree in all three modes; 70,000 empty files; a file of 4.5 GB made of zeros (ignored by default, run by hand); names in Japanese and with an emoji; empty folders; a file that can't be read is left out and listed.
- [ ] **Step 2:** Tests with the password `pä55 ț🔑`: NanaZip opens it, its list says `AES-256`, and a wrong one is refused by both.
- [ ] **Step 3:** Run, see them fail, implement: files up to 16 MB are compressed on all cores with `ZipFileBuilder` and added in order; larger ones are compressed one after another while small ones go on in the background. Dates are stored exactly, not only to 2 seconds. Already compressed files are stored as they are. Run. Expected: pass.
- [ ] **Step 4:** Cancelling in the middle leaves nothing. Commit "create .zip files".

### Task 3: `.7z`

**Files:** Create `write/seven.rs`. Test: `tests/creating.rs`.

- [ ] **Step 1:** The same tests as in Task 2. With a password, `7z l` without it can't list the names.
- [ ] **Step 2:** Run, see them fail, implement: files of the same kind go into blocks of 16 MB (Fast), 64 MB (Balanced) or 256 MB (Max) of original data, each packed with LZMA2 by `prepare_block` on its own core and added in order, never more at once than fit into the memory limit. Run. Expected: pass.
- [ ] **Step 3:** Commit "create .7z files".

### Task 4: `.tar`, alone and compressed, and single compressed files

**Files:** Create `write/tar.rs`. Test: `tests/creating.rs`.

- [ ] **Step 1:** Tests for `.tar`, `.tar.gz`, `.tar.bz2`, `.tar.xz` and `.tar.zst`: Windows' `tar.exe`, NanaZip and zipit read them back; paths of 300 characters and exact dates survive; a password is refused with "Only .zipit, .7z and .zip files can have a password". `notes.txt.gz`, `.bz2`, `.xz` and `.zst` hold exactly that file; a folder or two files are refused with "A .gz file holds a single file. Choose .tar.gz".
- [ ] **Step 2:** Run, see them fail, implement. gz, xz and zst are compressed on all cores, in pieces that every program reads as one file. Run. Expected: pass.
- [ ] **Step 3:** Commit "create .tar files".

### Task 5: Passwords for `.zipit`

**Files:** Create `crypt.rs`. Modify `format.rs`, `extract.rs`, `write/zipit.rs`, `other/mod.rs`. Add samples `tests/fixtures/v1-password.zipit`.

**The format:** bit 0 of the header's flags is set. After the header come 32 bytes: salt 16, Argon2id memory in KB u32, passes u32, lanes u32, zero u32. New archives use 65,536 KB, 3 passes and 4 lanes, the second recommendation of RFC 9106. The 32-byte key encrypts every block and the index with XChaCha20-Poly1305. The nonce is the block's number, with a different first byte for the index. It never repeats, because each archive has its own salt and so its own key. The header and the 32 bytes are authenticated with every piece, so nobody can change them. The index holds names, dates, sizes and checksums, so all of these are hidden. What stays visible: the size of the archive and its number of blocks.

**Interfaces:** Produces `crypt::Key::new(password: &Password, settings: &Settings) -> Result<Key>`, `Key::seal(&self, number: u64, data: &mut Vec<u8>)`, `Key::open(&self, number: u64, data: &mut Vec<u8>) -> bool`. `Archive::open_with` gives `PasswordNeeded` and `WrongPassword` for `.zipit` as for other types.

- [ ] **Step 1:** Tests with published numbers: Argon2id from RFC 9106, XChaCha20-Poly1305 from its draft standard.
- [ ] **Step 2:** Tests: a round trip in every mode; a wrong password says so; a changed byte in the header, in a block, in the index, two swapped blocks and a cut file are all damage and never wrong data; no name, no 16-byte piece of a file and no password is found in the archive's bytes; two archives of the same folder with the same password differ; 2 GB for Argon2id is refused at once; zipit from stage 2b says "made by a newer version".
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. Add the password to the fuzz tests of `hostile.rs`.
- [ ] **Step 4:** Commit "protect .zipit files with a password".

### Task 6: Parts

**Files:** Create `write/split.rs`. Modify `pack.rs`, `extract.rs`.

**Interfaces:** Produces `Split::create(out: &Path, size: u64) -> Result<Split>`, which is a `Target`, and `Split::finish(self) -> Result<Vec<PathBuf>>`.

- [ ] **Step 1:** Tests: `a.7z.001`, `a.zip.001` and `a.zipit.001` open in zipit from any part, and the first two in NanaZip; an archive smaller than one part becomes a normal file without a number; sizes of 1 KB, 1 byte more and 1 byte less than the archive work; the disk fills up in part 3 and nothing is left.
- [ ] **Step 2:** Tests: if any `a.7z.` with a number exists, zipit asks. After "Replace", the old parts are deleted only once the new ones are complete, also those the new set doesn't have.
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. `.tar` files can be split too.
- [ ] **Step 4:** Commit "split archives into parts".

### Task 7: Moving the originals to the recycle bin

**Files:** Modify `winfs.rs` (`recycle(paths: &[PathBuf]) -> io::Result<()>`, `has_recycle_bin(path: &Path) -> bool`), `scan.rs`, `pack.rs`. `PackReport` gets `originals: Originals::{Kept, Moved, KeptBecause(String)}`, `PackOptions` gets `recycle: bool`.

- [ ] **Step 1:** Tests on a folder made for this: after success it is gone, and the archive holds everything. It stays, completely and with a reason, if a file was left out, a file has another size or date than when it was packed, a new file appeared in it, the archive is damaged on the disk, the work is cancelled, or the drive has no recycle bin. The archive itself is never moved, also if it is in the folder.
- [ ] **Step 2:** Run, see them fail, implement with `SHFileOperationW` and `FOF_ALLOWUNDO`, never with a permanent delete. The finished archive is read back from the disk first. Run. Expected: pass.
- [ ] **Step 3:** Commit "move originals to the recycle bin".

### Task 8: Options in the window

**Files:** Modify `ui/*`, `session.rs`, `jobs.rs`, `words.rs`, `view.rs`, `main.rs`, `installer/hooks.nsh`, `start.rs`, `zipit-cli/src/main.rs`.

**Interfaces:** `Packing` becomes `{ mode, kind, password, split, exe, recycle }`. `ToPage::Pack` gets `chosen: String`, the line under "Save to".

- [ ] **Step 1:** Window tests: Options opens with the mouse and the keyboard, and Escape closes it; choosing `.zip` changes the name under "Save to"; `.tar.gz` turns the password off with a reason; two different passwords are refused in place; the Working and Done screens say what happens to the originals; going back to the Start screen forgets everything; every control has a name and can be reached.
- [ ] **Step 2:** "Pack as .zip" in the right-click menu, option `--pack-zip`. The command line gets `--password` (asks for it, twice), `--split <size>`, `--exe`, `--recycle`, and takes the type from the name after `-o`.
- [ ] **Step 3:** Run, see them fail, implement, run. Expected: pass. Look at pictures in every theme.
- [ ] **Step 4:** Commit "choose type, password and parts in the window".

### Task 9: Self-extracting archives

**Files:** Create `crates/zipit-sfx`. Modify `pack.rs`, `extract.rs`, `scripts/build-release.ps1`, `tauri.release.conf.json`, `scripts/check-install.ps1`.

**Interfaces:** Produces `make_exe(stub: &Path, archive: &Path, out: &Path) -> Result<Vec<PathBuf>>`. `Archive::open` also opens such an `.exe`.

- [ ] **Step 1:** Tests: the program extracts beside itself or into a chosen folder; asks for a password; says what couldn't be extracted; never overwrites silently; works from a folder with spaces and `ä`; an archive over 4 GB becomes two files; a cut `.exe` says that it is damaged; `7z t` isn't expected to open it, zipit is.
- [ ] **Step 2:** Run, see them fail, implement: one dialog with title, folder, password field if needed, progress bar and two buttons. It uses `zipit-core` for everything else and is at most 1.5 MB. It asks for no administrator rights and makes no connections. Run. Expected: pass.
- [ ] **Step 3:** Commit "make self-extracting archives".

### Task 10: Speed, notices and final check

- [ ] **Step 1:** `zipit-bench --create zip,7z,tar.zst` on the folders of stage 1 against NanaZip's normal level. Targets: `.zip` at least as fast at the same size, within 2%. `.7z` is measured and written down: the Rust packer is slower than NanaZip's, and a `.7z` is for others, not for speed.
- [ ] **Step 2:** `build-release.ps1` runs through, and the install check passes with the new menu entry.
- [ ] **Step 3:** Decisions and known gaps in `docs/decisions-stage-2c.md`, and the spec where something was decided differently.
- [ ] **Step 4:** `cargo test --workspace`, clippy, and commit "finish stage 2c".

## Downloads

Only after the user's OK, from crates.io: `argon2`, `chacha20poly1305` and what they need themselves (`blake2`, `chacha20`, `poly1305` and small helpers). All are MIT or Apache-2.0, from the RustCrypto project.
