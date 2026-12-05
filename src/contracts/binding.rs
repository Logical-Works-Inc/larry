//! E65 canonical owner-resolved identity, independent of display prose.

use lgwks_macros::Error;
use lgwks_std::hash::Hasher;

use crate::contracts::authority::SecurityEpoch;
use crate::contracts::decode::{DecodeError, same_digest};
use crate::contracts::ids::ContentDigest;

use lgwks_std::json::serde::{Deserialize, Serialize};

/// Maximum bytes of one resolved identity field. The payload has its own bound,
/// [`MAX_BOUND_PAYLOAD_BYTES`].
pub const MAX_BOUND_FIELD_BYTES: usize = 65_536;

/// Maximum bytes of one effect's payload, counted as the owner streams it: the
/// size of the largest folder snapshot Larry copies (larry#481, larry#514).
pub const MAX_BOUND_PAYLOAD_BYTES: usize = 268_435_456;

/// The domain every field identity is hashed under.
const FIELD_DOMAIN: &[u8] = b"larry/e65/field/v1\0";

/// The payload's place in the fixed field order.
const PAYLOAD_PLACE: u8 = 4;

/// A field whose identity must survive display, admission and dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BindingField {
    /// Stable resource identity and version, not merely its path spelling.
    Resource,
    /// Resolved link identity/version or an explicit empty no-link identity.
    Symlink,
    /// Exact destination identity.
    Recipient,
    /// Exact account identity.
    Account,
    /// Exact payload or artifact bytes.
    Payload,
    /// Adapter identity and version.
    Adapter,
    /// Protocol schema version.
    Schema,
    /// Owner policy generation.
    PolicyEpoch,
    /// Runtime policy revision.
    PolicyRevision,
    /// Runtime security generation.
    SecurityEpoch,
    /// Complete command envelope, including tenant and operation.
    Command,
}

/// Typed failures of display binding; messages disclose no field contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum BindingError {
    /// A resolved identity no longer equals what was displayed.
    #[error("display binding changed: {field:?}; display the current effect before submitting")]
    Changed {
        /// Deterministic first differing field.
        field: BindingField,
    },
    /// Hashing would exceed the declared work bound.
    #[error("display field {field:?} exceeds {} bytes", MAX_BOUND_FIELD_BYTES)]
    TooLarge {
        /// Oversized field.
        field: BindingField,
    },
    /// The owner streamed more payload than one effect may bind.
    #[error("the effect payload exceeds {} bytes", MAX_BOUND_PAYLOAD_BYTES)]
    PayloadTooLarge,
    /// The owner could not resolve a name to the identity it would bind, so nothing was bound.
    #[error("display field {field:?} could not be resolved ({kind}); nothing was bound")]
    Unresolved {
        /// The identity that has no value.
        field: BindingField,
        /// What refused the lookup; no path is carried.
        kind: std::io::ErrorKind,
    },
    /// No immutable display was supplied for an external effect.
    #[error("effect has no display binding; display it before submitting")]
    MissingDisplay,
    /// Owner cannot supply the required atomic binding contract.
    #[error("owner does not support resolved compare-and-dispatch")]
    UnsupportedOwner,
    /// No single grant covers the complete effect.
    #[error("no single grant covers this tenant, holder, scopes, cost, unit and expiry")]
    NoCoveringGrant,
    /// Bound limits apply before scanning the grant list.
    #[error("grant list exceeds the bound of {capacity}")]
    TooManyGrants {
        /// The configured bound the list passed.
        capacity: usize,
    },
    /// A displayed grant has expired by the time of admission or dispatch.
    #[error("display authority expired; obtain current authority and display again")]
    Expired,
}

/// The payload identity of one effect, computed by the owner as it reads the
/// payload, so the memory used does not grow with its length (larry#481).
#[derive(Debug)]
pub struct PayloadHasher {
    /// The field digest in progress.
    hasher: Hasher,
    /// Payload bytes taken so far.
    taken: usize,
}

impl PayloadHasher {
    /// A hasher that has taken no byte.
    #[must_use]
    pub fn start() -> Self {
        let mut hasher = Hasher::new();
        hasher.update(FIELD_DOMAIN);
        hasher.update(&[PAYLOAD_PLACE]);
        Self { hasher, taken: 0 }
    }

    /// Takes the next bytes of the payload, however the owner cut them.
    ///
    /// # Errors
    /// [`BindingError::PayloadTooLarge`] once the bytes pass
    /// [`MAX_BOUND_PAYLOAD_BYTES`]; the hasher is spent, so no digest of a cut
    /// payload can follow.
    pub fn chunk(mut self, bytes: &[u8]) -> Result<Self, BindingError> {
        self.taken = self.taken.saturating_add(bytes.len());
        if self.taken > MAX_BOUND_PAYLOAD_BYTES {
            return Err(BindingError::PayloadTooLarge);
        }
        self.hasher.update(bytes);
        Ok(self)
    }

