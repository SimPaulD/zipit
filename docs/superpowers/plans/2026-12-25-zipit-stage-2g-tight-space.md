# zipit Stage 2g: Extracting Without Space for Both Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** zipit can extract an archive that doesn't fit beside its own files, by freeing each part of the archive once its files are safely on the disk, and can go on after any interruption.

**Architecture:** Each type that allows it lists its *steps*: which files or blocks to unpack in which order, and which bytes of the archive each step needs. A new module `drain` tests the archive, runs the steps in rounds of 1 GB through the existing `Sink`, makes each round durable, writes a note into a second stream of the archive file, and frees the bytes that no later step needs.

**Tech Stack:** Rust and the libraries in the project. No new ones; `windows-sys` gets the features `Win32_System_IO` and `Win32_System_Ioctl`.

**Spec:** [2026-12-25-zipit-tight-space-design.md](../specs/2026-12-25-zipit-tight-space-design.md), and the sections "Safety" and "The window" of the [main design](../specs/2026-12-23-zipit-design.md)

**Before this:** stage 2d, on the branch `stage-2d-changing`. **After this:** 2e, the GitHub release.

## Decisions in this plan

Change any you disagree with.

1. **Compressed `.tar` files are left out**, unlike what I first said. They are one stream, so after a power cut the rest would be lost.
2. **Always the whole archive into a new folder.** If its name is taken, the new one gets a number. If only some files are picked, the offer doesn't appear.
3. **Anything zipit can't extract stops it before it starts:** damage, names Windows doesn't allow, links without the right to create them.
4. **If a file can't be written in the middle,** zipit stops there and keeps everything, instead of leaving the file out as it does otherwise.
5. **A round is 1 GB of extracted data,** or one step if that is larger. zipit keeps 256 MB of the drive free.
6. **The note about how far it is** is in a second stream of the archive file, which Windows keeps with the file. No extra file lies around, and it disappears with the archive. It holds the folder's name, but never a password.
7. **Not for** archives with a second name on the drive (hard links), in a cloud folder such as OneDrive, that are read-only, or that are programs. Freeing would reach further than the user expects, or fail.

## Global Constraints

- Order in every round: files flushed, note flushed, bytes freed. Never another one.
- Only bytes that no later step needs are freed, and never those needed to open the archive.
- Nothing is freed before the whole archive passed its test in the same run, or a valid note exists.
- After an interruption at any point, going on gives exactly the files that a normal extraction gives.
- `extract`, `test_archive` and `change` refuse a partly extracted archive and say what it is.
- Round: at most 1 GiB (`1 << 30`) of extracted data. Reserve: 256 MiB. Freed units: 64 KiB.
- `zipit-core` never prints. `unsafe` stays in `winfs.rs`, `zipit-sfx/src/dialog.rs` and tests.
- A hostile archive may cost an error, never a crash, an endless loop, a full memory, or bytes outside the archive.
- Every sentence is made in Rust, short and in plain words.
- Tests first. `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check` pass after every task.

## Review Focus

1. **The PC is switched off at any moment, also twice in a row:** "Continue" finishes with the right files. Pinned in Tasks 3 and 5.
2. **Between two runs, somebody deletes, moves or changes files in the `.zipit-part` folder:** zipit notices missing files and files of the wrong size, says which, and frees nothing more. Pinned in Task 3.
3. **Another program fills the drive meanwhile:** it stops before the drive is full, and goes on once there is space. Pinned in Task 3.
4. **A damaged or hostile archive whose blocks overlap or are used twice:** no byte is freed that a later file needs. Pinned in Task 2.
5. **The password is entered again for the rest of a `.zip` or `.7z` whose first files are freed:** the right one is accepted, a wrong one isn't. Pinned in Task 4.

## Files

