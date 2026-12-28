# Decisions and known gaps after stage 2c

What was decided while teaching zipit to create other types, passwords, parts and self-extracting archives, beyond the [design](superpowers/specs/2026-12-23-zipit-design.md), and what each decision costs if it turns out wrong. Earlier lists: [stage 1](decisions-stage-1.md), [stage 2a](decisions-stage-2a.md), [stage 2b](decisions-stage-2b.md).

## What you may notice

| Decision | Why | Cost |
|---|---|---|
| Links are left out of a `.7z` and listed | zipit can't extract them from there either | Someone with links must choose another type |
| In a `.zip` with a password, names and the targets of links can be read by anybody. `.zipit` and `.7z` hide them | The format has no way to hide them | The window says so |
| "Hidden" and "read-only" aren't kept in `.tar` files | The format has no place for them that Windows programs read | Another type keeps them |
| "4 GB" is one byte less | USB sticks with FAT32 can't hold exactly 4 GB | None |
| "Replace" for a split archive also covers a whole one with the same name, and the other way round | Otherwise old and new parts would lie side by side | Who kept both on purpose is asked once, not twice |
| Files that only look like parts, such as `backup.7z.2024`, are never replaced. zipit asks for another name | They may be backups, and the new parts couldn't be opened beside them | One more question |
| Originals go to the recycle bin only after the archive was read back from the disk. They stay if anything was left out, if one of them is open in another program, if the bin is too small, or if they are links | Nothing may be lost | Takes as long as a test |
| Options last for one archive only | A password must not reach the next one unnoticed | They must be chosen again |
| Escape in Options does the same as "Done" | Packing without the password that was just typed would be worse | Someone may expect "cancel" |
| A name typed under "Change" chooses the type, unless the password would be lost | `photos.zip` shouldn't become `photos.zip.zipit` | None |
| The command line ends with code 3 if the originals should have been moved but stayed | Scripts can notice it | None |
| A self-extracting archive over 4 GB, or a split one, is a small `.exe` with the `.zipit` beside it | Windows starts no larger programs | Both must stay together. The window says so |
| It asks about existing files in its own window: "Keep mine" or "Replace" | The safe answer comes first | None |
| Self-extracting archives are never signed, even if zipit is | An archive behind a program makes its signature invalid | Windows may warn people who download one |
| `.zip` in Balanced is up to 2.7% larger than NanaZip's, at 2.4 to 4.3 times the speed | The last half percent doubles the time | Max is there for it |
| `.7z` takes about 1.5 times as long as in NanaZip, but is smaller | Whoever chooses it wants it small | Waiting. `.zipit` is much faster |

## How it is built

| Decision | Why | Cost |
|---|---|---|
| zipit writes `.zip` files itself, in pieces of 1 MB on all cores | The library compresses a large file on one core only | More code of our own. NanaZip, Windows and Python read the results in the tests |
| Every new archive is checked before it gets its name, for all types also the last file and the very end | Whatever a library does wrong must be noticed before anybody relies on it | Takes as long as a test. A plain `.tar` has no checksums, so its whole content is compared |
| A `.zipit` password goes through Argon2id with 64 MB, and the data is sealed with XChaCha20-Poly1305 | Guessing passwords becomes slow, and changed data is always noticed | A moment and 64 MB when it is opened |
| Damage to a locked `.zipit` is told apart from a wrong password before the slow calculation | "That password is wrong" must be true | None |
| The format accepts at most 1 GB, 16 passes and 16 lanes for a password | An archive made to stop the PC is refused at once | None: zipit never makes one |
| A file that can't be read to its end is cut out of a `.tar`, not filled with zeros | It would look like a good file | None |
| In a `.7z`, files larger than a block come last | Memory stays limited, and they use all cores | Another order than in NanaZip's |
| Old files are renamed out of the way first, all or none, and deleted last | If one is in use, nothing has changed yet | After a power cut in that moment they end in `zipit-old` |
| The self-extracting program contains only the reader for `.zipit` | It has 0.8 MB instead of 5 | None |
| It loads libraries only from Windows' own folder | Otherwise a file planted beside a download would run | None |

## Known gaps

- A password for a `.zip` with letters outside of English, such as ț, may be refused by other programs as wrong. The format doesn't say how such letters are stored: zipit and NanaZip open these archives, 7-Zip 26.06 doesn't. All programs store English letters, digits and signs the same way.
- Making a self-extracting archive needs twice its size on the drive for a moment, because the finished archive is copied behind the program.
- If Windows stops in the middle of moving the originals, some are in the recycle bin and some aren't. zipit looks for open files first, and says which ones are left.
- Self-extracting archives of other programs can't be opened. That is planned for stage 2d.
- `.tar.xz` is slow for music and pictures.
- Windows on ARM and 32-bit Windows aren't tested.
