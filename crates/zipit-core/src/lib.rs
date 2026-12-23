//! The zipit engine: packs folders into `.zipit` archives and extracts them.

pub mod builder;
pub mod codec;
pub mod format;
mod error;
pub mod safe_path;
pub mod scan;
pub mod winfs;

use std::path::PathBuf;

pub use error::{Error, Result};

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
