//! What is the same for archives of every type: finding the files, writing under another name
//! until everything is complete and checked, and the report.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::names::another_name;
use crate::originals::{Snapshot, move_away};
use crate::other::parts::{Parts, is_part_of_archive};
use crate::other::unpacked_size;
use crate::scan::{ItemKind, Scan, ScanItem, scan};
use crate::write::split::{Output, UNFINISHED, existing, unfinished};
use crate::write::{self, PackKind, Target, Written};
use crate::{
    Archive, Error, Kind, Mode, Originals, Password, Progress, Result, Skipped, go_on,
    test_archive, winfs,
};

#[derive(Clone, Debug)]
pub struct PackOptions {
    pub mode: Mode,
    pub kind: PackKind,
    /// Only for types that [can have one](PackKind::can_have_password).
    pub password: Option<Password>,
    pub threads: usize,
    pub memory_limit: u64,
    pub overwrite: bool,
    /// The size of each part, if there should be several: `a.7z.001`, `a.7z.002` and so on.
    /// An archive that fits into one becomes an ordinary file.
    pub split: Option<u64>,
    /// Move what was packed to the recycle bin afterwards, if nothing can be lost by that.
    pub recycle: bool,
}

impl PackOptions {
    /// A `.zipit`, on every core, with at most half of the memory, and no overwriting.
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            kind: PackKind::Zipit,
            password: None,
            threads: crate::all_cores(),
            memory_limit: winfs::total_ram() / 2,
            overwrite: false,
            split: None,
            recycle: false,
        }
    }
}

#[derive(Debug)]
pub struct PackReport {
    /// The archive. Not the one that was asked for if that one would have been replaced by
    /// an incomplete one.
    ///
    /// If there are several parts, this is the first one.
    pub path: PathBuf,
    pub parts: usize,
    pub files: u64,
    pub raw_bytes: u64,
    pub packed_bytes: u64,
    pub skipped: Vec<Skipped>,
    pub originals: Originals,
    /// The new archive got another name, because it is too incomplete to replace the old one.
    pub kept_old: bool,
}