```
crates/zipit-core/src/drain/mod.rs     the rounds, from the test to deleting the archive
crates/zipit-core/src/drain/steps.rs   what each step needs, what can be freed, how much space it takes
crates/zipit-core/src/drain/note.rs    how far it is, in a stream of the archive
crates/zipit-core/src/winfs.rs         sparse files, freeing, what a drive can do
crates/zipit-core/src/sink.rs          a sink that survives a stop and makes files durable
crates/zipit-core/src/extract.rs       reads a range of blocks; knows a partly extracted archive
crates/zipit-core/src/other/{mod,parts,zip,seven,tar}.rs   steps of each type
crates/zipit-core/tests/draining.rs    whole runs and interruptions
crates/zipit-cli/src/main.rs           --delete-as-it-goes
crates/zipit-app/src/{jobs,session,words}.rs, ui/          the offer, "Continue", "Stop"
```

---

### Task 1: What Windows has to do

**Files:**
- Modify: `crates/zipit-core/Cargo.toml`, `src/winfs.rs`, `src/other/parts.rs`
- Test: in both source files

**Interfaces:**
- Produces, in `winfs`:
  - `pub fn make_sparse(file: &File, on: bool) -> io::Result<()>` (`FSCTL_SET_SPARSE`)
  - `pub fn free_range(file: &File, range: Range<u64>) -> io::Result<()>` (`FSCTL_SET_ZERO_DATA`)
  - `pub fn disk_use(path: &Path) -> io::Result<u64>` (`GetCompressedFileSizeW`)
  - `pub fn can_free(folder: &Path) -> io::Result<bool>`: the drive has `FILE_SUPPORTS_SPARSE_FILES` and `FILE_NAMED_STREAMS`
  - `pub fn same_drive(a: &Path, b: &Path) -> io::Result<bool>`, by volume name, so that mounted folders are right
  - `pub fn other_names(file: &File) -> io::Result<u32>`: hard links besides this one
- Produces, in `Parts`: `pub fn paths(&self) -> &[PathBuf]`, and `pub fn holder(&self) -> Result<Holder>`. `Holder` has each part open for writing with `share_mode(FILE_SHARE_READ)` and marked sparse. `Holder::free(&self, range: Range<u64>) -> io::Result<()>` takes places in the whole archive and spreads them over the parts.

- [ ] **Step 1: Write the failing tests**

  - `freed_ranges_give_their_space_back`: 4 MiB of noise, a second reader opened before. Free `0..3 MiB`. `disk_use` is 1 MiB, the length is still 4 MiB, and the reader reads the last MiB unchanged.
  - `only_whole_units_are_freed`: free `10 KiB..110 KiB`: `disk_use` unchanged. Then `0..200 KiB`: 192 KiB less.
  - `a_sparse_file_takes_only_what_is_written`: `set_len(4 GiB)`, 1 MiB written at 3 GiB: `disk_use` ≤ 1 MiB + 64 KiB. After `make_sparse(false)` on a full file of 8 MiB + 5 bytes, the attribute is gone and the content is right.
  - `parts_are_freed_like_one_file`: three parts of 300, 500 and 200 KiB; `free(100 KiB..900 KiB)`; the first 100 KiB and the last 100 KiB are intact, the second part uses at most 64 KiB.
  - `nobody_else_can_write_meanwhile`: with a `Holder`, opening a part for writing fails, reading works, and `Parts` opened earlier still read.
  - `other_names_are_counted`: 0, then 1 after `fs::hard_link`.

- [ ] **Step 2:** Run `cargo test -p zipit-core --lib winfs parts`. Expected: doesn't compile, the functions are missing.
- [ ] **Step 3:** Implement them, `free_range` with `start < end` only; an empty range does nothing.
- [ ] **Step 4:** Run the same. Expected: all pass.
- [ ] **Step 5:** Commit "free parts of a file on the disk".

### Task 2: Steps, and how much space it takes

**Files:**
- Create: `crates/zipit-core/src/drain/mod.rs`, `src/drain/steps.rs`
- Modify: `src/lib.rs`, `src/extract.rs`, `src/other/{mod,zip,seven,tar}.rs`
- Test: in `steps.rs`, and `crates/zipit-core/tests/draining.rs`

