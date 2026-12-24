//! Types from the time before `.zip`.

use std::io::{self, Read};

use super::fill;

/// Reads a `.Z` file of the Unix program `compress`. The type has no checksum, and nothing
/// says how long it should be.
///
/// Every code stands for a string: a byte, or an older string and one more byte. Each code
/// but the first also adds a new string, and codes get longer when there are more strings.
pub(crate) struct Unix<R> {
    inner: R,
    /// Bits that were read but not used yet, and how many.
    bits: u32,
    count: u32,
    /// How many bits a code has now, and how many codes had that length so far.
    width: u32,
    codes: u32,
    /// The longest codes.
    most: u32,
    /// Code 256 empties the list of strings.
    can_clear: bool,
    /// By code: the string without its last byte, and that byte.
    strings: Vec<(u16, u8)>,
    /// The string before, and its first byte.
    before: Option<(u16, u8)>,
    /// What comes next, from its end.
    ready: Vec<u8>,
}

const CLEAR: u16 = 256;

impl<R: Read> Unix<R> {
    pub fn new(mut inner: R) -> io::Result<Self> {
        let mut start = [0; 3];
        if fill(&mut inner, &mut start)? < 3 {
            return Err(wrong("its start is missing"));
        }
        let most = u32::from(start[2] & 0x1f);
        if !(9..=16).contains(&most) {
            return Err(wrong("its codes have an unknown length"));
        }
        let mut reader = Self {
            inner,
            bits: 0,
            count: 0,
            width: 9,
            codes: 0,
            most,
            can_clear: start[2] & 0x80 != 0,
            strings: Vec::with_capacity(1 << most),
            before: None,
            ready: Vec::new(),
        };
        reader.clear();
        Ok(reader)
    }

    fn clear(&mut self) {
        self.strings.clear();
        self.strings.extend((0..=255).map(|byte| (0, byte)));
        if self.can_clear {
            self.strings.push((0, 0));
        }
        self.before = None;
    }

    fn code(&mut self) -> io::Result<Option<u16>> {
        while self.count < self.width {
            let mut byte = [0];
            if fill(&mut self.inner, &mut byte)? == 0 {
                return Ok(None);
            }
            self.bits |= u32::from(byte[0]) << self.count;
            self.count += 8;
        }
        let code = self.bits & ((1 << self.width) - 1);
        self.bits >>= self.width;
        self.count -= self.width;
        self.codes += 1;
        // It has at most 16 bits.
        Ok(Some(code as u16))
    }

    /// Codes of one length come in groups of 8, of which the last is filled up.
    fn use_width(&mut self, width: u32) -> io::Result<()> {
        while !self.codes.is_multiple_of(8) && self.code()?.is_some() {}
        (self.width, self.codes) = (width, 0);
        Ok(())
    }

    /// Puts the next string into `ready`. Returns whether there is one.
    fn next(&mut self) -> io::Result<bool> {
        // The original program goes on to 10 bits even if 9 are the most.
        if self.strings.len() >> self.width != 0 && self.width < self.most.max(10) {
            self.use_width(self.width + 1)?;
        }
        let Some(code) = self.code()? else { return Ok(false) };
        if code == CLEAR && self.can_clear {
            self.use_width(9)?;
            self.clear();
            return Ok(true);
        }
        let known = self.strings.len();
        let mut at = match self.before {
            _ if usize::from(code) < known => code,
            // The one that is only added now: the one before and its own first byte.
            Some((before, first)) if usize::from(code) == known && known < 1 << self.most => {
                self.ready.push(first);
                before
            }
            _ => return Err(wrong("it refers to something that doesn't exist")),
        };
        // Every string refers to an older one, so this ends.
        while at > 255 {
            let (shorter, last) = self.strings[usize::from(at)];
            self.ready.push(last);
            at = shorter;
        }
        // A single byte is its own code.
        let first = at as u8;
        self.ready.push(first);
        if let Some((before, _)) = self.before
            && known < 1 << self.most
        {
            self.strings.push((before, first));
        }
        self.before = Some((code, first));
        Ok(true)
    }
}

impl<R: Read> Read for Unix<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut len = 0;
        while len < buffer.len() {
            match self.ready.pop() {
                Some(byte) => {
                    buffer[len] = byte;
                    len += 1;
                }
                None if !self.next()? => break,
                None => {}
            }
        }
        Ok(len)
    }
}

fn wrong(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}
