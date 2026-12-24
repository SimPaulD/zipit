//! What is the same for archives of every type: finding the files, writing under another name
//! until everything is complete and checked, and the report.

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::names::another_name_if;
use crate::originals::{Snapshot, move_away};
use crate::other::parts::{Parts, is_part_of_archive};
use crate::other::unpacked_size;
use crate::program::read_program;
use crate::scan::{ItemKind, Scan, ScanItem, scan};
use crate::write::split::{Finished, Output, UNFINISHED, existing, is_taken, left, no_parts};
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
    /// Put this program in front of the archive, which has to be a `.zipit`. The new file
    /// has to end in `.exe`. If it would be too large for Windows, or if it is split, the
    /// archive stays beside the program.
    pub exe: Option<PathBuf>,
}

/// Windows starts no larger programs.
const LARGEST_EXE: u64 = u32::MAX as u64;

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
            exe: None,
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
    /// The archive, or its first part, if `path` is a program that needs it.
    pub beside: Option<PathBuf>,
    pub parts: usize,
    pub files: u64,
    /// How many of them were put in now. All, unless an archive was changed.
    pub added: u64,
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
    pack_up_to(LARGEST_EXE, inputs, out, opts, progress, write)
}

fn pack_up_to(
    largest_exe: u64,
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
    let is_exe = out.extension().is_some_and(|ending| ending.eq_ignore_ascii_case("exe"));
    if opts.exe.is_some() && !(is_exe && opts.kind == PackKind::Zipit) {
        return Err(Error::CantCreate("exe".to_owned()));
    }
    // The archive's own name while it isn't in the program yet, or if it stays outside.
    let archive_name =
        if opts.exe.is_some() { out.with_extension("zipit") } else { out.to_path_buf() };
    let free = |old: &[PathBuf]| match old {
        _ if let Some(folder) = old.iter().find(|old| old.is_dir()) => {
            Err(Error::OutputExists(folder.clone()))
        }
        [] => Ok(()),
        _ if opts.overwrite => Ok(()),
        [path] => Err(Error::OutputExists(path.clone())),
        _ => Err(Error::WouldOverwrite(old.to_vec())),
    };
    let mut old = existing(out, is_split);
    if is_split {
        if opts.exe.is_some() {
            old.extend(existing(&archive_name, true));
        }
        if let Some(path) = no_parts(&archive_name).into_iter().next() {
            return Err(Error::NoPart(path));
        }
    }
    let may_be_beside = opts.exe.is_some() && !is_split;
    if !may_be_beside {
        free(&old)?;
    }
    let mut unfinished_files = left(out);
    if opts.exe.is_some() {
        unfinished_files.extend(left(&archive_name));
    }
    let scan = scan(inputs, &[&old[..], &unfinished_files].concat(), progress)?;
    // Almost never smaller than that if it comes close.
    let mut asked = old.clone();
    if may_be_beside && scan.total_bytes >= largest_exe - largest_exe / 64 {
        asked.extend(existing(&archive_name, false));
    }
    if may_be_beside {
        free(&asked)?;
    }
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
    let starter = opts.exe.as_deref().map(read_program).transpose()?;
    let file = Output::create(&archive_name, opts.split)?;

    let total = scan.total_bytes;
    let packed = opts.recycle.then(|| Snapshot::of(&scan));
    let (mut finished, written) = filled(file, out, |file| write(scan, file, opts, progress))?;
    let mut program = None;
    if let Some(starter) = starter {
        let fits = !is_split && starter.len() as u64 + finished.len <= largest_exe;
        let archive = fits.then(|| finished.path().to_path_buf());
        let exe = write_program(&starter, out, archive.as_deref(), progress);
        let exe = exe.map_err(|e| e.or_gone(folder, out))?;
        if fits {
            finished = exe;
        } else {
            program = Some(exe);
        }
    }
    let packed_bytes = finished.len + program.as_ref().map_or(0, |program| program.len);
    // Its blocks were checked one by one while packing, but not since they were copied.
    if opts.kind != PackKind::Zipit || opts.recycle || opts.exe.is_some() {
        if opts.recycle {
            // The copy in the memory proves nothing about the one on the disk.
            finished.paths().try_for_each(winfs::forget_cached).map_err(io_error)?;
        }
        check(finished.path(), opts, &written, progress).map_err(|e| e.or_gone(folder, out))?;
    }

    let is_beside = program.is_some();
    // The program finds its archive by the name.
    let archive_of =
        |path: &Path| if is_beside { path.with_extension("zipit") } else { path.to_path_buf() };
    let is_free = |path: &Path| !is_taken(path) && !is_taken(&archive_of(path));
    let archives = existing(&archive_of(out), is_split);
    let is_old = !existing(out, is_split).is_empty() || !archives.is_empty();
    let keep_old = written.unreadable && opts.overwrite && is_old;
    // The archive was expected to fit into the program, so nobody was asked about these.
    let is_surprise = is_beside && archives.iter().any(|path| !asked.contains(path));
    let path =
        if keep_old || is_surprise { another_name_if(out, is_free) } else { out.to_path_buf() };
    let rename = |finished: Finished, to: &Path| {
        finished.rename_to(to, opts.overwrite).map_err(|e| e.or_gone(folder, out))
    };
    let mut files = rename(finished, &archive_of(&path))?;
    let parts = files.len();
    let beside = if is_beside { files.first().cloned() } else { None };
    if let Some(program) = program {
        files.splice(0..0, rename(program, &path)?);
    }
    let path = files.first().cloned().unwrap_or(path);
    progress.update(total, total, packed_bytes);
    let Written { files: packed_files, raw_bytes, skipped, .. } = written;
    let originals = match (packed, skipped.first()) {
        (None, _) => Originals::Kept,
        (Some(_), Some(skipped)) => {
            let name = skipped.path.file_name().unwrap_or(skipped.path.as_os_str());
            let reason = format!("{} couldn't be packed", name.to_string_lossy());
            Originals::KeptBecause(reason)
        }
        (Some(packed), None) => {
            move_away(inputs, packed, &files, progress, &winfs::recycle_bin_room, &winfs::recycle)
        }
    };
    Ok(PackReport {
        path,
        beside,
        parts,
        files: packed_files,
        added: packed_files,
        raw_bytes,
        packed_bytes,
        skipped,
        originals,
        kept_old: keep_old,
    })
}

