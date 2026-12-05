//! The key a journal file's records are tagged under (larry#487, ADR 0193).
//!
//! The estate store chains records with an unkeyed hash, so a writer of the
//! state directory can rewrite history and compute a whole chain again
//! (CWE-354). Each record therefore ends in a keyed BLAKE3 tag over its
//! position, the tag before it and its entry, under a key the state directory
//! never holds (RFC 2104). Editing, dropping, moving or repeating a record
//! needs that key.

use std::fmt;

use lgwks_std::hash::{self, Digest};

/// Separates this tag from every other use of the same key.
const DOMAIN: &[u8] = b"larry.journal.record.v1";

/// The bytes a tag adds to a record.
pub(super) const TAG_BYTES: usize = 32;

/// A key only the journal's host holds.
///
/// It never appears in a record, an error or a `Debug` line.
#[derive(Clone)]
pub struct JournalKey([u8; 32]);

impl fmt::Debug for JournalKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JournalKey(..)")
    }
}

impl JournalKey {
    /// The key made of `bytes`, which the host drew at random and keeps outside
    /// the state directory.
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The tag of the record `body` at position `index`, after the record
    /// whose tag is `previous`.
    pub(super) fn tag(&self, index: u64, previous: &Digest, body: &[u8]) -> Digest {
        let body = hash::blake3(body);
        let message = [
            DOMAIN,
            &index.to_le_bytes(),
            previous.as_bytes(),
            body.as_bytes(),
        ]
        .concat();
        hash::keyed(&self.0, &message)
    }
}
