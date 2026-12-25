//! Extracting an archive that is freed on the way. Needs `7z` (NanaZip or 7-Zip).

mod common;

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use rayon::prelude::*;
use zipit_core::drain::testing::{steps_done, steps_of};
use zipit_core::drain::{After, Settings, drain_with};
use zipit_core::{
    Archive, CantDrain, Changes, Drained, Error, ExtractOptions, Mode, PackKind, PackOptions,
    Progress, Result, change, extract, pack, plan_drain, test_archive, winfs,
};
use zipit_testkit::{clear_readonly, compare_trees, noise, write_small_tree};

fn options() -> PackOptions {
    PackOptions { threads: 4, memory_limit: 1 << 30, ..PackOptions::new(Mode::Fast) }
}

/// Packs a folder with `small_tree`, some larger files and equal ones as this type.
fn sample(dir: &Path, name: &str, key: Option<&str>, split: Option<u64>) -> PathBuf {
    let tree = dir.join("tree");
    if !tree.exists() {
        write_small_tree(&tree);
        fs::create_dir(tree.join("more")).unwrap();
        for n in 0..12 {
            fs::write(tree.join(format!("more/{n}.bin")), noise(&format!("{n}"), 700_000)).unwrap();
        }
        let same = [noise("same", 900_000), noise("3", 700_000)].concat();
        fs::write(tree.join("more/a.bin"), &same).unwrap();
        fs::write(tree.join("more/z.bin"), &same).unwrap();
    }
    let out = dir.join(name);
    let kind = PackKind::from_name(&out).unwrap();
    let opts = PackOptions { kind, password: key.map(password), split, ..options() };
    pack(&[tree], &out, &opts, &()).unwrap().path
}

fn open(path: &Path, key: Option<&str>) -> Archive {
    Archive::open_with(path, key.map(password).as_ref(), &()).unwrap()
}

const PART: u64 = 3_000_000;

#[test]
fn every_type_lists_its_steps() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("a.zipit", None, None),
        ("b.zipit", Some("pass"), None),
        ("c.zipit", None, Some(PART)),
        ("a.zip", None, None),
        ("b.zip", Some("pass"), None),
        ("c.zip", None, Some(PART)),
        ("a.7z", None, None),
        ("b.7z", Some("pass"), None),
        ("a.tar", None, None),
    ];
    for (name, key, split) in cases {
        let path = sample(dir.path(), name, key, split);
        let archive = open(&path, key);
        let steps = steps_of(&archive).unwrap().unwrap();
        assert!(steps.len() > 1, "{name}");
        if !name.ends_with("zipit") {
            let files: BTreeSet<_> = steps.iter().flat_map(|(files, ..)| files.clone()).collect();
            let all = archive.entries().iter().enumerate();
            let all = all.filter(|(_, entry)| entry.file_size().is_some_and(|size| size > 0));
            assert!(all.into_iter().all(|(i, _)| files.contains(&i)), "{name}");
        }
        // Everything that can be freed is gone, and the list can still be read.
        let parts: Vec<_> = if split.is_some() {
            let numbered = |n| path.with_extension(format!("{n:03}"));
            (1..).map(numbered).take_while(|part| part.exists()).collect()
        } else {
            vec![path.clone()]
        };
        let mut bytes = parts.iter().flat_map(|part| fs::read(part).unwrap()).collect::<Vec<_>>();
        let (len, mut freed) = (bytes.len() as u64, 0);
        for range in steps.iter().flat_map(|(_, _, frees)| frees.clone()) {
            assert!(range.start < range.end && range.end <= len, "{name}: {range:?} of {len}");
            freed += range.end - range.start;
            bytes[range.start as usize..range.end as usize].fill(0);
        }
        assert!(freed > len * 9 / 10, "{name}: {freed} of {len}");
        let copy = dir.path().join("copy").join(name);
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::write(&copy, &bytes).unwrap();
        // The password of a .zip can only be checked with a file that is still there.
        let key = key.filter(|_| !name.ends_with("zip"));
        assert_eq!(open(&copy, key).entries(), archive.entries(), "{name}");
        let plan = plan_drain(&archive, &dir.path().join("new"), false).unwrap();
        // All in one round.
        let (size, spare) = (archive.total_size(), plan.needed - (256 << 20));
        assert!(spare >= size && spare < size + 300_000, "{name}: {spare} for {size}");
        assert!(plan.free > 1 << 30);
    }
}

#[test]
fn links_in_a_zip_can_still_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.zip");
    let script = "import sys, zipfile
z = zipfile.ZipFile(sys.argv[1], 'w')
z.writestr('a.bin', b'x' * 200000)
link = zipfile.ZipInfo('link'); link.create_system = 3; link.external_attr = 0o120777 << 16
z.writestr(link, 'a.bin')
z.writestr('b.bin', b'y' * 200000)
z.close()";
    let (ok, text) = run("python", &["-I", "-c", script], &[&path]);
    assert!(ok, "{text}");
    let archive = open(&path, None);
    let mut bytes = fs::read(&path).unwrap();
    for range in steps_of(&archive).unwrap().unwrap().into_iter().flat_map(|step| step.2) {
        bytes[range.start as usize..range.end as usize].fill(0);
    }
    fs::write(&path, bytes).unwrap();
    assert_eq!(open(&path, None).entries(), archive.entries());
}

