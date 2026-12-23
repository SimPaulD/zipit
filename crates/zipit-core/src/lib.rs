//! The zipit engine: packs folders into `.zipit` archives and extracts them.

pub mod codec;
pub mod format;
mod error;
pub mod safe_path;
pub mod winfs;

pub use error::{Error, Result};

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
