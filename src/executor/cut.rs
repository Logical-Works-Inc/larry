//! What of a command's output is kept and shown (larry#206, larry#512): the one
//! owner of the cut. A stream keeps its head and its tail as it is read, in
//! bounded memory, and a terminal session keeps a shorter head and tail of that.
//! Either way one counted [`cut_mark`] stands where the middle was.
//! Source: head(1) and tail(1): a log opens with what ran and ends with its error.

use std::io;

/// Bytes of each output stream kept from its start in the report (larry#206).
pub(in crate::executor) const HEAD_BYTES: usize = 524_288;

/// Bytes of each output stream kept from its end in the report (larry#206): the end of a
/// failing log holds its error.
pub(in crate::executor) const TAIL_BYTES: usize = 524_288;

/// Bytes of the start of each stream a terminal session shows its model and keeps in its report.
pub(crate) const SHOWN_HEAD_BYTES: usize = 2_048;

/// Bytes of its end: a compiler or a test run prints its verdict last (larry#512).
pub(crate) const SHOWN_TAIL_BYTES: usize = 6_144;

// The capture's own mark lies between its head and its tail, so it always falls inside the cut
// a session makes, which counts the capture's dropped bytes in its place.
const _: () = assert!(
    SHOWN_HEAD_BYTES <= HEAD_BYTES && SHOWN_TAIL_BYTES <= TAIL_BYTES,
    "what a session shows lies inside what the capture keeps"
);

/// One captured stream: its first bytes, its last bytes, and how many bytes fell between them.
#[cfg(unix)]
#[derive(Default)]
pub(in crate::executor) struct Captured {
    /// The first `HEAD_BYTES` of the stream.
    pub(in crate::executor) head: Vec<u8>,
    /// The last `TAIL_BYTES` of the stream, after the head.
    pub(in crate::executor) tail: Vec<u8>,
    /// The bytes between the head and the tail: counted, never kept.
    pub(in crate::executor) dropped: u64,
    /// Every byte the stream yielded: the head, the dropped bytes and the tail together. The
    /// report states it, so a person can check that kept plus dropped is what the command wrote
    /// and no byte went unaccounted (larry#319).
    pub(in crate::executor) bytes: u64,
}

#[cfg(unix)]
impl Captured {
    /// Adds the next bytes of the stream. The head fills first; the tail keeps the most recent
    /// `TAIL_BYTES`, and what it pushes out is counted as dropped. Every byte added is counted in
    /// `bytes`, so kept plus dropped is the stream's own length (larry#319).
    pub(in crate::executor) fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        let added = u64::try_from(bytes.len()).map_err(io::Error::other)?;
        self.bytes = self
            .bytes
            .checked_add(added)
            .ok_or_else(|| io::Error::other("the stream byte count overflowed"))?;
        let room = HEAD_BYTES.saturating_sub(self.head.len());
        let (head, tail) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(head);
        self.tail.extend_from_slice(tail);
        if self.tail.len() > TAIL_BYTES.saturating_mul(2) {
            self.trim()?;
        }
        Ok(())
    }

    /// Drops the tail's oldest bytes until it holds `TAIL_BYTES`, counting every one.
    pub(in crate::executor) fn trim(&mut self) -> io::Result<()> {
        let cut = self.tail.len().saturating_sub(TAIL_BYTES);
        self.tail.drain(..cut);
        let counted = u64::try_from(cut).map_err(io::Error::other)?;
        self.dropped = self
            .dropped
            .checked_add(counted)
            .ok_or_else(|| io::Error::other("the dropped byte count overflowed"))?;
        Ok(())
    }

    /// The kept bytes as text: the head, the [`cut_mark`] when bytes were dropped, then the
    /// tail. Returns the text and the dropped count.
    pub(in crate::executor) fn into_text(self) -> (String, u64) {
        let mut bytes = self.head;
        if self.dropped > 0 {
            bytes.extend_from_slice(cut_mark(self.dropped).as_bytes());
        }
        bytes.extend_from_slice(&self.tail);
        (String::from_utf8_lossy(&bytes).into_owned(), self.dropped)
    }
}

/// The one mark between the head and the tail of a cut stream: how many bytes are not there.
pub(in crate::executor) fn cut_mark(bytes: u64) -> String {
    format!("\n… {bytes} bytes cut …\n")
}

/// Cuts the middle out of `text`: its first `head` and last `tail` bytes stay, each on a
/// character boundary, with one [`cut_mark`] between them (larry#512). `unseen` is how many bytes
/// the capture dropped before `text` was made: its mark falls inside this cut, so those bytes are
/// counted in place of the mark's own text. Returns the count the new mark names, or `None` when
/// `text` fits and is left whole; a length that does not fit the count is the error.
pub(in crate::executor) fn cut_middle(
    text: &mut String,
    head: usize,
    tail: usize,
    unseen: u64,
) -> io::Result<Option<u64>> {
    if text.len() <= head.saturating_add(tail) {
        return Ok(None);
    }
    // Longer than both bounds together, so the head ends at or before the tail starts.
    let head_end = text.floor_char_boundary(head);
    let tail_start = text.ceil_char_boundary(text.len().saturating_sub(tail));
    let omitted = u64::try_from(tail_start.saturating_sub(head_end)).map_err(io::Error::other)?;
    let count = if unseen > 0 {
        let marked = u64::try_from(cut_mark(unseen).len()).map_err(io::Error::other)?;
        omitted.saturating_sub(marked).saturating_add(unseen)
    } else {
        omitted
    };
    text.replace_range(head_end..tail_start, &cut_mark(count));
    // The middle can be a mebibyte; the kept text holds only its own bytes from here on.
    text.shrink_to_fit();
    Ok(Some(count))
}

/// Cuts `text` to at most `bytes` on a character boundary and reports whether it cut.
pub(crate) fn clip(text: &mut String, bytes: usize) -> bool {
    if text.len() <= bytes {
        return false;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.truncate(end);
    true
}
