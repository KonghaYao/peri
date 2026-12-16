//! Version 1 JSONL framing. Never reconstruct a transcript or retain a large
//! field. JSON-encoded storage fields are exported as their original strings.
use super::ExportProgress;
use anyhow::{Result, ensure};
use peri_acp_types::session_export::{ExportEvent, ExportThread};
use serde::Serialize;
use serde_json::{Serializer, json, to_writer};
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, PartialEq)]
enum Field {
    None,
    Inherited,
    Content,
    Projection,
}

#[derive(Serialize)]
struct ThreadRecord<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    thread: &'a ExportThread,
}

#[derive(Serialize)]
struct ThreadCount {
    id: String,
    messages: u64,
}

pub(super) struct Encoder<W> {
    out: W,
    root: String,
    include: bool,
    progress: Arc<ExportProgress>,
    pending: Option<std::vec::IntoIter<ExportThread>>,
    counts: Vec<ThreadCount>,
    expected: i64,
    need_inherited: bool,
    field: Field,
    text: Fragments,
}

impl<W: Write> Encoder<W> {
    pub(super) fn new(
        mut out: W,
        root: String,
        include: bool,
        progress: Arc<ExportProgress>,
    ) -> Result<Self> {
        to_writer(
            &mut out,
            &json!({
                "type":"header", "version":1, "root_id":root, "include_inherited":include,
                "started_at":peri_time::now_utc_rfc3339(),
            }),
        )?;
        out.write_all(b"\n")?;
        Ok(Self {
            out,
            root,
            include,
            progress,
            pending: None,
            counts: Vec::new(),
            expected: 0,
            need_inherited: false,
            field: Field::None,
            text: Fragments::default(),
        })
    }

    fn close_field(&mut self) -> Result<()> {
        self.text.finish()?;
        match self.field {
            Field::None => return Ok(()),
            Field::Content => self.out.write_all(b"\",\"projection\":null}\n")?,
            Field::Inherited | Field::Projection => self.out.write_all(b"\"}\n")?,
        }
        self.field = Field::None;
        Ok(())
    }

    fn check_count(&self) -> Result<()> {
        ensure!(!self.need_inherited, "missing inherited context record");
        if let Some(last) = self.counts.last() {
            ensure!(
                u64::try_from(self.expected) == Ok(last.messages),
                "export count mismatch in {}: stored {}, read {}",
                last.id,
                self.expected,
                last.messages
            );
        }
        Ok(())
    }

    fn start_row(&mut self, kind: &str) -> Result<()> {
        self.out.write_all(b"{\"type\":\"")?;
        self.out.write_all(kind.as_bytes())?;
        self.out.write_all(b"\",\"thread_id\":")?;
        let current = self
            .counts
            .last()
            .ok_or_else(|| anyhow::anyhow!("missing export thread"))?;
        to_writer(&mut self.out, &current.id)?;
        Ok(())
    }

