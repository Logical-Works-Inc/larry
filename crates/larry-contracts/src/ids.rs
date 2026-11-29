//! Strongly-typed identifiers and content digests (spec C02, Cell 04).
//!
//! Each identifier is a distinct newtype over [`lgwks_std::id::Uuid`]
//! (lgwks_std feature `random`): two identifier kinds are never
//! interchangeable at the type level, so a `RunId` can never be passed
//! where a `TenantId` is required (rust-skills `type-newtype-ids`,
//! `api-newtype-safety`). Generation uses OS entropy through lgwks_std;
//! rehydration accepts canonical RFC 4122 text or raw bytes.
//!
//! No identifier is the nil or the max UUID (RFC 9562 sections 5.9 and 5.10):
//! either one is a value two callers can both name without ever being given it,
//! so every way to build an identifier, serde included, goes through the one
//! check that refuses both (larry#480). No version is required: recorded ids are
//! random or BLAKE3-derived bytes.
//!
//! [`ContentDigest`] is a BLAKE3 digest (lgwks_std feature `hash`,
//! INV-HASH-DETERMINISTIC: the same bytes always produce the same digest)
//! and is the canonical content-identity primitive used for command
//! dedup and terminal receipts.
//!
//! Wire note: serialized forms are transport data. C02 is a stateless
//! contract layer and makes no claim about authenticated wire integrity:
//! whoever can write a record can write a matching digest. A decode does
//! derive each content digest again and refuses a mismatch (larry#478).

use core::fmt;
use core::str::FromStr;

use lgwks_std::hash;
use lgwks_std::id::Uuid;

#[cfg(feature = "serde")]
use lgwks_std::json::serde as lgwks_serde;
#[cfg(feature = "serde")]
use lgwks_std::json::serde::de::Visitor;
#[cfg(feature = "serde")]
use lgwks_std::json::serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::IdError;

/// The nil UUID's bytes (RFC 9562 section 5.9).
const NIL: [u8; 16] = [0x00; 16];
/// The max UUID's bytes (RFC 9562 section 5.10).
const MAX: [u8; 16] = [0xff; 16];

/// The one admission every identifier passes, whatever built the bytes.
fn admitted(uuid: Uuid) -> Result<Uuid, IdError> {
    match *uuid.as_bytes() {
        NIL => Err(IdError::Nil),
        MAX => Err(IdError::Max),
        _ => Ok(uuid),
    }
}

/// Generates the identifier newtypes shared across the contract layer.
macro_rules! define_id {
    (
        $(#[$doc:meta])*
        $name:ident
    ) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Uuid);

        impl $name {
            /// Generates a fresh identifier from OS entropy.
            ///
            /// # Errors
            ///
            /// Returns [`IdError::Entropy`] when the OS entropy source fails.
            pub fn generate() -> Result<Self, IdError> {
                Uuid::new_v4()
                    .map_err(IdError::Entropy)
                    .and_then(admitted)
                    .map(Self)
            }

            /// Rehydrates an identifier from its raw 16 network-order bytes.
            ///
            /// This is the path for recorded and derived values; it imposes no
            /// version bits, mirroring `Uuid`'s `From<[u8; 16]>`.
            ///
            /// # Errors
            ///
            /// [`IdError::Nil`] or [`IdError::Max`] for the reserved values.
            pub fn from_bytes(raw: [u8; 16]) -> Result<Self, IdError> {
                admitted(Uuid::from(raw)).map(Self)
            }

            /// The identifier's raw 16 network-order bytes.
            #[must_use]
            pub fn as_bytes(&self) -> &[u8; 16] {
                self.0.as_bytes()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Uuid::parse(text)
                    .map_err(IdError::Parse)
                    .and_then(admitted)
                    .map(Self)
            }
        }

        #[cfg(feature = "serde")]
        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.collect_str(&self.0)
            }
        }

        #[cfg(feature = "serde")]
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                deserializer.deserialize_str(ReadText(Self::from_str))
            }
        }
    };
}

/// Reads a value from the text the format lends, so a decode copies none of it:
/// replay decodes ids and digests by the hundred thousand (larry#482).
#[cfg(feature = "serde")]
struct ReadText<T, E>(fn(&str) -> Result<T, E>);

#[cfg(feature = "serde")]
impl<T, E: fmt::Display> Visitor<'_> for ReadText<T, E> {
    type Value = T;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a string")
    }

    fn visit_str<F: lgwks_serde::de::Error>(self, text: &str) -> Result<T, F> {
        (self.0)(text).map_err(F::custom)
    }
}

