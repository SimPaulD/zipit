//! Extracting an archive and freeing the parts of it that aren't needed any more, for drives
//! that don't have enough space for the archive and its files at the same time.

use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::format::EntryKind;
use crate::names::another_folder;
use crate::other::parts::{Holder, Parts};
use crate::sink::{ExtractReport, Sink};
use crate::{
    Archive, Error, ExtractOptions, Kind, Progress, Result, Skipped, go_on, sink, test_archive,
    winfs,
};

pub(crate) mod note;
pub(crate) mod steps;

use note::{Found, Note};
use steps::{Ranges, Steps};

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

/// How far an archive is that wasn't extracted to its end.
#[derive(Clone, Debug, PartialEq)]
pub struct Rest {
    /// The folder's name once everything is done.
    pub dest: PathBuf,
    /// The folder with what is extracted already.
    pub part: PathBuf,
    /// Extracted bytes that are safe.
    pub done: u64,
    pub total: u64,
}

#[derive(Debug)]
pub struct Drained {
    pub report: ExtractReport,
    /// The new folder. Its name has a number if the one that was asked for got taken meanwhile.
    pub dest: PathBuf,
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
    // Every file has to come up exactly once, or it would be lost.
    let mut found = vec![false; archive.entries().len()];
    for &file in steps.list.iter().flat_map(|step| &step.files) {
        match found.get_mut(file) {
            Some(found) if !*found => *found = true,
            _ => return cant(CantDrain::Kind),
        }
    }
    let has_data = |i: usize| archive.entries()[i].file_size().is_some_and(|size| size > 0);
    if archive.kind() != Kind::Zipit && (0..found.len()).any(|i| has_data(i) && !found[i]) {
        return cant(CantDrain::Kind);
    }
    for path in Parts::open(archive.path())?.paths() {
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

/// Extracts everything into the new folder `dest`, and deletes the archive on the way.
///
/// First the whole archive is tested. If anything in it can't be extracted, nothing happens.
/// After that, `dest` is filled under another name, and what was extracted stays whatever
/// happens. Opened again, the archive then has a [`rest`](Archive::rest), and calling this
/// goes on with it. `dest` and `without_top` don't matter then.
pub fn drain(
    archive: &Archive,
    dest: &Path,
    without_top: bool,
    progress: &dyn Progress,
) -> Result<Drained> {
    drain_with(archive, dest, without_top, progress, &Settings::default())
}

/// What tests can change.
#[doc(hidden)]
pub struct Settings<'a> {
    pub round: u64,
    pub reserve: u64,
    /// Ends the run in this round, counted from 0, as if the PC was switched off.
    pub stop_at: Option<(usize, After)>,
    /// The free space before each round, instead of the real one.
    pub free: Option<&'a (dyn Fn(usize) -> u64 + Sync)>,
    /// As if Windows didn't let this user create links.
    pub no_links: bool,
    /// Called after each round.
    pub after_round: Option<&'a (dyn Fn(usize) + Sync)>,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum After {
    Files,
    Flush,
    Note,
    Free,
    /// In whichever round.
    Rename,
    LastNote,
}

impl Default for Settings<'_> {
    fn default() -> Self {
        Self {
            round: ROUND,
            reserve: RESERVE,
            stop_at: None,
            free: None,
            no_links: false,
            after_round: None,
        }
    }
}

impl Settings<'_> {
    fn stop(&self, round: usize, after: After) -> Result<()> {
        let is_end = matches!(after, After::Rename | After::LastNote);
        match self.stop_at {
            Some((at, what)) if what == after && (is_end || at == round) => Err(Error::Cancelled),
            _ => Ok(()),
        }
    }
}

