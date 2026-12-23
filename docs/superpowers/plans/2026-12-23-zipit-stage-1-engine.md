# zipit Stage 1: Engine and Command Line Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A working `zipit` command that packs and extracts `.zipit` archives safely, plus a first measured comparison with NanaZip.

**Architecture:** `zipit-core` does all the work. Packing scans files, cuts them into content-defined chunks, stores each distinct chunk once in independent blocks, compresses blocks on all cores, and writes an index at the end. Extraction decodes each block once and scatters its chunks to every file that needs them, through one checked writer (`Sink`) that later stages reuse for other archive types.

**Tech Stack:** Rust (edition 2024, stable 1.100 or later, MSVC toolchain), zstd, lzma-rust2, fastcdc, blake3, postcard, rayon, clap.

**Spec:** [docs/superpowers/specs/2026-12-23-zipit-design.md](../specs/2026-12-23-zipit-design.md)

**Not in this plan:** the desktop window, default-app registration, other archive types, and special filters. They are stages 2 to 4.

## Global Constraints

- Windows 10 and 11, 64-bit.
- Every extracted file matches the original, byte for byte.
- Original files are never changed or deleted.
- Existing files are never overwritten silently.
- "zipit uses at most half of the PC's RAM."
- Block sizes: Fast 4 MB, Balanced 16 MB, Max 64 MB. Chunks average 64 KB.
- In Max, "zstd wins ties within 2%".
- Every extracted file is written through `Sink`. No other code creates files in a destination.
- `zipit-core` never prints and never exits the process. No `unwrap`, `expect` or slice indexing on values read from an archive.
- Every `unsafe` block is a Windows API call inside `winfs.rs`.
- Dependencies: `zstd` 0.14, `lzma-rust2` 0.27, `fastcdc` 5, `blake3` 1, `serde` 1, `postcard` 1, `rayon` 1, `crossbeam-channel` 0.5, `thiserror` 2, `walkdir` 3, `windows-sys` 0.101, `clap` 4, `indicatif` 0.18, `ctrlc` 3. Tests: `proptest` 1, `tempfile` 3, `assert_cmd` 2.

## Review Focus

1. **The archive is saved inside the folder being packed** (`zipit pack . -o out.zipit`): it must not pack itself. Pinned in Task 5.
2. **A file is locked by a running game:** it is skipped and listed, and everything else is packed. Pinned in Task 5.
3. **Names that differ only by case** (`A.txt`, `a.txt`), which Windows treats as one file: the second is reported, and the first is not overwritten. Pinned in Task 3.
4. **Overwriting fails halfway** because of damage or Ctrl+C: the user's existing file is still intact. Pinned in Task 6.
5. **Packing `.` or a drive root**, where there is no obvious name: `.` uses the real folder name, and a drive root asks for `-o`. Pinned in Task 8.

## Files

```
Cargo.toml                       workspace, shared dependency versions
crates/zipit-core/src/
  lib.rs                         public API, Mode, Progress, Skipped
  error.rs                       Error
  codec.rs                       compress, check and decompress one block
  format.rs                      header, footer, index, validation
  safe_path.rs                   stored name -> safe destination path
  winfs.rs                       Windows calls: attributes, free space, RAM
  sink.rs                        the only code that writes extracted files
  scan.rs                        find files, detect kinds, order them
  builder.rs                     chunking, duplicates, filling blocks
  pack.rs                        packing pipeline
  extract.rs                     Archive, extract, test
crates/zipit-core/tests/         round_trip.rs, hostile.rs, golden.rs, fixtures/
crates/zipit-testkit/src/lib.rs  sample folders and folder comparison
crates/zipit-cli/src/main.rs     the `zipit` command
crates/zipit-bench/src/main.rs   comparison with NanaZip
```

---

### Task 1: Project setup and block compression

**Files:** Create `Cargo.toml`, `.gitignore` (`/target`), `crates/zipit-core/Cargo.toml`, `lib.rs`, `error.rs`, `codec.rs`, `winfs.rs`

**Interfaces:**
- Produces:

