# Sample archives

| Folder or file | What it is |
|---|---|
| `v1-*.zipit`, `v1-tree` | zipit's own format, version 1. They must open forever. Never make them again |
| `tar`, `zip`, `7z` | `small_tree` from `zipit-testkit`, packed by other programs. The test `make_samples` in `tests/others.rs` has the program and command for each |

Files that start with `nanazip` or `notes` are from [NanaZip](https://github.com/M2Team/NanaZip) 7.0,
those with `windows` from the `tar` that is part of Windows 11.

To make them again, in this folder:

```
cargo test -p zipit-core --test others -- --ignored
```
