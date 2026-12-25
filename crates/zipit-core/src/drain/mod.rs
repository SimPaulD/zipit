//! Extracting an archive and freeing the parts of it that aren't needed any more, for drives
//! that don't have enough space for the archive and its files at the same time.

use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::{Archive, Error, Kind, Result, Skipped, sink, winfs};

pub(crate) mod steps;

use steps::Steps;

/// Why an archive can't be freed while it is extracted.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum CantDrain {
    #[error("this type is one stream, so nobody could go on after an interruption")]
    Stream,
    #[error("this isn't possible for this type yet")]
    Kind,
    #[error("this archive is a program")]
    Program,
    /// It would be lost with the archive.
    #[error("{} can't be extracted: {}", .0.path.display(), .0.reason)]
    LeftOut(Skipped),
    #[error("the archive is on another drive")]
    OtherDrive,
    #[error("this drive can't free parts of a file")]
    Drive,
    #[error("this archive has a second name on the drive, and would be gone there too")]
    OtherNames,
    #[error("this archive is in a folder that is kept online too")]
    Cloud,
    #[error("this archive is read-only")]
    ReadOnly,
}

/// How much has to fit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrainPlan {
    /// The free space it takes at its worst moment, and some to spare.
    pub needed: u64,
    pub free: u64,
}

/// Bytes that are extracted before the archive is freed again.
const ROUND: u64 = 1 << 30;
/// Stays free on the drive.
const RESERVE: u64 = 256 << 20;
/// What Windows notes about a file or folder.
const RECORD: u64 = 1 << 10;
const CLUSTER: u64 = 4 << 10;

/// Finds out whether this archive can be freed while it is extracted into the new folder
/// `dest`, and how much space that takes. Changes nothing.
pub fn plan_drain(archive: &Archive, dest: &Path, without_top: bool) -> Result<DrainPlan> {
    let steps = check(archive, dest, without_top)?;
    let needed = steps.space(0, ROUND, extra(archive)).saturating_add(RESERVE);
    Ok(DrainPlan { needed, free: free_near(dest)? })
}

/// What the files take on the drive beyond their size.
fn extra(archive: &Archive) -> u64 {
    let of = |size: u64| (size.div_ceil(CLUSTER) * CLUSTER - size).saturating_add(RECORD);
    archive.entries().iter().map(|entry| of(entry.file_size().unwrap_or(0))).sum()
}

/// The free space where this folder is or will be.
fn free_near(folder: &Path) -> Result<u64> {
    let folder = std::path::absolute(folder)?;
    let there = existing(&folder);
    winfs::free_space(there).map_err(|source| Error::Io { path: there.to_path_buf(), source })
}

fn existing(folder: &Path) -> &Path {
    folder.ancestors().find(|folder| folder.is_dir()).unwrap_or(folder)
}

fn check(archive: &Archive, dest: &Path, without_top: bool) -> Result<Steps> {
    let cant = |why| Err(Error::CantDrain(why));
    let steps = match archive.steps()? {
        _ if archive.origin().is_program => return cant(CantDrain::Program),
        Some(steps) => steps,
        None if is_stream(archive.kind()) => return cant(CantDrain::Stream),
        None => return cant(CantDrain::Kind),
    };
    let dest = std::path::absolute(dest)?;
    let first = match archive.left_out().first() {
        Some(item) => Some(item.clone()),
        None => sink::first_problem(&dest, archive.entries(), without_top)?,
    };
    if let Some(item) = first {
        return cant(CantDrain::LeftOut(item));
    }
    let paths = archive.part_paths()?;
    for path in &paths {
        let file = File::open(path).map_err(|source| Error::Io { path: path.clone(), source })?;
        if let Some(why) = cant_free(path, &file, &dest)? {
            return cant(why);
        }
    }
    Ok(steps)
}

fn cant_free(path: &Path, file: &File, dest: &Path) -> io::Result<Option<CantDrain>> {
    /// Marks of files that a program like OneDrive looks after.
    const ONLINE: u32 = 0x400 | 0x1000 | 0x4_0000 | 0x8_0000 | 0x10_0000 | 0x40_0000;
    let attributes = path.symlink_metadata()?.file_attributes();
    let path = std::path::absolute(path)?;
    let online = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"];
    let online = online.iter().filter_map(std::env::var_os).map(PathBuf::from);
    let mut online = online.filter(|folder| !folder.as_os_str().is_empty());
    Ok(if attributes & ONLINE != 0 || online.any(|folder| path.starts_with(folder)) {
        Some(CantDrain::Cloud)
    } else if attributes & winfs::READONLY != 0 {
        Some(CantDrain::ReadOnly)
    } else if winfs::other_names(file)? > 0 {
        Some(CantDrain::OtherNames)
    } else if !winfs::same_drive(&path, existing(dest))? {
        Some(CantDrain::OtherDrive)
    } else if !winfs::can_free(&path)? {
        Some(CantDrain::Drive)
    } else {
        None
    })
}

fn is_stream(kind: Kind) -> bool {
    use Kind::*;
    matches!(kind, Gz | Bz2 | Xz | Zst | Lz4 | Br | Lz | Z | Lzma)
}

/// Only for tests.
#[doc(hidden)]
pub mod testing {
    use std::ops::Range;

    use super::*;

    /// For each step its files, what it needs and what can be freed after it.
    pub type Step = (Vec<usize>, Vec<Range<u64>>, Vec<Range<u64>>);

    pub fn steps_of(archive: &Archive) -> Result<Option<Vec<Step>>> {
        let Some(steps) = archive.steps()? else { return Ok(None) };
        let frees = steps.frees();
        let each = steps.list.into_iter().zip(frees);
        Ok(Some(each.map(|(step, frees)| (step.files, step.needs, frees)).collect()))
    }
}