```rust
// lib.rs
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Fast, Balanced, Max }
impl Mode { pub fn block_size(self) -> usize }            // 4, 16, 64 MiB

// error.rs
pub type Result<T> = std::result::Result<T, Error>;
pub enum Error {
    Io { path: PathBuf, source: io::Error }, NotAnArchive, Damaged(String),
    NewerVersion, OutputExists(PathBuf), WouldOverwrite(Vec<PathBuf>),
    NotEnoughSpace { needed: u64, free: u64 }, NoSuchEntry(String), NothingToPack, Cancelled,
}

// codec.rs
#[repr(u8)] pub enum Method { Store = 0, Zstd = 1, Lzma2 = 2 }
pub struct PackedBlock { pub method: Method, pub data: Vec<u8>, pub raw_len: u32, pub hash: [u8; 16] }
pub fn compress_block(raw: &[u8], mode: Mode) -> Result<PackedBlock>;
pub fn decompress_block(method: u8, data: &[u8], raw_len: u32, hash: &[u8; 16]) -> Result<Vec<u8>>;
pub fn workers_for(mode: Mode, threads: usize, memory_limit: u64) -> usize;

// winfs.rs
pub fn total_ram() -> u64;                                // GlobalMemoryStatusEx
```

- [ ] **Step 1: Install the tools. Needs the user's explicit yes first.** Rust through `winget install Rustlang.Rustup`, and the "Desktop development with C++" workload through the Visual Studio Installer (it asks for administrator approval).
  Run: `cargo --version`. Expected: `cargo 1.100` or later. Then build an empty `cargo new` project in a temporary folder. Expected: it links without errors.
- [ ] **Step 2: Create the workspace.** Run `git init`, then add the manifests. Set `[profile.dev.package."*"] opt-level = 3`, because unoptimised compression makes tests very slow. Commit the existing `docs/` folder with it.
- [ ] **Step 3: Write failing tests in `codec.rs`**

```rust
fn text(n: usize) -> Vec<u8> { b"level_01/texture_wall.dds;".iter().copied().cycle().take(n).collect() }
fn noise(n: usize) -> Vec<u8> { let mut v = vec![0; n]; blake3::Hasher::new().finalize_xof().fill(&mut v); v }

#[test] fn every_mode_restores_exactly() {
    for mode in [Mode::Fast, Mode::Balanced, Mode::Max] {
        for raw in [vec![], vec![7], text(3_000_000), noise(300_000)] {
            let p = compress_block(&raw, mode).unwrap();
            assert_eq!(decompress_block(p.method as u8, &p.data, p.raw_len, &p.hash).unwrap(), raw);
        }
    }
}
#[test] fn data_that_wont_shrink_is_stored() {
    let p = compress_block(&noise(1_000_000), Mode::Max).unwrap();
    assert_eq!((p.method as u8, p.data.len()), (0, 1_000_000));
}
#[test] fn wrong_bytes_length_or_method_are_errors() {
    let mut p = compress_block(&text(100_000), Mode::Fast).unwrap();
    assert!(matches!(decompress_block(1, &p.data, p.raw_len - 1, &p.hash), Err(Error::Damaged(_))));
    assert!(matches!(decompress_block(9, &p.data, p.raw_len, &p.hash), Err(Error::NewerVersion)));
    let mid = p.data.len() / 2; p.data[mid] ^= 1;
    assert!(matches!(decompress_block(1, &p.data, p.raw_len, &p.hash), Err(Error::Damaged(_))));
}
#[test] fn a_candidate_that_fails_its_check_is_never_used() {
    let raw = text(100_000);
    let good = zstd::bulk::compress(&raw, 3).unwrap();
    let p = choose(&raw, vec![(Method::Zstd, good), (Method::Lzma2, vec![1, 2, 3])]);
    assert_eq!(p.method as u8, 1);
}
#[test] fn zstd_wins_ties_within_two_percent() {
    assert!(!lzma_is_worth_it(1000, 980));   // (zstd size, lzma size)
    assert!(lzma_is_worth_it(1000, 979));
}
#[test] fn workers_fit_the_memory_limit() {
    assert_eq!(workers_for(Mode::Fast, 16, 8 << 30), 16);
    assert_eq!(workers_for(Mode::Max, 16, 8 << 30), 8);
    assert_eq!(workers_for(Mode::Max, 16, 1), 1);
}
```

