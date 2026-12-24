//! Compresses, checks and decompresses one independent block.

use std::io::{self, Read, Write};

use lzma_rust2::{Lzma2Options, Lzma2Reader, Lzma2Writer};

use crate::{Error, Mode, Result};

/// How a block's bytes are stored. The numbers are part of the file format.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Store = 0,
    Zstd = 1,
    Lzma2 = 2,
}

pub struct PackedBlock {
    pub method: Method,
    pub data: Vec<u8>,
    pub raw_len: u32,
    /// First 16 bytes of the BLAKE3 hash of the original data.
    pub hash: [u8; 16],
}

const SAMPLE: usize = 64 << 10;

/// Told how many more bytes of a block are finished, about every 128 KB. Returning true
/// cancels the work.
pub type Step<'a> = &'a dyn Fn(u64) -> bool;

/// Compresses `raw` with the best method for `mode`, checked by decompressing it again.
pub fn compress_block(raw: &[u8], mode: Mode, step: Step) -> Result<PackedBlock> {
    if !shrinks(raw)? {
        return Ok(store_block(raw));
    }
    let (level, window) = mode.zstd();
    let packed = match mode {
        // Max compresses twice.
        Mode::Max => zstd_compress(raw, level, window, false, &|bytes| step(bytes / 2)),
        _ => zstd_compress(raw, level, window, false, step),
    }?;
    let zstd_len = packed.len();
    let mut candidates = vec![(Method::Zstd, packed)];
    if mode == Mode::Max {
        let packed = lzma_compress(raw, &|bytes| step(bytes / 2))?;
        if lzma_is_worth_it(zstd_len, packed.len()) {
            candidates.push((Method::Lzma2, packed));
        }
    }
    Ok(choose(raw, candidates))
}

impl Mode {
    /// The level, and how far back it looks as a power of 2.
    pub(crate) fn zstd(self) -> (i32, u32) {
        match self {
            Mode::Fast => (3, 22),
            Mode::Balanced => (17, 24),
            Mode::Max => (22, 26),
        }
    }
}

/// For a block that couldn't be compressed.
pub fn store_block(raw: &[u8]) -> PackedBlock {
    choose(raw, vec![])
}

/// Restores a block and confirms that it matches the original data.
pub fn decompress_block(method: u8, data: &[u8], raw_len: u32, hash: &[u8; 16]) -> Result<Vec<u8>> {
    let method = match method {
        0 => Method::Store,
        1 => Method::Zstd,
        2 => Method::Lzma2,
        _ => return Err(Error::NewerVersion),
    };
    let raw = unpack(method, data, raw_len as usize).map_err(|e| Error::damaged(e.to_string()))?;
    if raw.len() != raw_len as usize || short_hash(&raw) != *hash {
        return Err(Error::damaged("a block does not match its checksum"));
    }
    Ok(raw)
}

/// How many blocks can be packed at once without using more than `memory_limit`.
pub fn workers_for(mode: Mode, threads: usize, memory_limit: u64) -> usize {
    let per_worker: u64 = match mode {
        Mode::Fast => 32 << 20,
        Mode::Balanced => 192 << 20,
        Mode::Max => 1 << 30,
    };
    let fits = usize::try_from(memory_limit / per_worker).unwrap_or(usize::MAX);
    fits.clamp(1, threads.max(1))
}

pub(crate) fn short_hash(data: &[u8]) -> [u8; 16] {
    let mut short = [0; 16];
    short.copy_from_slice(&blake3::hash(data).as_bytes()[..16]);
    short
}

/// Takes the smallest candidate that restores `raw` exactly, or stores `raw` as it is.
fn choose(raw: &[u8], mut candidates: Vec<(Method, Vec<u8>)>) -> PackedBlock {
    candidates.sort_by_key(|(_, data)| data.len());
    let (method, data) = candidates
        .into_iter()
        .filter(|(_, data)| data.len() < raw.len())
        .find(|(method, data)| unpack(*method, data, raw.len()).is_ok_and(|back| back == raw))
        .unwrap_or_else(|| (Method::Store, raw.to_vec()));
    PackedBlock { method, data, raw_len: raw.len() as u32, hash: short_hash(raw) }
}

