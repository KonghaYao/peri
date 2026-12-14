//! CSI 16t 单元格像素查询解析与超时回落。

use super::{CELL_SIZE_QUERY, CellSizeIo, CellSizeParser, query_cell_size};
use std::collections::VecDeque;
use std::io;
use std::time::Duration;

struct ScriptedIo {
    written: Vec<u8>,
    chunks: VecDeque<Vec<u8>>,
    timeouts: Vec<Duration>,
    write_fails: bool,
    read_calls: usize,
}

impl ScriptedIo {
    fn new(chunks: &[&[u8]]) -> Self {
        Self {
            written: Vec::new(),
            chunks: chunks.iter().map(|chunk| chunk.to_vec()).collect(),
            timeouts: Vec::new(),
            write_fails: false,
            read_calls: 0,
        }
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
        match self.chunks.pop_front() {
            Some(chunk) => {
                let len = chunk.len().min(buf.len());
                buf[..len].copy_from_slice(&chunk[..len]);
                Ok(len)
            }
            None => Ok(0),
        }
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
        parser.feed(b"plain6;34;16t\x1b[8;40;120t\x1b[6;34R\x1b[?6;34;16t\x1b[6:34:16t\x1b[6;34;16m\x9b6;34;16t"),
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
    assert_eq!(query_cell_size(&mut io, timeout), None);
    assert_eq!(io.written, b"\x1b[16t");
    assert_eq!(io.read_calls, 1);
    assert!(io.timeouts[0] <= timeout && !io.timeouts[0].is_zero());
}

#[test]
fn query_handles_partial_noise_and_invalid_reply_then_succeeds() {
    let mut io = ScriptedIo::new(&[b"noise", b"\x1b[6;0;16", b"t\x1b[6;3", b"4;1", b"6t"]);
    assert_eq!(
        query_cell_size(&mut io, Duration::from_millis(50)),
        Some((16, 34))
    );
    assert_eq!(io.written, b"\x1b[16t");
}

#[test]
fn query_returns_none_when_write_fails() {
    let mut io = ScriptedIo::new(&[b"\x1b[6;34;16t"]);
    io.write_fails = true;
    assert_eq!(query_cell_size(&mut io, Duration::from_millis(25)), None);
    assert_eq!(io.read_calls, 0);
}

#[test]
fn query_stops_after_noise_budget() {
    let noise = vec![b'x'; 64];
    let chunks: Vec<Vec<u8>> = (0..16).map(|_| noise.clone()).collect();
    let mut io = ScriptedIo::new(&[]);
    io.chunks = chunks.into();
    assert_eq!(query_cell_size(&mut io, Duration::from_secs(1)), None);
    assert!(io.read_calls >= 8, "noise must be bounded by byte budget");
}
