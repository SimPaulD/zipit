//! LZX and XPRESS, two methods that only Microsoft's own archives use.
//!
//! Both replace what was there before by a length and a distance, and write that with codes
//! of 1 to 16 bits. Their bits come in units of 16.

/// The data makes no sense.
#[derive(Debug)]
pub(super) struct Wrong;

type Result<T> = std::result::Result<T, Wrong>;

struct Bits<'a> {
    data: &'a [u8],
    /// Where the next unit is.
    at: usize,
    /// The next bits, from the top. There are always at least 16, or zeros after the end.
    next: u32,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], at: usize) -> Self {
        let mut bits = Self { data, at, next: 0, count: 0 };
        bits.load();
        bits.load();
        bits
    }

    fn load(&mut self) {
        let unit = self.data.get(self.at..).and_then(|rest| rest.first_chunk());
        let unit = unit.map_or(0, |unit| u16::from_le_bytes(*unit));
        self.next |= u32::from(unit) << (16 - self.count);
        (self.at, self.count) = (self.at + 2, self.count + 16);
    }

    /// Whether more was read than there is.
    fn is_over(&self) -> bool {
        self.at.saturating_sub(self.count as usize / 8) > self.data.len().next_multiple_of(2)
    }

    /// Up to 16.
    fn skip(&mut self, count: u32) {
        self.next = self.next.checked_shl(count).unwrap_or(0);
        self.count -= count;
        if self.count < 16 {
            self.load();
        }
    }

    /// Up to 17.
    fn read(&mut self, count: u32) -> u32 {
        if count > 16 {
            let high = self.read(count - 16);
            return high << 16 | self.read(16);
        }
        let value = self.next.checked_shr(32 - count).unwrap_or(0);
        self.skip(count);
        value
    }

    /// A single byte, which stands between the units.
    fn byte(&mut self) -> Result<u8> {
        let byte = *self.data.get(self.at).ok_or(Wrong)?;
        self.at += 1;
        Ok(byte)
    }
}

const FAST: u32 = 10;
const LONGEST: usize = 16;

/// Finds the symbol that a code stands for.
struct Codes {
    /// For codes up to [`FAST`] bits, by the next bits: the symbol, and the length in the
    /// lowest 4 bits.
    fast: Vec<u16>,
    /// By length: the first code, how many there are, and where their symbols start.
    longer: [(u32, u32, u32); LONGEST + 1],
    symbols: Vec<u16>,
}

impl Codes {
    fn new(lengths: &[u8]) -> Result<Self> {
        let mut counts = [0u32; LONGEST + 1];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        counts[0] = 0;
        let mut codes =
            Self { fast: vec![0; 1 << FAST], longer: [(0, 0, 0); LONGEST + 1], symbols: vec![] };
        let (mut code, mut start) = (0, 0);
        for (length, &count) in counts.iter().enumerate().skip(1) {
            code <<= 1;
            codes.longer[length] = (code, count, start);
            (code, start) = (code + count, start + count);
            if code > 1 << length {
                return Err(Wrong);
            }
        }
        codes.symbols = vec![0; start as usize];
        let mut next = codes.longer;
        for (symbol, &length) in lengths.iter().enumerate().filter(|&(_, &length)| length > 0) {
            let (code, _, place) = &mut next[usize::from(length)];
            codes.symbols[*place as usize] = symbol as u16;
            let length = u32::from(length);
            if length <= FAST {
                let free = FAST - length;
                let from = (*code << free) as usize;
                codes.fast[from..from + (1 << free)].fill((symbol as u16) << 4 | length as u16);
            }
            (*code, *place) = (*code + 1, *place + 1);
        }
        Ok(codes)
    }

    fn read(&self, bits: &mut Bits) -> Result<usize> {
        let found = self.fast[(bits.next >> (32 - FAST)) as usize];
        if found != 0 {
            bits.skip(u32::from(found & 15));
            return Ok(usize::from(found >> 4));
        }
        for length in FAST + 1..=LONGEST as u32 {
            let (first, count, start) = self.longer[length as usize];
            let code = bits.next >> (32 - length);
            if (first..first + count).contains(&code) {
                bits.skip(length);
                return Ok(self.symbols[(start + code - first) as usize].into());
            }
        }
        Err(Wrong)
    }
}