    pub(super) fn event(&mut self, event: ExportEvent) -> Result<()> {
        use ExportEvent::*;
        match event {
            Chunk(bytes) => {
                ensure!(self.field != Field::None, "unexpected export bytes");
                self.text.write(&mut self.out, &bytes)?;
            }
            Projection => {
                ensure!(self.field == Field::Content, "unexpected export projection");
                self.text.finish()?;
                self.out.write_all(b"\",\"projection\":\"")?;
                self.field = Field::Projection;
            }
            Tree(entries) => {
                ensure!(
                    self.pending.is_none() && entries.iter().any(|t| t.id == self.root),
                    "missing root or duplicate export tree"
                );
                self.pending = Some(entries.into_iter());
            }
            Thread(id) => {
                self.close_field()?;
                self.check_count()?;
                let node = self
                    .pending
                    .as_mut()
                    .and_then(Iterator::next)
                    .ok_or_else(|| anyhow::anyhow!("unexpected session in export"))?;
                ensure!(node.id == id, "export tree traversal changed");
                to_writer(
                    &mut self.out,
                    &ThreadRecord {
                        kind: "thread",
                        thread: &node,
                    },
                )?;
                self.out.write_all(b"\n")?;
                self.counts.push(ThreadCount { id, messages: 0 });
                self.expected = node.message_count;
                self.need_inherited = self.include;
                self.progress.threads.fetch_add(1, Relaxed);
            }
            Inherited(present) => {
                ensure!(self.need_inherited, "unexpected inherited context");
                self.start_row("inherited")?;
                self.need_inherited = false;
                if present {
                    self.out.write_all(b",\"content\":\"")?;
                    self.field = Field::Inherited;
                } else {
                    self.out.write_all(b",\"content\":null}\n")?;
                }
            }
            Message(m) => {
                self.close_field()?;
                ensure!(!self.need_inherited, "missing inherited context");
                self.start_row("message")?;
                let current = self
                    .counts
                    .last_mut()
                    .expect("start_row requires a current thread");
                current.messages += 1;
                write!(self.out, ",\"seq\":{},\"message_id\":", current.messages)?;
                to_writer(&mut self.out, &m.message_id)?;
                self.out.write_all(b",\"role\":")?;
                to_writer(&mut self.out, &m.role)?;
                write!(
                    self.out,
                    ",\"truncated\":{},\"excluded\":{},\"content\":\"",
                    m.truncated, m.excluded
                )?;
                self.field = Field::Content;
                self.progress.messages.fetch_add(1, Relaxed);
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<W> {
        self.close_field()?;
        self.check_count()?;
        ensure!(
            self.pending.as_ref().is_some_and(|rows| rows.len() == 0),
            "incomplete session export"
        );
        write!(
            self.out,
            "{{\"type\":\"end\",\"threads\":{},\"messages\":{},\"counts\":",
            self.counts.len(),
            self.progress.messages()
        )?;
        to_writer(&mut self.out, &self.counts)?;
        self.out.write_all(b"}\n")?;
        Ok(self.out)
    }
}

// serde_json does the escaping. Suppress just the quotes between fragments.
struct FragmentFormatter;

impl serde_json::ser::Formatter for FragmentFormatter {
    fn begin_string<W: ?Sized + Write>(&mut self, _: &mut W) -> io::Result<()> {
        Ok(())
    }
    fn end_string<W: ?Sized + Write>(&mut self, _: &mut W) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Fragments {
    tail: Vec<u8>,
}

fn escaped(out: &mut impl Write, text: &str) -> Result<()> {
    text.serialize(&mut Serializer::with_formatter(out, FragmentFormatter))?;
    Ok(())
}

// For long tool results and base64, most of the bytes are already JSON-safe.
// Mark whole runs of clean blocks for a single write. The small reduction
// vectorizes on common targets. Only serde_json emits escape sequences.
fn escape(out: &mut impl Write, text: &str) -> Result<()> {
    const BLOCK: usize = 64;
    if text.len() < 4 * BLOCK {
        return escaped(out, text);
    }
    let mut written = 0;
    let mut clean_from = 0;
    let blocks = text.as_bytes().as_chunks::<BLOCK>().0.iter().map(|block| {
        block
            .iter()
            .fold(false, |d, &b| d | (b < 0x20) | (b == b'"') | (b == b'\\'))
    });
    // Treat the last partial block as dirty, including any incomplete UTF-8
    // on either side of a block boundary in the adjacent serialized span.
    for (index, dirty) in blocks.chain(std::iter::once(true)).enumerate() {
        if dirty {
            let end = index * BLOCK;
            if end - clean_from >= 2 * BLOCK {
                let left = text.ceil_char_boundary(clean_from);
                let right = text.floor_char_boundary(end);
                escaped(out, &text[written..left])?;
                out.write_all(&text.as_bytes()[left..right])?;
                written = right;
            }
            clean_from = end + BLOCK;
        }
    }
    escaped(out, &text[written..])
}

impl Fragments {
    fn write(&mut self, out: &mut impl Write, mut bytes: &[u8]) -> Result<()> {
        while !self.tail.is_empty() && !bytes.is_empty() {
            self.tail.push(bytes[0]);
            bytes = &bytes[1..];
            match std::str::from_utf8(&self.tail) {
                Ok(s) => {
                    escape(out, s)?;
                    self.tail.clear();
                }
                Err(e) if e.error_len().is_none() => continue,
                Err(e) => return Err(e.into()),
            }
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => escape(out, text),
            Err(e) if e.error_len().is_none() => {
                let (prefix, tail) = bytes.split_at(e.valid_up_to());
                escape(out, std::str::from_utf8(prefix)?)?;
                self.tail.extend_from_slice(tail);
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    fn finish(&self) -> Result<()> {
        ensure!(self.tail.is_empty(), "truncated UTF-8 in session export");
        Ok(())
    }
}
