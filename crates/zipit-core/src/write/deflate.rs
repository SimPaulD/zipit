//! Deflate in pieces, so that all cores can work on one file.

use flate2::{Compress, Compression, FlushCompress, Status};

use crate::{Error, Mode, Result};

/// How far back Deflate looks. That much of the piece before helps with the next one.
pub(super) const WINDOW: usize = 32 << 10;

/// Follows after the last piece.
pub(super) const END: [u8; 2] = [3, 0];

pub(super) fn level(mode: Mode) -> u32 {
    match mode {
        Mode::Fast => 2,
        Mode::Balanced => 8,
        Mode::Max => 9,
    }
}

/// Compresses what comes after the first `before` bytes, which the piece before holds.
/// Pieces can be joined. If this isn't the `last` one, another or [`END`] must follow.
pub(super) fn deflate(data: &[u8], before: usize, level: u32, last: bool) -> Result<Vec<u8>> {
    let failed = |e: &dyn ToString| Error::Compression(e.to_string());
    let (before, data) = data.split_at(before);
    let mut compressor = Compress::new(Compression::new(level), false);
    if !before.is_empty() {
        compressor.set_dictionary(before).map_err(|e| failed(&e))?;
    }
    let start = compressor.total_in();
    let mut packed = Vec::with_capacity(data.len() / 2 + 256);
    loop {
        let rest = &data[(compressor.total_in() - start) as usize..];
        let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
        let status = compressor.compress_vec(rest, &mut packed, flush).map_err(|e| failed(&e))?;
        let read_all = compressor.total_in() - start == data.len() as u64;
        let is_done = if last {
            status == Status::StreamEnd
        } else {
            // With no room left, there may be more to come.
            read_all && packed.len() < packed.capacity()
        };
        if is_done {
            return Ok(packed);
        }
        packed.reserve(packed.len().max(256));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn pieces_can_be_joined() {
        let text: Vec<u8> =
            (0..60_000u32).flat_map(|i| (i % 7919).to_string().into_bytes()).collect();
        let whole = deflate(&text, 0, 6, true).unwrap();
        for data in [text, zipit_testkit::noise("pieces", 300_000), vec![0; 300_000], vec![7]] {
            for level in [2, 8, 9] {
                let mut packed = Vec::new();
                for at in (0..data.len()).step_by(100_000) {
                    let from = at.saturating_sub(WINDOW);
                    let piece = &data[from..data.len().min(at + 100_000)];
                    packed.extend(deflate(piece, at - from, level, false).unwrap());
                }
                packed.extend(END);
                let mut back = Vec::new();
                flate2::read::DeflateDecoder::new(&packed[..]).read_to_end(&mut back).unwrap();
                assert!(back == data, "{} at {level}", data.len());
                if data.len() == 60_000 * 4 && level == 8 {
                    assert!(packed.len() < whole.len() * 101 / 100);
                }
            }
        }
    }
}
