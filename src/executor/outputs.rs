//! A session's output store (larry#272, ADR 0240): a command's output that is cut
//! before the model sees it is kept whole, redacted, under a short ref, and the
//! `read_output` step shows any byte range of it. The model never runs a command
//! again to read the middle of a log it was shown the ends of.
//!
//! The store lives for the session and is bounded: at most [`STORE_BYTES`] of text,
//! the oldest output let go first. A ref the store no longer holds is a typed
//! refusal the model reads, never an empty answer. Nothing here reads a clock or a
//! random source: a ref is a digest of the text, so one seed replays one session.
//! Sources: Codex `compact_retained_tool_outputs`, Codelia's tool-output cache by
//! ref (larry#272), CWE-770 (every bound holds).

use std::collections::{BTreeMap, VecDeque};

use lgwks_macros::Error;

use super::digest_hex;
use super::run::{SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES, clip};

/// Most bytes of output one session keeps: 32 whole captures of a 1 MiB stream.
pub(super) const STORE_BYTES: usize = 64 << 20;

/// Most bytes one `read_output` shows, the same as a command's cut view.
pub(super) const RANGE_BYTES: usize = SHOWN_HEAD_BYTES + SHOWN_TAIL_BYTES;

/// Hex characters of a ref: 64 bits, unique within one session's outputs.
const REF_HEX: usize = 16;

/// Why a range was not shown; the model is told and may ask again.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(super) enum Unread {
    /// No output is kept under the ref: never given, or let go past [`STORE_BYTES`].
    #[error("no output is kept under ref {0}: run the command again to see it")]
    Unknown(String),
    /// The offset is at or past the end of the output.
    #[error("offset {offset} is past the output's {len} bytes")]
    Past {
        /// The offset asked for.
        offset: usize,
        /// The output's length.
        len: usize,
    },
}

/// The ref of `text`: the first [`REF_HEX`] hex characters of its BLAKE3 digest.
pub(super) fn reference_of(text: &str) -> String {
    digest_hex(text.as_bytes()).chars().take(REF_HEX).collect()
}

/// The outputs one session keeps, oldest first.
#[derive(Debug, Default)]
pub(super) struct Outputs {
    /// Each kept text by its ref.
    texts: BTreeMap<String, String>,
    /// The refs in the order they were kept.
    order: VecDeque<String>,
    /// The bytes every kept text holds.
    bytes: usize,
}

impl Outputs {
    /// Keeps `text` and returns its ref, letting the oldest outputs go until it fits.
    /// A text past [`STORE_BYTES`] alone is kept by its first [`STORE_BYTES`] bytes.
    pub(super) fn keep(&mut self, mut text: String) -> String {
        clip(&mut text, STORE_BYTES);
        let reference = reference_of(&text);
        if self.texts.contains_key(&reference) {
            return reference;
        }
        while self.bytes.saturating_add(text.len()) > STORE_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(gone) = self.texts.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(gone.len());
            }
        }
        self.bytes = self.bytes.saturating_add(text.len());
        self.order.push_back(reference.clone());
        self.texts.insert(reference.clone(), text);
        reference
    }

    /// The bytes every kept text holds; the sims check the bound with it.
    #[cfg(test)]
    pub(super) const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Up to [`RANGE_BYTES`] of the output under `reference` from `offset`, both ends
    /// moved back to a character boundary, under a line naming the range it covers.
    ///
    /// # Errors
    ///
    /// [`Unread::Unknown`] when no output is kept under the ref, [`Unread::Past`] when
    /// `offset` is at or past its end.
    pub(super) fn range(
        &self,
        reference: &str,
        offset: usize,
        length: usize,
    ) -> Result<String, Unread> {
        let unknown = || Unread::Unknown(reference.to_owned());
        let text = self.texts.get(reference).ok_or_else(unknown)?;
        if offset >= text.len() {
            return Err(Unread::Past {
                offset,
                len: text.len(),
            });
        }
        let start = text.floor_char_boundary(offset);
        let asked = offset.saturating_add(length.min(RANGE_BYTES));
        let end = text.floor_char_boundary(asked.min(text.len()));
        // A range narrower than its first character still shows that character.
        let end = if end > start {
            end
        } else {
            text.ceil_char_boundary(start.saturating_add(1))
        };
        let shown = text.get(start..end).ok_or_else(unknown)?;
        Ok(format!(
            "ref {reference} bytes {start}..{end} of {}\n{shown}",
            text.len()
        ))
    }
}

#[cfg(test)]
#[path = "sim_outputs.rs"]
mod sim;