fn why_not(path: &Path) -> CantDrain {
    match plan_drain(&open(path, None), &path.with_file_name("new"), false) {
        Err(Error::CantDrain(why)) => why,
        other => panic!("{}: {other:?}", path.display()),
    }
}

#[test]
fn types_that_cant() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.tar.gz", "a.tar.xz", "a.tar.zst", "a.tar.bz2"] {
        assert_eq!(why_not(&sample(dir.path(), name, None, None)), CantDrain::Stream, "{name}");
    }
    let single = dir.path().join("b.txt.gz");
    fs::write(&single, gz(b"hello")).unwrap();
    assert_eq!(why_not(&single), CantDrain::Stream);
    for name in ["rar/rar.rar", "cab/mszip.cab", "wim/nanazip.wim"] {
        let from = Path::new("tests/fixtures").join(name);
        assert_eq!(why_not(&from), CantDrain::Kind, "{name}");
    }

    let zip = sample(dir.path(), "a.zip", None, None);
    plan_drain(&open(&zip, None), &dir.path().join("new"), false).unwrap();
    let mut permissions = fs::metadata(&zip).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&zip, permissions.clone()).unwrap();
    assert_eq!(why_not(&zip), CantDrain::ReadOnly);
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&zip, permissions).unwrap();
    let second = dir.path().join("second.zip");
    fs::hard_link(&zip, &second).unwrap();
    assert_eq!(why_not(&zip), CantDrain::OtherNames);
    fs::remove_file(second).unwrap();

    let mut tar = Tar::default();
    tar.file("a.txt", b"hello").file("CON", b"not on Windows");
    let path = dir.path().join("name.tar");
    fs::write(&path, tar.end()).unwrap();
    assert!(matches!(why_not(&path), CantDrain::LeftOut(item) if item.path == Path::new("CON")));
    let mut tar = Tar::default();
    tar.file("a.txt", b"hello").add("pipe", b'6', "", b"");
    fs::write(&path, tar.end()).unwrap();
    assert!(matches!(why_not(&path), CantDrain::LeftOut(item) if item.path == Path::new("pipe")));
}

const MIB: u64 = 1 << 20;

/// Small rounds, and no need for much space.
fn settings() -> Settings<'static> {
    Settings { round: 4 * MIB, reserve: MIB, ..Default::default() }
}

fn stop_at(round: usize, after: After) -> Settings<'static> {
    Settings { stop_at: Some((round, after)), ..settings() }
}

/// An archive that is extracted again and again.
struct Case {
    dir: tempfile::TempDir,
    archive: PathBuf,
    key: Option<&'static str>,
    /// What a normal extraction gives.
    expected: PathBuf,
    round: u64,
}

impl Case {
    /// A small tree with a large file, some equal ones, and flags.
    fn new(name: &str, key: Option<&'static str>, split: Option<u64>, large: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        write_small_tree(&tree);
        fs::write(tree.join("large.bin"), noise("large", large)).unwrap();
        for n in 0..6 {
            fs::write(tree.join(format!("folder/{n}.bin")), noise(&format!("{n}"), 300_000))
                .unwrap();
        }
        fs::copy(tree.join("folder/1.bin"), tree.join("folder/same as 1.bin")).unwrap();
        for name in ["folder/2.bin", "folder/noise.bin", "empty"] {
            let mut permissions = fs::metadata(tree.join(name)).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(tree.join(name), permissions).unwrap();
        }
        let archive = dir.path().join(name);
        let kind = PackKind::from_name(&archive).unwrap();
        let opts = PackOptions { kind, password: key.map(password), split, ..options() };
        let archive = pack(std::slice::from_ref(&tree), &archive, &opts, &()).unwrap().path;
        clear_readonly(&tree);
        Self::of(dir, archive, key)
    }

    fn of(dir: tempfile::TempDir, archive: PathBuf, key: Option<&'static str>) -> Self {
        fs::write(mark_of(&archive), MARK).unwrap();
        let expected = dir.path().join("expected");
        let opened = open(&archive, key);
        extract(&opened, &expected, &ExtractOptions::default(), &()).unwrap();
        Self { dir, archive, key, expected, round: 4 * MIB }
    }

    /// With `7z`, which makes several blocks if it is told to.
    fn with_7z(name: &str, key: Option<&'static str>, args: &[&str]) -> Self {
        let mut case = Self::new("first.zipit", None, None, SMALL);
        let archive = case.dir.path().join(name);
        let key_arg = key.map(|key| format!("-p{key}"));
        let args = ["a", "-mx=1"].iter().chain(args).copied().chain(key_arg.as_deref());
        let args: Vec<_> = args.collect();
        let (ok, text) = run("7z", &args, &[&archive, &case.dir.path().join("tree\\*")]);
        assert!(ok, "{text}");
        fs::write(mark_of(&archive), MARK).unwrap();
        clear_readonly(&case.expected);
        fs::remove_dir_all(&case.expected).unwrap();
        extract(&open(&archive, key), &case.expected, &ExtractOptions::default(), &()).unwrap();
        (case.archive, case.key) = (archive, key);
        case.small_rounds()
    }