/// Lets `write` fill the unfinished archive that will be `out`, and makes sure that everything
/// is on the disk.
pub(crate) fn filled(
    mut file: BufWriter<Output>,
    out: &Path,
    write: impl FnOnce(&mut dyn Target) -> Result<Written>,
) -> Result<(Finished, Written)> {
    let full = std::path::absolute(out).unwrap_or_else(|_| out.to_path_buf());
    let folder = full.parent().unwrap_or(&full);
    let written = write(&mut file).map_err(|e| match e {
        Error::Io { path, source } => real_problem(source, path).at(out).or_gone(folder, out),
        e => e,
    })?;
    let file = file.into_inner().map_err(|e| real_problem(e.into_error(), out.to_path_buf()))?;
    let finished = file.finish().map_err(|source| Error::Io { path: out.to_path_buf(), source });
    Ok((finished.map_err(|e| e.or_gone(folder, out))?, written))
}

/// Creates the program `out`, with this archive in it if there is one.
fn write_program(
    program: &[u8],
    out: &Path,
    archive: Option<&Path>,
    progress: &dyn Progress,
) -> Result<Finished> {
    let out_error = |source| Error::Io { path: out.to_path_buf(), source };
    let mut file = Output::create(out, None)?;
    file.write_all(program).map_err(out_error)?;
    if let Some(path) = archive {
        let archive_error = |source| Error::Io { path: path.to_path_buf(), source };
        let mut archive = File::open(path).map_err(archive_error)?;
        let mut buffer = vec![0; 1 << 20];
        loop {
            go_on(progress)?;
            let n = archive.read(&mut buffer).map_err(archive_error)?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n]).map_err(out_error)?;
        }
    }
    let file = file.into_inner().map_err(|e| real_problem(e.into_error(), out.to_path_buf()))?;
    file.finish().map_err(out_error)
}

/// The output reports its own problems as I/O errors.
fn real_problem(source: io::Error, path: PathBuf) -> Error {
    source.downcast::<Error>().unwrap_or_else(|source| Error::Io { path, source })
}