    /// The identity of the bytes taken.
    #[must_use]
    pub fn finish(self) -> PayloadDigest {
        PayloadDigest(ContentDigest::from_blake3(self.hasher.finalize()))
    }
}

/// The identity [`PayloadHasher`] gives; there is no other way to make one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadDigest(ContentDigest);

/// Six domain-separated digests in fixed specification order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub struct EffectTarget {
    /// Resource, symlink, recipient, account, payload and adapter identities.
    fields: [ContentDigest; 6],
}

impl EffectTarget {
    /// Hashes canonical owner bytes; empty values explicitly mean absent.
    /// Resource bytes must include identity AND version. Owners must not
    /// substitute mutable names for resolved identities. The payload comes as
    /// the identity its owner streamed it into.
    ///
    /// # Errors
    /// Refuses any other field larger than [`MAX_BOUND_FIELD_BYTES`] before hashing.
    pub fn new(
        resource: &[u8],
        symlink: &[u8],
        recipient: &[u8],
        account: &[u8],
        payload: PayloadDigest,
        adapter: &[u8],
    ) -> Result<Self, BindingError> {
        let inputs: [(BindingField, u8, &[u8]); 5] = [
            (BindingField::Resource, 0, resource),
            (BindingField::Symlink, 1, symlink),
            (BindingField::Recipient, 2, recipient),
            (BindingField::Account, 3, account),
            (BindingField::Adapter, 5, adapter),
        ];
        for (field, _, bytes) in inputs {
            if bytes.len() > MAX_BOUND_FIELD_BYTES {
                return Err(BindingError::TooLarge { field });
            }
        }
        // Tagged here, with every variable part last, so these stay concatenated:
        // the bytes journaled intents and effect keys already carry (larry#479).
        let [resource, symlink, recipient, account, adapter] = inputs
            .map(|(_, place, bytes)| ContentDigest::concatenated(&[FIELD_DOMAIN, &[place], bytes]));
        let fields = [resource, symlink, recipient, account, payload.0, adapter];
        Ok(Self { fields })
    }

    /// Each value of the six beside the name of its field, in the fixed canonical order,
    /// independent of enum layout.
    fn named<T>(
        [resource, symlink, recipient, account, payload, adapter]: [T; 6],
    ) -> [(BindingField, T); 6] {
        [
            (BindingField::Resource, resource),
            (BindingField::Symlink, symlink),
            (BindingField::Recipient, recipient),
            (BindingField::Account, account),
            (BindingField::Payload, payload),
            (BindingField::Adapter, adapter),
        ]
    }

    /// Returns immutable per-field identities in specification order.
    #[must_use]
    pub const fn fields(&self) -> &[ContentDigest; 6] {
        &self.fields
    }
}

/// Owner-resolved target with protocol and policy versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub struct ResolvedEffect {
    /// Fixed-size resolved field identities.
    target: EffectTarget,
    /// Schema understood by the owner.
    schema: u64,
    /// Policy generation observed by the owner.
    policy_epoch: SecurityEpoch,
}

impl ResolvedEffect {
    /// Records owner observations, without granting authority.
    #[must_use]
    pub const fn new(target: EffectTarget, schema: u64, policy_epoch: SecurityEpoch) -> Self {
        Self {
            target,
            schema,
            policy_epoch,
        }
    }

    /// Immutable target identities suitable for machine-readable display.
    #[must_use]
    pub const fn target(&self) -> &EffectTarget {
        &self.target
    }

    /// Canonical, versioned digest with unambiguous fixed-width framing.
    #[must_use]
    pub fn digest(&self) -> ContentDigest {
        let [resource, symlink, recipient, account, payload, adapter] = self.target.fields;
        ContentDigest::concatenated(&[
            b"larry/e65/resolved/v1\0",
            resource.as_bytes(),
            symlink.as_bytes(),
            recipient.as_bytes(),
            account.as_bytes(),
            payload.as_bytes(),
            adapter.as_bytes(),
            &self.schema.to_be_bytes(),
            &self.policy_epoch.value().to_be_bytes(),
        ])
    }

