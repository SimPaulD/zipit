mod common;

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering, Ordering::SeqCst};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use zipit_core::{Archive, Error, Mode, PackOptions, Progress, pack, test_archive};
use zipit_testkit::noise;

#[test]
fn packs_a_tree_into_a_valid_archive() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    let report = pack(&[src], &out, &PackOptions::new(Mode::Fast), &()).unwrap();
    assert_eq!((report.files, report.raw_bytes), (3, 300_014));
    assert_eq!(report.packed_bytes, fs::metadata(&out).unwrap().len());
    let mut paths: Vec<_> = index_of(&out).entries.into_iter().map(|e| e.path).collect();
    paths.sort();
    assert_eq!(paths, ["a.txt", "sub", "sub/b.bin", "sub/c.txt", "sub/empty"]);
}

#[test]
fn same_input_gives_identical_archives() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    fs::write(src.join("big"), noise("big", 30_000_000)).unwrap();
    let archives = [1, 8].map(|threads| {
        let out = dir.path().join(format!("{threads}.zipit"));
        let opts = PackOptions { threads, ..PackOptions::new(Mode::Fast) };
        pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
        fs::read(out).unwrap()
    });
    assert!(archives[0] == archives[1]);
}

#[test]
fn does_not_pack_itself() {
    let dir = tempfile::tempdir().unwrap();
    tiny_tree(dir.path());
    let out = dir.path().join("out.zipit");
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    for _ in 0..2 {
        let report = pack(&[dir.path().to_path_buf()], &out, &opts, &()).unwrap();
        assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        assert_eq!(report.files, 3);
        assert!(index_of(&out).entries.iter().all(|e| !e.path.contains("zipit")));
    }
}

#[test]
fn names_that_only_look_alike_are_both_packed() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    for name in ["k\u{131}\u{15f}.txt", "ki\u{15f}.txt", "yedeki.zipit"] {
        fs::write(src.join(name), name).unwrap();
    }
    // Differs from `yedeki.zipit` only by the Turkish i without a dot.
    let out = src.join("yedek\u{131}.zipit");
    pack_to(&src, &out, Mode::Fast);
    assert_eq!(index_of(&out).entries.len(), 3);
}

#[test]
fn a_locked_file_is_skipped_and_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    let locked = src.join("sub/c.txt");
    let _hold = OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
    let report = pack(&[src], &out, &PackOptions::new(Mode::Fast), &()).unwrap();
    let skipped: Vec<&PathBuf> = report.skipped.iter().map(|s| &s.path).collect();
    assert_eq!(skipped, [&locked]);
    assert_eq!(report.files, 2);
    let index = index_of(&out);
    assert!(index.entries.iter().all(|e| e.path != "sub/c.txt"));
    assert!(index.entries.iter().any(|e| e.path == "a.txt"));
}

/// The files that can't be read now may be nowhere but in the old archive.
#[test]
fn an_incomplete_archive_never_replaces_another() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    let old = fs::read(&out).unwrap();
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    let hold = OpenOptions::new().read(true).share_mode(0).open(src.join("a.txt")).unwrap();
    let report = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
    assert!(fs::read(&out).unwrap() == old, "the old archive is gone");
    assert_eq!(report.path, dir.path().join("a (2).zipit"));
    assert_eq!((report.files, report.skipped.len()), (2, 1));
    assert_eq!(index_of(&report.path).entries.len(), 4);
    assert_eq!(listing(dir.path()), ["a (2).zipit", "a.zipit", "src"]);

    drop(hold);
    let report = pack(&[src], &out, &opts, &()).unwrap();
    assert_eq!((report.path, report.files), (out, 3));
}

