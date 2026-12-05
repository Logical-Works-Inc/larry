//! Why a decode through a constructor is refused (larry#478). A `Deserialize` derived over
//! private fields builds a record no constructor would, so each record its constructor can
//! refuse, or that holds a digest of its own content, is decoded into its fields and rebuilt
//! by that constructor. A stored digest is a claim: it is compared with the one the rebuilt
//! record derives (CWE-502, CWE-345).

use lgwks_macros::Error;

use crate::contracts::error::OrderingError;
use crate::contracts::ids::ContentDigest;

/// Why a stored record is not one its constructor would build.
#[derive(Debug, Error)]
pub(crate) enum DecodeError {
    /// The stored digest is not the digest of the stored content.
    #[error("stored {record} digest {stored} does not match its content, which derives {derived}")]
    DigestMismatch {
        /// Which record carried it.
        record: &'static str,
        /// The digest the record stored.
        stored: ContentDigest,
        /// The digest its content derives.
        derived: ContentDigest,
    },
    /// The record's causal citations are past their bound.
    #[error(transparent)]
    Ordering(#[from] OrderingError),
}

/// Refuses a stored digest that is not the derived one.
pub(crate) fn same_digest(
    record: &'static str,
    stored: ContentDigest,
    derived: ContentDigest,
) -> Result<(), DecodeError> {
    if stored == derived {
        Ok(())
    } else {
        Err(DecodeError::DigestMismatch {
            record,
            stored,
            derived,
        })
    }
}