    /// Compares every field in specification order, naming the first swap.
    ///
    /// # Errors
    /// Returns [`BindingError::Changed`] for any changed field.
    pub fn verify(&self, current: &Self) -> Result<(), BindingError> {
        for ((field, expected), actual) in EffectTarget::named(self.target.fields)
            .into_iter()
            .zip(current.target.fields)
        {
            if expected != actual {
                return Err(BindingError::Changed { field });
            }
        }
        if self.schema != current.schema {
            return Err(BindingError::Changed {
                field: BindingField::Schema,
            });
        }
        if self.policy_epoch != current.policy_epoch {
            return Err(BindingError::Changed {
                field: BindingField::PolicyEpoch,
            });
        }
        Ok(())
    }
}

/// What an [`EffectBinding`] holds, in memory and on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
struct EffectBindingFields {
    /// Target the user was shown.
    resolved: ResolvedEffect,
    /// Complete displayed command and selected authority identity.
    digest: ContentDigest,
    /// Command and grant identity needed to verify the recorded digest.
    approval: ContentDigest,
    /// Pinned runtime policy revision.
    policy_revision: u64,
    /// Exclusive expiry of the selected authority.
    valid_until: std::time::SystemTime,
}

/// Immutable display identity persisted inside the durable intent. A decode derives its
/// digest again and refuses a stored one that differs (larry#478).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
#[serde(try_from = "EffectBindingFields")]
pub struct EffectBinding(EffectBindingFields);

impl TryFrom<EffectBindingFields> for EffectBinding {
    type Error = DecodeError;

    fn try_from(stored: EffectBindingFields) -> Result<Self, Self::Error> {
        let binding = Self::new(
            stored.resolved,
            stored.approval,
            stored.policy_revision,
            stored.valid_until,
        );
        same_digest("effect binding", stored.digest, binding.digest())?;
        Ok(binding)
    }
}

impl EffectBinding {
    /// Combines a resolved target with the displayed command/authority digest.
    #[must_use]
    pub fn new(
        resolved: ResolvedEffect,
        approval: ContentDigest,
        policy_revision: u64,
        valid_until: std::time::SystemTime,
    ) -> Self {
        let digest = display_digest(resolved, approval, policy_revision, valid_until);
        Self(EffectBindingFields {
            resolved,
            digest,
            approval,
            policy_revision,
            valid_until,
        })
    }

    /// Exact effect identities that were displayed.
    #[must_use]
    pub const fn resolved(&self) -> &ResolvedEffect {
        &self.0.resolved
    }

    /// Canonical display identity retained across replay and retries.
    #[must_use]
    pub const fn digest(&self) -> ContentDigest {
        self.0.digest
    }

    /// Checks runtime policy and expiry in addition to owner-resolved fields.
    ///
    /// # Errors
    /// Returns a policy revision swap or an expired authority refusal.
    pub fn verify_runtime(
        &self,
        revision: u64,
        at: std::time::SystemTime,
    ) -> Result<(), BindingError> {
        if self.0.policy_revision != revision {
            return Err(BindingError::Changed {
                field: BindingField::PolicyRevision,
            });
        }
        if at >= self.0.valid_until {
            return Err(BindingError::Expired);
        }
        Ok(())
    }
}

/// Fixed-width expiry encoding includes pre-epoch instants without arithmetic.
fn display_digest(
    resolved: ResolvedEffect,
    approval: ContentDigest,
    revision: u64,
    expiry: std::time::SystemTime,
) -> ContentDigest {
    let (sign, duration) = match expiry.duration_since(std::time::SystemTime::UNIX_EPOCH) {
        Ok(duration) => (0_u8, duration),
        Err(error) => (1_u8, error.duration()),
    };
    ContentDigest::concatenated(&[
        b"larry/e65/display/v1\0",
        resolved.digest().as_bytes(),
        approval.as_bytes(),
        &revision.to_be_bytes(),
        &[sign],
        &duration.as_nanos().to_be_bytes(),
    ])
}

/// The payload bound is exact (larry#481): a payload of [`MAX_BOUND_PAYLOAD_BYTES`] is taken,
/// and one byte more is refused. Source: CWE-770 (allocation without limits).
#[cfg(test)]
mod tests {
    use super::{BindingError, MAX_BOUND_PAYLOAD_BYTES, PayloadHasher};

    #[test]
    fn a_payload_at_its_bound_is_taken_and_one_byte_past_it_is_refused() {
        let mut hasher = PayloadHasher::start();
        hasher.taken = MAX_BOUND_PAYLOAD_BYTES.saturating_sub(1);
        let at = hasher.chunk(b"a");
        assert!(at.is_ok(), "a payload at the bound is taken");
        let past = at.and_then(|hasher| hasher.chunk(b"b"));
        assert!(
            matches!(past, Err(BindingError::PayloadTooLarge)),
            "one byte past the bound is refused: {past:?}"
        );
    }
}