    fn small_rounds(mut self) -> Self {
        self.round = MIB;
        self
    }

    /// A folder with a copy of the archive.
    fn copy(&self) -> Copy<'_> {
        let dir = tempfile::tempdir_in(self.dir.path()).unwrap();
        for part in self.parts() {
            // Takes the web mark along.
            fs::copy(&part, dir.path().join(part.file_name().unwrap())).unwrap();
        }
        let archive = dir.path().join(self.archive.file_name().unwrap());
        Copy { case: self, archive, dest: dir.path().join("new"), dir }
    }

    fn parts(&self) -> Vec<PathBuf> {
        if self.archive.extension().unwrap() != "001" {
            return vec![self.archive.clone()];
        }
        let numbered = |n| self.archive.with_extension(format!("{n:03}"));
        (1..).map(numbered).take_while(|part| part.exists()).collect()
    }
}

struct Copy<'a> {
    case: &'a Case,
    archive: PathBuf,
    dest: PathBuf,
    dir: tempfile::TempDir,
}

const MARK: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

fn mark_of(path: &Path) -> PathBuf {
    format!("{}:Zone.Identifier", path.display()).into()
}

impl Copy<'_> {
    fn open(&self) -> Archive {
        open(&self.archive, self.case.key)
    }

    fn drain(&self, settings: &Settings) -> Result<Drained> {
        self.drain_and(&Settings { round: self.case.round, ..*settings }, &())
    }

    fn drain_and(&self, settings: &Settings, progress: &dyn Progress) -> Result<Drained> {
        drain_with(&self.open(), &self.dest, false, progress, settings)
    }

    fn is_untouched(&self) {
        let same = |part: PathBuf| {
            let copy = self.dir.path().join(part.file_name().unwrap());
            fs::read(part).unwrap() == fs::read(copy).unwrap()
        };
        assert!(self.case.parts().into_iter().all(same));
        assert_eq!(listing(self.dir.path()).len(), self.case.parts().len());
        assert!(self.open().rest().is_none());
        let sparse = fs::metadata(&self.archive).unwrap().file_attributes() & SPARSE;
        assert_eq!(sparse, 0);
    }

    fn is_done(&self) {
        assert_eq!(listing(self.dir.path()), ["new"]);
        assert_eq!(compare_trees(&self.case.expected, &self.dest), Ok(()));
        for item in walkdir::WalkDir::new(&self.dest) {
            let item = item.unwrap();
            let path = item.path();
            if item.file_type().is_file() {
                assert_eq!(fs::metadata(path).unwrap().file_attributes() & SPARSE, 0, "{path:?}");
                assert_eq!(fs::read_to_string(mark_of(path)).unwrap(), MARK, "{path:?}");
            }
        }
        clear_readonly(&self.dest);
    }
}

const SPARSE: u32 = 0x200;

impl Drop for Case {
    fn drop(&mut self) {
        clear_readonly(self.dir.path());
    }
}

fn zipit() -> Case {
    Case::new("a.zipit", None, None, 14 * MIB as usize)
}

#[test]
fn everything_is_there_and_the_archive_is_gone() {
    let case = zipit();
    let copy = case.copy();
    let drained = copy.drain(&settings()).unwrap();
    assert_eq!(drained.dest, copy.dest);
    let archive = open(&case.archive, None);
    assert_eq!((drained.report.files, drained.report.bytes), (13, archive.total_size()));
    assert!(drained.report.skipped.is_empty());
    copy.is_done();
    // With the usual settings, too.
    let copy = case.copy();
    zipit_core::drain(&copy.open(), &copy.dest, false, &()).unwrap();
    copy.is_done();
}

#[test]
fn space_comes_back_on_the_way() {
    space_comes_back(&zipit());
}

fn space_comes_back(case: &Case) {
    let copy = case.copy();
    let archive = copy.open();
    let steps = steps_of(&archive).unwrap().unwrap();
    let len = fs::metadata(&copy.archive).unwrap().len();
    let rounds = AtomicU64::new(0);
    let after_round = |_| {
        rounds.fetch_add(1, Ordering::SeqCst);
        let done = steps_done(&copy.open()).unwrap();
        let freed: Vec<_> = steps[..done].iter().flat_map(|step| &step.2).collect();
        let sum: u64 = freed.iter().map(|range| range.end - range.start).sum();
        let most = len - sum + 128 * 1024 * freed.len() as u64;
        let now = winfs::disk_use(&copy.archive).unwrap();
        assert!(now <= most, "{now} after {done} steps, at most {most}");
    };
    let settings = Settings { after_round: Some(&after_round), ..settings() };
    drain_with(&archive, &copy.dest, false, &(), &settings).unwrap();
    assert!(rounds.into_inner() >= 4);
    drop(archive);
    copy.is_done();
}