- [ ] **Step 4: Run `cargo test -p zipit-core codec`.** Expected: compile errors for the missing functions.
- [ ] **Step 5: Implement `codec.rs`.** Decisions:
  - Private helpers: `choose(raw: &[u8], candidates: Vec<(Method, Vec<u8>)>) -> PackedBlock` and `lzma_is_worth_it(zstd: usize, lzma: usize) -> bool`. `choose` decompresses its pick and compares it with `raw`; on a mismatch it tries the next candidate, ending at Store.
  - Sample check: three 64 KB pieces (start, middle, end) at zstd level 1. If they shrink by less than 3%, store. Also store when the result isn't smaller than `raw`.
  - Starting levels: Fast zstd 3; Balanced zstd 17 with `WindowLog(24)`; Max zstd 22 with `WindowLog(26)`, and LZMA2 preset 9. Task 9 tunes them.
  - LZMA2 dictionary size is `raw_len.max(4096)` on both sides, so it isn't stored.
  - `hash` is the first 16 bytes of BLAKE3 over `raw`.
  - Memory per worker: Fast 32 MiB, Balanced 192 MiB, Max 1 GiB. Result is clamped to `1..=threads`.
- [ ] **Step 6: Run the tests again.** Expected: 6 passed.
- [ ] **Step 7: Commit** `add block compression with built-in checking`

---

### Task 2: Archive format

**Files:** Create `format.rs`

**Interfaces:**
- Consumes: `Error`, `Method`
- Produces:

```rust
pub const MAGIC: [u8; 8] = *b"ZIPIT\x1a\r\n";
pub const VERSION: u16 = 1;
pub const MAX_BLOCK_RAW: u32 = 64 << 20;
pub struct BlockInfo { pub offset: u64, pub packed_len: u32, pub raw_len: u32, pub method: u8, pub filters: Vec<u8>, pub hash: [u8; 16] }
pub struct ChunkRef { pub block: u32, pub offset: u32, pub len: u32 }
pub struct Run { pub first: u32, pub count: u32 }          // consecutive chunk numbers
pub enum EntryKind { File { size: u64, runs: Vec<Run> }, Dir, Link { target: String, is_dir: bool } }
pub struct Entry { pub path: String, pub kind: EntryKind, pub modified_ns: i64, pub readonly: bool, pub hidden: bool }
pub struct Index { pub blocks: Vec<BlockInfo>, pub chunks: Vec<ChunkRef>, pub entries: Vec<Entry> }
pub fn write_header(w: &mut impl Write) -> io::Result<()>;
pub fn write_index(w: &mut impl Write, index: &Index, index_offset: u64) -> Result<()>;
pub fn read_index(file: &mut (impl Read + Seek)) -> Result<Index>;   // always validated
```

**Layout, little-endian:**

| Part | Bytes |
|---|---|
| Header, 16 | magic 8, version u16, flags u16 (0; bit 0 reserved for encryption), reserved u32 (0) |
| Blocks | packed data, back to back |
| Index | `Index` in postcard, compressed with zstd level 9 |
| Footer, 48 | index offset u64, packed length u64, raw length u64, BLAKE3 of packed index (first 16 bytes), magic 8 |

Paths use `/` and are relative.

- [ ] **Step 1: Write failing tests.** `sample()` returns an `Index` with two blocks, three chunks, and one entry of each kind, including the name `日本語/ünï.txt`.

```rust
#[test] fn index_survives_a_round_trip()        // read_index(write(sample())) == sample()
#[test] fn other_files_are_not_archives()       // b"hello" and 100 zero bytes -> NotAnArchive
#[test] fn a_cut_archive_is_damaged()           // every prefix of 16.. bytes, short of full length -> Damaged
#[test] fn newer_versions_flags_and_filters_say_so()  // version 2; flags 1; filters vec![1] -> NewerVersion
#[test] fn impossible_indexes_are_damaged() {
    let bad: [fn(&mut Index); 7] = [
        |i| i.blocks[0].offset = u64::MAX,
        |i| i.blocks[0].raw_len = MAX_BLOCK_RAW + 1,
        |i| i.blocks[0].packed_len = i.blocks[0].raw_len + 1,
        |i| i.chunks[0].block = 99,
        |i| i.chunks[0].offset = u32::MAX,
        |i| first_file(i).runs[0].count = u32::MAX,
        |i| first_file(i).size += 1,
    ];
    for f in bad { let mut i = sample(); f(&mut i); assert!(matches!(round_trip(&i), Err(Error::Damaged(_)))); }
}
#[test] fn index_larger_than_declared_is_damaged()   // footer raw length 10, real index longer -> Damaged
```

