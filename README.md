<div align="center">

<img src="assets/icon/app.svg" width="96" alt="The zipit icon">

# zipit

**A small, simple app for Windows that packs files and opens almost every archive.**

Free and open source. No ads, no accounts, no tracking.

![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-2D5BEB) ![Written in Rust](https://img.shields.io/badge/written%20in-Rust-B7410E) [![MIT licence](https://img.shields.io/badge/licence-MIT-2EA44F)](LICENSE)

[What it can do](#what-it-can-do) · [Formats](#formats) · [Speed](#how-it-compares) · [Get it](#get-it) · [Command line](#command-line)

<img src="docs/pictures/banner.png" alt="Three windows of zipit in different colour themes: packing a folder, choosing options, and an open archive">

</div>

## What it can do

📦 **Pack.** Drop files or a folder on the window and choose Fast, Balanced or Max. Data that appears more than once is stored only once.

📂 **Open and extract.** Look inside an archive, extract everything or only what you pick, or use "Extract here" in the right-click menu.

💾 **Extract without space for both.** A 180 GB archive, and no room for the files beside it? zipit can delete the archive bit by bit while it extracts. If it is stopped, it continues where it was.

✏️ **Change archives.** Add, rename and delete files. Nothing is written until you press Save.

🔒 **Protect with a password.** In `.zipit` and `.7z` files, even the names are hidden.

✂️ **Split.** Cut a large archive into parts, for example of 4 GB.

🚀 **Send to people without zipit.** Make a program that extracts itself.

✅ **Check.** Every new archive is tested before it gets its name. zipit also tests other archives and compares checksums of downloads.

🎨 **Five colour themes.** Light, Dark, Midnight, Pine and Sand.

| Not enough space? | Is this download the right file? |
|---|---|
| ![zipit offers to delete the archive while it extracts](docs/pictures/tight-dark.png) | ![zipit compares a checksum](docs/pictures/checksum-dark.png) |

## Formats

| | |
|---|---|
| **Create** | `.zipit` `.zip` `.7z` `.tar` `.tar.gz` `.tar.bz2` `.tar.xz` `.tar.zst`, and single files as `.gz` `.bz2` `.xz` `.zst` |
| **Open** | All of these, and `.rar` `.iso` `.cab` `.wim` `.arj` `.lzh` `.cpio` `.deb` `.rpm` `.lz4` `.br` `.lz` `.lzma` `.Z` |
| **Change** | `.zipit` `.zip` `.7z` and `.tar` files |

## How it compares

A `.zipit` in Balanced, compared with a `.7z` of NanaZip 7.0 at its normal level. Smaller is better:

| Folder | | zipit | NanaZip |
|---|---|---|---|
| **A game world**, 833 MB | Size | **69.0 MB** | 87.4 MB |
| | Packing | **11 s** | 35 s |
| | Extracting | **1.5 s** | 2.0 s |
| **A web project** with music and pictures, 358 MB | Size | **141.3 MB** | 145.2 MB |
| | Packing | **14 s** | 66 s |
| | Extracting | 15.0 s | **12.2 s** |
| **An installed program**, 958 MB | Size | 347.0 MB | **313.1 MB** |
| | Packing | **49 s** | 136 s |
| | Extracting | **7.6 s** | 9.9 s |

zipit isn't better at everything. Thousands of small files take longer to extract, programs become larger, and creating `.7z` files is slower. These numbers are from one PC in December 2026. Here are all of them: [`.zipit`](docs/benchmarks/2026-12-stage-1.md), [opening other types](docs/benchmarks/2026-12-stage-2b.md), [creating other types](docs/benchmarks/2026-12-stage-2c.md).

## Get it

**There is no download yet.** The first one will appear under [Releases](../../releases). Until then you can [build it yourself](#build-it-yourself).

It works on 64-bit Windows 10 and 11, needs no administrator rights, and becomes the default app for archives only if you choose that. The first versions won't be signed, so Windows will warn before it starts them.

> [!NOTE]
> zipit is new. Keep a backup of files you can't afford to lose, and please [report](../../issues) what goes wrong.

## Command line

```powershell
zipit pack "My Game"                           # makes My Game.zipit
zipit pack "My Game" -m max -p -o backup.zipit # smallest, with a password
zipit extract photos.zip
zipit extract big.zipit --delete-as-it-goes    # big.zipit is gone afterwards
zipit list photos.zip
zipit test photos.zip
```

`zipit help` shows the rest.

## Privacy

zipit works on your PC. It never sends your files, their names or anything about you anywhere, and it doesn't look for updates.

## Build it yourself

You need [Rust](https://rustup.rs) 1.100 or newer and the "Desktop development with C++" part of Visual Studio.

```powershell
cargo run --release -p zipit-app --features custom-protocol   # the app
cargo build --release -p zipit-cli                              # the command line, in target\release\zipit.exe
cargo test --workspace
```

Some tests compare with other programs, so they need `7z` ([NanaZip](https://github.com/M2Team/NanaZip) or [7-Zip](https://www.7-zip.org)) and `python`.

<details>
<summary>Making the installer</summary>

[`scripts/build-release.ps1`](scripts/build-release.ps1) tests everything and makes the installer. It also needs these two tools:

```powershell
cargo install tauri-cli --version 2.13.1 --locked
cargo install cargo-about --version 0.9.3 --locked --features cli
```

</details>

How zipit is made and why: the [design](docs/superpowers/specs/2026-12-23-zipit-design.md), and the decisions and known gaps of each stage in [`docs`](docs).

## Licence

[MIT](LICENSE). zipit can open `.rar` files but not create them, because their licence doesn't allow that.