/// Not too much for a moment.
const SMALL: usize = 3 * MIB as usize;

#[test]
fn a_zip_goes_on_after_every_stop() {
    goes_on_after_every_stop(&Case::new("a.zip", None, None, SMALL).small_rounds());
}

#[test]
fn a_7z_goes_on_after_every_stop() {
    goes_on_after_every_stop(&Case::with_7z("a.7z", None, &["-ms=700k"]));
}

#[test]
fn parts_go_on_after_every_stop() {
    goes_on_after_every_stop(&Case::new("a.zipit", None, Some(6 * MIB), 14 * MIB as usize));
    let zip = Case::new("a.zip", None, Some(2 * MIB), SMALL);
    assert!(zip.parts().len() >= 3);
    goes_on_after_every_stop(&zip.small_rounds());
}

#[test]
fn a_tar_goes_on_after_every_stop() {
    let mut tar = Tar::default();
    for n in 0..6 {
        let long = format!("{}x/{n}", "a long name, ".repeat(12));
        for (name, kind) in [(long.rsplit_once('/').unwrap().0, b'5'), (&long, b'0')] {
            tar.add("././@LongLink", b'L', "", format!("{name}\0").as_bytes());
            let data = if kind == b'0' { noise(name, 700_000) } else { Vec::new() };
            tar.add("cut", kind, "", &data);
        }
        tar.file(&format!("{n}.bin"), &noise(&format!("{n}"), 400_000));
        tar.add(&format!("same as {n}.bin"), b'1', &format!("{n}.bin"), b"");
    }
    tar.file("empty", b"").add("folder/", b'5', "", b"");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.tar");
    fs::write(&path, tar.end()).unwrap();
    goes_on_after_every_stop(&Case::of(dir, path, None).small_rounds());
}

#[test]
fn passwords_still_work_for_the_rest() {
    const KEY: Option<&str> = Some("a long secret");
    let cases = [
        Case::new("a.zipit", KEY, None, 14 * MIB as usize),
        Case::new("a.zip", KEY, None, SMALL).small_rounds(),
        Case::with_7z("old.zip", KEY, &["-mem=ZipCrypto"]),
        Case::with_7z("a.7z", KEY, &["-ms=700k"]),
        Case::with_7z("hidden.7z", KEY, &["-ms=700k", "-mhe=on"]),
    ];
    for case in cases {
        // Only one step is left, so whichever files a type tries first are gone.
        let rounds = AtomicU64::new(0);
        let count = |_| _ = rounds.fetch_add(1, Ordering::SeqCst);
        let copy = case.copy();
        copy.drain(&Settings { after_round: Some(&count), ..settings() }).unwrap();
        copy.is_done();
        let last = rounds.into_inner() as usize - 1;
        let copy = case.copy();
        copy.drain(&stop_at(last - 1, After::Free)).unwrap_err();

        let name = copy.archive.display();
        let wrong = Archive::open_with(&copy.archive, Some(&password("wrong")), &());
        assert!(matches!(wrong, Err(Error::WrongPassword)), "{name}: {wrong:?}");
        for stream in [1, 2] {
            let note = fs::read(format!("{name}:zipit.rest{stream}")).unwrap();
            let wide: Vec<u8> = "long secret".bytes().flat_map(|byte| [byte, 0]).collect();
            assert!(!note.windows(11).any(|part| part == b"long secret"));
            assert!(!note.windows(22).any(|part| part == wide));
        }
        copy.drain(&settings()).unwrap();
        copy.is_done();

        // Nothing is left that a password could be tried on.
        let copy = case.copy();
        copy.drain(&stop_at(last, After::Free)).unwrap_err();
        copy.drain(&settings()).unwrap();
        copy.is_done();
    }
}

#[test]
fn many_small_files_give_their_space_back() {
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    (0..5000).into_par_iter().for_each(|n| {
        fs::write(tree.join(format!("{n}")), noise(&format!("{n}"), 3 << 10)).unwrap();
    });
    let path = dir.path().join("a.zip");
    let opts = PackOptions { kind: PackKind::Zip, ..options() };
    pack(std::slice::from_ref(&tree), &path, &opts, &()).unwrap();
    let len = fs::metadata(&path).unwrap().len();
    let dest = dir.path().join("new");
    let settings = Settings { round: MIB / 2, ..stop_at(14, After::Free) };
    drain_with(&open(&path, None), &dest, false, &(), &settings).unwrap_err();
    let archive = open(&path, None);
    let rest = archive.rest().unwrap();
    assert!(rest.done > rest.total * 47 / 100 && rest.done < rest.total * 53 / 100);
    let now = winfs::disk_use(&path).unwrap();
    assert!(now <= len * 6 / 10, "{now} of {len}");
    zipit_core::drain(&archive, &dest, false, &()).unwrap();
    assert_eq!(compare_trees(&tree, &dest), Ok(()));
}

#[test]
fn overlapping_files_are_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.zip");
    let script = "import io, os, sys, zipfile
