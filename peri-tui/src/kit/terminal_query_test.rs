//! CSI 16t 单元格像素查询解析、超时回落与尾段消费。

use super::{CELL_SIZE_QUERY, CellSizeIo, CellSizeParser, query_cell_size};
use std::collections::VecDeque;
use std::io;
use std::time::Duration;

enum ScriptedChunk {
    Data(Vec<u8>),
    Timeout,
}

struct ScriptedIo {
    written: Vec<u8>,
    chunks: VecDeque<ScriptedChunk>,
    timeouts: Vec<Duration>,
    write_fails: bool,
    read_fails: Option<io::ErrorKind>,
    read_calls: usize,
}

impl ScriptedIo {
    fn new(chunks: &[&[u8]]) -> Self {
        Self::with_events(
            chunks
                .iter()
                .map(|chunk| ScriptedChunk::Data(chunk.to_vec())),
        )
    }

    fn with_events(events: impl IntoIterator<Item = ScriptedChunk>) -> Self {
        Self {
            written: Vec::new(),
            chunks: events.into_iter().collect(),
            timeouts: Vec::new(),
            write_fails: false,
            read_fails: None,
            read_calls: 0,
        }
    }

    fn remaining_input(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for chunk in &self.chunks {
            if let ScriptedChunk::Data(data) = chunk {
                bytes.extend_from_slice(data);
            }
        }
        bytes
    }
}

impl CellSizeIo for ScriptedIo {
    fn write_query(&mut self) -> io::Result<()> {
        if self.write_fails {
            return Err(io::Error::other("write failed"));
        }
        self.written.extend_from_slice(CELL_SIZE_QUERY);
        Ok(())
    }

    fn read_chunk(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.read_calls += 1;
        self.timeouts.push(timeout);
        if let Some(kind) = self.read_fails.take() {
            return Err(io::Error::from(kind));
        }
        if matches!(self.chunks.front(), Some(ScriptedChunk::Timeout)) {
            self.chunks.pop_front();
            return Ok(0);
        }
        let Some(ScriptedChunk::Data(chunk)) = self.chunks.front_mut() else {
            return Ok(0);
        };
        let len = chunk.len().min(buf.len());
        let done = len == chunk.len();
        buf[..len].copy_from_slice(&chunk[..len]);
        chunk.drain(..len);
        if done {
            self.chunks.pop_front();
        }
        Ok(len)
    }
}

#[test]
fn parses_standard_reply_and_preserves_height_width_order() {
    let mut parser = CellSizeParser::new();
    assert_eq!(parser.feed(b"\x1b[6;34;16t"), Some((16, 34)));

    let mut parser = CellSizeParser::new();
    assert_eq!(parser.feed(b"\x1b[6;16;34t"), Some((34, 16)));
}

#[test]
fn parses_reply_split_across_partial_reads() {
    let mut parser = CellSizeParser::new();
    assert_eq!(parser.feed(b"\x1b["), None);
    assert_eq!(parser.feed(b"6;3"), None);
    assert_eq!(parser.feed(b"4;1"), None);
    assert_eq!(parser.feed(b"6"), None);
    assert_eq!(parser.feed(b"t"), Some((16, 34)));
}

#[test]
fn parser_tracks_incomplete_escape_and_rejected_reply_state() {
    let mut parser = CellSizeParser::new();
    assert!(!parser.is_incomplete());
    assert_eq!(parser.feed(b"\x1b"), None);
    assert!(parser.is_incomplete());
    assert_eq!(parser.feed(b"[6;34;"), None);
    assert!(parser.is_incomplete());
    assert_eq!(parser.feed(b"16t"), Some((16, 34)));
    assert!(!parser.is_incomplete());
    assert_eq!(parser.feed(b"\x1b[6;0;16t"), None);
    assert!(parser.rejected_reply());
    assert!(!parser.is_incomplete());
    assert_eq!(parser.feed(b"noise"), None);
    assert!(!parser.is_incomplete());
}

