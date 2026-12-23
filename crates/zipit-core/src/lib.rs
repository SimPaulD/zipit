//! The zipit engine: packs folders into `.zipit` archives and extracts them.

pub mod builder;
pub mod codec;
mod error;
mod extract;
pub mod format;
mod pack;
pub mod safe_path;
pub mod scan;
pub mod sink;
pub mod winfs;

use std::path::PathBuf;

pub use error::{Error, Result};
pub use extract::{Archive, ExtractOptions, extract, test_archive};
pub use pack::{PackOptions, PackReport, pack};
pub use sink::{Existing, ExtractReport};

/// Lets a window or terminal follow long work and cancel it.
pub trait Progress: Sync {
    /// `done` of `total` original bytes are finished; `packed` is the archive's size so far.
    fn update(&self, _done: u64, _total: u64, _packed: u64) {}

    fn cancelled(&self) -> bool {
        false
    }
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