/// Like a USB stick that is pulled out.
#[test]
fn files_that_disappear_do_not_cost_the_old_archive() {
    struct PullOut(PathBuf);
    impl Progress for PullOut {
        fn update(&self, _: u64, _: u64, _: u64) {
            // Files that are being read stay a moment longer.
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    fs::create_dir(&src).unwrap();
    for i in 0..60 {
        fs::write(src.join(format!("{i}.jpg")), noise(&i.to_string(), 2_000_000)).unwrap();
    }
    pack_to(&src, &out, Mode::Fast);
    let opts = PackOptions { overwrite: true, threads: 1, ..PackOptions::new(Mode::Fast) };
    let report = pack(std::slice::from_ref(&src), &out, &opts, &PullOut(src.clone())).unwrap();
    assert!(!report.skipped.is_empty(), "everything was read before it disappeared");
    assert_ne!(report.path, out);
    assert_eq!(index_of(&out).entries.len(), 60);
}

/// What can never be packed wasn't in the old archive either.
#[test]
fn names_that_can_not_be_packed_do_not_prevent_replacing() {
    use std::os::windows::ffi::OsStringExt;
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    fs::write(src.join(std::ffi::OsString::from_wide(&[0xD800])), "x").unwrap();
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    for _ in 0..2 {
        let report = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
        assert_eq!((&report.path, report.skipped.len()), (&out, 1));
    }
}

#[test]
fn an_existing_archive_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    fs::write(&out, "precious").unwrap();
    let result = pack(std::slice::from_ref(&src), &out, &PackOptions::new(Mode::Fast), &());
    assert!(matches!(result, Err(Error::OutputExists(p)) if p == out));
    assert_eq!(fs::read(&out).unwrap(), b"precious");
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    pack(&[src], &out, &opts, &()).unwrap();
    assert_eq!(index_of(&out).entries.len(), 5);
}

#[test]
fn cancelling_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    // One thread is at most two blocks ahead of the disk, and these are more. Otherwise all
    // could be done before the first one is written.
    fs::write(src.join("big"), noise("big", 130_000_000)).unwrap();
    let out = dir.path().join("a.zipit");
    let opts = PackOptions { threads: 1, ..PackOptions::new(Mode::Fast) };
    let result = pack(&[src], &out, &opts, &CancelSoon::default());
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(listing(dir.path()), ["src"]);
}

#[test]
fn an_empty_folder_can_be_packed() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    fs::create_dir(&src).unwrap();
    pack_to(&src, &out, Mode::Fast);
    assert_eq!(index_of(&out), Default::default());
}

#[test]
fn no_inputs_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = pack(&[], &dir.path().join("a.zipit"), &PackOptions::new(Mode::Fast), &());
    assert!(matches!(result, Err(Error::NothingToPack)));
}