#[doc(hidden)]
pub fn drain_with(
    archive: &Archive,
    dest: &Path,
    without_top: bool,
    progress: &dyn Progress,
    settings: &Settings,
) -> Result<Drained> {
    if archive.locked() {
        return Err(Error::PasswordNeeded);
    }
    let parts = Parts::open(archive.path())?;
    let first = parts.path();
    let old = archive.rest.as_deref().map(|(_, note)| note.clone());
    let (dest, without_top) = match &old {
        Some(note) => (note.dest(), note.without_top),
        None => (absolute(dest)?, without_top),
    };
    let steps = check(archive, &dest, without_top)?;
    let holder = parts.holder()?;
    // From here on, nobody else can write to it.
    let found = note_of(archive, first, &steps)?;
    if !holder.is(archive.origin().id) || found != old {
        return Err(Error::ChangedMeanwhile(first.to_path_buf()));
    }
    let run = Run { archive, frees: steps.frees(), steps, first, holder, progress, settings };
    let (report, dest) = match old {
        Some(note) if note.part().is_dir() => run.go_on(note)?,
        Some(note) if run.is_renamed(&note)? => (run.report(), note.dest()),
        // Nothing was freed yet, so this can start again.
        Some(note) if note.step == 0 => run.start(&dest, without_top)?,
        Some(note) => return Err(Error::Gone(note.part())),
        None => run.start(&dest, without_top)?,
    };
    // It can't be deleted as long as it is held.
    drop(run);
    // The first part has the note, so it goes last.
    for path in parts.paths().iter().rev() {
        winfs::patiently(Duration::from_secs(5), || winfs::remove(path))
            .map_err(|source| Error::Io { path: path.clone(), source })?;
    }
    Ok(Drained { report, dest })
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|source| Error::Io { path: path.to_path_buf(), source })
}

struct Run<'a> {
    archive: &'a Archive,
    steps: Steps,
    /// What can be freed after each step.
    frees: Vec<Vec<Range<u64>>>,
    /// The first part of the archive.
    first: &'a Path,
    holder: Holder,
    progress: &'a dyn Progress,
    settings: &'a Settings<'a>,
}