/// LZMA2 extracts more slowly, so it must beat zstd by more than 2%.
fn lzma_is_worth_it(zstd: usize, lzma: usize) -> bool {
    lzma * 100 < zstd * 98
}

/// Whether a quick pass saves at least 3%. Tries three samples before the whole block.
pub(crate) fn shrinks(raw: &[u8]) -> Result<bool> {
    let saves = |data: &[u8]| -> Result<bool> {
        let packed = zstd::bulk::compress(data, 1).map_err(failed)?;
        Ok(saves_enough(packed.len(), data.len()))
    };
    if raw.len() > 3 * SAMPLE {
        let middle = raw.len() / 2;
        let samples =
            [&raw[..SAMPLE], &raw[middle..middle + SAMPLE], &raw[raw.len() - SAMPLE..]].concat();
        if saves(&samples)? {
            return Ok(true);
        }
    }
    saves(raw)
}

/// Like `shrinks`, but also notices what repeats far away, such as two equal pictures.
pub(crate) fn shrinks_far(raw: &[u8]) -> Result<bool> {
    if shrinks(raw)? {
        return Ok(true);
    }
    struct Count(usize);
    impl Write for Count {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0 += data.len();
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut encoder = zstd::stream::write::Encoder::new(Count(0), 1).map_err(failed)?;
    // As far back as the start, but at most 128 MB.
    encoder.window_log((raw.len().max(1).ilog2() + 1).clamp(20, 27)).map_err(failed)?;
    encoder.long_distance_matching(true).map_err(failed)?;
    encoder.write_all(raw).map_err(failed)?;
    Ok(saves_enough(encoder.finish().map_err(failed)?.0, raw.len()))
}

fn saves_enough(packed: usize, raw: usize) -> bool {
    packed * 100 < raw * 97
}

pub(crate) fn zstd_compress(
    raw: &[u8],
    level: i32,
    window_log: u32,
    checksum: bool,
    step: Step,
) -> Result<Vec<u8>> {
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), level).map_err(failed)?;
    encoder.window_log(window_log).map_err(failed)?;
    encoder.include_checksum(checksum).map_err(failed)?;
    encoder.set_pledged_src_size(Some(raw.len() as u64)).map_err(failed)?;
    feed(&mut encoder, raw, step)?;
    encoder.finish().map_err(failed)
}

fn lzma_compress(raw: &[u8], step: Step) -> Result<Vec<u8>> {
    let mut options = Lzma2Options::with_preset(9);
    options.lzma_options.dict_size = lzma_dict_size(raw.len());
    let mut writer = Lzma2Writer::new(Vec::new(), options);
    feed(&mut writer, raw, step)?;
    writer.finish().map_err(failed)
}

/// Compresses in small steps, so that a slow block can be followed, and cancelled halfway.
pub(crate) fn feed(compressor: &mut impl Write, raw: &[u8], step: Step) -> Result<()> {
    let mut finished = 0;
    for piece in raw.chunks(128 << 10) {
        if step(finished) {
            return Err(Error::Cancelled);
        }
        compressor.write_all(piece).map_err(failed)?;
        finished = piece.len() as u64;
    }
    Ok(())
}

fn failed(e: io::Error) -> Error {
    Error::Compression(e.to_string())
}

/// Derived from the block size on both sides, so it is not stored.
fn lzma_dict_size(raw_len: usize) -> u32 {
    (raw_len as u32).max(4096)
}