/// Repeats what is `distance` before the end. The two may overlap.
fn repeat(out: &mut Vec<u8>, distance: usize, len: usize) -> Result<()> {
    let from = out.len().checked_sub(distance).filter(|_| distance > 0).ok_or(Wrong)?;
    if distance >= len {
        out.extend_from_within(from..from + len);
    } else {
        for at in from..from + len {
            out.push(out[at]);
        }
    }
    Ok(())
}

/// Decompresses one block of XPRESS, which is on its own.
pub(super) fn xpress(data: &[u8], size: usize) -> Result<Vec<u8>> {
    const LENGTHS: usize = 256;
    let lengths = data.get(..LENGTHS).ok_or(Wrong)?;
    let lengths: Vec<_> = lengths.iter().flat_map(|two| [two & 15, two >> 4]).collect();
    let codes = Codes::new(&lengths)?;
    let mut bits = Bits::new(data, LENGTHS);
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let symbol = codes.read(&mut bits)?;
        if symbol < 256 {
            out.push(symbol as u8);
            continue;
        }
        let mut len = symbol & 15;
        if len == 15 {
            len += usize::from(bits.byte()?);
            if len == 15 + 255 {
                len = usize::from(u16::from_le_bytes([bits.byte()?, bits.byte()?]));
            }
        }
        let distance = 1 << (symbol >> 4 & 15);
        let distance = distance + bits.read((symbol >> 4 & 15) as u32) as usize;
        let len = (len + 3).min(size - out.len());
        repeat(&mut out, distance, len)?;
    }
    if bits.is_over() { Err(Wrong) } else { Ok(out) }
}

/// Numbers up to 7 for the length are in the symbol itself.
const LENGTH_CODES: usize = 249;
/// Data comes in pieces of this size. No length goes over the end of one.
pub(super) const FRAME: usize = 32 << 10;

/// Decompresses LZX, one piece after the other.
pub(super) struct Lzx {
    /// How far back a distance can lead, as a power of 2.
    window: u32,
    /// Whether this is in a `.wim`, where some details are different.
    is_wim: bool,
    /// What was decompressed so far, as far as it is still needed.
    out: Vec<u8>,
    /// How much was forgotten.
    gone: u64,
    /// If jumps were changed, the size that was used for it.
    jumps: Option<i32>,
    main: Vec<u8>,
    lengths: [u8; LENGTH_CODES],
    block: Block,
    left: usize,
    /// The last three distances.
    recent: [usize; 3],
}

enum Block {
    /// Before the first one.
    None,
    /// With the codes for the last 3 bits of a distance, if there are any.
    Codes(Box<BlockCodes>),
    /// As it is, and whether a byte follows that means nothing.
    Stored { is_odd: bool },
}

struct BlockCodes {
    main: Codes,
    lengths: Codes,
    low: Option<Codes>,
}

impl Lzx {
    /// `window` is a power of 2 from 15 to 21.
    pub fn new(window: u32, is_wim: bool) -> Option<Self> {
        let slots = match window {
            15..=17 => window * 2,
            18 => 36,
            19 => 38,
            20 => 42,
            21 => 50,
            _ => return None,
        };
        Some(Self {
            window,
            is_wim,
            out: Vec::new(),
            gone: 0,
            // The same for every `.wim`.
            jumps: is_wim.then_some(12_000_000),
            main: vec![0; 256 + 8 * slots as usize],
            lengths: [0; LENGTH_CODES],
            block: Block::None,
            left: 0,
            recent: [1; 3],
        })
    }