**Interfaces:**
- Produces:

```rust
/// Unpacked in this order. Once steps 0..=n are done, `frees[n]` may go.
pub(crate) struct Step {
    pub files: Vec<usize>,      // entries it completes or adds to; for .zipit, empty
    pub blocks: Range<usize>,   // chunks of one block, only for .zipit
    pub needs: Vec<Range<u64>>, // bytes of the archive
    pub writes: u64,            // extracted bytes, copies of the same data counted each time
}
pub(crate) fn steps(archive: &Archive) -> std::result::Result<Vec<Step>, CantDrain>;
pub(crate) fn frees(steps: &[Step]) -> Vec<Vec<Range<u64>>>;
pub(crate) fn rounds(steps: &[Step]) -> Vec<Range<usize>>;

pub enum CantDrain { Stream, Kind, Program, LeftOut(Skipped), OtherDrive, Drive, OtherNames, Cloud, ReadOnly }
/// `needed` is the free space it takes at the worst moment, with the reserve.
pub struct DrainPlan { pub needed: u64, pub free: u64 }
pub fn plan_drain(archive: &Archive, dest: &Path) -> std::result::Result<DrainPlan, CantDrain>;
```

- `trait Reader` gets `fn steps(&self) -> Option<Vec<Step>> { None }`.

- [ ] **Step 1: Write the failing tests**

  - `what_a_later_step_needs_stays`: steps needing `[0..100, 200..300]`, `[50..150]`, `[200..250]`, `[300..400]` give frees `[0..50, 250..300]`, `[50..150]`, `[200..250]`, `[300..400]`.
  - `rounds_hold_a_gigabyte_or_one_step`: writes of 600, 300, 200, 3000 and 10 MiB give rounds `0..2, 2..3, 3..4, 4..5`.
  - `needed_space_is_the_worst_moment`: steps writing 1 GiB and needing 0.5 GiB each, ten of them: `needed` = 256 MiB + 1 GiB + 9 × 0.5 GiB, up to 1 % more for file records.
  - `every_type_lists_its_steps` (in `draining.rs`, by a hidden `#[doc(hidden)] pub fn drain_steps_of(path)` that returns `(files, needs)`): for `.zipit`, `.zip`, `.7z` with several blocks, `.tar`, a split `.zip` and archives with a password, every file with content is in the steps, all `needs` lie inside the archive, and none touches the list of files: the archive opens with the same entries after all `frees` are zeroed in a copy.
  - `types_that_cant`: `.tar.gz`, `.gz`, `.xz` and `.zst` give `Stream`; `.rar`, `.iso`, `.cab` give `Kind`; `.exe` gives `Program`; a hard-linked archive gives `OtherNames`; one with a left-out item gives `LeftOut`.

- [ ] **Step 2:** Run `cargo test -p zipit-core --lib drain` and `--test draining`. Expected: doesn't compile.
- [ ] **Step 3: Implement.**
  - `frees`: go through the steps backwards with the set of ranges that later steps need, and take that set away from each step's own ranges.
  - Space: go through the rounds and add up `writes`, rounded up to 4 KiB for each file, plus 1 KiB for each file and folder. After each round subtract the whole 64 KiB units inside everything freed so far. Going on after a stop, the same sum starts at the noted step.
  - `.zipit`: one step for each group of neighbouring chunks of the same block, in the order of the chunks; `writes` from a running sum over the chunk ranges of all files.
  - `.zip`: files by `header_start`. Each needs from there to the next one's start, the last one to `central_directory_start()`.
  - `.7z`: one step for each block, with all its packed streams. `.tar`: one for each header that has data, with all its hard-link copies, and `raw_file_position()` to its stored end. The headers stay, because the list is read from them.
- [ ] **Step 4:** Run the same. Expected: all pass.
- [ ] **Step 5:** Commit "work out which parts of an archive can be freed when".

