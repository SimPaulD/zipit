# zipit design

Date: 2026-12-23. Status: approved in conversation, on condition that zipit is a desktop app that can be the default app for archives. That is included below.
Window mockup: [2026-12-23-zipit-mockup.html](2026-12-23-zipit-mockup.html)

Added later the same day, on request: the section "Icon, installer, terms and signing". Later still: zipit will be free on GitHub, which settled the signing route and added "Publishing on GitHub".

Lines marked **(call)** are decisions made for you. Change any you disagree with.

## What it is and why

zipit is a Windows desktop app that packs and extracts files. You install it like any other program, and it can be the default app for every common archive type. It combines the strengths of several compression methods by choosing the right one for each piece of data. It is tuned first for game files and huge folders, and it has a simple, modern, minimalist window with themes.

It exists because today's tools are each good at one thing: some extract fast, some compress small, some find duplicates. zipit should be the one you reach for because it does all three well.

## Goals

1. **Fast extraction at a good size.** See the targets below.
2. **Exact restoration.** Every extracted file matches the original, byte for byte.
3. **A window anyone understands at first sight.** One main action per screen.
4. **Good enough to be the default.** Double-clicking any common archive opens it in zipit and just works.
5. **Proof.** Speed and size claims come from repeatable benchmarks.

### Targets

The comparison is NanaZip, the 7-Zip-based app already on this PC.

| Mode | Target |
|---|---|
| Fast | Packs at least 5x faster than NanaZip's normal level |
| Balanced | Extracts at least 3x faster than NanaZip's normal level, at most 5% larger |
| Max | Smaller than NanaZip's highest level, and extracts at least as fast |
| Opening `.zip` files | Extracts at least as fast as NanaZip |

These are starting goals, not promises. The first benchmark may show that the SSD limits both tools, or that NanaZip already extracts on many cores, and either would narrow the lead. If so, we look at the numbers together and adjust. Max is judged after stage 3, when its special methods exist.

First results: [benchmark after stage 1](../../benchmarks/2026-12-stage-1.md). Packing is far beyond its target. Extraction to disk is limited by Windows, not by zipit, so its target is proposed to become: at least 3x faster when testing an archive, and at least as fast as NanaZip when writing files, once signed.

Creating other types: [benchmark after stage 2c](../../benchmarks/2026-12-stage-2c.md). A `.zip` is made 2.4 to 4.3 times faster than in NanaZip and is 2 to 2.7% larger.

Opening other types: [benchmark after stage 2b](../../benchmarks/2026-12-stage-2b.md). A `.zip` with larger files extracts 2.3x faster than in NanaZip, but thousands of small files take almost twice as long, most likely because zipit isn't signed yet.

### What would make this a failure

- One corrupted or lost file, however fast the app is.
- A window full of settings.
- Claims the benchmarks don't support.

## Not in the first version

- Creating `.rar` files, which its licence doesn't allow. NanaZip can't either.
- A new compression algorithm, AI restoration, or games that start before extraction finishes.
- macOS and Linux.

**A known limit:** many modern games ship with assets that are already compressed. Those shrink very little in any tool. The gains come from uncompressed assets, duplicates and repeated builds.

## Approaches considered

**Language: Rust.** Approved in conversation.

| Option | For | Against |
|---|---|---|
| **Rust** | About as fast as C++, memory-safe, easy to use every core, has all the libraries we need | Must be installed |
| C++ | Same speed, most libraries | Memory bugs, which are dangerous when opening untrusted archives |
| C# | Already installed, quick to write | Slower core code, larger app |

**Archive format: our own (call).** Putting newer methods inside `.7z` or `.zip` would lose duplicate finding across files, and most apps still couldn't open the result.

**Window: Tauri 2 (call).** The engine stays in Rust and the window is plain HTML and CSS, which makes a clean look and themes easy. It uses the browser component already in Windows 11, so the app stays small. A fully native Windows toolkit would start a little faster but make custom themes harder.

## How packing works

1. **Scan** the folder and list files, sizes and dates.
2. **Recognise** each file by its contents, not its extension.
3. **Find duplicates.** Files are cut into chunks averaging 8 KB (more above 32 GB of data), at points decided by the content (FastCDC). Each chunk is identified by a BLAKE3 hash, and repeated chunks are stored once.
4. **Group** similar data together into independent blocks.
5. **Choose a method** per block. A quick sample detects data that won't shrink, and that is stored as is.
6. **Compress** blocks on all cores.
7. **Check** each block by decompressing it and comparing it with the original before writing it. If a special method fails the check, that data falls back to plain zstd.
8. **Write** to a temporary name, then rename when complete. A cancelled or failed run removes its own unfinished archive. A finished one that can't get its name is kept, and the message says where. The archive never replaces a file that was meant to be packed, and one that lacks files that couldn't be read never replaces an older archive. Original files are never changed or deleted.

