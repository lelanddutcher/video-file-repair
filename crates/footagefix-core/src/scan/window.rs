//! A large read buffer that slides forward over a source.
//!
//! The scanner moves mostly forward through files of many gigabytes, but it looks at small
//! pieces (NAL headers, audio frame starts) and sometimes steps back a little (to try a second
//! reading of an audio chunk). Reading each piece with its own system call would be slow on a
//! network share, so all reads go through one buffer of several megabytes.

use std::io;

use crate::read_at::ReadAt;

/// Default buffer size.
pub const DEFAULT_CAPACITY: usize = 8 << 20;
/// Bytes kept before the requested offset when the buffer is refilled, so short steps back
/// do not cause a new read.
const BACK_MARGIN: u64 = 256 << 10;

pub struct Window<'a> {
    src: &'a dyn ReadAt,
    size: u64,
    buf: Vec<u8>,
    /// File offset of `buf[0]`.
    start: u64,
    /// Valid bytes in `buf`.
    len: usize,
    cap: usize,
}

impl<'a> Window<'a> {
    pub fn new(src: &'a dyn ReadAt, cap: usize) -> Self {
        let cap = cap.max(1 << 20);
        Window {
            src,
            size: src.size(),
            buf: Vec::new(),
            start: 0,
            len: 0,
            cap,
        }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Longest slice [`Window::get`] can return.
    pub fn max_get(&self) -> usize {
        self.cap / 2
    }

    /// Returns up to `n` bytes at `pos` (fewer at the end of the source, empty past it).
    /// `n` is capped at [`Window::max_get`].
    pub fn get(&mut self, pos: u64, n: usize) -> io::Result<&[u8]> {
        if pos >= self.size {
            return Ok(&[]);
        }
        let n = (n.min(self.max_get()) as u64).min(self.size - pos) as usize;
        let end = pos + n as u64;
        if pos < self.start || end > self.start + self.len as u64 {
            self.fill(pos)?;
        }
        let off = (pos - self.start) as usize;
        Ok(&self.buf[off..off + n])
    }

    /// One byte, or `None` past the end.
    pub fn byte(&mut self, pos: u64) -> io::Result<Option<u8>> {
        Ok(self.get(pos, 1)?.first().copied())
    }

    /// Big-endian unsigned integer of `n` bytes (1..=8), or `None` when it does not fit.
    pub fn be(&mut self, pos: u64, n: usize) -> io::Result<Option<u64>> {
        let b = self.get(pos, n)?;
        if b.len() < n {
            return Ok(None);
        }
        Ok(Some(b.iter().fold(0u64, |a, &x| (a << 8) | x as u64)))
    }

    fn fill(&mut self, pos: u64) -> io::Result<()> {
        if self.buf.len() < self.cap {
            self.buf.resize(self.cap, 0);
        }
        let start = pos.saturating_sub(BACK_MARGIN);
        let want = (self.cap as u64).min(self.size - start) as usize;
        let mut got = 0;
        while got < want {
            match self
                .src
                .read_at(&mut self.buf[got..want], start + got as u64)
            {
                Ok(0) => break,
                Ok(k) => got += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.start = start;
        self.len = got;
        if pos >= start + got as u64 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_across_refills_and_stops_at_end() {
        let data: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut w = Window::new(&data, 1 << 20);
        assert_eq!(w.get(10, 3).unwrap(), &data[10..13]);
        assert_eq!(w.get(3_000_000, 4).unwrap(), &data[3_000_000..3_000_004]);
        assert_eq!(w.get(4_999_998, 10).unwrap(), &data[4_999_998..]);
        assert!(w.get(5_000_000, 1).unwrap().is_empty());
        assert_eq!(w.be(0, 4).unwrap(), Some(0x00010203));
        assert_eq!(w.be(4_999_999, 4).unwrap(), None);
    }
}