/// Reads the unfinished archive like any other, and fails unless everything is in it.
pub(crate) fn check(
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
    let damaged = |Skipped { path, reason }: &Skipped| {
        Error::damaged(format!("{} in the new archive: {reason}", path.display()))
    };
    // A compressed tar is read completely to open it, and what is damaged is noted here.
    if let Some(problem) = archive.left_out().first() {
        return Err(damaged(problem));
    }
    let files = archive.entries().iter().filter(|entry| entry.file_size().is_some()).count();
    let found = (archive.entries().len() as u64, files as u64, archive.total_size());
    if found != (written.entries, written.files, written.raw_bytes) {
        return Err(incomplete());
    }
    if let Some(hash) = written.hash {
        return if hash_of(path, progress)? == hash { Ok(()) } else { Err(incomplete()) };
    }
    if !matches!(opts.kind, PackKind::Zipit | PackKind::Zip | PackKind::SevenZip) {
        return Ok(());
    }
    test_archive(&archive, progress)?.first().map_or(Ok(()), |problem| Err(damaged(problem)))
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

    #[test]
    fn a_program_that_would_be_too_large_only_starts_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("src"), dir.path().join("a.exe"));
        fs::write(&src, zipit_testkit::noise("large", 100_000)).unwrap();
        let exe = std::env::current_exe().unwrap();
        let program = fs::metadata(&exe).unwrap().len();
        let opts = PackOptions { exe: Some(exe), ..PackOptions::new(Mode::Fast) };
        let pack = |largest, opts: &PackOptions| {
            pack_up_to(largest, std::slice::from_ref(&src), &out, opts, &(), &write::write)
        };
        let whole = pack(LARGEST_EXE, &opts).unwrap().packed_bytes;
        fs::remove_file(&out).unwrap();
        assert_eq!(pack(whole, &opts).unwrap().beside, None);
        fs::remove_file(&out).unwrap();
        let archive = dir.path().join("a.zipit");
        let report = pack(whole - 1, &opts).unwrap();
        assert_eq!((report.path, report.beside.as_ref()), (out.clone(), Some(&archive)));
        assert_eq!((report.parts, report.packed_bytes), (1, whole));
        assert_eq!(fs::metadata(&out).unwrap().len(), program);
        assert_eq!(fs::metadata(&archive).unwrap().len(), whole - program);
        assert!(Archive::open(&archive).is_ok());
        // If that comes as a surprise, nobody was asked about an older archive.
        fs::remove_file(&out).unwrap();
        fs::write(&archive, "mine").unwrap();
        for overwrite in [false, true] {
            let report = pack(105_000, &PackOptions { overwrite, ..opts.clone() }).unwrap();
            assert_eq!(report.path, dir.path().join("a (2).exe"));
            assert_eq!(fs::read(&archive).unwrap(), b"mine");
            fs::remove_file(report.path).unwrap();
            fs::remove_file(report.beside.unwrap()).unwrap();
        }
        // The question is about both.
        fs::write(&out, "mine too").unwrap();
        let result = pack(100_000, &opts);
        let both = [out.clone(), archive.clone()];
        assert!(matches!(&result, Err(Error::WouldOverwrite(files)) if *files == both));
        // An older archive with this name is only replaced if the user wants that.
        fs::remove_file(&out).unwrap();
        fs::write(&archive, "mine").unwrap();
        let result = pack(100_000, &opts);
        assert!(matches!(&result, Err(Error::OutputExists(path)) if *path == archive));
        assert_eq!(fs::read(&archive).unwrap(), b"mine");
        pack(100_000, &PackOptions { overwrite: true, ..opts }).unwrap();
        assert!(Archive::open(&archive).is_ok() && out.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    /// The last file and the very end: nothing after them would look wrong.
    #[test]
    fn no_type_is_finished_with_damage_on_the_disk() {
        let endings = [
            "zipit", "zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst", "gz", "bz2",
            "xz", "zst",
        ];
        for (ending, from_end) in endings.iter().flat_map(|e| [(e, 6), (e, 60_000)]) {
            let dir = tempfile::tempdir().unwrap();
            let (src, out) = (dir.path().join("src.bin"), dir.path().join(format!("a.{ending}")));
            // Shrinks a little, so that it is compressed.
            let mut data = zipit_testkit::noise("damage", 200_000);
            data.iter_mut().for_each(|byte| *byte &= 0x7f);
            fs::write(&src, data).unwrap();
            let kind = PackKind::from_name(&out).unwrap();
            // A .zipit is only read back for this.
            let recycle = kind == PackKind::Zipit;
            let opts = PackOptions { kind, recycle, ..PackOptions::new(Mode::Fast) };
            let result =
                pack_with(std::slice::from_ref(&src), &out, &opts, &(), &|scan, file, o, p| {
                    let written = write::write(scan, file, o, p)?;
                    file.seek(io::SeekFrom::End(-from_end))?;
                    file.write_all(b"\xd5\x3b\x91")?;
                    Ok(written)
                });
            assert!(result.is_err(), "{ending}, {from_end} from the end");
            assert!(src.exists() && !out.exists(), "{ending}");
        }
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
