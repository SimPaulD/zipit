//! Explorer starts one process for every selected file. The first one collects what the
//! others were given, and only that one opens a window.
//!
//! Everyone leaves a note with their paths in a shared folder and then tries to open the
//! lock. Whoever holds the lock takes all notes. It looks once more after letting go of the
//! lock, so a note left at the last moment is never lost.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};
use std::{process, thread};

pub struct Gathering {
    folder: PathBuf,
    lock: File,
    started: SystemTime,
}

impl Gathering {
    /// Leaves a note for the others. Returns nothing if another process is collecting.
    pub fn join(folder: &Path, paths: &[PathBuf]) -> io::Result<Option<Self>> {
        fs::create_dir_all(folder)?;
        let started = SystemTime::now();
        leave_note(folder, paths)?;
        Self::first(folder, started)
    }

    fn first(folder: &Path, started: SystemTime) -> io::Result<Option<Self>> {
        while let Some(lock) = try_lock(folder)? {
            if !notes(folder).is_empty() {
                return Ok(Some(Self { folder: folder.to_path_buf(), lock, started }));
            }
            // An earlier one has taken the note already and shows the paths.
            drop(lock);
            // Somebody may have relied on this one in the meantime.
            if notes(folder).is_empty() {
                break;
            }
        }
        Ok(None)
    }