/// Packs `inputs` into a new archive at `out`.
///
/// The archive appears under its final name only once it is complete and checked. Files that can't
/// be read are left out and listed in the report. Such an archive replaces no other one,
/// because that may hold the only copy; it gets another name.
pub fn pack(
    inputs: &[PathBuf],
    out: &Path,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<PackReport> {
    pack_with(inputs, out, opts, progress, &write::write)
}

type WriteFn<'a> =
    &'a dyn Fn(Scan, &mut dyn Target, &PackOptions, &dyn Progress) -> Result<Written>;

fn pack_with(
    inputs: &[PathBuf],
    out: &Path,
    opts: &PackOptions,
    progress: &dyn Progress,
    write: WriteFn,
) -> Result<PackReport> {
    if inputs.is_empty() {
        return Err(Error::NothingToPack);
    }
    if opts.password.is_some() && !opts.kind.can_have_password() {
        return Err(Error::NoPasswordPossible);
    }
    let is_split = opts.split.is_some();
    let old = existing(out, is_split);
    let in_the_way = if opts.overwrite { old.iter().find(|old| old.is_dir()) } else { old.first() };
    if let Some(path) = in_the_way {
        return Err(Error::OutputExists(path.clone()));
    }
    let unfinished = existing(&unfinished(out), is_split);
    let scan = scan(inputs, &[&old[..], &unfinished].concat(), progress)?;
    // It would be replaced without being packed. An older archive in one of the folders
    // may be: it is what `overwrite` is for.
    let is_archive =
        |path: &Path| Kind::of(path).is_ok_and(|kind| kind.is_some()) || is_part_of_archive(path);
    // What a crashed run left is worth nothing.
    let is_left = |path: &Path| path.to_string_lossy().contains(UNFINISHED);
    let would_be_lost =
        |path: &&PathBuf| inputs.contains(path) || !(is_archive(path) || is_left(path));
    let is_file = |item: &ScanItem| matches!(item.kind, ItemKind::File { .. });
    if opts.kind.is_single() && !(scan.items.len() == 1 && scan.items.iter().all(is_file)) {
        return Err(Error::SingleFile(opts.kind.ending()));
    }
    if !old.is_empty()
        && let Some(path) = scan.excluded.iter().find(would_be_lost)
    {
        return Err(Error::OutputIsInput(path.clone()));
    }

    let io_error = |source| Error::Io { path: out.to_path_buf(), source };
    let folder = std::path::absolute(out).map_err(io_error)?;
    let folder = folder.parent().unwrap_or(&folder);
    let io_error = |source| io_error(source).or_gone(folder, out);
    let mut file = Output::create(out, opts.split)?;

    let total = scan.total_bytes;
    let packed = opts.recycle.then(|| Snapshot::of(&scan));
    let written = write(scan, &mut file, opts, progress).map_err(|e| match e {
        Error::Io { path, source } => real_problem(source, path).at(out).or_gone(folder, out),
        e => e,
    })?;
    let file = file.into_inner().map_err(|e| real_problem(e.into_error(), out.to_path_buf()))?;
    let finished = file.finish().map_err(io_error)?;
    let packed_bytes = finished.len;
    // Its blocks were checked one by one while packing.
    if opts.kind != PackKind::Zipit || opts.recycle {
        if opts.recycle {
            // The copy in the memory proves nothing about the one on the disk.
            finished.paths().try_for_each(winfs::forget_cached).map_err(io_error)?;
        }
        check(finished.path(), opts, &written, progress).map_err(|e| e.or_gone(folder, out))?;
    }

    let keep_old = written.unreadable && opts.overwrite && !existing(out, is_split).is_empty();
    let path = if keep_old { another_name(out) } else { out.to_path_buf() };
    let parts = finished.rename_to(&path, opts.overwrite).map_err(|e| e.or_gone(folder, out))?;
    let path = parts.first().cloned().unwrap_or(path);
    progress.update(total, total, packed_bytes);
    let Written { files, raw_bytes, skipped, .. } = written;
    let originals = match (packed, skipped.first()) {
        (None, _) => Originals::Kept,
        (Some(_), Some(skipped)) => {
            let name = skipped.path.file_name().unwrap_or(skipped.path.as_os_str());
            let reason = format!("{} couldn't be packed", name.to_string_lossy());
            Originals::KeptBecause(reason)
        }
        (Some(packed), None) => {
            move_away(inputs, packed, &parts, progress, &winfs::recycle_bin_room)
        }
    };
    Ok(PackReport {
        path,
        parts: parts.len(),
        files,
        raw_bytes,
        packed_bytes,
        skipped,
        originals,
        kept_old: keep_old,
    })
}

/// The output reports its own problems as I/O errors.
fn real_problem(source: io::Error, path: PathBuf) -> Error {
    source.downcast::<Error>().unwrap_or_else(|source| Error::Io { path, source })
}

/// Reads the unfinished archive like any other, and fails unless everything is in it.
fn check(
    path: &Path,
    opts: &PackOptions,
    written: &Written,
    progress: &dyn Progress,
) -> Result<()> {
    struct Checking<'a>(&'a dyn Progress);
    impl Progress for Checking<'_> {
        fn update(&self, done: u64, total: u64, _packed: u64) {
            self.0.checking(done, total);
        }

        fn cancelled(&self) -> bool {
            self.0.cancelled()
        }
    }
    let progress = &Checking(progress);
    let incomplete = || Error::damaged("the new archive doesn't hold everything");
    if opts.kind.is_single() {
        let size = unpacked_size(path, progress)?;
        return if size == written.raw_bytes { Ok(()) } else { Err(incomplete()) };
    }
    let archive = Archive::open_with(path, opts.password.as_ref(), progress)?;
    let files = archive.entries().iter().filter(|entry| entry.file_size().is_some()).count();
    let found = (archive.entries().len() as u64, files as u64, archive.total_size());
    if found != (written.entries, written.files, written.raw_bytes) {
        return Err(incomplete());
    }
    if let Some(hash) = written.hash {
        return if hash_of(path, progress)? == hash { Ok(()) } else { Err(incomplete()) };
    }
    if !matches!(opts.kind, PackKind::Zipit | PackKind::Zip | PackKind::SevenZip) {
        return Ok(()); // A compressed tar has to be read completely to open it.
    }
    match test_archive(&archive, progress)?.first() {
        Some(Skipped { path, reason }) => {
            Err(Error::damaged(format!("{} in the new archive: {reason}", path.display())))
        }
        None => Ok(()),
    }
}