#[test]
fn cancelling_does_not_wait_for_a_whole_max_block() {
    struct CancelAfter(Instant);
    impl Progress for CancelAfter {
        fn cancelled(&self) -> bool {
            self.0.elapsed() > Duration::from_millis(500)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("log.txt");
    // Varied text keeps Max busy for far longer than the limit below.
    let line = |i: u64| format!("{:x} player {} entered zone {}\n", i * i * 7919, i % 97, i % 31);
    fs::write(&src, (0..1_200_000).map(line).collect::<String>()).unwrap();
    let start = Instant::now();
    let out = dir.path().join("a.zipit");
    let result = pack(&[src], &out, &PackOptions::new(Mode::Max), &CancelAfter(start));
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    assert_eq!(listing(dir.path()), ["log.txt"]);
}

#[test]
fn an_output_folder_that_does_not_exist_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("nope/a.zipit"));
    tiny_tree(&src);
    match pack(&[src], &out, &PackOptions::new(Mode::Fast), &()) {
        Err(Error::Io { path, .. }) => assert!(path.starts_with(dir.path().join("nope"))),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_file_of_nothing_but_duplicates_can_be_cancelled() {
    /// Is cancelled the 50th time it is asked.
    #[derive(Default)]
    struct CancelLate(AtomicU32);
    impl Progress for CancelLate {
        fn cancelled(&self) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst) >= 50
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("zeros");
    fs::write(&src, vec![0; 30_000_000]).unwrap();
    let out = dir.path().join("a.zipit");
    let result = pack(&[src], &out, &PackOptions::new(Mode::Fast), &CancelLate::default());
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(listing(dir.path()), ["zeros"]);
}

#[test]
fn slow_blocks_report_how_far_they_are() {
    #[derive(Default)]
    struct Seen {
        working: Mutex<Vec<u64>>,
        before_the_first_block: AtomicUsize,
    }
    impl Progress for Seen {
        fn working(&self, done: u64, total: u64) {
            assert!(done <= total, "{done} of {total}");
            self.working.lock().unwrap().push(done);
        }
        fn update(&self, _: u64, _: u64, _: u64) {
            let seen = self.working.lock().unwrap().len();
            let _ = self.before_the_first_block.compare_exchange(0, seen, SeqCst, SeqCst);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("data"), dir.path().join("a.zipit"));
    let text: Vec<u8> = (0..1_500_000u32).flat_map(|i| (i / 7).to_le_bytes()).collect();
    fs::write(&src, &text).unwrap();
    // The same again adds nothing to the archive, but it is work all the same.
    fs::write(dir.path().join("copy"), &text).unwrap();
    let inputs = [src, dir.path().join("copy")];
    let total = 2 * text.len() as u64;
    for mode in [Mode::Fast, Mode::Balanced, Mode::Max] {
        let mut opts = PackOptions::new(mode);
        (opts.overwrite, opts.threads) = (true, 1);
        let seen = Seen::default();
        pack(&inputs, &out, &opts, &seen).unwrap();
        let working = seen.working.into_inner().unwrap();
        assert!(working.is_sorted(), "{mode:?}");
        assert!(seen.before_the_first_block.into_inner() >= 15, "{mode:?}: {working:?}");
        assert!(working.last() <= Some(&total), "{mode:?}");
    }
}

#[test]
fn a_finished_archive_is_kept_if_its_name_is_taken() {
    /// Another program creates a file with the archive's name meanwhile.
    struct Rival(PathBuf);
    impl Progress for Rival {
        fn update(&self, _: u64, _: u64, _: u64) {
            fs::write(&self.0, "precious").unwrap();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    let result = pack(&[src], &out, &PackOptions::new(Mode::Fast), &Rival(out.clone()));
    let Err(Error::Io { path, source }) = result else { panic!("{result:?}") };
    assert!(source.to_string().contains("a.zipit"), "{source}");
    assert_eq!(index_of(&path).entries.len(), 5);
    assert_eq!(fs::read(&out).unwrap(), b"precious");
}

#[test]
fn a_read_only_archive_can_be_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    let mut permissions = fs::metadata(&out).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&out, permissions).unwrap();
    fs::write(src.join("new.txt"), "new").unwrap();
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    pack(&[src], &out, &opts, &()).unwrap();
    assert_eq!(index_of(&out).entries.len(), 6);
}

#[test]
fn a_crash_in_one_thread_does_not_stop_the_packing() {
    #[derive(Default)]
    struct CrashOnce(AtomicU32);
    impl Progress for CrashOnce {
        fn cancelled(&self) -> bool {
            if thread::current().name() == Some("zipit packer") {
                assert!(self.0.fetch_add(1, Ordering::SeqCst) != 3, "this crash is part of a test");
            }
            false
        }
    }
    let (tell, told) = std::sync::mpsc::channel();
    // In a thread of its own, because without protection it would hang forever.
    thread::spawn(move || {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("half"), dir.path().join("a.zipit"));
        // Shrinks to half, but never repeats.
        let data: Vec<u8> = noise("half", 40_000_000).iter().map(|b| b & 15).collect();
        fs::write(&src, data).unwrap();
        let opts = PackOptions { threads: 2, ..PackOptions::new(Mode::Fast) };
        let packed = pack(&[src], &out, &opts, &CrashOnce::default()).map(|_| ());
        let damaged = Archive::open(&out).and_then(|archive| test_archive(&archive, &()));
        let _ = tell.send((packed, damaged));
    });
    let (packed, damaged) = told.recv_timeout(Duration::from_secs(20)).expect("it hangs");
    packed.unwrap();
    assert!(damaged.unwrap().is_empty());
}

#[test]
fn a_file_to_pack_is_never_replaced_by_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    let inside = src.join("a.txt");
    for input in [&src, &inside] {
        let result = pack(std::slice::from_ref(input), &inside, &opts, &());
        assert!(matches!(&result, Err(Error::OutputIsInput(p)) if *p == inside), "{result:?}");
        assert_eq!(fs::read(&inside).unwrap(), b"hello");
    }
    // An older archive in the folder isn't something to keep, unless it is what to pack.
    let old = src.join("old.zipit");
    pack_to(&src, &old, Mode::Fast);
    pack(std::slice::from_ref(&src), &old, &opts, &()).unwrap();
    assert_eq!(index_of(&old).entries.len(), 5);
    let result = pack(std::slice::from_ref(&old), &old, &opts, &());
    assert!(matches!(result, Err(Error::OutputIsInput(_))), "{result:?}");
    assert_eq!(index_of(&old).entries.len(), 5);
}