impl Run<'_> {
    fn start(&self, dest: &Path, without_top: bool) -> Result<(ExtractReport, PathBuf)> {
        // A folder in the way or too little space should be known before the long test.
        if dest.symlink_metadata().is_ok() {
            return Err(Error::OutputExists(dest.to_path_buf()));
        }
        self.has_space(0, 0, None, 0, dest)?;
        let damaged = test_archive(self.archive, &Checking(self.progress))?;
        if let Some(item) = damaged.into_iter().next() {
            return Err(Error::CantDrain(CantDrain::LeftOut(item)));
        }
        go_on(self.progress)?;
        let mut sink = self.sink(dest, None, without_top, 0)?;
        sink.try_link(!self.settings.no_links)?;
        self.remove_notes()?;
        let mut note = Note::new(about(self.archive, &self.steps), dest, sink.root(), without_top);
        self.holder.allow_freeing(true).map_err(|e| self.error(e))?;
        self.write(&mut note)?;
        let result = self.rounds(&mut sink, &mut note);
        if result.is_err() && note.step == 0 && self.settings.stop_at.is_none() {
            // Nothing is freed, so it is as if nothing had happened. If this fails, the note
            // leads back to the folder.
            let _ = self.remove_notes();
            let _ = self.holder.allow_freeing(false);
        }
        if self.settings.stop_at.is_some() {
            sink.keep();
        }
        result?;
        self.finish(sink, note)
    }

    fn go_on(&self, mut note: Note) -> Result<(ExtractReport, PathBuf)> {
        let from = usize::try_from(note.step).unwrap_or(usize::MAX);
        if note.unsure {
            self.is_there(from)?;
        }
        let part = note.part();
        let mut sink = self.sink(&note.dest(), Some(&part), note.without_top, from)?;
        self.holder.allow_freeing(true).map_err(|e| self.error(e))?;
        // It may have been stopped after the note and before this.
        self.free(&mut Ranges::default(), 0..from)?;
        self.rounds(&mut sink, &mut note)?;
        self.finish(sink, note)
    }

    /// Whether the next round is still in the archive. Otherwise a newer note was lost, and the
    /// files that came after this one must stay.
    fn is_there(&self, from: usize) -> Result<()> {
        let Some(round) = self.steps.rounds(from, self.settings.round).into_iter().next() else {
            return Ok(());
        };
        let ExtractOptions { threads, memory_limit, .. } = ExtractOptions::default();
        let limits = (threads, memory_limit);
        let quiet = Onward { progress: self.progress, before: 0, total: 0 };
        let steps = &self.steps.list[round];
        let read = self.archive.read_steps(steps, limits, &quiet, &|piece| match piece.data {
            Ok(_) => Ok(()),
            Err(reason) => Err(Error::damaged(reason)),
        });
        read.map_err(|error| match error {
            Error::Damaged(_) => Error::damaged(UNCLEAR),
            error => error,
        })
    }

    fn sink(
        &self,
        dest: &Path,
        part: Option<&Path>,
        without_top: bool,
        from: usize,
    ) -> Result<Sink<'_>> {
        let left = self.left(from);
        let mark = self.archive.web_mark().map(<[u8]>::to_vec);
        let entries = self.archive.entries();
        Sink::lasting(dest, part, entries, without_top, &left, mark, self.progress)
    }

    /// Extracts, makes that safe, notes it and frees that part of the archive, in this order.
    fn rounds(&self, sink: &mut Sink, note: &mut Note) -> Result<()> {
        let from = usize::try_from(note.step).unwrap_or(usize::MAX);
        let sizes = self.steps.list.iter().map(|step| step.writes);
        let total = sizes.clone().fold(0, u64::saturating_add);
        let mut done = sizes.take(from).fold(0, u64::saturating_add);
        let mut freed = Ranges::default();
        for range in self.frees[..from.min(self.frees.len())].iter().flatten() {
            freed.add(range.clone());
        }
        let mut too_early = sink.taken_too_early();
        let ExtractOptions { threads, memory_limit, .. } = ExtractOptions::default();
        for (number, round) in self.steps.rounds(from, self.settings.round).into_iter().enumerate()
        {
            go_on(self.progress)?;
            // The first time, the rest has to fit. Later, half of the reserve may be used up,
            // because this is only an estimate.
            let writes = self.steps.list[round.clone()].iter().map(|step| step.writes).sum::<u64>();
            let enough = (number > 0).then(|| writes.saturating_add(self.settings.reserve / 2));
            self.has_space(round.start, number, enough, too_early, sink.root())?;
            too_early = 0;
            let onward = Onward { progress: self.progress, before: done, total };
            let limits = (threads, memory_limit);
            let steps = &self.steps.list[round.clone()];
            let to = &*sink;
            self.archive.read_steps(steps, limits, &onward, &|piece| match piece.data {
                Ok(data) => to.write_at(piece.entry, piece.offset, data),
                // It was fine during the test, so the drive may be failing.
                Err(reason) => {
                    let path = &self.archive.entries()[piece.entry].path;
                    Err(Error::damaged(format!("{path}: {reason}")))
                }
            })?;
            if !sink.lacks(&self.left(round.end)) {
                return Err(Error::damaged("part of the data is missing"));
            }
            self.settings.stop(number, After::Files)?;
            sink.flush()?;
            self.settings.stop(number, After::Flush)?;
            note.step = round.end as u64;
            // If this fails, nobody knows whether the note is there.
            sink.keep();
            self.write(note)?;
            self.settings.stop(number, After::Note)?;
            self.free(&mut freed, round.clone())?;
            self.settings.stop(number, After::Free)?;
            done += writes;
            if let Some(after_round) = self.settings.after_round {
                after_round(number);
            }
        }
        Ok(())
    }

    fn finish(&self, sink: Sink, mut note: Note) -> Result<(ExtractReport, PathBuf)> {
        let part = sink.root().to_path_buf();
        let report = sink.finish_lasting()?;
        let mut dest = note.dest();
        if dest.symlink_metadata().is_ok() {
            // Somebody else took the name. The note has to know the new one first.
            dest = another_folder(&dest);
            note.set_dest(&dest);
            self.write(&mut note)?;
        }
        winfs::patiently(Duration::from_secs(5), || winfs::rename_new(&part, &dest))
            .map_err(|source| Error::Io { path: part.clone(), source })?;
        self.settings.stop(0, After::Rename)?;
        note.finished = true;
        self.write(&mut note)?;
        self.settings.stop(0, After::LastNote)?;
        Ok((report, dest))
    }

    /// Whether everything is done, except for deleting the archive.
    fn is_renamed(&self, note: &Note) -> Result<bool> {
        let dest = note.dest();
        if !dest.is_dir() {
            return Ok(false);
        }
        if !note.finished && note.step > 0 && note.step == self.steps.list.len() as u64 {
            let entries = self.archive.entries();
            Sink::is_complete(&dest, entries, note.without_top, self.progress)?;
            return Ok(true);
        }
        Ok(note.finished)
    }

    fn report(&self) -> ExtractReport {
        let sizes = self.archive.entries().iter().filter_map(|entry| entry.file_size());
        ExtractReport {
            files: sizes.clone().count() as u64,
            bytes: sizes.fold(0, u64::saturating_add),
            ..Default::default()
        }
    }

    /// How much of each file isn't extracted yet, if all steps before this one are done.
    fn left(&self, from: usize) -> impl Fn(usize) -> u64 + Sync {
        left_of(self.archive, &self.steps, from)
    }

    /// `too_early` is taken already by data that will be written again.
    fn has_space(
        &self,
        from: usize,
        round: usize,
        enough: Option<u64>,
        too_early: u64,
        folder: &Path,
    ) -> Result<()> {
        let Settings { round: most, reserve, free, .. } = *self.settings;
        let free = match free {
            Some(free) => free(round),
            None => free_near(folder)?.saturating_add(too_early),
        };
        if enough.is_some_and(|enough| free >= enough) {
            return Ok(());
        }
        let needed = self.steps.space(from, most, extra(self.archive)).saturating_add(reserve);
        let is_enough = enough.is_none() && free >= needed;
        if is_enough { Ok(()) } else { Err(Error::NotEnoughSpace { needed, free }) }
    }

    /// `freed` is what was freed before.
    fn free(&self, freed: &mut Ranges, steps: Range<usize>) -> Result<()> {
        let new: Vec<_> = self.frees[steps].iter().flatten().cloned().collect();
        for range in &new {
            freed.add(range.clone());
        }
        let mut last = 0..0;
        for range in new {
            // Windows only gives back whole units. One that was used up in pieces has to be
            // freed as a whole, and it may begin anywhere in one of several parts.
            let joined = freed.add(range.clone());
            let start = joined.start.max(range.start.saturating_sub(winfs::FREE_UNIT));
            let end = joined.end.min(range.end.saturating_add(winfs::FREE_UNIT));
            if start >= last.start && end <= last.end {
                continue;
            }
            last = start..end;
            self.holder.free(last.clone()).map_err(|e| self.error(e))?;
        }
        Ok(())
    }

    fn write(&self, note: &mut Note) -> Result<()> {
        note.write(self.first).map_err(|e| self.error(e))
    }

    fn remove_notes(&self) -> Result<()> {
        note::remove(self.first).map_err(|e| self.error(e))
    }

    fn error(&self, source: io::Error) -> Error {
        Error::Io { path: self.first.to_path_buf(), source }
    }
}

