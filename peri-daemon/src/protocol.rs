//! v1 socket: one command byte. Attach carries a size and switches to
//! raw output; input is u16 length + bytes. Zero introduces a resize.

use std::io;
use std::num::NonZeroU16;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const STATUS: u8 = b'S';
pub const STOP: u8 = b'Q';
pub const ATTACH: u8 = b'A';
pub const MAX_INPUT: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub rows: NonZeroU16,
    pub cols: NonZeroU16,
}

impl Size {
    pub fn new(cols: u16, rows: u16) -> io::Result<Self> {
        // Bound the two in-memory terminal grids even for malformed peers.
        if cols == 0 || rows == 0 || cols > 1024 || rows > 512 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid terminal size (maximum 1024x512)",
            ));
        }
        Ok(Self {
            rows: rows.try_into().unwrap(),
            cols: cols.try_into().unwrap(),
        })
    }

    pub async fn read(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Self> {
        Self::new(reader.read_u16().await?, reader.read_u16().await?)
    }

    pub async fn write(self, writer: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        writer.write_u16(self.cols.get()).await?;
        writer.write_u16(self.rows.get()).await
    }
}

// Recognize a detach key only outside bracketed paste, even if a delimiter
// or the paste itself was split across two terminal reads.
#[derive(Default)]
pub(super) struct Paste {
    inside: bool,
    matched: usize,
}

impl Paste {
    /// Finish a paste interrupted by loss of the controlling terminal.
    /// This closes the terminal input event, without submitting the draft.
    pub fn finish(&mut self) -> Option<&'static [u8]> {
        let suffix = self.inside.then(|| &b"\x1b[201~"[self.matched..]);
        *self = Self::default();
        suffix
    }

    pub fn before_detach(&mut self, bytes: &[u8]) -> usize {
        for (i, byte) in bytes.iter().copied().enumerate() {
            if !self.inside && byte == 0x1d {
                return i;
            }
            let delimiter = if self.inside {
                b"\x1b[201~"
            } else {
                b"\x1b[200~"
            };
            if byte == delimiter[self.matched] {
                self.matched += 1;
                if self.matched == delimiter.len() {
                    self.matched = 0;
                    self.inside = !self.inside;
                }
            } else {
                self.matched = usize::from(byte == 0x1b);
            }
        }
        bytes.len()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bracketed_paste_cannot_detach_a_view() {
        let mut paste = super::Paste::default();
        assert_eq!(paste.before_detach(b"\x1b[2"), 3);
        assert_eq!(paste.before_detach(b"00~\x1d\x1b[20"), 8);
        assert_eq!(paste.before_detach(b"1~\x1d"), 2);
    }

    #[test]
    fn incomplete_paste_gets_only_its_missing_delimiter() {
        let mut paste = super::Paste::default();
        paste.before_detach(b"\x1b[200~half\x1b[20");
        assert_eq!(paste.finish(), Some(&b"1~"[..]));
        assert!(paste.finish().is_none());
    }
}
