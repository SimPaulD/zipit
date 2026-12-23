# Decisions and known gaps after stage 1

What was decided while building the engine and the command line, beyond the [design](superpowers/specs/2026-12-23-zipit-design.md), and what each decision costs if it turns out wrong.

## What you may notice

| Decision | Why | Cost |
|---|---|---|
| `notes.txt` is packed as `notes.zipit` | Extracting then makes a folder `notes`, which can't collide with the file | `a.txt` and `a.jpg`, packed separately, want the same name; the second is refused |
| Packing a `.zipit` asks for a name | The default name would be the file itself | One more thing to type |
| The archive never replaces a file that should be packed, even with `--overwrite` | The file would be lost. An older archive inside the folder may be replaced | None |
| `--overwrite` keeps the old archive if some files couldn't be read, and the new one gets another name. Changed in [stage 2a](decisions-stage-2a.md) | An unreadable file is perhaps only in the old archive | Numbered archives can pile up |
| With `--overwrite`, existing folders get the archive's dates and flags | The result should look like the archive. Otherwise existing folders aren't touched | A folder's date changes |
| Links in the destination are not followed; files behind them are listed as skipped | Nothing may be written outside the chosen folder | Who redirects folders with junctions must extract elsewhere |
| Links that lead outside the packed folder are listed as skipped | Following them could pack a whole drive | Pack that content separately |
| Names that Windows can't create, and names that differ only by case, are reported while packing | The originals still exist then | They are not in the archive |
| Two names can mean one file through short names like `LONGNA~1.TXT` | Only the odd one is reported, the other file stays whole | One file may be missing, with exit code 3 |
| If the finished archive or folder can't get its name, it is kept as `.zipit-part` | Deleting hours of work would be worse | Rename it by hand |
| A program that is killed leaves a `.zipit-part` | The name shows that it is unfinished | Some space, until it is deleted |
| The download mark is lost on FAT and exFAT drives, without a message | These drives can't store it. Windows Explorer behaves the same | Windows won't warn about a program extracted to such a drive |

## Format

| Decision | Why | Cost |
|---|---|---|
| Names: 255 characters, 32,767 with folders, 1,000 levels | The first two are Windows' limits; the third stops hostile archives | Deeper files are listed as skipped |
| No fixed number of files. Opening may use half of the memory, about 12 million files with 16 GB | Tiny hostile archives could otherwise fill the memory | A huge archive may not open on a much smaller PC |
| A block with an unknown method or filter only affects its own files | Newer versions can add methods without making older apps useless | None |
| Pieces are stored in block order and are never empty | Extraction walks through both side by side with little memory | Future packers must keep the order |
| Pieces average 8 KB up to 32 GB of input, then grow up to 1 MB | Smallest archives at the same speed | Very large inputs find slightly fewer duplicates |

## Speed

| Decision | Why | Cost |
|---|---|---|
| Balanced uses zstd level 17 | Level 19 takes twice the time for 1 to 3% | One of three test folders is 11% larger than with NanaZip, 2% over all three |
| Files that share a block are written by all threads | Median 17.3 s before, 5.1 s after, with 10,025 small files | None |
| Nothing more is done about small files for now | Windows Defender checks files from unsigned programs more slowly. To be measured again when releases are signed | Slower than NanaZip until then |

## How it is built

- Blocks are written in order, and only a fixed number is in work at once. The same input gives the same archive, but one slow block can briefly hold up the others.
- Compression is fed in steps of 256 KB, so that cancelling never waits for a whole block.
- If a compressor crashes, its block is stored uncompressed.
- The C++ runtime is linked in, so that the program starts on any PC. It is about 100 KB larger for that.
- The licence is MIT. It fits every library used, and can be changed until the first release.
- Creating symbolic links is only tested where Windows allows it. It didn't on the PC this was built on, so a fault there would only show on GitHub's machines.

## Known gaps

- The check for free space counts replaced files as free, although the new ones are completed first.
- The memory estimate for packing ignores that every small file is a piece of its own: with 10 million files it is 600 MB, not 14.
- The progress bar in Max can stand still for minutes, because it moves per block of 64 MB. Planned for the app.
- `zipit pack src\*.txt` doesn't work; Windows leaves wildcards to the program.
- A damaged version number in the header is reported as "made by a newer version".
- Files such as `aux.c` are left out and listed. Windows 11 allows these names, Windows 10 doesn't.
- The random damage tests only cover Fast archives. A separate run of 543,000 damaged LZMA2 blocks found nothing.
- The length of the header is written out twice in `pack.rs`.