### Task 3: The rounds, for `.zipit`

**Files:**
- Create: `crates/zipit-core/src/drain/note.rs`
- Modify: `src/drain/mod.rs`, `src/sink.rs`, `src/extract.rs`, `src/error.rs`, `src/change/mod.rs`
- Test: in `note.rs` and `sink.rs`, `tests/draining.rs`

**Interfaces:**
- Consumes: everything from Tasks 1 and 2.
- Produces:

```rust
/// Extracts into the new folder `dest` and deletes the archive on the way. If the archive has
/// a note, goes on with it, and `dest` is ignored.
pub fn drain(archive: &Archive, dest: &Path, progress: &dyn Progress) -> Result<ExtractReport>;
pub struct Rest { pub dest: PathBuf, pub part: PathBuf, pub done: u64, pub total: u64 } // bytes
impl Archive { pub fn rest(&self) -> Option<&Rest> }

// errors
Error::PartlyExtracted(PathBuf)      // the .zipit-part folder
Error::CantDrain(CantDrain)
Error::RestChanged(PathBuf)          // a file in that folder is missing or has another size
```

- `Sink::prepare_lasting(part: &Path, entries, without_top, left: impl Fn(usize) -> u64, ..)`: files are sparse, open or are created without `set_len` taking space, `complete` flushes, and `Drop` deletes nothing. `Sink::flush(&self) -> Result<()>` flushes files that are still open.
- `read_blocks` takes an additional `chunks: Range<usize>` and passes over all others.
- Progress: the test calls `checking`, the rounds call `update`, going on from `done`.

- [ ] **Step 1: Write the failing tests**

  - `the_newest_whole_note_counts`: two streams, `zipit.rest1` and `zipit.rest2`, written in turn, each with a number and a BLAKE3 checksum. If the newer one is cut or changed, the older one is used. If both are bad, that's an error and not "no note".
  - `everything_is_there_and_the_archive_is_gone`: `small_tree` and a file of 40 MiB in blocks of 4 MiB, with small rounds. The result equals a normal `extract` (names, content, dates, flags, web mark), the archive and the `.zipit-part` folder are gone, and no file is marked sparse.
  - `space_comes_back_on_the_way`: after each round, `disk_use` of the archive is at most what `needs` of the remaining steps add up to, plus 128 KiB for each freed range.
  - `it_goes_on_after_every_stop`: a hidden `stop_at: (round, After::{Files, Flush, Note, Free, Rename})` ends the run without cleaning up. For every round and every place: reopen, `rest()` is there or the archive is whole, `drain` again, result as above. Also with two stops in a row.
  - `cancelling_keeps_everything`: cancelled at every tenth question, then continued.
  - `nothing_starts_with_damage`: one changed byte in the last block, a name like `CON`, a link that can't be created (forced by a hidden switch): error, archive byte for byte as before, no folder left.
  - `a_file_that_cant_be_written_stops_it`: a folder stands where the file should go in round 2. Error with its name, nothing of that round is freed, and after removing it "go on" finishes.
  - `changes_in_the_part_folder_are_noticed`: a finished file deleted, another cut short: `RestChanged` with its path, nothing freed.
  - `a_full_drive_stops_it_in_time`: free space comes from a hidden function that drops after round 1: `NotEnoughSpace`, then it goes on.
  - `a_partly_extracted_archive_says_so`: `extract`, `test_archive`, `change` give `PartlyExtracted`; listing works.
  - `finished_but_not_deleted`: stopped after the rename: going on only deletes the archive. If neither folder exists, that's `Gone`, and the archive stays.

- [ ] **Step 2:** Run `cargo test -p zipit-core --test draining`. Expected: doesn't compile.
- [ ] **Step 3: Implement `drain`** in this order: check that it can (Task 2) and that the archive is as it was when opened; take the `Holder`; without a note, test everything and try a link if there are links; make the folder; first note; then rounds: check the free space, unpack, `flush`, check the report for skipped files, note, free from the start of the 64 KiB unit; links and folder dates; rename; last note; delete all parts. With a note: check every finished file's size, free the finished ranges once more, go on.
  How much a file still lacks is the sum of its chunks from the noted step on, so the note only needs the step's number.
