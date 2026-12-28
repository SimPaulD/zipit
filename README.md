<img src="assets/icon/app.svg" width="64" alt="">

# zipit

A small, simple app for Windows that packs files and opens almost every archive. Free and open source, with no ads, no accounts and no tracking.

[**Download**](../../releases/latest)

![Packing a folder: choose Fast, Balanced or Max](docs/pictures/pack-light.png)

## What it does

- **Opens** `.zipit`, `.zip`, `.7z`, `.rar`, `.tar` (also `.gz`, `.bz2`, `.xz`, `.zst`, `.lz4`, `.br`, `.lz`, `.Z`), `.iso`, `.cab`, `.wim`, `.arj`, `.lzh`, `.cpio`, `.deb` and `.rpm`
- **Creates** `.zipit`, `.zip`, `.7z` and `.tar` files, with a password, in parts, or as a program that extracts itself
- **Changes** archives: add, rename and delete files without extracting everything
- **Extracts archives that don't fit beside their files.** If space is short, zipit can delete the archive bit by bit while it extracts, and continue after a stop
- **Checks its work.** Every new archive is tested before it gets its name
- **Right-click menu** in Explorer, five colour themes, and a [command line](#command-line)

| | |
|---|---|
| ![Options: type, password, parts](docs/pictures/options-dark.png) | ![Too little space: extract and delete the archive as it goes](docs/pictures/tight-dark.png) |

## How it compares

zipit's own `.zipit` type finds repeated data in a whole folder, then compresses it with zstd or LZMA2. Compared with NanaZip 7.0 at its normal level for `.7z`:

| Folder | zipit Balanced | NanaZip | Packing | Extracting |
|---|---|---|---|---|
| A game world, 833 MB | **69.0 MB** | 87.4 MB | 11 s, NanaZip 35 s | 1.5 s, NanaZip 2.0 s |
| A web project with music and pictures, 358 MB | **141.3 MB** | 145.2 MB | 14 s, NanaZip 66 s | 15.0 s, NanaZip 12.2 s |
| An installed program, 958 MB | 347.0 MB | **313.1 MB** | 49 s, NanaZip 136 s | 7.6 s, NanaZip 9.9 s |

It isn't better at everything: thousands of small files take longer to extract, programs become larger, and creating `.7z` files is slower. All numbers, also the bad ones, are in the [benchmarks](docs/benchmarks/2026-12-stage-1.md) ([opening](docs/benchmarks/2026-12-stage-2b.md) and [creating](docs/benchmarks/2026-12-stage-2c.md) other types). They are from one PC, in December 2026.

## Install

1. Download `zipit-setup.exe` from the [latest release](../../releases/latest) and open it.
2. The first versions aren't signed, so Windows says "Windows protected your PC". Press **More info**, then **Run anyway**. To check first that the file is the right one, compare it with `SHA256SUMS.txt` of the release:

   ```powershell
   Get-FileHash zipit-setup.exe
   ```

It works on 64-bit Windows 10 and 11 and needs no administrator rights. You choose whether it becomes the default app for archives.

zipit is new. Keep a backup of files you can't afford to lose.

## Command line

It comes with the app, or alone as `zipit-command-line.zip`.

```powershell
zipit pack "My Game"
zipit pack "My Game" -m max -p -o backup.zipit
zipit extract photos.zip
zipit extract big.zipit --delete-as-it-goes
zipit list photos.zip
zipit test photos.zip
```

`zipit help` shows the rest. `--delete-as-it-goes` leaves you without the archive.

## Privacy

zipit works on your PC. It never sends your files, their names or anything about you anywhere, and it doesn't look for updates.

## Build it yourself

You need [Rust](https://rustup.rs) 1.100 or newer and the "Desktop development with C++" part of Visual Studio.

```powershell
cargo test --workspace
cargo run -p zipit-app
```

Some tests compare with other programs, so they need `7z` ([NanaZip](https://github.com/M2Team/NanaZip) or [7-Zip](https://www.7-zip.org)) and `python`. The installer is made by [`scripts/build-release.ps1`](scripts/build-release.ps1), which also needs `tauri-cli` and `cargo-about`. Releases are built by GitHub, by the steps in [`release.yml`](.github/workflows/release.yml).

How it is made and why: the [design](docs/superpowers/specs/2026-12-23-zipit-design.md), and the decisions and known gaps of each stage in [`docs`](docs).

## Licence

[MIT](LICENSE). zipit can open `.rar` files but not create them, because that isn't allowed. The licences of the libraries inside are under Settings, About, and come with every download.