fn left_of(archive: &Archive, steps: &Steps, from: usize) -> impl Fn(usize) -> u64 + Sync + use<> {
    let entries = archive.entries();
    let sizes = entries.iter().map(|entry| entry.file_size().unwrap_or(0));
    let mut left: Vec<u64> = sizes.collect();
    if let Some((_, index)) = archive.own() {
        // `starts[n]` is the length of the first `n` chunks.
        let mut starts = vec![0u64];
        starts.extend(index.chunks.iter().scan(0, |sum, chunk| {
            *sum += u64::from(chunk.len);
            Some(*sum)
        }));
        let from = steps.list.get(from).map_or(index.chunks.len(), |step| step.chunks.start);
        for (left, entry) in left.iter_mut().zip(entries) {
            let EntryKind::File { runs, .. } = &entry.kind else { continue };
            let of = |run: &crate::format::Run| {
                let end = run.first as usize + run.count as usize;
                let first = (run.first as usize).max(from).min(end);
                starts.get(end).zip(starts.get(first)).map_or(0, |(end, first)| end - first)
            };
            *left = runs.iter().map(of).fold(0, u64::saturating_add);
        }
    } else {
        for &file in steps.list.iter().take(from).flat_map(|step| &step.files) {
            if let Some(left) = left.get_mut(file) {
                *left = 0;
            }
        }
    }
    move |entry| left.get(entry).copied().unwrap_or(0)
}