- [ ] **Step 4:** Run `--test draining`, `--test extracting`, `--test hostile` and `--lib`. Expected: all pass.
- [ ] **Step 5:** Commit "extract an archive and free it on the way".

### Task 4: `.zip`, `.7z`, `.tar`, parts and passwords

**Files:**
- Modify: `src/other/{mod,zip,seven,tar}.rs`, `src/drain/mod.rs`, `src/extract.rs`
- Test: `tests/draining.rs`

**Interfaces:**
- `Reader::check(&self, password: &Password, is_there: &dyn Fn(usize) -> bool)`: only files whose data is still there are used to try the password. If none is left, any password counts, because nothing needs it any more.
- `Run` gets `done_before: u64`, so progress goes on across rounds.

- [ ] **Step 1: Write the failing tests**

  - `every_type_goes_on_after_every_stop`: the test of Task 3 for `.zip`, `.7z` with four blocks, `.tar` with hard links and long names, `.zipit` and `.zip` in three parts. At the end all parts are gone.
  - `passwords_still_work_for_the_rest`: `.zipit`, `.zip` and `.7z` with a password, stopped after half: a wrong password gives `WrongPassword`, the right one finishes. The password is in neither stream.
  - `many_small_files_give_their_space_back`: 5,000 files of 3 KiB in a `.zip`: after half of the steps, `disk_use` is at most 60 % of the size.
  - `overlapping_files_are_not_lost`: a `.zip` whose second entry lies inside the first one's data extracts like a normal extraction does, or doesn't start.

- [ ] **Step 2:** Run `--test draining`. Expected: the new ones fail.
- [ ] **Step 3:** Implement: a round reads the files of its steps with `Run::read`.
- [ ] **Step 4:** Run `--test draining`, `--test locked`, `--test others`, `--test splitting`. Expected: all pass.
- [ ] **Step 5:** Commit "free .zip, .7z and .tar archives on the way too".

### Task 5: The command line, and a real power cut

**Files:**
- Modify: `crates/zipit-cli/src/main.rs`
- Test: `crates/zipit-cli/tests/cli.rs`

**Interfaces:** `zipit extract ARCHIVE [-o FOLDER] --delete-as-it-goes`, which excludes `--only`, `--overwrite` and `--skip-existing`.

- [ ] **Step 1: Write the failing tests**

  - `extract_and_delete_on_the_way`: prints `Testing …`, then `Extracted 3 files, … and deleted MyGame.zipit`; exit code 0.
  - `too_little_space_mentions_it`: the message for `NotEnoughSpace` ends with `--delete-as-it-goes needs only 1.2 GB.` if it would work, and doesn't mention it if not (space from a hidden environment variable that only debug builds read).
  - `a_partly_extracted_archive_explains_itself`: a normal `extract` says `MyGame.zipit is partly extracted. Go on with: zipit extract MyGame.zipit --delete-as-it-goes`.
  - `killed_again_and_again`: 300 MB of mixed files, rounds of 16 MiB (same kind of variable). Start the program, kill it after a random 20 to 400 ms, and repeat until it finishes; the seed is printed. The result equals the original. Five times for `.zipit`, twice for `.zip`, at most a minute in all.

- [ ] **Step 2:** Run `cargo test -p zipit-cli`. Expected: the new ones fail.
- [ ] **Step 3:** Implement. No question is asked: whoever types the option means it.
- [ ] **Step 4:** Run the same. Expected: all pass.
- [ ] **Step 5:** Commit "zipit extract --delete-as-it-goes".

### Task 6: The window

**Files:**
- Modify: `crates/zipit-app/src/{jobs,session,words,main}.rs`, `ui/index.html`, `ui/app.js`
- Test: in `session.rs` and `jobs.rs`, `tests/window.rs`