define_id!(
    /// Identifies a tenant: the isolation boundary for every record the
    /// runtime admits (Cell 04 ordering; E35 cursor isolation).
    TenantId
);
define_id!(
    /// Identifies one run of the finite state algebra (Cell 04).
    RunId
);
define_id!(
    /// Identifies a Moo-owned workspace, distinct from a run or tenant.
    WorkspaceId
);
define_id!(
    /// Identifies a worker process holding delegated, attenuated authority
    /// (Cell 04 authority equation; D07 standing authority).
    WorkerId
);
define_id!(
    /// Identifies a command submission; stable across retries so duplicate
    /// submission is suppressed by identity (Cell 04 ordering, E28).
    CommandId
);
define_id!(
    /// Identifies the local effect record inside one run; distinct from the
    /// stable operation ID presented to the external endpoint.
    EffectId
);
define_id!(
    /// Identifies an effect operation at the external endpoint; assigned
    /// once at dispatch and reused verbatim on every reconciliation
    /// attempt, so endpoints can deduplicate (Cell 04 effect protocol).
    OperationId
);

impl EffectId {
    /// The local effect identity of `operation`: the same bytes, so a resumed
    /// run rebuilds the identity it recorded. An operation id is already an
    /// admitted value, so nothing here can be refused.
    #[must_use]
    pub const fn of_operation(operation: OperationId) -> Self {
        Self(operation.0)
    }
}

/// What marks a framed digest in text; a digest written before larry#479 has no mark.
const FRAMED_MARK: &str = "v2:";

/// What a digest is of. Each kind is its own domain, so one preimage read as two
/// kinds gives two digests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DigestKind {
    /// A caller's own parts ([`ContentDigest::over`]).
    Parts,
    /// A command's kind tag and payload.
    CommandContent,
    /// A command's scoped envelope.
    CommandEnvelope,
    /// An event's kind tag and payload.
    EventPayload,
    /// A terminal receipt's fields.
    TerminalReceipt,
    /// A consumer's empty history for one tenant.
    ConsumerOrigin,
    /// A consumer's chained history prefix.
    ConsumerPrefix,
    /// One journal entry as a consumer chains it.
    ConsumerEntry,
}

impl DigestKind {
    /// The domain string framed ahead of the parts. It stands in for a BLAKE3
    /// `derive_key` context, which lgwks_std does not offer (logicalworks-crates#1176).
    const fn domain(self) -> &'static str {
        match self {
            Self::Parts => "larry/digest/v2/parts",
            Self::CommandContent => "larry/digest/v2/command-content",
            Self::CommandEnvelope => "larry/digest/v2/command-envelope",
            Self::EventPayload => "larry/digest/v2/event-payload",
            Self::TerminalReceipt => "larry/digest/v2/terminal-receipt",
            Self::ConsumerOrigin => "larry/digest/v2/consumer-origin",
            Self::ConsumerPrefix => "larry/digest/v2/consumer-prefix",
            Self::ConsumerEntry => "larry/digest/v2/consumer-entry",
        }
    }
}

/// How a digest was computed. It travels with the digest, so a stored record is
/// checked by the rule that wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum DigestFormat {
    /// The parts concatenated, with no domain of their own: records written before
    /// larry#479, and the e65 binding family, whose parts carry their own tag and
    /// are fixed width.
    Concatenated,
    /// The domain and then each part, every one behind its length.
    Framed,
}

/// A BLAKE3 content digest (32 bytes) over canonical contract content.
///
/// Determinism is inherited from lgwks_std hashing (INV-HASH-DETERMINISTIC):
/// identical parts always produce an identical digest, which is what makes
/// dedup decisions and receipt identity replayable (E28, E55). A framed digest
/// is written `v2:<hex>`; bare hex is a digest from before larry#479.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentDigest {
    /// The 32 digest bytes.
    hash: hash::Digest,
    /// The rule that computed them.
    format: DigestFormat,
}

impl ContentDigest {
    /// Hashes `parts` as `kind`: the kind's domain and then each part are length
    /// framed, so neither a different split nor a different kind gives this digest.
    #[must_use]
    pub fn of(kind: DigestKind, parts: &[&[u8]]) -> Self {
        let mut hasher = hash::Hasher::new();
        hasher.write_framed(kind.domain().as_bytes());
        for part in parts {
            hasher.write_framed(part);
        }
        Self {
            hash: hasher.finalize(),
            format: DigestFormat::Framed,
        }
    }

    /// Hashes a caller's own byte parts, in order, as [`DigestKind::Parts`].
    #[must_use]
    pub fn over(parts: &[&[u8]]) -> Self {
        Self::of(DigestKind::Parts, parts)
    }

    /// Hashes the parts concatenated. Only for parts that are unambiguous by
    /// themselves, and for checking a record written that way.
    pub(crate) fn concatenated(parts: &[&[u8]]) -> Self {
        let mut hasher = hash::Hasher::new();
        for part in parts {
            hasher.update(part);
        }
        Self {
            hash: hasher.finalize(),
            format: DigestFormat::Concatenated,
        }
    }