| | Fast | Balanced (default) | Max |
|---|---|---|---|
| Method | zstd, low level | zstd, high level | zstd or LZMA2, whichever suits the block |
| Block size | 4 MB | 16 MB | 64 MB |
| Duplicate finding | Yes | Yes | Yes |
| Filters for EXE, audio, textures | No | Yes | Yes |
| JPEG and zip-style recompression | No | No | Yes |

Exact levels and block sizes are tuned by benchmark. In Max, zstd wins ties within 2% because it extracts faster.

**Memory (call):** zipit uses at most half of the PC's RAM. When large blocks would exceed that, it runs fewer at once.

## How extracting works

- Work goes **block by block**: each block is decompressed once and its chunks are written to every file that needs them. All cores work at the same time.
- Extracting a single file reads only the blocks it uses.
- Free disk space is checked first, and file space is reserved up front.
- A new destination folder is filled under a temporary name on the same drive, then renamed once everything is checked. Nothing is copied twice.
- When extracting into an existing folder, unfinished files are removed on cancel or error, and finished ones stay.
- If the drive or folder disappears, zipit stops and says that the work isn't complete.
- Several archives selected in Explorer are extracted one after another in one window.
- **Existing files are never overwritten silently.** The window asks. The command line stops unless told to overwrite or skip.

## The `.zipit` file

- **Header:** a signature and format version.
- **Blocks:** each records the method and filters used, its sizes and a checksum of the original data.
- **Index at the end:** folders, files, dates, attributes, and which chunks make up each file. It is compressed and has its own checksum.

Methods are numbered, so later versions can add new ones. A block that is damaged, or uses a method or filter this app doesn't know, affects only the files that use it: those are listed with the reason ("made by a newer version"), and the rest can still be extracted.

**Limits:** a name has at most 255 characters, a name with its folders 32,767, and folders are nested at most 1,000 deep. The first two are Windows' own. The number of files has no fixed limit; opening an archive may use half of the PC's memory, which is enough for about 12 million files with 16 GB.

**Kept:** names in any language, empty folders, modified dates, read-only and hidden flags, and symbolic links as links. **Not kept (call):** Windows permissions and alternate data streams.

## Safety

Archives from the internet are untrusted. zipit must:

- write every extracted file through its own single, checked code path, whatever the archive type; format libraries only supply the data and never write files themselves
- keep Windows' "downloaded from the internet" mark: if the archive has it, the extracted files get it too, so Windows' own protections still work
- never write outside the chosen folder, including through `..`, absolute paths, links or alternate data streams
- not follow links or junctions that are already in the destination; files that would go through one are listed as skipped
- refuse names Windows treats specially, such as `CON`
- compare names exactly as Windows does, so that no file replaces another
- refuse an archive whose list of files would fill the memory
- never write more data than the index declares, and show the total before extracting
- report damaged archives with a clear message and never crash
- support paths longer than 260 characters
- never delete an archive or a part of it, except in the mode for drives without enough space, where the user agreed to it ([design](2026-12-25-zipit-tight-space-design.md))
- report a link as skipped if it points outside the chosen folder or Windows doesn't allow creating it

If a file can't be read while packing, zipit continues, lists what it skipped, and never shows the result as fully successful.

## The window

Five screens, all in the mockup: **Start** (drop files), **Pack** (choose a mode), **Working**, **Done** and **Open archive**. Testing an archive ends on a sixth, which says whether everything in it is fine.

Rules:

- One main button per screen. No toolbars or tabs. One small settings menu holds the themes and the default-app option.
- Three modes in plain words. Technical settings exist only on the command line.
- The one distinctive element is the **squeeze bar**. Its full width is the original size, and the solid part is how small the data has become. It shows progress while packing and the saving when done.
- Extraction uses the same Working and Done screens with a plain progress bar.
- On the Open screen, each file and folder has a box to pick it. The main button always says what it will do: "Extract all" or "Extract 3 files". A double click on a file opens a read-only copy in its usual app. Only types that can't start a program, such as pictures, videos and documents, are opened this way. Everything else must be extracted first.
- Dropping an archive opens it. Dropping anything else starts packing.
- Closing the window during work asks first.
- Everything works by keyboard and has names for screen readers.