- [ ] **Step 2: Run `cargo test -p zipit-core format`.** Expected: compile errors.
- [ ] **Step 3: Implement.** Decompress the index as a stream limited to the declared raw length, growing the buffer as data arrives, so a false length can't allocate huge memory. Use checked arithmetic in validation.
- [ ] **Step 4: Run the tests.** Expected: 6 passed.
- [ ] **Step 5: Commit** `add archive format with full index validation`

---

### Task 3: Safe names

**Files:** Create `safe_path.rs`

**Interfaces:**
- Produces:

```rust
pub fn safe_join(dest: &Path, stored: &str) -> std::result::Result<PathBuf, &'static str>;  // Err = reason shown to the user
pub fn link_stays_inside(link_path: &str, target: &str) -> bool;
pub struct NameSet;   // new(), insert(&mut self, stored: &str) -> bool; false if Windows sees it as already used
```

- [ ] **Step 1: Write failing tests**

```rust
#[test] fn ordinary_names_are_fine() {
    for ok in ["a.txt", "dir/sub/b.bin", "日本語/ünï.txt", ".gitignore", "console.log", "a..b"] {
        assert!(safe_join(Path::new(r"D:\out"), ok).unwrap().starts_with(r"D:\out"), "{ok}");
    }
}
#[test] fn dangerous_names_are_refused() {
    for bad in ["", "..", "../x", "a/../../x", "/x", "//srv/x", r"a\b", r"C:\x", "C:x", "a//b", "./a",
                "file.txt:hidden", "a\0b", "a\nb", "a?b", "a*b", "a<b", "a|b", "a\"b", "end.", "end ", "dir./x",
                "CON", "con.txt", "a/NUL", "com1.log", "LPT9", "COM¹", "CONIN$"] {
        assert!(safe_join(Path::new(r"D:\out"), bad).is_err(), "{bad:?}");
    }
}
#[test] fn links_must_stay_inside() {
    assert!(link_stays_inside("a/link", "../b.txt"));
    assert!(!link_stays_inside("a/link", "../../b.txt"));
    assert!(!link_stays_inside("link", r"C:\Windows"));
    assert!(!link_stays_inside("link", "/x"));
}
#[test] fn names_differing_only_by_case_collide() {
    let mut s = NameSet::new();
    assert!(s.insert("Dir/A.txt") && !s.insert("dir/a.TXT") && s.insert("Dir/b.txt"));
}
```

- [ ] **Step 2: Run `cargo test -p zipit-core safe_path`.** Expected: compile errors.
- [ ] **Step 3: Implement.** Check each `/`-separated part on its own. Reserved names are compared without extension and ignoring case.
- [ ] **Step 4: Run the tests.** Expected: 4 passed.
- [ ] **Step 5: Commit** `refuse unsafe names from archives`

---

### Task 4: Scanning, chunking and duplicate finding

**Files:** Create `scan.rs`, `builder.rs`, `crates/zipit-testkit/`; modify `lib.rs`

**Interfaces:**
- Produces:

```rust
// lib.rs
pub struct Skipped { pub path: PathBuf, pub reason: String }

// scan.rs
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Debug)]
pub enum FileKind { Text, Executable, Other, Packed }     // order = order in the archive
pub fn detect(head: &[u8]) -> FileKind;
pub enum ItemKind { File { size: u64, kind: FileKind }, Dir, Link { target: String, is_dir: bool } }
pub struct ScanItem { pub source: PathBuf, pub stored: String, pub kind: ItemKind, pub modified_ns: i64, pub readonly: bool, pub hidden: bool }
pub struct Scan { pub items: Vec<ScanItem>, pub skipped: Vec<Skipped>, pub total_bytes: u64 }
pub fn scan(inputs: &[PathBuf], exclude: &[PathBuf]) -> Result<Scan>;

// builder.rs
pub struct RawBlock { pub id: u32, pub data: Vec<u8> }
pub struct BlockBuilder;
impl BlockBuilder {
    pub fn new(block_size: usize) -> Self;
    pub fn add_file(&mut self, r: impl Read, emit: &mut dyn FnMut(RawBlock) -> Result<()>) -> Result<(u64, Vec<Run>)>;
    pub fn end_group(&mut self, emit: &mut dyn FnMut(RawBlock) -> Result<()>) -> Result<()>;
    pub fn finish(self, emit: &mut dyn FnMut(RawBlock) -> Result<()>) -> Result<Vec<ChunkRef>>;
}

// zipit-testkit
pub fn sample_tree(root: &Path);                          // see Step 1
pub fn compare_trees(a: &Path, b: &Path) -> std::result::Result<(), String>;  // names, bytes, dates, flags
```

