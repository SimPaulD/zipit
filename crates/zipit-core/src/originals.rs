//! Moves what was packed to the recycle bin, if nothing in it could be lost by that.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

use crate::scan::{ItemKind, Scan, ScanItem, list};
use crate::{Error, Progress, winfs};

/// What happened to the files that were packed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Originals {
    /// Nobody asked for anything else.
    #[default]
    Kept,
    /// They are in the recycle bin.
    Moved,
    /// They should have been moved. The reason fits after "because".
    KeptBecause(String),
    /// Windows moved only some of them, and stopped. The reason fits after "because".
    PartlyMoved { left: Vec<PathBuf>, reason: String },
}

/// Everything that was packed, as it was then.
pub(crate) struct Snapshot(HashMap<String, State>);

#[derive(PartialEq)]
enum State {
    File { size: u64, modified_ns: i64 },
    Dir,
    Link(String),
}

impl Snapshot {
    pub fn of(scan: &Scan) -> Self {
        Self(scan.items.iter().map(|item| (item.stored.clone(), State::of(item))).collect())
    }
}

impl State {
    fn of(item: &ScanItem) -> Self {
        match &item.kind {
            &ItemKind::File { size, .. } => Self::File { size, modified_ns: item.modified_ns },
            ItemKind::Dir => Self::Dir,
            ItemKind::Link { target, .. } => Self::Link(target.clone()),
        }
    }
}

/// Call this only once the archive is complete and was read back from the disk.
/// `room` tells how much fits into the recycle bin for a path, if it has one, and `recycle`
/// moves things there.
pub(crate) fn move_away(
    inputs: &[PathBuf],
    packed: Snapshot,
    archive: &[PathBuf],
    progress: &dyn Progress,
    room: &dyn Fn(&Path) -> Option<u64>,
    recycle: &dyn Fn(&[PathBuf]) -> io::Result<()>,
) -> Originals {
    let ToMove { paths, everything } = match check(inputs, packed, archive, progress, room) {
        Ok(to_move) => to_move,
        Err(reason) => return Originals::KeptBecause(reason),
    };
    let Err(e) = recycle(&paths) else { return Originals::Moved };
    let reason = format!("Windows couldn't move them: {e}");
    let is_there = |path: &PathBuf| path.symlink_metadata().is_ok();
    if everything.iter().all(is_there) {
        return Originals::KeptBecause(reason);
    }
    let left = paths.into_iter().filter(is_there).collect();
    Originals::PartlyMoved { left, reason }
}

#[derive(Debug)]
struct ToMove {
    paths: Vec<PathBuf>,
    /// Also what is inside.
    everything: Vec<PathBuf>,
}

/// What to move, or why that isn't safe.
fn check(
    inputs: &[PathBuf],
    mut packed: Snapshot,
    archive: &[PathBuf],
    progress: &dyn Progress,
    room: &dyn Fn(&Path) -> Option<u64>,
) -> Result<ToMove, String> {
    let real = |path: &Path| fs::canonicalize(path).map_err(|e| format!("{}: {e}", shown(path)));
    let archive = archive.iter().map(|path| real(path)).collect::<Result<Vec<_>, _>>()?;
    let mut paths: Vec<(PathBuf, PathBuf)> = Vec::new();
    for input in inputs {
        let path = std::path::absolute(input).map_err(|e| e.to_string())?;
        if path.symlink_metadata().is_ok_and(|meta| meta.is_symlink()) {
            return Err(format!("{} only leads to what was packed", shown(&path)));
        }
        let real = real(&path)?;
        if real.parent().is_none() {
            return Err("a whole drive can't be moved".to_owned());
        }
        if archive.iter().any(|archive| archive.starts_with(&real)) {
            return Err("the new archive is in the same folder".to_owned());
        }
        paths.push((path, real));
    }

    let now = list(inputs, &[], progress).map_err(|e| match e {
        Error::Cancelled => "you stopped it".to_owned(),
        e => e.to_string(),
    })?;
    if let Some(skipped) = now.skipped.first() {
        return Err(format!("{} wasn't packed: {}", shown(&skipped.path), skipped.reason));
    }
    for item in &now.items {
        match packed.0.remove(&item.stored) {
            Some(state) if state == State::of(item) => {}
            Some(_) => return Err(format!("{} has changed since", shown(&item.source))),
            None => return Err(format!("{} is new", shown(&item.source))),
        }
    }
    if let Some(gone) = packed.0.keys().min() {
        return Err(format!("{gone} is no longer there"));
    }

    // One inside another moves with it.
    let is_inside = |real: &Path| paths.iter().any(|(_, p)| p != real && real.starts_with(p));
    let mut to_move: Vec<PathBuf> = Vec::new();
    for (path, real) in &paths {
        if !is_inside(real) && !to_move.contains(path) {
            to_move.push(path.clone());
        }
    }
    let no_bin = "this drive has no recycle bin".to_owned();
    let room = to_move.iter().map(|path| room(path)).min().flatten().ok_or(no_bin)?;
    if now.total_bytes > room {
        return Err("they are too large for the recycle bin".to_owned());
    }
    // Windows moves one after the other, and would stop in the middle.
    let everything: Vec<_> = now.items.into_iter().map(|item| item.source).collect();
    for path in to_move.iter().chain(&everything) {
        winfs::can_be_moved(path).map_err(|e| match e.raw_os_error() {
            Some(winfs::IN_USE) => format!("{} is open in another program", shown(path)),
            _ => format!("{} can't be moved: {e}", shown(path)),
        })?;
    }
    Ok(ToMove { paths: to_move, everything })
}

