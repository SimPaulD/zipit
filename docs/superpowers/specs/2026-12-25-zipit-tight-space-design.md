# Extracting without space for both

Date: 2026-12-25. Status: approved in conversation. One thing is different from what was said there: compressed `.tar` files are left out, for the reason under "Which archives". It belongs to the [main design](2026-12-23-zipit-design.md), and its rules stay in force.

## Why

Somebody has an archive of 180 GB and not enough space for the archive and its files at the same time. zipit extracts a part, gives the space of that part of the archive back, and goes on until the files are there and the archive is gone.

## How it behaves

1. **Only when asked.** If there isn't enough space, the window says so and offers "Extract and delete the archive as it goes", with how much space that needs. It is never done by itself, and never offered if it can't work. On the command line it is `zipit extract --delete-as-it-goes`.
2. **The whole archive is tested first.** If anything in it is damaged or couldn't be extracted, nothing starts and the archive stays as it is.
3. **Extract, make safe, note, free.** A round extracts up to 1 GB, waits until Windows has it on the disk, notes how far it is, and only then frees that part of the archive.
4. **It can stop at any moment**, by "Stop", a crash or a power cut. Opening the archive again shows "Partly extracted" and one button, "Continue". The files that are done are in a folder that ends in `.zipit-part`.
5. **At the end** the folder gets its real name and the archive is deleted for good, not into the recycle bin.

## Which archives

| Type | | Why |
|---|---|---|
| `.zipit` | Best | Goes on from any block, also in the middle of one huge file |
| `.zip` | Yes | File by file. A file that is larger than the free space can't be done |
| `.7z` | Yes | Block by block. Many `.7z` are one single block, and then it doesn't help |
| `.tar` | Yes | File by file |
| `.tar.gz`, `.tar.xz`, `.gz` and the like | No | One stream from start to end. Once its start is gone, nobody could continue after a power cut |
| `.rar` and the rest | No | Not looked at yet |

Archives in several parts work, also those with a password. Programs that extract themselves don't, because Windows can't change a program that may be running.

## Limits

- The archive and the new folder are on the same drive, and that drive can give back parts of a file. NTFS can, USB sticks with FAT can't.
- Always the whole archive, and always into a new folder. What isn't extracted would be lost.
- Some free space is needed anyway: what the files need more than the archive, plus one round. zipit works it out before it starts.
- While it is unfinished, the archive and the `.zipit-part` folder belong together. Neither is of use alone.

## Approaches

| | For | Against |
|---|---|---|
| **Free the used parts of the file (chosen)** | Works from the front, for four types, and the rest never moves | Only on NTFS |
| Cut the file off from its end | Works on every drive | `.7z` can't be read backwards, and the list of files is at the end, so it would have to be kept elsewhere |
| Split the archive into small files first | Simple afterwards | Has to copy everything once, and needs space for that |

Tried on this PC: 200 of 256 MB came back in 2.4 seconds while another program had the file open, and the rest was intact. A new file of 4 GB takes no space until something is written into it, if it is marked for that. Making 4,000 files of 10 KB safe takes 4.5 seconds instead of 1.8.

## Must never happen

- A part of the archive is freed before its files are safely on the disk.
- An archive is started that holds something zipit can't extract.
- Half an archive is taken for a good or a damaged one. It always says what it is.
