# What the Microsoft Store shows and asks

To be copied into Partner Center. The only names in it are "BMC Studio" and "SimPaulD".

| Field | Text |
|---|---|
| Name | zipit archiver ("zipit" was taken) |
| Publisher | BMC Studio |
| Category | Utilities & tools, File managers |
| Price | Free, no purchases |
| Privacy policy | https://github.com/SimPaulD/zipit/blob/main/docs/privacy.md |
| Website | https://github.com/SimPaulD/zipit |
| Support | https://github.com/SimPaulD/zipit/issues |
| Licence | MIT, https://github.com/SimPaulD/zipit/blob/main/LICENSE |
| Collects personal information | No |
| Copyright | Copyright (c) 2026 the zipit authors |

## Short description

Packs files into small archives and opens almost every archive. Free and open source, with no ads and no tracking.

## Description

zipit needs Microsoft Edge WebView2, which is part of Windows 11 and of most PCs with Windows 10.

zipit is a small, simple app that packs files and opens almost every archive.

Pack: Drop files or a folder on the window and choose Fast, Balanced or Max. Data that appears more than once is stored only once.

Open and extract: Look inside an archive, extract everything or only what you pick, or right-click a file and choose "Extract here".

Extract without space for both: If there is no room for an archive and its files at the same time, zipit can delete the archive bit by bit while it extracts. If it is stopped, it continues where it was.

Change archives: Add, rename and delete files. Nothing is written until you press Save.

Protect with a password: In .zipit and .7z files, even the names are hidden.

Also: split large archives into parts, make a program that extracts itself, test archives, compare checksums of downloads, and choose from five colour themes.

Creates: .zipit .zip .7z .tar .tar.gz .tar.bz2 .tar.xz .tar.zst
Opens: all of these, and .rar .iso .cab .wim .arj .lzh .cpio .deb .rpm .lz4 .br .lz .lzma .Z

zipit is free and open source. It has no ads and no accounts, and it never sends anything anywhere.

zipit is new. Keep a backup of files you can't afford to lose.

## Search words

zip, unzip, rar, 7z, archive, extract, compress

## Why it needs runFullTrust

zipit is a desktop app written in Rust. It reads and writes the files and folders that the user chooses, wherever they are on the PC, and adds entries for archives to the right-click menu of File Explorer. It installs no drivers or services and never asks for administrator rights.

## Notes for the testers

No account is needed. To try it: right-click any folder, choose "zipit", then "Pack with zipit" and press "Pack". Right-click the new file and choose "zipit", then "Extract to folder". The command line works too: run `zipit help` in a terminal. The source code is at https://github.com/SimPaulD/zipit.