inner = io.BytesIO()
z = zipfile.ZipFile(inner, 'w')
z.writestr('b', os.urandom(300000))
z.close()
z = zipfile.ZipFile(sys.argv[1], 'w')
z.writestr('a', os.urandom(300000) + inner.getvalue() + os.urandom(300000))
z.writestr('c', os.urandom(300000))
b = zipfile.ZipFile(inner).infolist()[0]
b.header_offset += 30 + 1 + 300000
z.filelist.append(b)
z.close()";
    let (ok, text) = run("python", &["-I", "-c", script], &[&path]);
    assert!(ok, "{text}");
    let expected = dir.path().join("expected");
    let archive = open(&path, None);
    let report = extract(&archive, &expected, &ExtractOptions::default(), &()).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    for stop in 0..3 {
        let copy = dir.path().join("copy.zip");
        fs::copy(&path, &copy).unwrap();
        let dest = dir.path().join("new");
        let settings = Settings { round: 1, ..stop_at(stop, After::Free) };
        drain_with(&open(&copy, None), &dest, false, &(), &settings).unwrap_err();
        zipit_core::drain(&open(&copy, None), &dest, false, &()).unwrap();
        for name in ["a", "b", "c"] {
            let same = fs::read(dest.join(name)).unwrap() == fs::read(expected.join(name)).unwrap();
            assert!(same, "{name} after {stop}");
        }
        fs::remove_dir_all(dest).unwrap();
    }
}

const PLACES: [After; 4] = [After::Files, After::Flush, After::Note, After::Free];

/// Stops at every place, and at two places in a row.
fn goes_on_after_every_stop(case: &Case) {
    let rounds = AtomicU64::new(0);
    let count = |_| _ = rounds.fetch_add(1, Ordering::SeqCst);
    let copy = case.copy();
    copy.drain(&Settings { after_round: Some(&count), ..settings() }).unwrap();
    copy.is_done();
    let rounds = rounds.into_inner() as usize;
    assert!(rounds >= 4);
    let mut stops: Vec<_> = (0..rounds).flat_map(|n| PLACES.map(|place| (n, place))).collect();
    stops.extend([(0, After::Rename), (0, After::LastNote)]);
    stops.par_iter().for_each(|&(round, after)| {
        for second in [None, Some((0, After::Files)), Some((1, After::Note))] {
            let copy = case.copy();
            let stopped = copy.drain(&stop_at(round, after));
            assert!(matches!(stopped, Err(Error::Cancelled)), "{round} {after:?}: {stopped:?}");
            let archive = copy.open();
            let rest = archive.rest().unwrap();
            assert_eq!(rest.dest, copy.dest);
            assert_eq!(rest.part.is_dir(), after != After::Rename && after != After::LastNote);
            assert_eq!(rest.total, archive.total_size());
            let is_noted = !matches!(after, After::Files | After::Flush);
            assert_eq!(rest.done > 0, round > 0 || is_noted, "{round} {after:?}");
            drop(archive);
            if let Some((round, after)) = second {
                match copy.drain(&stop_at(round, after)) {
                    Err(Error::Cancelled) => {}
                    Ok(_) => {
                        copy.is_done();
                        continue;
                    }
                    Err(e) => panic!("{round} {after:?}: {e}"),
                }
            }
            copy.drain(&settings()).unwrap();
            copy.is_done();
        }
    });
}

#[test]
fn it_goes_on_after_every_stop() {
    goes_on_after_every_stop(&zipit());
}

/// Says "cancelled" from the question with this number on.
struct CancelAfter(AtomicU64);

impl Progress for CancelAfter {
    fn cancelled(&self) -> bool {
        self.0.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_err()
    }
}

#[test]
fn cancelling_keeps_everything() {
    let case = Case::new("a.zipit", None, None, 14 * MIB as usize);
    let (mut untouched, mut kept) = (0, 0);
    let copy = case.copy();
    for questions in (1..).step_by(10) {
        match copy.drain_and(&settings(), &CancelAfter(questions.into())) {
            Err(Error::Cancelled) => {}
            Err(e) => panic!("{questions}: {e}"),
            Ok(_) => break,
        }
        if copy.open().rest().is_some() {
            kept += 1;
        } else {
            copy.is_untouched();
            untouched += 1;
        }
    }
    copy.is_done();
    assert!(untouched > 1 && kept > 1, "{untouched} {kept}");
}

