//! What to unpack in which order, and which parts of the archive nobody needs after that.
// Places in a file, not the numbers in them.
#![allow(clippy::single_range_in_vec_init)]

use std::collections::BTreeMap;
use std::ops::Range;

use crate::format::{EntryKind, Index};
use crate::winfs::FREE_UNIT;

/// The parts of an extraction, in the order in which they happen.
#[derive(Debug, Default)]
pub(crate) struct Steps {
    pub list: Vec<Step>,
    /// Bytes of the archive that must stay, because it couldn't be opened without them.
    pub keep: Vec<Range<u64>>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Step {
    /// The files whose data it has. Empty for a `.zipit`.
    pub files: Vec<usize>,
    /// Only for a `.zipit`: neighbouring chunks of one block.
    pub chunks: Range<usize>,
    /// Bytes of the archive.
    pub needs: Vec<Range<u64>>,
    /// Extracted bytes. Data that several files share counts for each of them.
    pub writes: u64,
}

impl Steps {
    /// Of a `.zipit` of this length, whose list of files starts at `list_at`.
    pub fn of_zipit(index: &Index, list_at: u64, len: u64) -> Self {
        // How many files use a chunk is the sum of all changes up to it.
        let mut changes = vec![0i64; index.chunks.len() + 1];
        for entry in &index.entries {
            let EntryKind::File { runs, .. } = &entry.kind else { continue };
            for run in runs {
                let end = (run.first as usize).saturating_add(run.count as usize);
                changes[(run.first as usize).min(index.chunks.len())] += 1;
                changes[end.min(index.chunks.len())] -= 1;
            }
        }
        let (mut list, mut at, mut users) = (Vec::new(), 0, 0);
        for group in index.chunks.chunk_by(|a, b| a.block == b.block) {
            let chunks = at..at + group.len();
            let mut writes = 0u64;
            for (chunk, change) in group.iter().zip(&changes[chunks.clone()]) {
                users += change;
                let users = u64::try_from(users).unwrap_or(0);
                writes = writes.saturating_add(users.saturating_mul(chunk.len.into()));
            }
            let block = index.blocks.get(group[0].block as usize);
            let needs = block.map(|b| b.offset..b.offset.saturating_add(b.packed_len.into()));
            at = chunks.end;
            list.push(Step {
                chunks,
                needs: needs.into_iter().collect(),
                writes,
                ..Step::default()
            });
        }
        let start = crate::format::LOCKED_START as u64;
        Self { list, keep: vec![0..start.min(len), list_at.min(len)..len] }
    }

    /// For each step, what may be freed once it and all before it are done.
    pub fn frees(&self) -> Vec<Vec<Range<u64>>> {
        let mut needed = Ranges::default();
        for range in &self.keep {
            needed.add(range.clone());
        }
        let mut all: Vec<_> = self
            .list
            .iter()
            .rev()
            .map(|step| {
                let free = step.needs.iter().flat_map(|range| needed.missing_in(range.clone()));
                let free: Vec<_> = free.collect();
                for range in &step.needs {
                    needed.add(range.clone());
                }
                free
            })
            .collect();
        all.reverse();
        all
    }

    /// Groups the steps from this one on, so that each group writes at most `most` bytes, or
    /// is a single step.
    pub fn rounds(&self, from: usize, most: u64) -> Vec<Range<usize>> {
        let mut rounds: Vec<Range<usize>> = Vec::new();
        let mut size = 0u64;
        for (number, step) in self.list.iter().enumerate().skip(from) {
            size = size.saturating_add(step.writes);
            match rounds.last_mut() {
                Some(round) if size <= most => round.end = number + 1,
                _ => {
                    rounds.push(number..number + 1);
                    size = step.writes;
                }
            }
        }
        rounds
    }

    /// How much space the rest takes at its worst moment, if steps `..from` are done. The
    /// files together take `extra` more bytes on the drive than they have.
    pub fn space(&self, from: usize, most: u64, extra: u64) -> u64 {
        let frees = self.frees();
        let total: u64 = self.list.iter().map(|step| step.writes).fold(0, u64::saturating_add);
        let mut freed = Ranges::default();
        let mut free = |steps: Range<usize>| {
            for range in frees[steps].iter().flatten() {
                freed.add(range.clone());
            }
            freed.units * FREE_UNIT
        };
        let before = free(0..from.min(self.list.len()));
        let (mut written, mut back, mut worst) = (0u64, 0u64, 0u64);
        for round in self.rounds(from, most) {
            for step in &self.list[round.clone()] {
                let share = u128::from(extra) * u128::from(step.writes) / u128::from(total.max(1));
                let share = u64::try_from(share).unwrap_or(u64::MAX);
                written = written.saturating_add(step.writes).saturating_add(share);
            }
            worst = worst.max(written.saturating_sub(back));
            back = free(round) - before;
        }
        // Folders and empty files take space too.
        if total == 0 { extra } else { worst }
    }
}

/// Places in a file. Neighbours are joined.
#[derive(Default)]
pub(crate) struct Ranges {
    /// Each start and end.
    all: BTreeMap<u64, u64>,
    /// How many whole units of [`FREE_UNIT`] are inside.
    pub units: u64,
}

impl Ranges {
    /// Returns the joined range that this one is a part of now.
    pub fn add(&mut self, range: Range<u64>) -> Range<u64> {
        if range.is_empty() {
            return range;
        }
        let mut joined = range;
        while let Some((&start, &end)) = self.all.range(..=joined.end).next_back() {
            if end < joined.start {
                break;
            }
            self.all.remove(&start);
            self.units -= units(start..end);
            joined = joined.start.min(start)..joined.end.max(end);
        }
        self.all.insert(joined.start, joined.end);
        self.units += units(joined.clone());
        joined
    }