- [ ] **Step 1: Write `zipit-testkit`.** `sample_tree` creates: an empty file, an empty folder, a 1-byte file, 500 tiny text files, a 20 MB noise file, a 20 MB repetitive file, an exact copy of the noise file, the noise file with 100 bytes inserted near its start, `日本語/ünï.txt`, a read-only file, a hidden file, a file dated 2001-02-03, and a path over 300 characters long. `compare_trees` allows dates to differ by up to 100 ns, the precision Windows keeps.
- [ ] **Step 2: Write failing tests**

```rust
// builder.rs
#[test] fn copies_are_stored_once()               // add the same 5 MB twice: chunk count and emitted bytes unchanged by the second
#[test] fn an_insertion_near_the_start_keeps_most_duplicates()  // 5 MB, then same with 100 bytes inserted: under 10% new bytes
#[test] fn blocks_never_exceed_the_limit_and_chunks_never_cross_them()
#[test] fn runs_and_chunks_rebuild_each_file()     // rebuild from emitted blocks; equals input, for 0, 1 and 5,000,000 bytes
#[test] fn end_group_starts_a_new_block()

// scan.rs
#[test] fn kinds_come_from_contents()  // b"MZ.." Executable; PNG, JPEG, ZIP, 7z, RAR, GZIP, XZ, ZSTD, OGG, FLAC, MP3, MP4 Packed; "hello" Text; [0, 1, 2, 255] Other
#[test] fn one_folder_is_stored_without_its_own_name()     // pack MyGame -> "readme.txt", not "MyGame/readme.txt"
#[test] fn several_inputs_keep_their_names()               // pack A, b.txt -> "A/x", "b.txt"
#[test] fn excluded_files_are_left_out()
#[test] fn links_leading_outside_are_reported()            // skipped, reason "link points outside the folder"
#[test] fn missing_input_is_an_error()
```

- [ ] **Step 3: Run `cargo test -p zipit-core`.** Expected: compile errors for the new functions.
- [ ] **Step 4: Implement.** Decisions:
  - Chunk with `fastcdc::v2020::StreamCDC::new(reader, 16 * 1024, 64 * 1024, 256 * 1024)`. Identify chunks by the full 32-byte BLAKE3 hash.
  - Order files by `FileKind`, then extension, then stored path. Detect kinds in parallel from the first 4 KB.
  - Never follow links or junctions. A name that isn't valid Unicode is skipped with a reason.
  - Tests that create links pass early with a printed note if Windows refuses permission (error 1314).
- [ ] **Step 5: Run the tests.** Expected: all pass.
- [ ] **Step 6: Commit** `find files and duplicates`

---

### Task 5: Packing

**Files:** Create `pack.rs`; modify `lib.rs`; create `tests/round_trip.rs`

**Interfaces:**
- Consumes: Tasks 1, 2 and 4
- Produces:

```rust
// lib.rs
pub trait Progress: Sync {
    fn update(&self, done: u64, total: u64, packed: u64) {}
    fn cancelled(&self) -> bool { false }
}
impl Progress for () {}

// pack.rs
pub struct PackOptions { pub mode: Mode, pub threads: usize, pub memory_limit: u64, pub overwrite: bool }
impl PackOptions { pub fn new(mode: Mode) -> Self }       // all cores, half of RAM, overwrite false
pub struct PackReport { pub files: u64, pub raw_bytes: u64, pub packed_bytes: u64, pub skipped: Vec<Skipped> }
pub fn pack(inputs: &[PathBuf], out: &Path, opts: &PackOptions, progress: &dyn Progress) -> Result<PackReport>;
```

- [ ] **Step 1: Write failing tests**