    /// Decompresses the next piece. All but the last have the full size.
    pub fn next(&mut self, data: &[u8], size: usize) -> Result<Vec<u8>> {
        let window = 1 << self.window;
        if self.out.len() >= 2 * window + FRAME {
            let old = self.out.len() - window;
            self.out.drain(..old);
            self.gone += old as u64;
        }
        if self.left == 0 {
            // What follows an odd block was still in the piece before.
            self.block = Block::None;
        }
        let start = self.out.len();
        let mut bits = Bits::new(data, 0);
        let is_first = start == 0 && self.gone == 0;
        if is_first && !self.is_wim && bits.read(1) == 1 {
            self.jumps = Some((bits.read(16) << 16 | bits.read(16)) as i32);
        }
        while self.out.len() < start + size {
            if self.left == 0 {
                self.start_block(&mut bits)?;
            }
            // It may go on in the next piece.
            let most = self.left.min(start + size - self.out.len());
            let before = self.out.len();
            self.read_block(&mut bits, most)?;
            self.left -= self.out.len() - before;
            if bits.is_over() {
                return Err(Wrong);
            }
        }
        let mut piece = self.out[start..].to_vec();
        if let Some(jumps) = self.jumps {
            let position = self.gone + start as u64;
            // Only up to 1 GB.
            if position < (FRAME as u64) << 15 {
                restore_jumps(&mut piece, position as i32, jumps);
            }
        }
        Ok(piece)
    }

    fn start_block(&mut self, bits: &mut Bits) -> Result<()> {
        if let Block::Stored { is_odd: true } = self.block {
            // Units start at even places.
            bits.at = bits.at - bits.count as usize / 8 + 1;
            *bits = Bits::new(bits.data, bits.at);
        }
        let kind = bits.read(3);
        self.left = match self.is_wim {
            true if bits.read(1) == 1 => FRAME as u32,
            true if self.window >= 16 => bits.read(16) << 8 | bits.read(8),
            true => bits.read(16),
            false => bits.read(16) << 8 | bits.read(8),
        } as usize;
        if self.left == 0 {
            return Err(Wrong);
        }
        self.block = match kind {
            1 | 2 => {
                let low = (kind == 2).then(|| {
                    let lengths: [u8; 8] = std::array::from_fn(|_| bits.read(3) as u8);
                    Codes::new(&lengths)
                });
                let low = low.transpose()?;
                let (letters, others) = self.main.split_at_mut(256);
                read_lengths(bits, letters)?;
                read_lengths(bits, others)?;
                read_lengths(bits, &mut self.lengths)?;
                let (main, lengths) = (Codes::new(&self.main)?, Codes::new(&self.lengths)?);
                Block::Codes(Box::new(BlockCodes { main, lengths, low }))
            }
            3 => {
                // It starts with the next unit, even if this one was used up.
                let unused = bits.count % 16;
                bits.skip(if unused == 0 { 16 } else { unused });
                let mut at = bits.at - bits.count as usize / 8;
                for recent in &mut self.recent {
                    let four = bits.data.get(at..).and_then(|rest| rest.first_chunk());
                    *recent = u32::from_le_bytes(*four.ok_or(Wrong)?) as usize;
                    at += 4;
                }
                *bits = Bits::new(bits.data, at);
                Block::Stored { is_odd: self.left % 2 == 1 }
            }
            _ => return Err(Wrong),
        };
        Ok(())
    }

    fn read_block(&mut self, bits: &mut Bits, most: usize) -> Result<()> {
        let end = self.out.len() + most;
        let BlockCodes { main, lengths, low } = match &self.block {
            Block::Codes(codes) => &**codes,
            Block::None => return Err(Wrong),
            Block::Stored { .. } => {
                let at = bits.at - bits.count as usize / 8;
                let data = bits.data.get(at..).and_then(|rest| rest.get(..most));
                self.out.extend(data.ok_or(Wrong)?);
                *bits = Bits::new(bits.data, at + most);
                return Ok(());
            }
        };
        while self.out.len() < end {
            let symbol = main.read(bits)?;
            let Some(symbol) = symbol.checked_sub(256) else {
                self.out.push(symbol as u8);
                continue;
            };
            let mut len = symbol % 8 + 2;
            if len == 9 {
                len += lengths.read(bits)?;
            }
            let distance = match symbol / 8 {
                recent @ 0..=2 => {
                    self.recent.swap(0, recent);
                    self.recent[0]
                }
                slot => {
                    let extra = (slot as u32 / 2).saturating_sub(1).min(17);
                    // Every two slots cover twice as much as the two before.
                    let base = match slot {
                        3 => 3,
                        4..36 => (2 + slot % 2) << extra,
                        _ => (slot - 34) << 17,
                    };
                    let more = match low {
                        Some(low) if extra >= 3 => {
                            let high = bits.read(extra - 3) as usize;
                            high << 3 | low.read(bits)?
                        }
                        _ => bits.read(extra) as usize,
                    };
                    let distance = base + more - 2;
                    self.recent = [distance, self.recent[0], self.recent[1]];
                    distance
                }
            };
            if len > end - self.out.len() || distance > 1 << self.window {
                return Err(Wrong);
            }
            repeat(&mut self.out, distance, len)?;
        }
        Ok(())
    }
}