#[test]
fn nothing_starts_with_damage() {
    let case = Case::new("a.zipit", None, None, 6 * MIB as usize);
    let copy = case.copy();
    let block = index_of(&copy.archive).blocks.pop().unwrap();
    let file = OpenOptions::new().write(true).open(&copy.archive).unwrap();
    let original = fs::read(&copy.archive).unwrap();
    let at = block.offset + u64::from(block.packed_len) - 1;
    file.seek_write(&[!original[at as usize]], at).unwrap();
    drop(file);
    let damaged = fs::read(&copy.archive).unwrap();
    let error = copy.drain(&settings()).unwrap_err();
    assert!(matches!(error, Error::CantDrain(CantDrain::LeftOut(_))), "{error}");
    assert!(fs::read(&copy.archive).unwrap() == damaged);
    assert_eq!(listing(copy.dir.path()), ["a.zipit"]);
    // A taken name stops it as well.
    let copy = case.copy();
    fs::create_dir(&copy.dest).unwrap();
    assert!(matches!(copy.drain(&settings()), Err(Error::OutputExists(_))));
    fs::remove_dir(&copy.dest).unwrap();
    copy.is_untouched();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.tar");
    let mut tar = Tar::default();
    tar.file("a.txt", &[b'a'; 1000]).add("link", b'2', "a.txt", b"");
    fs::write(&path, tar.end()).unwrap();
    let settings = Settings { no_links: true, ..settings() };
    let error =
        drain_with(&open(&path, None), &dir.path().join("new"), false, &(), &settings).unwrap_err();
    let Error::CantDrain(CantDrain::LeftOut(item)) = error else { panic!("{error}") };
    assert_eq!(item.path, Path::new("link"));
    assert_eq!(fs::read(&path).unwrap(), tar.end());
    assert_eq!(listing(dir.path()), ["links.tar"]);
    assert!(open(&path, None).rest().is_none());
}

#[test]
fn a_file_that_cant_be_written_stops_it() {
    let case = zipit();
    let copy = case.copy();
    copy.drain(&stop_at(0, After::Free)).unwrap_err();
    let rest = copy.open().rest().unwrap().clone();
    let entries = copy.open();
    let files = entries.entries().iter().filter(|e| e.file_size() > Some(0));
    let missing = files.map(|e| rest.part.join(&e.path)).find(|path| !path.exists()).unwrap();
    drop(entries);
    fs::create_dir(&missing).unwrap();
    fs::write(missing.join("mine"), "mine").unwrap();
    // Whichever round it is in, that one doesn't count.
    let error = copy.drain(&settings()).unwrap_err();
    assert!(matches!(&error, Error::Io { path, .. } if *path == missing), "{error}");
    assert_eq!(fs::read(missing.join("mine")).unwrap(), b"mine");
    let archive = copy.open();
    let done = steps_done(&archive).unwrap();
    let bytes = fs::read(&copy.archive).unwrap();
    let whole = fs::read(&case.archive).unwrap();
    for (_, needs, _) in &steps_of(&archive).unwrap().unwrap()[done..] {
        for range in needs {
            let range = range.start as usize..range.end as usize;
            assert!(bytes[range.clone()] == whole[range]);
        }
    }
    drop(archive);
    fs::remove_file(missing.join("mine")).unwrap();
    fs::remove_dir(&missing).unwrap();
    copy.drain(&settings()).unwrap();
    copy.is_done();
}

#[test]
fn changes_in_the_part_folder_are_noticed() {
    let case = zipit();
    let whole_steps = steps_of(&open(&case.archive, None)).unwrap().unwrap();
    for change in ["delete", "cut", "folder"] {
        let copy = case.copy();
        copy.drain(&stop_at(whole_steps.len() / 2 / 2, After::Free)).unwrap_err();
        let part = copy.open().rest().unwrap().part.clone();
        let there = |name: &&str| fs::metadata(part.join(name)).is_ok_and(|meta| meta.len() > 0);
        let name = ["folder/0.bin", "folder/1.bin", "large.bin"].into_iter().find(there).unwrap();
        let path = part.join(name);
        let before = winfs::disk_use(&copy.archive).unwrap();
        let mut expected = path.clone();
        match change {
            "delete" => fs::remove_file(&path).unwrap(),
            "cut" => OpenOptions::new().write(true).open(&path).unwrap().set_len(5).unwrap(),
            _ => {
                fs::rename(&part, part.with_extension("moved")).unwrap();
                expected = part.clone();
            }
        }
        let error = copy.drain(&settings()).unwrap_err();
        match &error {
            Error::RestChanged(path) if change != "folder" => assert_eq!(*path, expected),
            Error::Gone(path) if change == "folder" => assert_eq!(*path, expected),
            _ => panic!("{change}: {error}"),
        }
        assert_eq!(winfs::disk_use(&copy.archive).unwrap(), before);
        if change == "folder" {
            fs::rename(part.with_extension("moved"), &part).unwrap();
            copy.drain(&settings()).unwrap();
            copy.is_done();
        }
    }
}

#[test]
fn a_full_drive_stops_it_in_time() {
    let case = zipit();
    let copy = case.copy();
    let few = |round: usize| if round < 2 { 1 << 40 } else { 3 * MIB };
    let settings_ = Settings { free: Some(&few), ..settings() };
    let error = copy.drain(&settings_).unwrap_err();
    assert!(matches!(error, Error::NotEnoughSpace { needed, free } if free < needed), "{error}");
    let done = copy.open().rest().unwrap().done;
    assert!(done > 4 * MIB && done <= 8 * MIB, "{done}");
    let few = |_| 3 * MIB;
    let settings_ = Settings { free: Some(&few), ..settings() };
    assert!(matches!(copy.drain(&settings_), Err(Error::NotEnoughSpace { .. })));
    assert_eq!(copy.open().rest().unwrap().done, done);
    copy.drain(&settings()).unwrap();
    copy.is_done();
    // Before the start, nothing happens at all.
    let copy = case.copy();
    assert!(matches!(copy.drain(&settings_), Err(Error::NotEnoughSpace { .. })));
    copy.is_untouched();
}