fn shown(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (src, archive) = (dir.path().join("src"), dir.path().join("a.zipit"));
        fs::create_dir_all(src.join("sub")).unwrap();
        for name in ["one.txt", "sub/two.txt"] {
            fs::write(src.join(name), "text").unwrap();
        }
        fs::write(&archive, "archive").unwrap();
        (dir, src, archive)
    }

    /// Whatever goes wrong at the last moment, nobody is told that all is as before.
    #[test]
    fn it_says_if_only_some_were_moved() {
        let run = |recycle: &dyn Fn(&[PathBuf]) -> io::Result<()>| {
            let (_dir, src, archive) = setup();
            let inputs = [src.join("one.txt"), src.join("sub")];
            let packed = Snapshot::of(&scan(&inputs, &[], &()).unwrap());
            let room = |_: &Path| Some(u64::MAX);
            let result = move_away(&inputs, packed, &[archive], &(), &room, recycle);
            (result, src.join("sub"))
        };
        let fail = || Err(io::Error::other("no"));
        let reason = "Windows couldn't move them: no".to_owned();
        assert_eq!(run(&|_| fail()).0, Originals::KeptBecause(reason.clone()));
        let (result, sub) = run(&|paths| fs::remove_file(&paths[0]).and_then(|()| fail()));
        assert_eq!(result, Originals::PartlyMoved { left: vec![sub], reason: reason.clone() });
        // Also if it is something in a folder.
        let (result, sub) =
            run(&|paths| fs::remove_file(paths[1].join("two.txt")).and_then(|()| fail()));
        let left = vec![sub.with_file_name("one.txt"), sub];
        assert_eq!(result, Originals::PartlyMoved { left, reason });
        assert_eq!(run(&|_| Ok(())).0, Originals::Moved);
    }

    fn why(result: Result<ToMove, String>) -> String {
        result.unwrap_err()
    }

    #[test]
    fn whatever_changed_since_keeps_everything() {
        type Change = fn(&Path);
        let changes: [(Change, &str); 6] = [
            (|src| fs::write(src.join("one.txt"), "longer").unwrap(), "one.txt has changed since"),
            (
                |src| {
                    let date = std::time::SystemTime::UNIX_EPOCH;
                    zipit_testkit::set_modified(&src.join("sub/two.txt"), date);
                },
                "two.txt has changed since",
            ),
            (|src| fs::write(src.join("sub/new.txt"), "").unwrap(), "new.txt is new"),
            (|src| fs::create_dir(src.join("new")).unwrap(), "new is new"),
            (|src| fs::remove_file(src.join("one.txt")).unwrap(), "one.txt is no longer there"),
            (
                |src| {
                    fs::remove_file(src.join("one.txt")).unwrap();
                    fs::create_dir(src.join("one.txt")).unwrap();
                },
                "one.txt has changed since",
            ),
        ];
        for (change, want) in changes {
            let (_dir, src, archive) = setup();
            let inputs = [src.clone()];
            let packed = Snapshot::of(&scan(&inputs, &[], &()).unwrap());
            change(&src);
            let result = check(&inputs, packed, &[archive], &(), &|_| Some(u64::MAX));
            assert_eq!(why(result), want);
        }
    }

    #[test]
    fn only_where_there_is_room_in_a_recycle_bin() {
        let (_dir, src, archive) = setup();
        let inputs = [src.join("one.txt"), src.join("sub")];
        let result = |room: &dyn Fn(&Path) -> Option<u64>| {
            let packed = Snapshot::of(&scan(&inputs, &[], &()).unwrap());
            check(&inputs, packed, std::slice::from_ref(&archive), &(), room)
        };
        assert_eq!(result(&|_| Some(8)).unwrap().paths, inputs);
        assert_eq!(why(result(&|_| Some(7))), "they are too large for the recycle bin");
        assert_eq!(why(result(&|_| None)), "this drive has no recycle bin");
        let only_one = |path: &Path| path.ends_with("sub").then_some(u64::MAX);
        assert_eq!(why(result(&only_one)), "this drive has no recycle bin");
    }

    #[test]
    fn the_archive_itself_is_never_moved() {
        let (_dir, src, _) = setup();
        let archive = src.join("sub/a.zipit");
        let packed = Snapshot::of(&scan(std::slice::from_ref(&src), &[], &()).unwrap());
        fs::write(&archive, "archive").unwrap();
        // However the folder is written.
        for input in [src.clone(), src.join("sub/.."), src.to_string_lossy().to_uppercase().into()]
        {
            let packed = Snapshot(packed.0.keys().map(|k| (k.clone(), State::Dir)).collect());
            let archive = std::slice::from_ref(&archive);
            let result = check(&[input], packed, archive, &(), &|_| Some(u64::MAX));
            assert_eq!(why(result), "the new archive is in the same folder");
        }
    }

    /// Moving the folder first would make moving the file fail.
    #[test]
    fn a_file_inside_another_input_moves_with_it() {
        let (_dir, src, archive) = setup();
        let inputs = [src.join("sub/two.txt"), src.clone(), src.clone()];
        let packed = Snapshot::of(&scan(&inputs[..2], &[], &()).unwrap());
        let result = check(&inputs[..2], packed, &[archive], &(), &|_| Some(u64::MAX));
        assert_eq!(result.unwrap().paths, [src]);
    }
}
