# Sample archives

| Folder or file | What it is |
|---|---|
| `v1-*.zipit`, `v1-tree` | zipit's own format, version 1. They must open forever. Never make them again |
| `tar`, `zip`, `7z` | `small_tree` from `zipit-testkit`, packed by other programs. The test `make_samples` in `tests/others.rs` has the program and command for each |
| `cab`, `wim` | Files with every method that Windows' `makecab` has, and `small_tree` in a `.wim`. The test `make_samples` in `tests/cabinets.rs` makes them |
| `unix` | `small_tree` in a `.cpio`, `.deb` and `.rpm`, and its `notes.txt` in a `.lzma`. The test `make_samples` in `tests/older.rs` makes them |
| `lzh` | Files packed with every method that is still common, by `make.py` in the same folder |
| `arj` | Samples of [unarj-rs](https://github.com/mkrueger/unarj-rs) 0.2.1 (`tests/data`), which has the MIT licence, Copyright (c) Mike Krüger. They hold a copy of the Apache licence |
| `iso` | Images of `small_tree`, and one with links, compressed as `.xz`. Those with `windows` are from Windows' `tar`, those with `imapi` from the part of Windows that burns discs. The test `make_samples` in `tests/images.rs` makes them |
| `rar` | Samples of [libarchive](https://github.com/libarchive/libarchive) (commit 2d3a8539, `libarchive/test`), made with real versions of RAR. `expected.txt` has the CRC-32, size and name of every file in them, as NanaZip extracts them. A word after an archive's name is its password |

Files that start with `nanazip`, `notes`, `long` or `program` are from [NanaZip](https://github.com/M2Team/NanaZip) 7.0,
those with `windows` from the `tar` that is part of Windows 11, those with `dism` from Windows' `dism`
(`/Capture-Image` with `/Compress:fast` for XPRESS and `/Compress:max` for LZX). `zip/explorer.zip` was made with
Explorer's own "Compressed folder", which can't store empty folders or names in other alphabets.
No program at hand makes the methods from before 1993 (Shrink, Reduce, Implode), so nothing tests them.

To make those in `tar`, `zip` and `7z` again, in this folder:

```
cargo test -p zipit-core --test others -- --ignored
```

`ZIPIT_SAMPLES` can be set to a part of a name, to make only those.

## Licence of the samples in `rar`

Copyright (c) 2003-2018 Tim Kientzle and the other authors of libarchive. All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are permitted
provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions
   and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice, this list of
   conditions and the following disclaimer in the documentation and/or other materials provided
   with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR(S) ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES,
INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE AUTHOR(S) BE LIABLE FOR ANY DIRECT,
INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
