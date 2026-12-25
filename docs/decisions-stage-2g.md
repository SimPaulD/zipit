# Decisions and known gaps after stage 2g

What was decided while teaching zipit to extract an archive that doesn't fit beside its own files, beyond the [design](superpowers/specs/2026-12-25-zipit-tight-space-design.md), and what each decision costs if it turns out wrong. Earlier lists: [stage 1](decisions-stage-1.md), [stage 2a](decisions-stage-2a.md), [stage 2b](decisions-stage-2b.md), [stage 2c](decisions-stage-2c.md), [stage 2d](decisions-stage-2d.md).

## What you may notice

| Decision | Why | Cost |
|---|---|---|
| The offer appears only if the space is short, everything is extracted, and it would work | It deletes the archive | Whoever wants it anyway has the command line |
| After "Replace" or "Keep mine" the offer doesn't appear | Everything would go into another folder than the one that was decided about | The old message |
| With "Extract here" everything goes into a new folder named after the archive | It has to be a new folder | One more folder than usual |
| If it is stopped before the first part of the archive was freed, the archive is whole again and the new files are deleted | Nothing is gained by keeping less than one round | Up to 1 GB is extracted again |
| "Extract" or "Test" in the right click menu only shows a partly extracted archive, with "Continue" | Going on deletes more, so it should be seen first | One click |
| If any file in the archive can't be extracted, it doesn't start | That file would be lost | The user has to make space in another way |
| An archive in the folder of OneDrive, a read-only one, and one with a second name on the drive are refused | Freeing would reach further than expected | Other cloud programs that don't mark their files aren't noticed |
| Parts are deleted from the last to the first at the end | The first one knows how far it is | After a power cut in that moment, a few parts have to be deleted by hand |

## How it is built

| Decision | Why | Cost |
|---|---|---|
| Notes are written in turn into two streams of the archive, each with a number and a checksum | A power cut while writing one leaves the other | They don't survive copying the archive to a drive without streams |
| From the second round on, the next round and half of the reserve have to fit, not the whole estimate | The estimate is slightly wrong, and stopping for that near the end would be silly | Free space may fall to 128 MB |
| `.tar` files with holes are extracted, but what they take isn't freed | Their length in the archive isn't their size | A little less space |
| If no locked file is left in a `.zip`, any password is accepted | There is nothing to try it on, and nothing it is used for | None |
| If a note can't be opened, zipit stops instead of using the older one. If the newest one is broken, it first looks whether the data after the older one is still there | The older one would make it delete files whose data is freed already | A program that holds the note stops it for that moment |
| The folders are also looked for beside the archive, and on the drive's new letter | People move folders, and other PCs give other letters | None |

## Known gaps

- Changed files of the same size in the unfinished folder aren't noticed.
- With an old kind of password (ZipCrypto) and many empty files, a wrong password may be accepted for the rest of a `.zip`. It then says that the archive is damaged. Nothing is lost.
- On a network path, the message is only "The parameter is incorrect".
- A forged `.7z` whose data overlaps its own list may not open any more after a stop.
- A real power cut, which also loses what Windows had only in memory, wasn't tried. Killing the program at random moments was, and taking the drive away.
- `.rar` and the types that are read only aren't supported, and neither are archives in one stream such as `.tar.gz`.
- While it runs, another program can still fill the drive. It stops then, and goes on once there is space.

## Tried on a drive that is too small

A virtual drive of 6 GB with NTFS, and a `.zipit` of 3.9 GB with 4.8 GB of files, 3 GB of them one file. 2.3 GB were free.

| | Result |
|---|---|
| Extracting as usual | Refused: 4.5 GB needed, 2.3 GB available. Nothing was written |
| `--delete-as-it-goes` | All 3,007 files the same, in 120 s. The free space never fell below 811 MB, measured four times a second |
| The drive taken away in the middle, attached again and continued | Went on at 44%. All files the same |

Here GB means what Windows calls GB, except for the sizes of the drive and its files.

How long it takes, compared with testing and extracting as usual, three times each on an ordinary SSD:

| | As usual | Deleting as it goes |
|---|---|---|
| 2.2 GB in 4 files, until everything is on the disk | 4.3 to 23.3 s | 4.2 to 29.4 s, 0.7 to 1.3 times as long |
| 20,000 small files, 0.2 GB | 15.2 to 16.6 s | 16.0 to 18.6 s, 1.05 to 1.14 times as long |

As usual, extracting ends before Windows has written everything, so it can seem up to 8 times as fast with large files. The rest is written afterwards.