#[test]
fn a_partly_extracted_archive_says_so() {
    let case = zipit();
    let copy = case.copy();
    copy.drain(&stop_at(1, After::Free)).unwrap_err();
    let archive = copy.open();
    assert_eq!(archive.entries(), open(&case.archive, None).entries());
    let part = copy.dir.path().join("new.zipit-part");
    let is_partly = |error: Error| matches!(error, Error::PartlyExtracted(path) if path == part);
    let other = copy.dir.path().join("other");
    let options_ = ExtractOptions::default();
    assert!(is_partly(extract(&archive, &other, &options_, &()).unwrap_err()));
    assert!(is_partly(test_archive(&archive, &()).unwrap_err()));
    let changes = Changes { delete: vec!["empty".into()], ..Default::default() };
    assert!(is_partly(change(&archive, &changes, &options(), &()).unwrap_err()));
    assert!(!other.exists());
}

#[test]
fn finished_but_not_deleted() {
    let case = zipit();
    for (after, change) in [(After::Rename, false), (After::LastNote, false), (After::Rename, true)]
    {
        let copy = case.copy();
        copy.drain(&stop_at(0, after)).unwrap_err();
        assert!(copy.dest.is_dir() && copy.archive.exists());
        if change {
            // Without the last note, the files have to be there.
            fs::remove_file(copy.dest.join("large.bin")).unwrap();
            assert!(matches!(copy.drain(&settings()), Err(Error::RestChanged(_))));
            clear_readonly(&copy.dest);
            fs::remove_dir_all(&copy.dest).unwrap();
            let part = copy.dir.path().join("new.zipit-part");
            assert!(matches!(copy.drain(&settings()), Err(Error::Gone(path)) if path == part));
            assert!(copy.archive.exists());
            continue;
        }
        let drained = copy.drain(&settings()).unwrap();
        assert_eq!((drained.report.files, drained.dest), (13, copy.dest.clone()));
        copy.is_done();
    }
}

#[test]
fn a_name_that_is_taken_meanwhile() {
    let case = Case::new("a.zipit", None, None, 6 * MIB as usize);
    let mut copy = case.copy();
    copy.dest.set_file_name("new v1.2");
    copy.drain(&stop_at(0, After::Free)).unwrap_err();
    fs::write(&copy.dest, "mine").unwrap();
    let drained = copy.drain(&settings()).unwrap();
    assert_eq!(drained.dest, copy.dir.path().join("new v1.2 (2)"));
    assert_eq!(fs::read(&copy.dest).unwrap(), b"mine");
    assert_eq!(compare_trees(&case.expected, &drained.dest), Ok(()));
    clear_readonly(&drained.dest);
}

#[test]
fn another_archive_in_the_same_file_starts_anew() {
    let case = Case::new("a.zipit", None, None, 6 * MIB as usize);
    let copy = case.copy();
    copy.drain(&stop_at(0, After::Free)).unwrap_err();
    // Written over the old one, which keeps its streams.
    let tree = copy.dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("b.txt"), "b").unwrap();
    let other = copy.dir.path().join("b.zipit");
    pack_to(&tree, &other, Mode::Fast);
    let file = OpenOptions::new().write(true).open(&copy.archive).unwrap();
    let bytes = fs::read(&other).unwrap();
    file.set_len(bytes.len() as u64).unwrap();
    file.seek_write(&bytes, 0).unwrap();
    drop(file);
    assert!(copy.open().rest().is_none());
    copy.drain(&settings()).unwrap();
    assert_eq!(compare_trees(&tree, &copy.dest), Ok(()));
    clear_readonly(copy.dir.path());
}

fn stream(path: &Path, number: usize) -> PathBuf {
    format!("{}:zipit.rest{number}", path.display()).into()
}

fn hold(path: &Path) -> fs::File {
    OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
}

/// The files of a folder and their sizes.
fn sizes(folder: &Path) -> Vec<(PathBuf, u64)> {
    let items = walkdir::WalkDir::new(folder).sort_by_file_name();
    let items = items.into_iter().map(|item| item.unwrap());
    items.map(|item| (item.path().to_path_buf(), item.metadata().unwrap().len())).collect()
}