**Themes:** Match Windows (default), Light, Dark, Midnight, Sand and Pine. A theme is eight colours and nothing else, so adding one is easy. Text must keep a contrast of at least 4.5 to 1. The choice is remembered.

## Archives it opens

| Type | Notes |
|---|---|
| `.zipit` | Our own format, all features |
| `.zip` | Files are independent, so extraction uses all cores |
| `.7z` | Including password-protected |
| `.rar` | Old and new versions, including password-protected |
| `.tar`, `.gz`, `.tgz`, `.bz2`, `.xz`, `.zst` | Including combinations such as `.tar.gz` |

All of them use the same screens. If a password is needed, the Open archive screen asks for it in place and says so if it's wrong. Passwords are never saved. Archives split into several parts open from the first part where the library supports it; otherwise zipit says plainly that it can't.

**RAR library:** first choice is `rars`, which is pure Rust and memory-safe. It is young, so stage 2 tests it on real archives first. The fallback is `libarchive` (BSD licence), which opens old and new `.rar` files but not password-protected ones **(call)**. The official UnRAR code, and the `unrar` library that contains it, are ruled out: the licence isn't open source, which free signing requires.

## Everything NanaZip does

Asked for while stage 2b was being built: "add all the features NanaZip has but better, also password protected". This replaces the earlier limits on creating other types, passwords and changing archives. NanaZip 7.0 on this PC is what it is measured against.

| NanaZip | zipit | Stage |
|---|---|---|
| Opens `.zip`, `.7z`, `.rar`, `.tar` and compressed files, with passwords and in parts | The same, also `.rar` files it can't open. A file that fails its check never replaces a good one | 2b |
| Extract here, extract to folder, without a double folder | The same, from the right-click menu | 2b |
| Extracts only what is selected, and opens a file inside an archive | The same, on the Open screen | 2b |
| Tests archives | On the Open screen, in the right-click menu and on the command line | 2b |
| Creates password-protected archives and hides names | For `.zipit`, `.7z` and `.zip`, always with modern encryption, and with a warning that a lost password can't be recovered | 2c |
| Creates `.7z`, `.zip`, `.tar` and compressed files | The same. `.zipit` stays the suggestion, because it is smaller and faster | 2c |
| Splits archives, makes self-extracting ones, deletes the originals afterwards | The same. Originals go to the recycle bin, and only after the archive was tested | 2c |
| Adds, deletes and renames inside an archive | The same, and the old archive stays until the new one is complete | 2d |
| Checksums in the right-click menu | SHA-256 and the others people publish, with a field to compare | 2d |
| Opens about 50 more types, such as `.iso`, `.cab`, `.wim` and disk images | Those people meet: `.iso`, `.cab`, `.wim`, `.lzh`, `.arj`, `.cpio`, `.deb`, `.rpm`, `.lz4`, `.br`, `.lz`, `.lzma`, `.Z`, and self-extracting archives | 2d |
| Disk images | `.dmg`, `.vhd` and `.vhdx`, after the release | 2f |
| Nothing like it | [Extracts without space for the archive and its files](2026-12-25-zipit-tight-space-design.md), before the release | 2g |

**Left out (call):** sending by email, the benchmark, formats nobody else reads (`lizard`, `lz5`), and looking inside program files. Everything new follows the window's rules: one main button per screen, and technical settings only on the command line. Stages 2c and 2d each get a plan to approve first, because passwords and changing archives can lose data if done wrong.

## The command line

```
zipit pack <files or folders> [-o out.zipit] [--mode fast|balanced|max] [--overwrite]
zipit extract <archive> [-o folder] [--only <path>]... [--overwrite | --skip-existing]
zipit list <archive>
zipit test <archive>
```

**Default names (call):** an archive is saved next to the first item packed and named after it. An archive extracts into a new folder next to it with the same name. If that name is taken, the rule about never overwriting silently applies.

It returns a non-zero code if anything failed or was skipped. If an archive needs a password, it asks for it and doesn't show what is typed.

## Windows integration

