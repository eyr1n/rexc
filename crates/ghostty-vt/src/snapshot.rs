//! Find where a Ghostty snapshot ends in a byte stream without decoding it.
//!
//! A Rex terminal stream starts with a snapshot and continues with VT bytes,
//! split across WebSocket messages at arbitrary points. The snapshot format
//! (third_party/ghostty/src/terminal/snapshot/{envelope,record}.zig) is a
//! 10-byte envelope, then records of `tag: u16, payload_len: u32, crc: u32,
//! payload`, ending with the FINISH record. Walking those headers tells us
//! when the whole snapshot has arrived, so it can be decoded in one call.

pub const MAGIC: &[u8; 8] = b"GHOSTSNP";
pub const VERSION: u16 = 1;
const ENVELOPE_LEN: usize = 10;
const HEADER_LEN: usize = 10;
const TAG_FINISH: u16 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    /// More bytes are needed.
    Incomplete,
    /// The snapshot is the first `n` bytes.
    Complete(usize),
    /// The bytes are not a snapshot this crate understands.
    Invalid(&'static str),
}

/// Incremental scanner. Feed it the growing buffer; it remembers how far it
/// has walked, so each call only looks at new record headers.
#[derive(Debug, Default)]
pub struct Scanner {
    pos: usize,
}

impl Scanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// `buf` must always start at the first byte of the stream and only grow.
    pub fn scan(&mut self, buf: &[u8]) -> Scan {
        if self.pos == 0 {
            if buf.len() < ENVELOPE_LEN {
                let n = buf.len().min(MAGIC.len());
                return if buf[..n] == MAGIC[..n] {
                    Scan::Incomplete
                } else {
                    Scan::Invalid("bad magic")
                };
            }
            if &buf[..8] != MAGIC {
                return Scan::Invalid("bad magic");
            }
            if u16::from_le_bytes([buf[8], buf[9]]) != VERSION {
                return Scan::Invalid("unsupported snapshot version");
            }
            self.pos = ENVELOPE_LEN;
        }
        loop {
            let Some(hdr) = buf.get(self.pos..self.pos + HEADER_LEN) else {
                return Scan::Incomplete;
            };
            let tag = u16::from_le_bytes([hdr[0], hdr[1]]);
            let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
            let end = self.pos + HEADER_LEN + len;
            if buf.len() < end {
                return Scan::Incomplete;
            }
            self.pos = end;
            if tag == TAG_FINISH {
                return Scan::Complete(end);
            }
        }
    }
}