/// The older note would be wrong, because what came after it is freed already.
#[test]
fn a_note_that_cant_be_read_is_not_a_missing_one() {
    let case = zipit();
    let copy = case.copy();
    copy.drain(&stop_at(1, After::Free)).unwrap_err();
    let part = copy.open().rest().unwrap().part.clone();
    let before = sizes(&part);
    for number in [1, 2] {
        let held = hold(&stream(&copy.archive, number));
        let error = Archive::open(&copy.archive).unwrap_err();
        assert!(matches!(error, Error::Io { .. }), "{error}");
        drop(held);
        assert_eq!(sizes(&part), before);
    }

    // The newest one went bad on the disk.
    let newest = stream(&copy.archive, 1);
    let whole = fs::read(&newest).unwrap();
    let mut bad = whole.clone();
    bad[20] ^= 1;
    fs::write(&newest, bad).unwrap();
    let error = copy.drain(&settings()).unwrap_err();
    assert!(matches!(error, Error::Damaged(_)), "{error}");
    assert_eq!(sizes(&part), before);
    fs::write(&newest, whole).unwrap();
    copy.drain(&settings()).unwrap();
    copy.is_done();

    // It was cut off while it was written, so nothing was freed after it.
    let copy = case.copy();
    copy.drain(&stop_at(1, After::Note)).unwrap_err();
    let newest = stream(&copy.archive, 1);
    let whole = fs::read(&newest).unwrap();
    fs::write(&newest, &whole[..30]).unwrap();
    copy.drain(&settings()).unwrap();
    copy.is_done();
}

#[test]
fn if_the_first_note_fails_nothing_is_thrown_away() {
    struct Holding<'a>(&'a Path, std::sync::Mutex<Option<fs::File>>);
    impl Progress for Holding<'_> {
        fn update(&self, _: u64, _: u64, _: u64) {
            let mut held = self.1.lock().unwrap();
            if held.is_none() {
                let mut options = OpenOptions::new();
                let options = options.create(true).truncate(false).write(true).share_mode(0);
                *held = Some(options.open(stream(self.0, 2)).unwrap());
            }
        }
    }
    let case = zipit();
    let copy = case.copy();
    let holding = Holding(&copy.archive, Default::default());
    let error = copy.drain_and(&settings(), &holding).unwrap_err();
    assert!(matches!(error, Error::Io { .. }), "{error}");
    drop(holding);
    // Nobody can know how much of the note is there.
    assert!(copy.open().rest().unwrap().part.is_dir());
    copy.drain(&settings()).unwrap();
    copy.is_done();
}

#[test]
fn it_goes_on_after_the_folder_was_moved() {
    let case = zipit();
    for (after, copied) in [(After::Free, false), (After::Free, true), (After::Rename, false)] {
        let copy = case.copy();
        copy.drain(&stop_at(1, after)).unwrap_err();
        let moved = case.dir.path().join("moved");
        if copied {
            // The files of the other one are not its own.
            fs::create_dir(&moved).unwrap();
            let script = format!(
                "Copy-Item -Recurse -Path '{}\\*' -Destination '{}'",
                copy.dir.path().display(),
                moved.display()
            );
            assert!(run("powershell", &["-NoProfile", "-Command", &script], &[]).0);
        } else {
            fs::rename(copy.dir.path(), &moved).unwrap();
        }
        let archive = moved.join("a.zipit");
        let opened = open(&archive, None);
        assert_eq!(opened.rest().unwrap().dest, moved.join("new"));
        let drained = drain_with(&opened, &copy.dest, false, &(), &settings()).unwrap();
        assert_eq!(drained.dest, moved.join("new"));
        assert_eq!(compare_trees(&case.expected, &moved.join("new")), Ok(()));
        assert_eq!(listing(&moved), ["new"]);
        clear_readonly(&moved);
        fs::remove_dir_all(&moved).unwrap();
        if copied {
            copy.drain(&settings()).unwrap();
            copy.is_done();
        }
    }
}

/// Other programs can put blocks with and without a password into one archive.
#[test]
fn a_7z_with_only_open_blocks_left_takes_the_password() {
    use sevenz_rust2::encoder_options::AesEncoderOptions;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.7z");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.set_encrypt_header(false);
    let aes = AesEncoderOptions::new("correct".into());
    writer.set_content_methods(vec![aes.into(), EncoderMethod::COPY.into()]);
    let data = [noise("locked", 300_000), noise("open", 300_000)];
    writer.push_archive_entry(ArchiveEntry::new_file("locked"), Some(&data[0][..])).unwrap();
    writer.set_content_methods(vec![EncoderMethod::COPY.into()]);
    writer.push_archive_entry(ArchiveEntry::new_file("open"), Some(&data[1][..])).unwrap();
    writer.finish().unwrap();
    let wrong = Archive::open_with(&path, Some(&password("wrong")), &());
    assert!(matches!(wrong, Err(Error::WrongPassword)), "{wrong:?}");
    let dest = dir.path().join("new");
    let settings = Settings { round: 1, ..stop_at(0, After::Free) };
    drain_with(&open(&path, Some("correct")), &dest, false, &(), &settings).unwrap_err();
    let archive = open(&path, Some("correct"));
    assert_eq!(steps_done(&archive), Some(1));
    drain_with(&archive, &dest, false, &(), &Settings::default()).unwrap();
    for (name, data) in ["locked", "open"].iter().zip(data) {
        assert!(fs::read(dest.join(name)).unwrap() == data, "{name}");
    }
}
