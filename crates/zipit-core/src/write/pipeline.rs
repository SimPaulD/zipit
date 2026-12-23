//! One thread reads, many compress, one writes in order.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use crossbeam_channel::bounded;

use crate::{Error, Progress, Result};

/// Asked regularly during long work; returning true cancels it.
pub(super) type Stop<'a> = &'a (dyn Fn() -> bool + Sync);

/// Hands on a job. The number says how many bytes of the input had been read by then.
pub(super) type Emit<'a, T> = &'a mut dyn FnMut(T, u64) -> Result<()>;

/// `read` makes the jobs, `work` does them on `workers` threads, and `write` gets the results
/// in the order of the jobs, each with the number that came with its job. At most twice as
/// many jobs as there are workers exist at any time.
pub(super) fn run<T: Send, R: Send, P>(
    (total, workers): (u64, usize),
    progress: &dyn Progress,
    read: impl FnOnce(Emit<T>, Stop) -> Result<P>,
    work: impl Fn(T, &Part) -> Result<R> + Sync,
    mut write: impl FnMut(R, u64) -> Result<()> + Send,
) -> Result<P> {
    let failed = AtomicBool::new(false);
    let stop = || failed.load(Ordering::Relaxed) || progress.cancelled();
    let working = Working { done: AtomicU64::new(0), total, stop: &stop, progress };

    struct Job<T> {
        number: u64,
        job: T,
        read: u64,
        /// How much was read since the job before.
        share: u64,
    }
    let (job_tx, job_rx) = bounded::<Job<T>>(workers);
    let (done_tx, done_rx) = bounded(workers);
    // One permit per job in flight. Without them, results would pile up in memory behind
    // one that is slow to compress.
    let (permit_tx, permit_rx) = bounded::<()>(2 * workers);
    for _ in 0..2 * workers {
        let _ = permit_tx.send(());
    }

    thread::scope(|s| {
        for _ in 0..workers {
            let worker = thread::Builder::new().name("zipit packer".to_owned());
            let (job_rx, done_tx) = (job_rx.clone(), done_tx.clone());
            let (working, work) = (&working, &work);
            let run = move || {
                for Job { number, job, read, share } in job_rx {
                    let part = Part { working, share, added: Cell::new(0) };
                    // A crash in a compressor must not leave the others waiting forever.
                    let crashed = |_| Err(Error::Compression("the compressor crashed".into()));
                    let result =
                        catch_unwind(AssertUnwindSafe(|| work(job, &part))).unwrap_or_else(crashed);
                    part.report(share);
                    if done_tx.send((number, read, result)).is_err() {
                        break;
                    }
                }
            };
            worker.spawn_scoped(s, run)?;
        }
        drop((job_rx, done_tx));
        let failed = &failed;
        let writer = s.spawn(move || {
            let write_all = || {
                let (mut waiting, mut next) = (BTreeMap::new(), 0);
                for (number, read, result) in done_rx {
                    waiting.insert(number, (read, result?));
                    while let Some((read, result)) = waiting.remove(&next) {
                        next += 1;
                        write(result, read)?;
                        // The reader may already have finished and stopped listening.
                        let _ = permit_tx.send(());
                    }
                }
                Ok(())
            };
            let written = write_all();
            if written.is_err() {
                failed.store(true, Ordering::Relaxed);
            }
            written
        });
        let (mut number, mut before) = (0, 0);
        let mut emit = |job: T, read: u64| {
            // Either channel closes only when the writer has given up.
            permit_rx.recv().map_err(|_| Error::Cancelled)?;
            if stop() {
                return Err(Error::Cancelled);
            }
            let share = read.saturating_sub(std::mem::replace(&mut before, read));
            let job = Job { number, job, read, share };
            number += 1;
            job_tx.send(job).map_err(|_| Error::Cancelled)
        };
        let read = read(&mut emit, &stop);
        // Lets the workers finish.
        drop(job_tx);
        let written: Result<()> =
            writer.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        // When writing fails, reading stops too; the writer knows the real reason.
        written?;
        read
    })
}

/// Adds up what all workers have done, including unfinished jobs.
struct Working<'a> {
    done: AtomicU64,
    total: u64,
    stop: Stop<'a>,
    progress: &'a dyn Progress,
}

/// One job's part of the work.
pub(super) struct Part<'a> {
    working: &'a Working<'a>,
    share: u64,
    /// How much of `share` is counted already.
    added: Cell<u64>,
}

impl Part<'_> {
    /// Says that `done` of `size` bytes are finished. They can differ from what was read,
    /// because a block lacks what was already in the archive. Returns true to cancel.
    pub fn done(&self, done: u64, size: u64) -> bool {
        let part = u128::from(self.share) * u128::from(done.min(size)) / u128::from(size.max(1));
        self.report(part as u64);
        (self.working.stop)()
    }

    fn report(&self, part: u64) {
        let new = part.saturating_sub(self.added.get());
        if new > 0 {
            self.added.set(part);
            let Working { done, total, progress, .. } = self.working;
            let done = done.fetch_add(new, Ordering::Relaxed) + new;
            progress.working(done.min(*total), *total);
        }
    }
}