```rust
#[test] fn packs_a_tree_into_a_valid_archive()     // read_index succeeds; file count and raw_bytes match sample_tree
#[test] fn same_input_gives_identical_archives()   // pack twice with 1 and 8 threads -> same bytes
#[test] fn does_not_pack_itself()                  // out inside the input folder; pack twice with overwrite -> no "out.zipit" entry
#[test] fn a_locked_file_is_skipped_and_listed()   // open one file with share_mode(0): 1 skipped, the rest present
#[test] fn an_existing_archive_is_left_alone()     // Err(OutputExists) and its bytes unchanged; overwrite: true replaces it
#[test] fn cancelling_leaves_nothing_behind()      // cancelled() true after the first update -> Err(Cancelled), folder has no new files
#[test] fn an_empty_folder_can_be_packed()
#[test] fn no_inputs_is_an_error()                 // Err(NothingToPack)
```

- [ ] **Step 2: Run `cargo test -p zipit-core --test round_trip`.** Expected: compile errors.
- [ ] **Step 3: Implement.** One thread reads and fills blocks, `workers_for(..)` threads compress, and one thread writes blocks **in block order** so output is reproducible. The channels between them are bounded to the worker count, which keeps memory within the limit. Call `end_group` when `FileKind` changes. Write to `<out>.zipit-part`, flush it to disk, then rename. A guard removes the part file on any error. A file that fails while being read is dropped from the index and added to `skipped`. A file's size is the number of bytes actually read, not the size seen while scanning.
- [ ] **Step 4: Run the tests.** Expected: 8 passed.
- [ ] **Step 5: Commit** `pack folders into archives`

---

### Task 6: Extraction and testing archives

**Files:** Create `sink.rs`, `extract.rs`; modify `winfs.rs`, `tests/round_trip.rs`

**Interfaces:**
- Consumes: Tasks 1 to 3 and 5
- Produces:

```rust
// winfs.rs
pub fn free_space(dir: &Path) -> io::Result<u64>;                          // GetDiskFreeSpaceExW
pub fn set_flags(path: &Path, readonly: bool, hidden: bool) -> io::Result<()>;
pub fn read_web_mark(path: &Path) -> Option<Vec<u8>>;                      // the Zone.Identifier stream
pub fn write_web_mark(path: &Path, mark: &[u8]) -> io::Result<()>;

// sink.rs: stage 2 reuses this for .zip, .7z, .rar and .tar
pub enum Existing { Stop, Overwrite, Skip }
pub struct Sink;
impl Sink {
    pub fn prepare(dest: &Path, entries: &[Entry], wanted: &[usize], existing: Existing, web_mark: Option<Vec<u8>>) -> Result<Sink>;
    pub fn wants(&self, entry: usize) -> bool;
    pub fn kept_existing(&self) -> u64;                                     // files left alone by Existing::Skip
    pub fn write_at(&self, entry: usize, offset: u64, data: &[u8]) -> Result<()>;   // callable from many threads
    pub fn fail(&self, entry: usize, reason: &str);
    pub fn finish(self) -> Result<Vec<Skipped>>;                            // dropping it instead cleans up
}

// extract.rs
pub struct Archive;
impl Archive {
    pub fn open(path: &Path) -> Result<Archive>;
    pub fn entries(&self) -> &[Entry];
    pub fn total_size(&self) -> u64;
}
pub struct ExtractOptions { pub only: Option<String>, pub existing: Existing, pub threads: usize, pub memory_limit: u64 }
pub struct ExtractReport { pub files: u64, pub bytes: u64, pub kept_existing: u64, pub skipped: Vec<Skipped> }
pub fn extract(a: &Archive, dest: &Path, opts: &ExtractOptions, p: &dyn Progress) -> Result<ExtractReport>;
pub fn test(a: &Archive, p: &dyn Progress) -> Result<Vec<Skipped>>;         // names files that use damaged blocks
```

- [ ] **Step 1: Write failing tests**