- **A normal desktop program:** Start menu entry, optional desktop shortcut, own icon for archive files, and a clean uninstall.
- **Default app:** the installer registers zipit for every type in the table above. Windows doesn't let an app make itself the default, so zipit asks once on the Start screen, then opens Windows' settings on zipit's own page, where you confirm. The option stays in the settings menu, and zipit never asks again.
- **Double-click:** opens the archive on the Open archive screen with the destination already filled in, so pressing Enter extracts it. A second double-click opens a second window.
- **Right-click menu:** "Pack with zipit", "Extract here", "Extract to folder" and "Test". On Windows 11 these appear under **Show more options**. The top-level menu requires a digitally signed package, which needs a signing certificate, so that comes later.
- **Self-extracting `.exe` (stage 2c):** for people without zipit. Windows can't run an `.exe` over 4 GB, so larger archives become a small `.exe` next to the `.zipit` file.
- **Installer:** for the current user, no administrator rights. See the next section.

## Icon, installer, terms and signing

**Icon.** Three ideas, shown at real sizes in [2026-12-23-zipit-icons.html](2026-12-23-zipit-icons.html). Idea 1, a bold white Z on blue **(call)**, because it stays readable at 16 pixels. Archive files get a page with the same Z. One drawing (SVG) is the source of every size. The icon doesn't change with the theme. In the window's corner it is the first letter of the name, followed by "ipit" (asked for during stage 2b).

**Installer.** One `zipit-setup.exe`, made with NSIS through Tauri. Its pages are Welcome, Terms, Folder, Installing and Done, where "Start zipit" and "Desktop shortcut" can be ticked.

- It contains everything zipit needs, including Microsoft's C++ runtime, so it works on a PC that never had it. If Windows' browser component is missing, the installer downloads it from Microsoft. Windows 11 already has it.
- A newer installer updates the installed version and keeps the settings.
- Uninstalling removes the program, its shortcuts, menu entries and file registrations. It never touches archives. The chosen theme stays unless "Delete the application data" is ticked, because an update can run the old uninstaller.
- **It must not take over other apps' file types.** Tauri's built-in registration makes the app the handler of every listed type without asking. It is used only for `.zipit`. All other types are registered as "zipit can open this", and you choose in Windows' settings.

**Terms.** The Terms page has to be accepted to continue. Silent installs skip it. The text is short and in plain language **(call)**:

> zipit is free and open source. You can use it at home and at work, under the MIT licence shown below.
> It is provided as it is, without any guarantee. Keep a backup of files you can't afford to lose. As far as the law allows, its makers are not liable for damage or lost data.
> zipit has no accounts, no ads and no tracking. It works on your PC and never sends your files, their names or anything about you anywhere.
> zipit contains open-source software. Its licences are listed under Settings, About.

The full licence text follows on the same page.

- This is a plain draft, not legal advice.
- To keep the promise about your files true, zipit makes no network connections at all in the first version, so it doesn't check for updates. Microsoft's browser component, which draws the window, would contact Microsoft and a DNS service by itself, and report its crashes. zipit switches that off, and a test reads the component's own network log to prove it. The one exception is the installer, which downloads that component if a PC doesn't have it.
- The licences of the libraries require their notices to be included. The list is generated at build time, and the build fails if a library has a licence that isn't on the allowed list.

**Publisher name.** It appears in the installer, in Windows' app list and in a signature, where everyone can read it. It is "zipit" **(call)** until you choose one. Your own name is never used without your OK. In a signature from SignPath Foundation, the publisher is "SignPath Foundation".

**Signing.** A signature proves who made the app and that nobody changed it. It has to come from an authority Windows trusts, which checks the publisher's identity, so nobody can make one for themselves. Checked with Microsoft's documentation on 2026-12-23:

| Way | Cost | Windows warning | Notes |
|---|---|---|---|
| Not signed | Free | Yes, strong | Fine for your own PC |
| Microsoft Store | Free | None | Microsoft signs it. Needs your own developer account and a Store package. The Store then replaces our installer and shows the terms on its page |
| Certificate from an authority | $150 to $300 a year | At first, until enough people have used it | Works in every country. Shows the verified name |
| Microsoft Artifact Signing | About $10 a month | At first, as above | Private persons only from the USA and Canada |
| **SignPath Foundation** | Free | At first, as above **(assumed)** | Only for open-source projects that are already released. Shows "SignPath Foundation" as publisher |

