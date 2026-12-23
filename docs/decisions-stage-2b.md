# Decisions and known gaps after stage 2b

What was decided while teaching zipit to open every archive type, beyond the [design](superpowers/specs/2026-12-23-zipit-design.md), and what each decision costs if it turns out wrong. Earlier lists: [stage 1](decisions-stage-1.md), [stage 2a](decisions-stage-2a.md).

## What you may notice

| Decision | Why | Cost |
|---|---|---|
| Damage costs only the files it hits. The others are extracted, and the window lists the rest with the reason | A download that was cut short often still holds most files | None |
| In a `.7z`, a file that fails its check also costs the files after it in the same block | The library stops there | NanaZip can save more from such a file |
| A compressed file that isn't a `.tar` and is damaged isn't opened at all | Its size is only known after reading everything | Nothing of it can be rescued |
| "Checked: every extracted file is exactly as it was packed" isn't said for `.tar` and `.zst`, and "Test" says that not every kind of damage can be seen there | They have no checksums, or only sometimes | One line less |
| A `.rar` that lacks only its last few bytes counts as whole | Every file in it was checked | Nobody hears about the missing bytes |
| `\` in a name in a `.zip` or `.7z` file counts as a folder. In a `.tar` such a file is left out and listed | Old Windows programs wrote it. In a `.tar` it comes from Linux, and Windows can't have it in a name | A few files from Linux end up in a folder, or are missing |
| Links in a `.zip` or an old `.rar` that need a password, and all links in a `.7z`, are left out and listed | Where they lead can only be read later | These links are missing |
| If everything in an archive is in one folder with the archive's name, no second folder is made around it | Nobody wants `photos\photos` | None |
| One of several selected archives that needs a password is listed: "It needs a password. Open it on its own." | A question for each would stop the others | One more double click |
| Typed passwords are forgotten as soon as another screen appears | They are never needed twice | They must be typed again |
| The main button counts files, not ticks: "Extract 4 files" | A folder without one of its files is no whole item | None |
| Files that were looked at are deleted when the window closes, but only if they are older than a minute. The next start deletes the rest. zipit deletes only its own copy, and only while it is still read-only | The other app may still be starting, and what it saves beside the copy belongs to you | They stay in the temporary folder a little longer |
| Only types that can't start a program open with a double click in an archive, such as text, pictures, sound, video, PDF, newer Office files and other archives. The list has 84 types and all archives | A list of dangerous types always has gaps: Windows' own lacks `.sh` | Everything else must be extracted first, also harmless files of rare types and old Office files like `.doc` |
| An archive opened from inside another one is extracted beside the outer one | Its copy lies in a temporary folder that nobody would find | None |
| A file whose name only ends with a number, like `invoices.2024`, is packed unless its first part is an archive | Usually it is a year or a version | The last parts of a split archive without its first part are packed instead of asking for that part, if the name doesn't say `.7z` or `.zip` |
| "Test" and "Default app" in the menu say what they do in one word each | Explorer's menu shows zipit's icon beside them | None |
| Choosing "Default app" in the menu also answers the question on the Start screen | Who has been there knows about it | The question doesn't come back |
| The logo in the window's corner keeps its blue in every theme | It is the same as in the taskbar | Two colours in one file |

## How it is built

| Decision | Why | Cost |
|---|---|---|
| Libraries only supply names and data. zipit writes every file through its one checked path | A trick in an archive has to get past one place, not five | None |
| If a library fails badly, zipit reports damage and keeps the files that were finished | These libraries read files from strangers | None |
| `rars` is fixed to one exact version, because three of its parts may change at any time | The public way unpacks everything or keeps files in memory | Each update needs a look |
| A block of a `.7z` that needs more than half of the PC's memory costs only its own files | Other blocks may be fine | A list of reasons instead of one message |
| Lists of files that would fill the memory are refused | The same as for `.zipit` | None |
| A size in an archive's list that doesn't fit the data is damage, also if it is too small | The library cut the file without a word | None |
| The installer writes no app's own entry for a type. It only adds zipit to the list of apps that can open it | It must not take over other apps' files | You choose zipit in Windows' settings |
| The installer packs both programs in one window of 32 MB | Both contain the same engine, so the second copy costs almost nothing: 4.6 MB instead of 6.1 MB (stage 2a: 3.0 MB) | Installing needs 32 MB of memory for a moment |
| 27 of libarchive's `.rar` samples are kept, with size and checksum of every file | Nothing but WinRAR can make such files | 125 KB in the project |

## Known gaps

- `.zip` methods from before 1993 are untested, because no program at hand makes them. Such files may be reported as damaged.
- A wrong password for a classic `.zip` that has only empty files goes unnoticed.
- Read-only marks from Linux archives aren't kept. Other Windows programs do the same.
- If zipit is uninstalled within a minute after a file was looked at, its copy stays in the temporary folder.
- Folders without a `/` at the end of their name, which a few Linux programs write into a `.zip`, become empty files, and what is in them is left out and listed.
- An uncompressed `.tar` whose last file is an old-style sparse file is reported as damaged.
- If an archive holds both `Makefile` and `makefile`, picking one picks both.
- A `.7z` with a password and thousands of separately packed files opens slowly, because the key is made again for each.
- Self-extracting `.exe` files and `.Z` files can't be opened yet. That is planned for stage 2d.
- Thousands of small files take about twice as long to extract as in NanaZip, whatever the archive's type. Windows seems to check the files of unsigned programs more strictly. See the [benchmark](benchmarks/2026-12-stage-2b.md).
- `.7z` files unpack more slowly than in NanaZip, and compressed `.tar` files are read twice, once for the list and once for the data.
- Packing and extracting use all processor cores at normal priority, so other programs may feel slower meanwhile.