fn hash_of(path: &Path, progress: &dyn Progress) -> Result<blake3::Hash> {
    let io_error = |source| Error::Io { path: path.to_path_buf(), source };
    let mut file = Parts::open(path)?;
    let total = file.len();
    let (mut hash, mut done, mut buffer) = (blake3::Hasher::new(), 0, vec![0; 1 << 20]);
    loop {
        go_on(progress)?;
        let n = file.read(&mut buffer).map_err(io_error)?;
        if n == 0 {
            return Ok(hash.finalize());
        }
        hash.update(&buffer[..n]);
        done += n as u64;
        progress.update(done, total, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_full_drive_leaves_no_parts() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::write(&src, "1").unwrap();
        let opts = PackOptions { split: Some(1000), ..PackOptions::new(Mode::Fast) };
        let out = dir.path().join("a.zipit");
        let seen = std::cell::Cell::new(0);
        let result = pack_with(&[src], &out, &opts, &(), &|_, file, _, _| {
            file.write_all(&[1; 2500])?;
            file.flush()?;
            seen.set(fs::read_dir(dir.path()).unwrap().count());
            Err(io::Error::from_raw_os_error(112).into())
        });
        assert!(matches!(result, Err(Error::Io { path, .. }) if path == out));
        assert_eq!(seen.get(), 4, "three parts were begun");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// Not even a `.zipit` whose blocks were all right in the memory.
    #[test]
    fn originals_stay_if_the_archive_is_damaged_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
        fs::create_dir(&src).unwrap();
        fs::write(src.join("noise"), zipit_testkit::noise("disk", 100_000)).unwrap();
        let opts = PackOptions { recycle: true, ..PackOptions::new(Mode::Fast) };
        let result =
            pack_with(std::slice::from_ref(&src), &out, &opts, &(), &|scan, file, o, p| {
                let written = write::write(scan, file, o, p)?;
                file.seek(io::SeekFrom::Start(50_000))?;
                file.write_all(b"damaged")?;
                Ok(written)
            });
        assert!(matches!(result, Err(Error::Damaged(_))), "{result:?}");
        assert!(src.join("noise").exists() && !out.exists());
    }

    /// Whatever a library does wrong must be noticed before anybody relies on the archive.
    #[test]
    fn a_damaged_archive_is_never_finished() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"));
        let sample = sample.join("tests/fixtures/zip/nanazip-deflate.zip");
        let good = fs::read(&sample).unwrap();
        let archive = Archive::open(&sample).unwrap();
        let files = archive.entries().iter().filter(|e| e.file_size().is_some()).count() as u64;
        let (entries, raw_bytes) = (archive.entries().len() as u64, archive.total_size());
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("src"), dir.path().join("a.zip"));
        fs::write(&src, "1").unwrap();
        let pack_these = |bytes: &[u8], entries| {
            let opts = PackOptions { kind: PackKind::Zip, ..PackOptions::new(Mode::Fast) };
            let written = Written { entries, files, raw_bytes, ..Default::default() };
            let written = std::cell::Cell::new(Some(written));
            pack_with(std::slice::from_ref(&src), &out, &opts, &(), &|_, file, _, _| {
                file.write_all(bytes)?;
                Ok(written.take().unwrap())
            })
        };
        let mut wrong = good.clone();
        wrong[good.len() / 2] ^= 1;
        for (bytes, entries) in [(&wrong, entries), (&good, entries + 1)] {
            let result = pack_these(bytes, entries);
            assert!(matches!(result, Err(Error::Damaged(_))), "{result:?}");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
        assert_eq!(pack_these(&good, entries).unwrap().files, files);
        assert!(fs::read(&out).unwrap() == good);
    }
}