```rust
#[test] fn every_mode_restores_the_whole_tree()        // compare_trees(source, extracted) for all three modes
#[test] fn one_file_or_one_folder_can_be_extracted()   // only: "a/b.txt" and only: "a"; unknown -> NoSuchEntry
#[test] fn conflicts_stop_before_anything_is_written() // Stop -> Err(WouldOverwrite), folder byte-identical to before
#[test] fn skip_keeps_existing_files_and_overwrite_replaces_them()   // including a read-only existing file
#[test] fn failed_overwrite_keeps_the_old_file()       // damaged block + Overwrite -> old bytes still there, file listed
#[test] fn a_damaged_block_only_affects_its_files()    // flip a byte in one block: those files listed and absent, others exact
#[test] fn cancelling_a_new_folder_leaves_nothing_behind()
#[test] fn too_little_space_is_reported_first()        // forged entry size u64::MAX / 4 via Sink::prepare -> NotEnoughSpace, nothing written
#[test] fn writing_past_the_declared_size_is_refused()  // Sink::write_at beyond size -> Damaged, file not kept
#[test] fn downloaded_mark_is_passed_on()              // mark the archive; every extracted file has the same mark; none without it
#[test] fn unsafe_entries_are_listed_and_not_written() // Sink with "../x", "CON", "A.txt" + "a.txt": 3 skipped, nothing outside dest
#[test] fn links_are_created_last_and_only_inside()
#[test] fn test_names_the_damaged_files()
```

- [ ] **Step 2: Run `cargo test -p zipit-core --test round_trip`.** Expected: compile errors.
- [ ] **Step 3: Implement.** Decisions:
  - **New destination:** fill a sibling folder `<name>.zipit-part`, then rename it in `finish`. **Existing destination:** write each file as `<file>.zipit-part`, then rename it over the target once all its bytes have arrived.
  - `prepare` checks names, conflicts and free space before creating anything, then creates folders.
  - A file inside a single block is created, written and closed in one go. A file spanning blocks opens on first write, is reserved to full size, and closes when its remaining byte count reaches zero. This keeps few files open at once.
  - Set date, flags and web mark when a file is complete. Set folder dates at the very end, and create links after all files.
  - Decode blocks in ascending order with `threads` workers limited by `memory_limit`. Skip blocks nobody needs. Near-sequential writing also stops Windows from filling gaps with zeros first.
  - Write with `std::os::windows::fs::FileExt::seek_write` in a loop until every byte is written.
- [ ] **Step 4: Run the tests.** Expected: all pass.
- [ ] **Step 5: Commit** `extract archives safely on all cores`

---

### Task 7: Hostile archives and format stability

**Files:** Create `tests/hostile.rs`, `tests/golden.rs`, `tests/fixtures/`

**Interfaces:** Consumes `pack`, `Archive`, `extract`, `test`, `read_index`, `write_index`

- [ ] **Step 1: Write the tests**

```rust
proptest! {
    #[test] fn random_damage_never_panics_or_escapes(edits in vec((any::<Index>(), any::<u8>()), 1..20), cut in any::<Index>())
    // change bytes and cut a small valid archive; open + extract returns Ok or Err; the parent folder gains only dest
    #[test] fn forged_indexes_never_panic_or_escape(index in any_index())
    // random Index values written with a correct checksum, so they get past it; same assertions
    #[test] fn random_trees_survive(files in vec((name(), vec(any::<u8>(), 0..200_000)), 0..30), mode in any_mode())
}
#[test] fn version_1_archives_still_open()   // each fixtures/v1-*.zipit extracts to exactly fixtures/v1-tree
```

- [ ] **Step 2: Create the fixtures once** with an ignored test `make_fixtures`: a tree of 5 small files and one archive per mode. The strategies `any_index()`, `any_mode()` and `name()` live in `hostile.rs`. Set `*.zipit binary` and `crates/zipit-core/tests/fixtures/** -text` in `.gitattributes`, so git never changes them.
- [ ] **Step 3: Run `cargo test -p zipit-core --test hostile --test golden`.** Expected: all pass. Fix any failure in the module at fault, and add the shrunk case as a named test.
- [ ] **Step 4: Run a longer fuzz pass once, in Git Bash:** `PROPTEST_CASES=20000 cargo test --release -p zipit-core --test hostile`. Expected: pass.
- [ ] **Step 5: Commit** `prove hostile archives are handled`

---

### Task 8: The `zipit` command

**Files:** Create `crates/zipit-cli/src/main.rs`, `crates/zipit-cli/tests/cli.rs`

**Interfaces:** Consumes the public API of `zipit-core`. Produces the `zipit.exe` that Task 9 runs.