    /// Every path, once nobody has left a note for as long as `quiet`. Notes are taken as
    /// they come: if the window is closed meanwhile, the next one must not find them.
    pub fn all(self, quiet: Duration) -> Vec<PathBuf> {
        let Self { folder, mut lock, started } = self;
        // Older notes were left by a run that crashed.
        let since = started - Duration::from_secs(60);
        let start = Instant::now();
        let mut paths = Vec::new();
        let mut taken = HashSet::new();
        let mut newest = started;
        loop {
            loop {
                let mut in_use = false;
                for note in notes(&folder) {
                    let date = modified(&note).unwrap_or(since);
                    if date > since && !taken.contains(&note) {
                        let Ok(more) = read_note(&note) else {
                            in_use = true; // perhaps by a virus scanner, for a moment
                            continue;
                        };
                        paths.extend(more);
                        newest = newest.max(date);
                    }
                    // If it can't be deleted, it is too old for the next run.
                    let _ = fs::remove_file(&note);
                    taken.insert(note);
                }
                let waited = newest.elapsed().unwrap_or_default();
                if (waited >= quiet && !in_use) || start.elapsed() > LONGEST {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            drop(lock);
            let is_done = notes(&folder).iter().all(|note| taken.contains(note));
            if is_done || start.elapsed() > LONGEST {
                break;
            }
            match try_lock(&folder) {
                Ok(Some(again)) => lock = again,
                // Somebody else takes care of them.
                _ => break,
            }
        }
        // Explorer starts the processes in no particular order.
        paths.sort();
        paths.dedup();
        paths
    }
}

const LONGEST: Duration = Duration::from_secs(10);

/// Only one process at a time can open the lock. Windows deletes it when that one closes
/// it, even after a crash.
fn try_lock(folder: &Path) -> io::Result<Option<File>> {
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const IN_USE: Option<i32> = Some(32);
    let start = Instant::now();
    loop {
        let mut options = File::options();
        options.write(true).create(true).share_mode(0).custom_flags(DELETE_ON_CLOSE);
        match options.open(folder.join("lock")) {
            Ok(lock) => return Ok(Some(lock)),
            Err(e) if e.raw_os_error() == IN_USE => return Ok(None),
            // For a moment, it is closed but not deleted yet.
            Err(e)
                if e.kind() == ErrorKind::PermissionDenied
                    && start.elapsed() < Duration::from_secs(1) =>
            {
                thread::sleep(Duration::from_millis(2));
            }
            Err(e) => return Err(e),
        }
    }
}

fn leave_note(folder: &Path, paths: &[PathBuf]) -> io::Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let name = format!("{}-{}", process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    let mut text = Vec::new();
    for path in paths {
        // Zero can't be part of a name.
        text.extend(path.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
    }
    let unfinished = folder.join(&name);
    fs::write(&unfinished, text)?;
    fs::rename(unfinished, folder.join(name).with_extension(NOTE))
}

fn read_note(note: &Path) -> io::Result<Vec<PathBuf>> {
    let text = fs::read(note)?;
    let text: Vec<_> = text.as_chunks().0.iter().map(|two| u16::from_le_bytes(*two)).collect();
    let paths = text.split(|letter| *letter == 0).filter(|path| !path.is_empty());
    Ok(paths.map(|path| OsString::from_wide(path).into()).collect())
}

const NOTE: &str = "note";

fn notes(folder: &Path) -> Vec<PathBuf> {
    let Ok(files) = fs::read_dir(folder) else { return Vec::new() };
    let is_note = |path: &PathBuf| path.extension().is_some_and(|ext| ext == NOTE);
    files.filter_map(|file| Some(file.ok()?.path())).filter(is_note).collect()
}

fn modified(note: &Path) -> Option<SystemTime> {
    note.metadata().and_then(|meta| meta.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    const QUIET: Duration = Duration::from_millis(300);

    fn paths(numbers: impl IntoIterator<Item = u32>) -> Vec<PathBuf> {
        numbers.into_iter().map(|n| PathBuf::from(format!(r"C:\ü b\{n:02}"))).collect()
    }

    /// What everyone gets who joins at the same moment.
    fn together(
        folder: &Path,
        numbers: std::ops::Range<u32>,
        quiet: Duration,
    ) -> Vec<Vec<PathBuf>> {
        let barrier = Barrier::new(numbers.len());
        thread::scope(|s| {
            let join = |n| {
                barrier.wait();
                let gathering = Gathering::join(folder, &paths([n])).unwrap();
                gathering.map(|gathering| gathering.all(quiet))
            };
            let threads: Vec<_> = numbers.map(|n| s.spawn(move || join(n))).collect();
            threads.into_iter().filter_map(|thread| thread.join().unwrap()).collect()
        })
    }

    #[test]
    fn many_starts_at_once_give_one_list() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..5 {
            // Long, because a busy drive can stop for a moment. Then there would be two lists.
            let quiet = Duration::from_millis(1500);
            assert_eq!(together(dir.path(), 0..20, quiet), [paths(0..20)]);
        }
        // Nothing stays behind.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Windows can hold a process back between leaving its note and opening the lock.
    #[test]
    fn a_start_that_was_held_back_opens_no_empty_window() {
        let dir = tempfile::tempdir().unwrap();
        let started = SystemTime::now();
        leave_note(dir.path(), &paths([1])).unwrap();
        let first = Gathering::join(dir.path(), &paths([0])).unwrap().unwrap();
        assert_eq!(first.all(Duration::ZERO), paths([0, 1]));
        assert!(Gathering::first(dir.path(), started).unwrap().is_none());
    }

    #[test]
    fn separate_starts_give_separate_lists() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..2 {
            assert_eq!(together(dir.path(), n..n + 1, QUIET), [paths([n])]);
        }
    }

    #[test]
    fn late_ones_are_never_lost() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        // They arrive just when the first one stops waiting.
        for delay in (0..60).step_by(3) {
            let lists = thread::scope(|s| {
                let first = Gathering::join(dir, &paths([0])).unwrap().unwrap();
                let late = s.spawn(move || {
                    thread::sleep(Duration::from_millis(delay));
                    let gathering = Gathering::join(dir, &paths([1])).unwrap();
                    gathering.map_or(vec![], |gathering| gathering.all(Duration::ZERO))
                });
                let mut all = first.all(Duration::from_millis(30));
                all.extend(late.join().unwrap());
                all
            });
            assert_eq!(lists, paths([0, 1]), "after {delay} ms");
        }
    }

    #[test]
    fn waiting_ends_early_if_enough_time_has_passed() {
        let dir = tempfile::tempdir().unwrap();
        let gathering = Gathering::join(dir.path(), &paths([1])).unwrap().unwrap();
        thread::sleep(QUIET);
        let start = Instant::now();
        assert_eq!(gathering.all(QUIET), paths([1]));
        assert!(start.elapsed() < QUIET / 2, "{:?}", start.elapsed());
    }

    /// Its files would be packed together with what is selected next.
    #[test]
    fn a_window_that_is_closed_early_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let gathering = Gathering::join(dir.path(), &paths([1])).unwrap().unwrap();
        thread::scope(|s| {
            let all = s.spawn(|| gathering.all(QUIET));
            let start = Instant::now();
            while !notes(dir.path()).is_empty() {
                assert!(start.elapsed() < QUIET * 2 / 3, "the note is still there");
                thread::sleep(Duration::from_millis(1));
            }
            assert!(!all.is_finished());
            assert_eq!(all.join().unwrap(), paths([1]));
        });
    }

    /// Virus scanners like to look at new files.
    #[test]
    fn a_note_that_is_in_use_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let gathering = Gathering::join(dir.path(), &paths([1])).unwrap().unwrap();
        let note = notes(dir.path()).remove(0);
        let hold = File::options().read(true).share_mode(0).open(note).unwrap();
        thread::scope(|s| {
            let all = s.spawn(|| gathering.all(Duration::ZERO));
            thread::sleep(Duration::from_millis(50));
            // If the lock was free for a moment, another one would open a window as well.
            for _ in 0..2000 {
                assert!(try_lock(dir.path()).unwrap().is_none(), "nobody is collecting");
            }
            assert!(Gathering::join(dir.path(), &paths([2])).unwrap().is_none());
            drop(hold);
            assert_eq!(all.join().unwrap(), paths([1, 2]));
        });
    }

    #[test]
    fn notes_of_a_crashed_run_are_thrown_away() {
        let dir = tempfile::tempdir().unwrap();
        drop(Gathering::join(dir.path(), &paths([1])).unwrap());
        let note = fs::read_dir(dir.path()).unwrap();
        let note = note.map(|e| e.unwrap().path()).find(|p| p.extension().is_some()).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(120);
        File::options().write(true).open(&note).unwrap().set_modified(long_ago).unwrap();
        let gathering = Gathering::join(dir.path(), &paths([2])).unwrap().unwrap();
        assert_eq!(gathering.all(Duration::ZERO), paths([2]));
        assert!(!note.exists());
    }
}
