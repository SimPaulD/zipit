# Decisions and known gaps after stage 2d

What was decided while teaching zipit to change archives, compare checksums and open more types, beyond the [design](superpowers/specs/2026-12-23-zipit-design.md), and what each decision costs if it turns out wrong. Earlier lists: [stage 1](decisions-stage-1.md), [stage 2a](decisions-stage-2a.md), [stage 2b](decisions-stage-2b.md), [stage 2c](decisions-stage-2c.md).

## What you may notice

| Decision | Why | Cost |
|---|---|---|
| Changes are only marked until "Save changes". The old archive stays until the new one is complete and checked | Nothing may be lost | A large archive is copied for a small change |
| "Discard changes" doesn't ask, Escape and closing do | Ctrl+Z brings the changes back | One key after a wrong click |
| A read-only archive can't be changed | Whoever sets that flag wants no changes | One click in Windows |
| A file never replaces a folder of the same name, or the other way round | Everything in the folder would be gone | The folder must be deleted first |
| Files dropped on an archive that can't be changed start a new one | Nothing is lost | Someone may expect the reason instead |
| Added files can only be opened after saving, and what appears in an added folder later isn't added | What is shown is what is saved | None |
| `README` and `readme` in one archive are two files. A name means the one that is spelled exactly like it, and any case only if there is none | Archives from Linux have such pairs, and only the file that was meant may go | None |
| `zipit rename` takes the whole new path | Moving works too | Whoever types only a name moves the file to the top |
| For MD5, SHA-1 and CRC-32, "the same" comes with a sentence that they can't show deliberate changes | "Exactly the file it should be" would be wrong | A longer text |
| Damage in a `.br`, `.Z`, `.cpio` and some others can't always be noticed, and the window says so | These types have no checksum, or only for a part | A damaged file may look fine, as in every other program |
| Programs with a `.zip`, `.7z` or `.rar` behind them open like an archive when they are dropped on the window. They are never started, and can't be changed | That is what self-extracting archives are | A few ordinary programs open too, such as those that Python makes |
| Of a `.rar` in parts that starts with a program, only that first part can be opened | The others don't say what the first one is called | A message says which part is missing |
| zipit offers itself for all new types, but never becomes the default app by itself. `.iso` keeps Windows' own double click | The choice belongs to the user | One more click |

## How it is built

| Decision | Why | Cost |
|---|---|---|
| Adding to a `.zipit` unpacks everything that stays | Copies of its data can be found only that way | Adding to a large archive takes about twice as long as testing it |
| Changing a small file in a `.zipit` packs its block again, which takes about a second whatever the archive's size | Data that belongs to no file anymore mustn't stay | For an archive of 540 MB, deleting takes 2.4 s and a plain copy 0.65 s. For a `.zip` of 800 MB it is 1.4 s and 0.9 s, and NanaZip needs 0.6 s, but doesn't check the result |
| Where Windows can't replace an open file, the old archive is renamed first and deleted last | Otherwise nothing could be saved on some USB sticks | A power cut in that moment leaves it as `.zipit-old` |
| The method LZX of `.cab` and `.wim` is written here | No library knows the kind that `.wim` needs | A mistake would be ours. It is compared with Windows' own programs |
| `.arj`, `.cpio`, `.deb`, `.rpm`, UDF and ISO 9660 are read by our own code | The libraries read whole files into memory, crash on damaged ones, or don't exist | More code of our own. Damaged and forged files are part of the tests |
| If a disc image has two lists of its files, the better one is used, and the other one if that can't be read | Some programs write `?` for letters that they can't store | Links may be lost in such an image |
| A mark in a program counts only behind the program itself, and if the checksum after it is right | Marks appear by chance. None of 700 ordinary programs was taken for an archive | Archives more than 4 MB behind a program aren't found |

## Known gaps

- `.dmg`, `.vhd` and `.vhdx` are planned for stage 2f, after the release.
- `.esd` files and `.wim` files in parts can't be opened. zipit says so.
- Images of whole CDs (`.bin` with `.cue`) and of discs that were written in several steps can't be opened.
- `.cab`, `.lzh` and `.arj` files behind a program aren't found.
- Files in a password-protected `.arj`, and those that continue in another part, are left out with a reason.
- A `.zip` in which one file is compressed in a way zipit doesn't know can't be changed, except by deleting that file. The message wrongly calls the archive damaged. Nothing is lost.
- Folders in very old `.tar` files can't be renamed, with the same wrong message.
- A changed archive isn't "hidden" anymore if it was before.
- Checksums that only cover names in `.rpm` and some `.cpio` files aren't compared.
- Extra streams of a file in a `.wim`, such as the mark for files from the internet, aren't extracted.
- The methods XPRESS and LZX in a `.wim` were compared with Windows' own compressor and with `.cab` files, but not yet with a `.wim` that uses them.
- The method 1 of `.lzh` was tested only with a file made for that, because no other program at hand knows it.