```
zipit pack <paths>... [-o out.zipit] [--mode fast|balanced|max] [--overwrite]
zipit extract <archive> [-o folder] [--only <path>] [--overwrite | --skip-existing]
zipit list <archive>
zipit test <archive>
```

Exit codes: 0 success, 1 failed, 2 wrong usage, 3 finished but something was skipped or damaged. Files kept because of `--skip-existing` don't count as skipped.

- [ ] **Step 1: Write failing tests** with `assert_cmd`

```rust
#[test] fn pack_then_extract_with_default_names()  // MyGame -> MyGame.zipit beside it; moved elsewhere, extracts to MyGame beside it
#[test] fn pack_dot_uses_the_real_folder_name()    // run in MyGame: `pack .` -> ..\MyGame.zipit
#[test] fn pack_drive_root_asks_for_a_name()       // `pack C:\` -> exit 2, stderr contains "-o"; must fail before scanning
#[test] fn refuses_to_overwrite()                  // exit 1, stderr names the file and mentions --overwrite
#[test] fn skipped_files_give_exit_code_3()        // locked file: stderr lists it
#[test] fn list_shows_sizes_and_names()
#[test] fn test_reports_ok_or_damaged()            // stdout "OK"; after flipping a byte, exit 3 and the file name
#[test] fn not_an_archive_is_a_clear_message()     // "photo.jpg is not a zipit archive"
```

- [ ] **Step 2: Run `cargo test -p zipit-cli`.** Expected: failures, because no commands exist.
- [ ] **Step 3: Implement.** Show an `indicatif` bar with percent, speed and time left when the output is a terminal. Before extracting, print the file count, total size and destination. `--only` accepts both `/` and `\`. Ctrl+C sets the flag behind `Progress::cancelled`, so cleanup runs. The success line for packing is `MyGame.zipit: 31.8 GB, was 48.2 GB (34% smaller)`, with sizes in units of 1024 as Windows shows them.
- [ ] **Step 4: Run the tests.** Expected: 8 passed.
- [ ] **Step 5: Try it by hand:** pack and extract a real folder, press Ctrl+C halfway through another run, and confirm nothing is left behind.
- [ ] **Step 6: Commit** `add the zipit command`

---

### Task 9: Benchmark against NanaZip, then tune

**Files:** Create `crates/zipit-bench/src/main.rs`, `docs/benchmarks/2026-12-stage-1.md`; modify starting levels in `codec.rs`

**Interfaces:** `zipit-bench <folders>... --work <dir> [--runs 3] [--seven-zip 7z] [--zipit <exe>]`, printing a Markdown table.

- [ ] **Step 1: Write a failing test** `measures_a_small_folder`: on `sample_tree` with one run, the table has a row for each of zipit fast, balanced and max, and NanaZip `-mx=1`, `-mx=5` and `-mx=9`, with every size above zero.
- [ ] **Step 2: Implement.** For each tool and level: pack, extract, check the result with `compare_trees`, then delete only what this run created. Report the median time of the runs, the size, and separately the time of `zipit test` and `7z t`, which decompress without writing and so show when the SSD is the limit. Read every source file once beforehand and rotate the tool order between runs, so caching favours nobody. Stop early if the work drive has less than 2.5 times the folder size free. A mismatch is a failure, not a number.
- [ ] **Step 3: Run the test.** Expected: pass.
- [ ] **Step 4: Ask the user which folders to use:** a game, two versions of the same build if available, photos, and many small files. They are only read.
- [ ] **Step 5: Run the release build** on those folders and save the tables, the PC's details and the tool versions to `docs/benchmarks/2026-12-stage-1.md`.
- [ ] **Step 6: Tune.** Try Balanced zstd levels 12, 15, 17 and 19, and chunk averages of 32, 64 and 128 KB. Keep the setting that best meets the spec's targets, and record every result, including the ones that lost. If another chunk average wins, update the 64 KB in the spec.
- [ ] **Step 7: Write the verdict:** each Fast, Balanced and `.zipit` target from the spec as met or missed, with its number. Max is recorded but judged after stage 3. Take misses to the user before starting stage 2.
- [ ] **Step 8: Run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.** Expected: both clean.
- [ ] **Step 9: Commit** `add benchmarks and tuned defaults`