    /// A digest a caller streamed itself over concatenated, self-tagged bytes
    /// (the e65 payload identity), so it keeps the unmarked form.
    pub(crate) const fn from_blake3(hash: hash::Digest) -> Self {
        Self {
            hash,
            format: DigestFormat::Concatenated,
        }
    }

    /// The digest of `parts` as `kind` under the rule `format` names.
    pub(crate) fn derive(format: DigestFormat, kind: DigestKind, parts: &[&[u8]]) -> Self {
        match format {
            DigestFormat::Concatenated => Self::concatenated(parts),
            DigestFormat::Framed => Self::of(kind, parts),
        }
    }

    /// The rule that computed this digest.
    pub(crate) const fn format(self) -> DigestFormat {
        self.format
    }

    /// The raw 32 digest bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.hash.as_bytes()
    }

    /// Lowercase hex form of the bytes (64 characters).
    #[must_use]
    pub fn to_hex(&self) -> String {
        self.hash.to_hex()
    }
}

impl fmt::Display for ContentDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.format == DigestFormat::Framed {
            f.write_str(FRAMED_MARK)?;
        }
        f.write_str(&self.hash.to_hex())
    }
}

#[cfg(feature = "serde")]
impl Serialize for ContentDigest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(self)
    }
}

#[cfg(feature = "serde")]
impl ContentDigest {
    /// The digest `text` writes: `v2:<hex>` framed, bare hex from before the frame.
    fn read(text: &str) -> Result<Self, hash::DigestParseError> {
        let (format, hex) = match text.strip_prefix(FRAMED_MARK) {
            Some(hex) => (DigestFormat::Framed, hex),
            None => (DigestFormat::Concatenated, text),
        };
        hash::Digest::from_hex(hex).map(|hash| Self { hash, format })
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ContentDigest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_str(ReadText(Self::read))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: [u8; 16] = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];

    #[test]
    fn same_bytes_rehydrate_to_equal_identifiers() -> Result<(), IdError> {
        let run_a = RunId::from_bytes(RAW)?;
        let run_b = RunId::from_bytes(RAW)?;
        assert_eq!(run_a, run_b);
        Ok(())
    }

    #[test]
    fn identifier_kinds_are_distinct_newtypes() -> Result<(), IdError> {
        // Distinct kinds over the same bytes are equal to themselves but
        // cannot be assigned to each other; the type system enforces it.
        let run = RunId::from_bytes(RAW)?;
        let tenant = TenantId::from_bytes(RAW)?;
        assert_eq!(run, RunId::from_bytes(run.as_bytes().to_owned())?);
        assert_eq!(tenant, TenantId::from_bytes(tenant.as_bytes().to_owned())?);
        Ok(())
    }

    #[test]
    fn display_roundtrips_through_parse() -> Result<(), IdError> {
        let id = TenantId::from_bytes(RAW)?;
        let text = id.to_string();
        assert_eq!(text.len(), 36);
        let parsed = text.parse::<TenantId>();
        assert!(
            matches!(parsed, Ok(ref value) if *value == id),
            "canonical display must parse: {parsed:?}"
        );
        Ok(())
    }

    #[test]
    fn malformed_identifier_text_is_a_typed_error() {
        let parsed = TenantId::from_str("not-a-uuid");
        assert!(matches!(parsed, Err(IdError::Parse(_))));
    }

    #[test]
    fn generate_yields_a_usable_identifier() {
        let generated = WorkerId::generate();
        assert!(
            generated.is_ok(),
            "entropy must be available: {generated:?}"
        );
    }

    #[test]
    fn digest_is_deterministic_over_identical_parts() {
        let first = ContentDigest::over(&[b"kind", b"payload"]);
        let repeated = ContentDigest::over(&[b"kind", b"payload"]);
        assert_eq!(first, repeated);
        assert_eq!(first.to_hex().len(), 64);
    }

    #[test]
    fn digest_differs_over_different_parts() {
        let alpha = ContentDigest::over(&[b"alpha"]);
        let beta = ContentDigest::over(&[b"beta"]);
        assert_ne!(alpha, beta);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn identifiers_and_digests_roundtrip_through_json() -> Result<(), Box<dyn std::error::Error>> {
        let id = RunId::from_bytes(RAW)?;
        let decoded: RunId = lgwks_std::json::from_str(&lgwks_std::json::to_string(&id)?)?;
        assert_eq!(decoded, id, "identifier must roundtrip through JSON");

        let digest = ContentDigest::over(&[b"x"]);
        let decoded_digest: ContentDigest =
            lgwks_std::json::from_str(&lgwks_std::json::to_string(&digest)?)?;
        assert_eq!(decoded_digest, digest, "digest must roundtrip through JSON");
        Ok(())
    }
}