fn unpack(method: Method, data: &[u8], raw_len: usize) -> io::Result<Vec<u8>> {
    match method {
        Method::Store => Ok(data.to_vec()),
        Method::Zstd => zstd::bulk::decompress(data, raw_len),
        Method::Lzma2 => {
            let mut raw = Vec::with_capacity(raw_len);
            Lzma2Reader::new(data, lzma_dict_size(raw_len), None)
                .take(raw_len as u64 + 1)
                .read_to_end(&mut raw)?;
            Ok(raw)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, Mode};

    fn compress_block(raw: &[u8], mode: Mode) -> Result<PackedBlock> {
        super::compress_block(raw, mode, &|_| false)
    }

    fn text(n: usize) -> Vec<u8> {
        b"level_01/texture_wall.dds;".iter().copied().cycle().take(n).collect()
    }

    fn noise(n: usize) -> Vec<u8> {
        let mut v = vec![0; n];
        blake3::Hasher::new().finalize_xof().fill(&mut v);
        v
    }

    #[test]
    fn every_mode_restores_exactly() {
        for mode in [Mode::Fast, Mode::Balanced, Mode::Max] {
            for raw in [vec![], vec![7], text(3_000_000), noise(300_000)] {
                let p = compress_block(&raw, mode).unwrap();
                let back = decompress_block(p.method as u8, &p.data, p.raw_len, &p.hash).unwrap();
                assert!(back == raw, "{mode:?}, {} bytes", raw.len());
            }
        }
    }

    #[test]
    fn data_that_wont_shrink_is_stored() {
        let p = compress_block(&noise(1_000_000), Mode::Max).unwrap();
        assert_eq!((p.method as u8, p.data.len()), (0, 1_000_000));
    }

    #[test]
    fn repetitive_data_shrinks_in_every_mode() {
        for mode in [Mode::Fast, Mode::Balanced, Mode::Max] {
            assert!(compress_block(&text(3_000_000), mode).unwrap().data.len() < 10_000);
        }
    }

    #[test]
    fn compressible_data_between_the_samples_is_noticed() {
        let mut raw = text(2_000_000);
        let (middle, end) = (raw.len() / 2, raw.len() - SAMPLE);
        for at in [0, middle, end] {
            raw[at..at + SAMPLE].copy_from_slice(&noise(SAMPLE));
        }
        assert!(compress_block(&raw, Mode::Fast).unwrap().data.len() < 300_000);
    }

    #[test]
    fn lzma2_restores_exactly() {
        for raw in [vec![], vec![7], text(5_000), text(3_000_000), noise(300_000)] {
            let packed = lzma_compress(&raw, &|_| false).unwrap();
            assert!(unpack(Method::Lzma2, &packed, raw.len()).unwrap() == raw);
        }
    }

    #[test]
    fn compression_stops_when_asked() {
        for mode in [Mode::Fast, Mode::Balanced, Mode::Max] {
            let result = super::compress_block(&text(3_000_000), mode, &|_| true);
            assert!(matches!(result, Err(Error::Cancelled)), "{mode:?}");
        }
    }

    #[test]
    fn wrong_bytes_length_or_method_are_errors() {
        let mut p = compress_block(&text(100_000), Mode::Fast).unwrap();
        let short = decompress_block(1, &p.data, p.raw_len - 1, &p.hash);
        assert!(matches!(short, Err(Error::Damaged(_))));
        let long = decompress_block(1, &p.data, p.raw_len + 1, &p.hash);
        assert!(matches!(long, Err(Error::Damaged(_))));
        let unknown = decompress_block(9, &p.data, p.raw_len, &p.hash);
        assert!(matches!(unknown, Err(Error::NewerVersion)));
        let mid = p.data.len() / 2;
        p.data[mid] ^= 1;
        let flipped = decompress_block(1, &p.data, p.raw_len, &p.hash);
        assert!(matches!(flipped, Err(Error::Damaged(_))));
    }

    #[test]
    fn a_candidate_that_fails_its_check_is_never_used() {
        let raw = text(100_000);
        let good = zstd::bulk::compress(&raw, 3).unwrap();
        let p = choose(&raw, vec![(Method::Zstd, good), (Method::Lzma2, vec![1, 2, 3])]);
        assert_eq!(p.method as u8, 1);
        let p = choose(&raw, vec![(Method::Zstd, vec![1, 2, 3])]);
        assert_eq!((p.method as u8, p.data), (0, raw));
    }

    #[test]
    fn zstd_wins_ties_within_two_percent() {
        assert!(!lzma_is_worth_it(1000, 980));
        assert!(lzma_is_worth_it(1000, 979));
    }

    #[test]
    fn workers_fit_the_memory_limit() {
        assert_eq!(workers_for(Mode::Fast, 16, 8 << 30), 16);
        assert_eq!(workers_for(Mode::Max, 16, 8 << 30), 8);
        assert_eq!(workers_for(Mode::Max, 16, 1), 1);
    }
}
