//! What is the same for archives of every type: finding the files, writing under another name
//! until everything is complete and checked, and the report.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::names::another_name;
use crate::other::unpacked_size;
use crate::scan::{ItemKind, Scan, ScanItem, scan};
use crate::write::{self, PackKind, Target, Written};
use crate::{
    Archive, Error, Kind, Mode, Password, Progress, Result, Skipped, go_on, test_archive, winfs,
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
        }
    }
}

#[derive(Debug)]
pub struct PackReport {
    /// The archive. Not the one that was asked for if that one would have been replaced by
    /// an incomplete one.
    pub path: PathBuf,
    pub files: u64,
    pub raw_bytes: u64,
    pub packed_bytes: u64,
    pub skipped: Vec<Skipped>,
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
    if out.is_dir() || (out.exists() && !opts.overwrite) {
        return Err(Error::OutputExists(out.to_path_buf()));
    }
    let part_path = part_path(out);
    let scan = scan(inputs, &[out.to_path_buf(), part_path.clone()], progress)?;
    // It would be replaced without being packed. An older archive in one of the folders
    // may be: it is what `overwrite` is for.
    let is_archive = |path: &PathBuf| Kind::of(path).is_ok_and(|kind| kind.is_some());
    let is_file = |item: &ScanItem| matches!(item.kind, ItemKind::File { .. });
    if opts.kind.is_single() && !(scan.items.len() == 1 && scan.items.iter().all(is_file)) {
        return Err(Error::SingleFile(opts.kind.ending()));
    }
    if out.exists() && scan.excluded.iter().any(|path| inputs.contains(path) || !is_archive(path)) {
        return Err(Error::OutputIsInput(out.to_path_buf()));
    }

    let io_error = |source| Error::Io { path: out.to_path_buf(), source };
    let (part, file) = PartFile::create(part_path.clone()).map_err(io_error)?;
    let folder = std::path::absolute(out).map_err(io_error)?;
    let folder = folder.parent().unwrap_or(&folder);
    let io_error = |source| io_error(source).or_gone(folder, out);
    let mut file = BufWriter::with_capacity(1 << 20, file);

    let total = scan.total_bytes;
    let written =
        write(scan, &mut file, opts, progress).map_err(|e| e.at(out).or_gone(folder, out))?;
    let file = file.into_inner().map_err(|e| io_error(e.into_error()))?;
    file.sync_all().map_err(io_error)?;
    let packed_bytes = file.metadata().map_err(io_error)?.len();
    drop(file);
    // Its blocks were checked one by one while packing.
    if opts.kind != PackKind::Zipit {
        check(&part_path, opts, &written, progress).map_err(|e| e.or_gone(folder, out))?;
    }

    let keep_old = written.unreadable && opts.overwrite && out.exists();
    let path = if keep_old { another_name(out) } else { out.to_path_buf() };
    part.rename_to(&path, opts.overwrite).map_err(|e| e.or_gone(folder, out))?;
    progress.update(total, total, packed_bytes);
    let Written { files, raw_bytes, skipped, .. } = written;
    Ok(PackReport { path, files, raw_bytes, packed_bytes, skipped })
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
    if !matches!(opts.kind, PackKind::Zip | PackKind::SevenZip) {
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
    let mut file = File::open(path).map_err(io_error)?;
    let total = file.metadata().map_err(io_error)?.len();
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

impl Target for BufWriter<File> {
    fn cut(&mut self, len: u64) -> io::Result<()> {
        self.seek(SeekFrom::Start(len))?;
        self.get_ref().set_len(len)
    }
}

fn part_path(out: &Path) -> PathBuf {
    let mut name = OsString::from(out);
    name.push(".zipit-part");
    name.into()
}

/// The unfinished archive. Dropping it deletes the file.
struct PartFile(Option<PathBuf>);

impl PartFile {
    /// Replaces what a crashed run may have left, but not a file another zipit is writing.
    fn create(path: PathBuf) -> io::Result<(Self, File)> {
        use std::os::windows::fs::OpenOptionsExt;
        let file =
            File::options().write(true).create(true).truncate(true).share_mode(0).open(&path)?;
        Ok((Self(Some(path)), file))
    }

    /// Gives the finished archive its name. If that fails, it is kept as it is, because
    /// making it may have taken hours.
    fn rename_to(mut self, out: &Path, overwrite: bool) -> Result<()> {
        let Some(part) = self.0.take() else { return Ok(()) };
        let rename = || {
            if overwrite && out.exists() {
                winfs::replace(&part, out)
            } else {
                winfs::rename_new(&part, out)
            }
        };
        winfs::patiently(Duration::from_secs(5), rename).map_err(|e| {
            let problem = format!(
                "the archive is complete, but could not be renamed to {}: {e}",
                out.display()
            );
            Error::Io { path: part, source: io::Error::new(e.kind(), problem) }
        })
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            // Nothing more can be done if this fails; the name shows it is unfinished.
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