**Interfaces:**
- `Job::Drain { archive: Arc<Archive>, dest: PathBuf }`, `Event::Tight { needed, free, with_deleting }`.
- `ToPage::Tight { title, detail, warning }`, a screen with "Cancel" and "Extract and delete the archive as it goes"; the page answers with `tight()`.
- `ToPage::Working` gets `stop: String`, the text of its button, and `AskToStop` gets `detail: String`.

Texts:

| Where | Text |
|---|---|
| Title | There isn't enough space |
| Detail | 250 GB needed, 90 GB free. zipit can delete the archive bit by bit while it extracts. Then 71 GB are enough. |
| Warning | At the end the archive is gone, and not in the recycle bin. If you stop halfway, you can continue later. |
| Working, first | Checking MyGame.zipit / Nothing is deleted before everything in it has been checked. |
| Working, then | Extracting MyGame.zipit / The archive is deleted as it goes. |
| Button while working | Stop |
| Closing the window | Stop extracting? / You can continue later. Keep the archive and the folder "MyGame.zipit-part". |
| Opened again | Partly extracted, 43% / Continue |
| Done | 1,204 files extracted / The archive is deleted. |

- [ ] **Step 1: Write the failing tests**

  - `with_too_little_space_it_offers_to_delete_on_the_way`: the screen appears with these texts; "Cancel" goes back and nothing has changed; agreeing extracts and the archive is gone.
  - `it_isnt_offered_when_it_cant_work`: `.tar.gz`, picked files, several archives, and too little space even so: the old message, for `.tar.gz` and `.rar` without a mention.
  - `a_taken_folder_name_gets_a_number`: `MyGame` exists: the files go to `MyGame (2)`.
  - `a_partly_extracted_archive_can_only_be_continued`: main button "Continue", the list can be looked at, no adding, deleting, testing or opening of files, with the reason.
  - `stopping_keeps_what_is_done`: "Stop" leads to the "Partly extracted" screen; closing the window ends the program only after the running round is safe or given up.
  - `a_locked_rest_asks_for_its_password`.
  - `window.rs`: the new screen has names for screen readers, and Escape is "Cancel".

- [ ] **Step 2:** Run `cargo test -p zipit-app`. Expected: the new ones fail.
- [ ] **Step 3:** Implement. The safe button "Cancel" has the focus.
- [ ] **Step 4:** Run the same, then take a screenshot of each changed screen in all six themes, as in stage 2a. Expected: all pass, and no text is cut off.
- [ ] **Step 5:** Commit "offer to delete the archive on the way when space is short".

### Task 7: A real drive that is too small

**Files:**
- Create: `docs/decisions-stage-2g.md`
- Modify: `docs/superpowers/specs/2026-12-23-zipit-design.md` ("Safety": the archive is deleted only in this mode)

- [ ] **Step 1:** Ask the user for one administrator click to create a virtual drive of 6 GB (NTFS, a `.vhdx` in the scratch folder). If they'd rather not, run on `C:` and compare `disk_use` only, and say so in the decisions.
- [ ] **Step 2:** On it, a `.zipit` of 4 GB with 5 GB of files, 3 GB of them one file. A normal extraction says that there isn't enough space; `--delete-as-it-goes` finishes. Compare all files. The free space never falls below 200 MB, measured four times a second.
- [ ] **Step 3:** The same once with the drive taken away in the middle (`Dismount-DiskImage`), attached again and continued.
- [ ] **Step 4:** Time it against `test` plus `extract` on `C:`, with 2 GB of large files and with 20,000 small ones. Expected: at most 1.3 times and 3 times as long. Write down the real numbers.
- [ ] **Step 5:** Detach the drive and delete its file. Write the decisions and known gaps.
- [ ] **Step 6:** Full suite, clippy, fmt, release build. Commit "decisions of stage 2g".
- [ ] **Step 7:** Ask the user before the installer check, as in stage 2d.