#[test]
fn ignores_zero_invalid_and_oversized_values() {
    for invalid in [
        b"\x1b[6;0;16t".as_slice(),
        b"\x1b[6;34;0t",
        b"\x1b[6;34t",
        b"\x1b[6;;16t",
        b"\x1b[6;34;16;1t",
        b"\x1b[0;34;16t",
        b"\x1b[6;abc;16t",
        b"\x1b[6;34;5000t",
        b"\x1b[6;65536;16t",
    ] {
        let mut parser = CellSizeParser::new();
        assert_eq!(parser.feed(invalid), None, "must reject {invalid:?}");
        assert_eq!(
            parser.feed(b"\x1b[6;20;10t"),
            Some((10, 20)),
            "parser must resync after {invalid:?}"
        );
    }
}

#[test]
fn ignores_unknown_sequences_noise_and_private_markers() {
    let mut parser = CellSizeParser::new();
    assert_eq!(
        parser.feed(
            b"plain6;34;16t\x1b[8;40;120t\x1b[6;34R\x1b[?6;34;16t\x1b[6:34:16t\x1b[6;34;16m\x9b6;34;16t"
        ),
        None
    );
    assert_eq!(parser.feed(b"\x1b[6;34;16t"), Some((16, 34)));
}

#[test]
fn duplicate_replies_return_first_valid_value() {
    let mut parser = CellSizeParser::new();
    assert_eq!(
        parser.feed(b"noise\x1b[6;34;16t\x1b[6;20;10t"),
        Some((16, 34))
    );
    assert_eq!(parser.feed(b"\x1b[6;20;10t"), Some((10, 20)));
}

#[test]
fn query_writes_csi_16t_and_falls_back_on_timeout() {
    let mut io = ScriptedIo::new(&[]);
    let timeout = Duration::from_millis(25);
    assert_eq!(query_cell_size(&mut io, timeout).unwrap(), None);
    assert_eq!(io.written, b"\x1b[16t");
    assert_eq!(io.read_calls, 1);
    assert!(io.timeouts[0] <= timeout && !io.timeouts[0].is_zero());
}

#[test]
fn query_handles_partial_noise_and_invalid_reply_then_succeeds() {
    let mut io = ScriptedIo::new(&[b"noise", b"\x1b[6;0;16", b"t\x1b[6;3", b"4;1", b"6t"]);
    assert_eq!(
        query_cell_size(&mut io, Duration::from_millis(50)).unwrap(),
        Some((16, 34))
    );
    assert_eq!(io.written, b"\x1b[16t");
}

#[test]
fn query_returns_error_when_write_fails() {
    let mut io = ScriptedIo::new(&[b"\x1b[6;34;16t"]);
    io.write_fails = true;
    assert_eq!(
        query_cell_size(&mut io, Duration::from_millis(25))
            .unwrap_err()
            .kind(),
        io::ErrorKind::Other
    );
    assert_eq!(io.read_calls, 0);
}

#[test]
fn query_returns_error_when_read_fails() {
    let mut io = ScriptedIo::new(&[]);
    io.read_fails = Some(io::ErrorKind::PermissionDenied);
    assert_eq!(
        query_cell_size(&mut io, Duration::from_millis(25))
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(io.read_calls, 1);
}

#[test]
fn query_preserves_input_bytes_after_reply() {
    let mut io = ScriptedIo::new(&[b"\x1b[6;34;16tuser"]);
    assert_eq!(
        query_cell_size(&mut io, Duration::from_millis(50)).unwrap(),
        Some((16, 34))
    );
    assert_eq!(io.remaining_input(), b"user");
}

#[test]
fn query_consumes_late_csi_tail_after_timeout() {
    let mut io = ScriptedIo::with_events([
        ScriptedChunk::Data(b"\x1b[6;34;".to_vec()),
        ScriptedChunk::Timeout,
        ScriptedChunk::Data(b"16tuser".to_vec()),
    ]);
    assert_eq!(
        query_cell_size(&mut io, Duration::from_millis(50)).unwrap(),
        None
    );
    assert_eq!(io.read_calls, 11);
    assert_eq!(io.remaining_input(), b"user");
}

#[test]
fn query_stops_after_noise_budget() {
    let noise = vec![b'x'; 64];
    let chunks: Vec<Vec<u8>> = (0..16).map(|_| noise.clone()).collect();
    let mut io = ScriptedIo::new(&[]);
    io.chunks = chunks.into_iter().map(ScriptedChunk::Data).collect();
    assert_eq!(
        query_cell_size(&mut io, Duration::from_secs(1)).unwrap(),
        None
    );
    assert!(io.read_calls >= 8, "noise must be bounded by byte budget");
}
