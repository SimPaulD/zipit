//! The zipit engine: packs folders into `.zipit` archives and extracts them.

pub mod builder;
mod change;
pub mod checksum;
pub mod codec;
mod crypt;
pub mod drain;
mod error;
mod extract;
pub mod format;
pub mod names;
mod originals;
pub mod other;
mod pack;
mod program;
pub mod safe_path;
pub mod scan;
pub mod sink;
pub mod winfs;
pub mod words;
mod write;

use std::path::PathBuf;

pub use change::{CantChange, Changes, cant_change, change, check_changes};
pub use drain::{CantDrain, DrainPlan, Drained, Rest, drain, plan_drain};
pub use error::{Error, Result};
pub use extract::{Archive, ExtractOptions, extract, test_archive};
pub use originals::Originals;
pub use other::{Kind, NO_DATE, Password};
pub use pack::{PackOptions, PackReport, pack};
pub use program::starter;
pub use sink::{Existing, ExtractReport};
pub use write::PackKind;

/// Lets a window or terminal follow long work and cancel it.
pub trait Progress: Sync {
    /// `done` of `total` original bytes are finished; `packed` is the archive's size so far.
    fn update(&self, _done: u64, _total: u64, _packed: u64) {}

    /// Like `update`, but counts what is done of blocks that aren't finished yet, so it
    /// moves several times a second. Only called while packing, and from many threads.
    fn working(&self, _done: u64, _total: u64) {}

    /// The new archive is complete, and `done` of its `total` original bytes were read back.
    fn checking(&self, _done: u64, _total: u64) {}

    fn cancelled(&self) -> bool {
        false
    }
}

/// Fills `bytes` with what nobody can guess.
pub(crate) fn random(bytes: &mut [u8]) -> Result<()> {
    getrandom::fill(bytes).map_err(|e| std::io::Error::other(e.to_string()).into())
}

/// Long loops ask this regularly.
pub(crate) fn go_on(progress: &dyn Progress) -> Result<()> {
    if progress.cancelled() { Err(Error::Cancelled) } else { Ok(()) }
}

/// For callers that don't need progress.
impl Progress for () {}

/// Something that was left out, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

const MIB: usize = 1 << 20;

/// How hard to compress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Fast,
    Balanced,
    Max,
}

impl Mode {
    /// Most original bytes that go into one independent block.
    pub fn block_size(self) -> usize {
        match self {
            Mode::Fast => 4 * MIB,
            Mode::Balanced => 16 * MIB,
            Mode::Max => 64 * MIB,
        }
    }
}

fn all_cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

#[cfg(test)]
mod testing {
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Counts how often it is asked, and is cancelled from a certain time on.
    pub struct CancelAt {
        call: u32,
        asked: AtomicU32,
    }

    impl CancelAt {
        pub fn call(call: u32) -> Self {
            Self { call, asked: AtomicU32::new(0) }
        }
    }

    impl super::Progress for CancelAt {
        fn cancelled(&self) -> bool {
            self.asked.fetch_add(1, Ordering::SeqCst) + 1 >= self.call
        }
    }
}