    /// The parts of `range` that aren't in here.
    fn missing_in(&self, range: Range<u64>) -> Vec<Range<u64>> {
        let mut missing = Vec::new();
        let mut at = range.start;
        let first = self.all.range(..=range.start).next_back();
        let others = self.all.range(range.start.saturating_add(1)..);
        for (&start, &end) in first.into_iter().chain(others) {
            if start >= range.end {
                break;
            }
            if at < start {
                missing.push(at..start);
            }
            at = at.max(end);
        }
        if at < range.end {
            missing.push(at..range.end);
        }
        missing
    }
}

fn units(range: Range<u64>) -> u64 {
    (range.end / FREE_UNIT).saturating_sub(range.start.div_ceil(FREE_UNIT))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    fn step(needs: &[Range<u64>], writes: u64) -> Step {
        Step { needs: needs.to_vec(), writes, ..Step::default() }
    }

    #[test]
    fn what_a_later_step_needs_stays() {
        let needs: [&[Range<u64>]; 4] = [&[0..100, 200..300], &[50..150], &[200..250], &[300..400]];
        let list: Vec<_> = needs.iter().map(|needs| step(needs, 1)).collect();
        let steps = Steps { list, keep: Vec::new() };
        let frees: [&[Range<u64>]; 4] = [&[0..50, 250..300], &[50..150], &[200..250], &[300..400]];
        assert_eq!(steps.frees(), frees);
        let steps = Steps { keep: vec![0..10, 380..500], ..steps };
        let frees: [&[Range<u64>]; 4] = [&[10..50, 250..300], &[50..150], &[200..250], &[300..380]];
        assert_eq!(steps.frees(), frees);
    }

    #[test]
    fn rounds_hold_a_gigabyte_or_one_step() {
        let list = [600, 300, 200, 3000, 10].map(|size| step(&[], size * MIB)).into();
        let steps = Steps { list, keep: Vec::new() };
        assert_eq!(steps.rounds(0, GIB), [0..2, 2..3, 3..4, 4..5]);
        assert_eq!(steps.rounds(1, GIB), [1..3, 3..4, 4..5]);
        assert!(steps.rounds(5, GIB).is_empty());
    }

    #[test]
    fn needed_space_is_the_worst_moment() {
        let half = GIB / 2;
        let list = (0..10).map(|n| step(&[n * half..(n + 1) * half], GIB)).collect();
        let steps = Steps { list, keep: Vec::new() };
        assert_eq!(steps.space(0, GIB, 0), GIB + 9 * half);
        assert_eq!(steps.space(0, GIB, 10), GIB + 9 * half + 10);
        assert_eq!(steps.space(4, GIB, 0), GIB + 5 * half);
        assert_eq!(steps.space(10, GIB, 0), 0);
        // Pieces smaller than a unit give nothing back until they are joined.
        let list = (0..64).map(|n| step(&[n * 1024..(n + 1) * 1024], MIB)).collect();
        let steps = Steps { list, keep: Vec::new() };
        assert_eq!(steps.space(0, MIB, 0), 64 * MIB);
    }

    #[test]
    fn ranges_are_joined() {
        let mut ranges = Ranges::default();
        assert_eq!(ranges.add(10..20), 10..20);
        assert_eq!(ranges.add(30..40), 30..40);
        assert_eq!(ranges.add(50..60), 50..60);
        assert_eq!(ranges.missing_in(0..100), [0..10, 20..30, 40..50, 60..100]);
        assert!(ranges.missing_in(12..18).is_empty());
        assert_eq!(ranges.missing_in(15..35), [20..30]);
        assert_eq!(ranges.add(20..35), 10..40);
        assert_eq!(ranges.add(5..100), 5..100);
        assert_eq!(ranges.add(7..7), 7..7);
        assert_eq!(ranges.all.len(), 1);
        assert_eq!((ranges.add(0..FREE_UNIT - 1), ranges.units), (0..FREE_UNIT - 1, 0));
        ranges.add(FREE_UNIT - 1..2 * FREE_UNIT);
        assert_eq!(ranges.units, 2);
    }
}