/// Tells archives apart, so that nobody goes on with another one.
fn about(archive: &Archive, steps: &Steps) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    let mut add = |number: u64| {
        hash.update(&number.to_le_bytes());
    };
    add(steps.list.len() as u64);
    for step in &steps.list {
        add(step.writes);
        add(step.files.len() as u64);
        step.files.iter().for_each(|&file| add(file as u64));
        step.needs.iter().for_each(|range| {
            add(range.start);
            add(range.end);
        });
    }
    for entry in archive.entries() {
        hash.update(&entry.file_size().unwrap_or(u64::MAX).to_le_bytes());
        hash.update(&(entry.path.len() as u64).to_le_bytes());
        hash.update(entry.path.as_bytes());
    }
    *hash.finalize().as_bytes()
}

/// The note of this archive, unless it is about another one that was in the same file.
fn note_of(archive: &Archive, first: &Path, steps: &Steps) -> Result<Option<Note>> {
    match read_note(first)? {
        Found::Nothing => Ok(None),
        Found::Unreadable => Err(Error::damaged(UNCLEAR)),
        Found::Note(note) if note.about != about(archive, steps) => Ok(None),
        Found::Note(note) if note.step > steps.list.len() as u64 => Err(Error::damaged(UNCLEAR)),
        Found::Note(mut note) => {
            note.follow(first).map_err(|source| Error::Io { path: first.to_path_buf(), source })?;
            Ok(Some(note))
        }
    }
}

const UNCLEAR: &str = "nobody can tell how much of it is extracted already";

fn read_note(first: &Path) -> Result<Found> {
    note::read(first).map_err(|source| Error::Io { path: first.to_path_buf(), source })
}

/// How far this archive is, if it was started.
pub(crate) fn rest_of(archive: &Archive, first: &Path) -> Result<Option<Box<(Rest, Note)>>> {
    if read_note(first)? == Found::Nothing {
        return Ok(None);
    }
    let Some(steps) = archive.steps()? else { return Ok(None) };
    let Some(note) = note_of(archive, first, &steps)? else { return Ok(None) };
    let sizes = steps.list.iter().map(|step| step.writes);
    let done = sizes.clone().take(usize::try_from(note.step).unwrap_or(usize::MAX));
    let sum = |sizes: &mut dyn Iterator<Item = u64>| sizes.fold(0, u64::saturating_add);
    let (done, total) = (sum(&mut { done }), sum(&mut { sizes }));
    Ok(Some(Box::new((Rest { dest: note.dest(), part: note.part(), done, total }, note))))
}

/// The test before the start.
struct Checking<'a>(&'a dyn Progress);

impl Progress for Checking<'_> {
    fn update(&self, done: u64, total: u64, _: u64) {
        self.0.checking(done, total);
    }
    fn cancelled(&self) -> bool {
        self.0.cancelled()
    }
}

/// A round, as a part of the whole.
struct Onward<'a> {
    progress: &'a dyn Progress,
    before: u64,
    total: u64,
}

impl Progress for Onward<'_> {
    fn update(&self, done: u64, _: u64, packed: u64) {
        self.progress.update(self.before.saturating_add(done).min(self.total), self.total, packed);
    }
    fn cancelled(&self) -> bool {
        self.progress.cancelled()
    }
}

/// Only for tests.
#[doc(hidden)]
pub mod testing {
    use super::*;

    /// For each step its files, what it needs and what can be freed after it.
    pub type Step = (Vec<usize>, Vec<Range<u64>>, Vec<Range<u64>>);

    /// How many steps are safe.
    pub fn steps_done(archive: &Archive) -> Option<usize> {
        archive.rest.as_deref().map(|(_, note)| note.step as usize)
    }

    pub fn steps_of(archive: &Archive) -> Result<Option<Vec<Step>>> {
        let Some(steps) = archive.steps()? else { return Ok(None) };
        let frees = steps.frees();
        let each = steps.list.into_iter().zip(frees);
        Ok(Some(each.map(|(step, frees)| (step.files, step.needs, frees)).collect()))
    }
}