/// Reads how long the codes are, as the difference to those of the block before.
fn read_lengths(bits: &mut Bits, lengths: &mut [u8]) -> Result<()> {
    let own: [u8; 20] = std::array::from_fn(|_| bits.read(4) as u8);
    let own = Codes::new(&own)?;
    let changed = |old: u8, by: usize| ((usize::from(old) + 17 - by) % 17) as u8;
    let mut at = 0;
    while at < lengths.len() {
        let symbol = own.read(bits)?;
        let (count, new) = match symbol {
            0..=16 => (1, changed(lengths[at], symbol)),
            17 => (4 + bits.read(4) as usize, 0),
            18 => (20 + bits.read(5) as usize, 0),
            _ => {
                let count = 4 + bits.read(1) as usize;
                let by = own.read(bits)?;
                if by > 16 {
                    return Err(Wrong);
                }
                (count, changed(lengths[at], by))
            }
        };
        lengths.get_mut(at..at + count).ok_or(Wrong)?.fill(new);
        at += count;
    }
    Ok(())
}

/// Jumps in programs say how far to jump. They are stored as the place to jump to, because
/// then the same place always looks the same.
fn restore_jumps(piece: &mut [u8], position: i32, size: i32) {
    const JUMP: u8 = 0xe8;
    let end = piece.len().saturating_sub(10);
    let mut at = 0;
    while at < end {
        if piece[at] != JUMP {
            at += 1;
            continue;
        }
        let here = position.wrapping_add(at as i32);
        if let Some(four) = piece[at + 1..].first_chunk_mut() {
            let place = i32::from_le_bytes(*four);
            if place >= -here && place < size {
                let by = if place >= 0 { place - here } else { place + size };
                *four = by.to_le_bytes();
            }
        }
        at += 5;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block of data as it is, with a byte that means nothing after an odd one.
    fn stored(is_first: bool, is_wim: bool, content: &[u8]) -> Vec<u8> {
        let mut bits = String::from(if is_first && !is_wim { "0" } else { "" });
        bits += "011";
        bits += &if is_wim {
            format!("0{:016b}", content.len())
        } else {
            format!("{:024b}", content.len())
        };
        while bits.len() % 16 != 0 {
            bits.push('0');
        }
        let units = bits.as_bytes().chunks(16);
        let units =
            units.map(|unit| u16::from_str_radix(str::from_utf8(unit).unwrap(), 2).unwrap());
        let mut block: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
        block.extend([1u32, 1, 1].iter().flat_map(|recent| recent.to_le_bytes()));
        block.extend(content);
        block.resize(block.len().next_multiple_of(2), 0xff);
        block
    }

    #[test]
    fn blocks_that_are_stored() {
        for is_wim in [false, true] {
            let (a, b, c) = (vec![b'a'; 3], vec![b'b'; FRAME - 3], vec![b'c'; 7]);
            let first = [stored(true, is_wim, &a), stored(false, is_wim, &b)].concat();
            let mut lzx = Lzx::new(15, is_wim).unwrap();
            assert!(lzx.next(&first, FRAME).unwrap() == [a, b].concat(), "{is_wim}");
            // An odd one before was the last of its piece.
            assert_eq!(lzx.next(&stored(false, is_wim, &c), 7).unwrap(), c, "{is_wim}");
        }
    }

    #[test]
    fn a_stored_block_can_go_on_in_the_next_piece() {
        let (a, b) = (vec![b'a'; FRAME + 5], vec![b'b'; 4]);
        let whole = stored(true, false, &a);
        let header = whole.len() - a.len() - 1;
        let (first, second) = whole.split_at(header + FRAME);
        let second = [second, &stored(false, false, &b)].concat();
        let mut lzx = Lzx::new(16, false).unwrap();
        assert!(lzx.next(first, FRAME).unwrap() == a[..FRAME]);
        assert_eq!(lzx.next(&second, 9).unwrap(), b"aaaaabbbb");
    }
}