- The build signs the app, the command line, the installer and the uninstaller as soon as a certificate is set up, and says clearly when it made an unsigned version. Keys and passwords never go into the project.
- **Chosen route:** the first GitHub release is unsigned, because SignPath Foundation only accepts projects that have already been released. Then you apply there, and later releases are signed. They decide whether to accept zipit. The Microsoft Store stays possible as an addition.
- SignPath Foundation allows open-source parts only. That rules out the official UnRAR code, see "Archives it opens".

## Publishing on GitHub

zipit is free, and its source code is public under the **MIT licence (call)**: anyone may use, change and share it, also in paid products, as long as the licence text stays with it. You had no preference between MIT and GPL-3.0, so this is the simpler one. It can still be changed until the first upload.

- **Releases are built by GitHub, not on this PC.** Pushing a version tag runs all tests on a clean Windows machine, builds the installer and the command line, adds SHA-256 checksums and prepares a draft release. You read it and press Publish. Building there is also what SignPath Foundation requires.
- **The project page** has a README with a screenshot, download link, benchmark results, how to build, the privacy promise and, once accepted, the code signing policy. The first releases explain the Windows warning honestly.
- **Third-party notices** ship with every download.
- **Your account:** you create the repository or approve it being created. Two-step sign-in has to be on, which SignPath Foundation requires. Nothing is uploaded before you say so.

**Nothing private goes public.** Before the first upload:

- The commits made so far carry your email address. They are rewritten to GitHub's private no-reply address and the name you want to show.
- Programs built on this PC contain your Windows user name in file paths, so they are never handed out. Only GitHub's builds are.
- Benchmarks describe the folders in general words, not by their names.
- A search for names, email addresses and local paths over all files and the whole history must find nothing.

## Building blocks

All permissively licensed and checked on 2026-12-23.

| Need | Library | Licence |
|---|---|---|
| zstd | `zstd` | BSD-3-Clause |
| LZMA2 | `lzma-rust2` | Apache-2.0 |
| JPEG recompression | `lepton_jpeg` (Microsoft) | Apache-2.0 |
| Zip-style recompression | `preflate-rs` (Microsoft) | Apache-2.0 |
| Chunking, hashing | `fastcdc`, `blake3` | MIT, CC0 or Apache-2.0 |
| Opening `.zip`, `.7z`, `.rar` | `zip`, `sevenz-rust2`, `rars` | MIT, Apache-2.0, Apache-2.0 |
| Opening `.tar`, `.gz`, `.bz2` | `tar`, `flate2`, `bzip2` | MIT or Apache-2.0 |
| Window | `tauri` 2, latest stable (3 is still alpha) | Apache-2.0 or MIT |

**To install, only after your OK:** Rust, and the "Desktop development with C++" part of the Visual Studio already on this PC.

## Testing and benchmarks

- **Round trips:** pack, extract and compare every byte, across random data, empty files, huge files, odd names and thousands of tiny files.
- **Damage:** cut, flipped and hostile archives must give an error, not a crash or a stray file. The archive reader is also fuzz tested.
- **Other formats:** archives made by other programs, including old ones, non-English names and passwords, must extract to the same bytes as NanaZip gives.
- **Format:** sample archives from each version are kept, and newer versions must still open them.
- **Benchmarks:** a separate tool runs zipit and NanaZip on the same folders and reports packing time, extraction time and size. It uses the median of three runs and checks the output each time. Test sets are a game folder, two versions of the same build, photos, and a folder of many small files. You choose the folders. They are only read, and nothing leaves this PC.

**A technique stays only if it earns its place:** at least 1% smaller on the files it targets, without missing the mode's extraction target.

## Build order

This is several projects in a row. Each stage ends with something that works and gets its own plan.

1. **Engine and command line:** put the project under git **(call)**, then format, duplicate finding, zstd, LZMA2, all three modes, safety, and the first benchmark against NanaZip.
2. **Desktop app:** the five screens, themes, icon, every archive type above, installer with terms, signing step, default app, double-click and right-click menu, and the GitHub release. After this stage zipit can replace your current extractor. It has six plans: 2a the app, 2b opening every type, 2c creating other types and passwords, 2d changing archives and more types, 2g extracting without space for both, 2e the GitHub release.
3. **Special methods:** filters for EXE, audio and textures, then JPEG and zip-style recompression.
4. **Extras:** the top-level Windows 11 menu once releases are signed.

The desktop app comes before the special methods **(call)** so there is a usable app sooner. The format supports adding methods later.

## Left to the builder

Code structure, exact index layout, compression levels, chunk size limits, the sampling rule for data that won't shrink, and thread scheduling, as long as the rules above hold.
