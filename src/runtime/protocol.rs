//! Version and capability negotiation at the runtime ingress.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::contracts::ids::{TenantId, WorkerId};
use lgwks_macros::Error;

/// Minimum protocol version accepted by this runtime.
pub const MIN_PROTOCOL_VERSION: u16 = 1;
/// Maximum protocol version accepted by this runtime.
pub const MAX_PROTOCOL_VERSION: u16 = 1;
/// Maximum deterministic overload delay, measured in logical ticks. A door that refuses
/// a client for load names this delay, as [`ProtocolError::Overloaded`] does.
pub const MAX_PROTOCOL_BACKOFF_TICKS: u32 = 4;

/// A full pending set drains `MAX_RUNS_PER_TICK` commands a tick, so it needs at
/// least `MAX_PROTOCOL_BACKOFF_TICKS` ticks: the overload delay is always the cap.
const _: () = assert!(
    crate::runtime::MAX_READY_WORK >= crate::runtime::MAX_RUNS_PER_TICK.saturating_mul(4)
        && MAX_PROTOCOL_BACKOFF_TICKS == 4,
    "a full pending set takes at least the capped backoff to drain"
);

/// Capabilities a client may offer to the runtime protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum ProtocolCapability {
    /// Command submission.
    SubmitCommand,
    /// Human response to a question.
    HumanQuestion,
}

/// Inclusive protocol-version interval offered by a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolVersionRange(u16, u16);

impl ProtocolVersionRange {
    /// Creates an inclusive version interval; validity is checked at negotiation.
    #[must_use]
    pub const fn new(minimum: u16, maximum: u16) -> Self {
        Self(minimum, maximum)
    }

    /// The inclusive lower bound.
    #[must_use]
    pub(crate) const fn minimum(self) -> u16 {
        self.0
    }

    /// The inclusive upper bound.
    #[must_use]
    pub(crate) const fn maximum(self) -> u16 {
        self.1
    }
}

/// What ties a proof to the runtime that issued it: two marks are the same only
/// as clones of one allocation, so no caller can build a matching one.
#[derive(Debug, Clone, Default)]
struct Mark(Arc<()>);

impl PartialEq for Mark {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Mark {}

/// One runtime's authority to say who is speaking (larry#488, CWE-290).
///
/// [`Runtime::principal_issuer`](crate::runtime::Runtime::principal_issuer)
/// hands it out once. Its holder is that runtime's authentication layer: it
/// establishes who a client is and then mints the [`PrincipalProof`] the
/// client's offer presents. It has no public constructor and no `Clone`.
#[derive(Debug)]
pub struct PrincipalIssuer(Mark);

impl PrincipalIssuer {
    /// The proof that the holder authenticated `worker` for `tenant`.
    #[must_use]
    pub fn authenticate(&self, tenant: TenantId, worker: WorkerId) -> PrincipalProof {
        PrincipalProof {
            mark: self.0.clone(),
            tenant,
            worker,
        }
    }
}

/// An authenticated worker of one tenant at one runtime. Only that runtime's
/// [`PrincipalIssuer`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrincipalProof {
    /// The issuing runtime.
    mark: Mark,
    /// The tenant the worker was authenticated for.
    tenant: TenantId,
    /// The authenticated worker.
    worker: WorkerId,
}

/// One runtime's side of its principal proofs: the mark they must carry and
/// whether the issuer is out.
#[derive(Debug, Default)]
pub(crate) struct Principals {
    /// What this runtime's proofs carry.
    mark: Mark,
    /// Whether the one issuer was handed out.
    issued: bool,
}

impl Principals {
    /// The one issuer.
    ///
    /// # Errors
    ///
    /// [`ProtocolError::IssuerTaken`] after the first call.
    pub(crate) fn issue(&mut self) -> Result<PrincipalIssuer, ProtocolError> {
        if self.issued {
            return Err(ProtocolError::IssuerTaken);
        }
        self.issued = true;
        Ok(PrincipalIssuer(self.mark.clone()))
    }

    /// The worker `proof` names, for a request of `tenant`.
    ///
    /// # Errors
    ///
    /// [`ProtocolError::ForeignPrincipal`] for a proof another runtime issued,
    /// or one issued for another tenant.
    pub(crate) fn admit(
        &self,
        proof: &PrincipalProof,
        tenant: TenantId,
    ) -> Result<WorkerId, ProtocolError> {
        if proof.mark != self.mark || proof.tenant != tenant {
            return Err(ProtocolError::ForeignPrincipal { tenant });
        }
        Ok(proof.worker)
    }
}

/// Tenant-scoped protocol range and request requirements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolOffer(
    TenantId,
    ProtocolVersionRange,
    BTreeSet<ProtocolCapability>,
    bool,
    bool,
    Option<PrincipalProof>,
);

impl ProtocolOffer {
    /// Creates a protocol offer for one tenant.
    ///
    /// The offer carries no principal until [`Self::authenticated`] sets one.
    /// A client declares its capabilities; the host proves the worker a question
    /// is answered by, and an offer without that proof can never raise or answer
    /// a question (E30, larry#331).
    #[must_use]
    pub fn new(
        tenant_id: TenantId,
        version_range: ProtocolVersionRange,
        offered_capabilities: BTreeSet<ProtocolCapability>,
        is_headless: bool,
        needs_human_answer: bool,
    ) -> Self {
        Self(
            tenant_id,
            version_range,
            offered_capabilities,
            is_headless,
            needs_human_answer,
            None,
        )
    }

    /// Binds the host-authenticated principal this offer presents. Only this
    /// worker's answer counts, and a question a client asks can never be
    /// approved by its requester (E30, larry#331).
    ///
    /// It takes the proof the runtime's [`PrincipalIssuer`] minted, never a
    /// bare id, so a caller that builds an offer cannot choose who it is
    /// (larry#488):
    ///
    /// ```compile_fail
    /// use crate::contracts::ids::WorkerId;
    /// use crate::runtime::protocol::ProtocolOffer;
    ///
    /// fn name_myself(offer: ProtocolOffer, worker: WorkerId) -> ProtocolOffer {
    ///     offer.authenticated(worker)
    /// }
    /// ```
    #[must_use]
    pub fn authenticated(mut self, proof: PrincipalProof) -> Self {
        self.5 = Some(proof);
        self
    }

    /// The principal proof, when the host bound one.
    pub(crate) const fn proof(&self) -> Option<&PrincipalProof> {
        self.5.as_ref()
    }
}

impl ProtocolOffer {
    /// Whether the offering client can put a question before a human and
    /// carry the answer back: it offers `HumanQuestion`, is not headless and
    /// presents a host-authenticated principal (E30, E47, larry#331).
    ///
    /// # Errors
    ///
    /// [`ProtocolError::CapabilityMissing`] without `HumanQuestion`, then
    /// [`ProtocolError::HeadlessQuestion`] for a headless client, then
    /// [`ProtocolError::NoPrincipal`] for an offer the host did not bind to a
    /// worker.
    pub(crate) fn serves_questions(&self) -> Result<(), ProtocolError> {
        let &Self(_, _, ref capabilities, headless, _, ref principal) = self;
        if !capabilities.contains(&ProtocolCapability::HumanQuestion) {
            return Err(ProtocolError::CapabilityMissing {
                capability: ProtocolCapability::HumanQuestion,
            });
        }
        if headless {
            return Err(ProtocolError::HeadlessQuestion);
        }
        if principal.is_none() {
            return Err(ProtocolError::NoPrincipal);
        }
        Ok(())
    }
}

/// Negotiated version and tenant identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NegotiatedProtocol {
    /// Tenant bound to this negotiation.
    pub(crate) tenant: TenantId,
    /// Highest mutually supported protocol version.
    pub(crate) version: u16,
}

/// Typed refusals returned by negotiation and protocol submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ProtocolError {
    /// The offered range is reversed.
    #[error(
        "invalid protocol version range {min}..={max}; set the minimum no greater than the maximum"
    )]
    InvalidVersionRange {
        /// Inclusive lower bound supplied by the client.
        min: u16,
        /// Inclusive upper bound supplied by the client.
        max: u16,
    },
    /// No offered version is supported by this runtime.
    #[error(
        "unsupported protocol version range {offered_min}..={offered_max}; supported range is {supported_min}..={supported_max}"
    )]
    UnsupportedVersion {
        /// Lowest version offered by the client.
        offered_min: u16,
        /// Highest version offered by the client.
        offered_max: u16,
        /// Lowest version accepted by the runtime.
        supported_min: u16,
        /// Highest version accepted by the runtime.
        supported_max: u16,
    },
    /// A required capability is absent.
    #[error(
        "required protocol capability {capability:?} is absent; enable it or remove the dependent request"
    )]
    CapabilityMissing {
        /// Required capability not present in the offer.
        capability: ProtocolCapability,
    },
    /// A human question cannot be handled by a headless client.
    #[error(
        "human question cannot be served headlessly; attach an authorized response surface or remove the question requirement"
    )]
    HeadlessQuestion,
    /// A question or an answer arrived from an offer with no
    /// host-authenticated principal, so no worker's answer could count.
    #[error(
        "human question needs the host-authenticated principal; bind one with ProtocolOffer::authenticated"
    )]
    NoPrincipal,
    /// The runtime's one principal issuer was already handed out.
    #[error(
        "the principal issuer was already taken; the host that took it authenticates every client of this runtime"
    )]
    IssuerTaken,
    /// An offer's principal proof was issued by another runtime, or for
    /// another tenant.
    #[error(
        "the principal proof was not issued by this runtime for tenant {tenant}; ask the holder of its issuer for one"
    )]
    ForeignPrincipal {
        /// The tenant the request is made for.
        tenant: TenantId,
    },
    /// The offer and command belong to different tenants.
    #[error(
        "protocol offer is scoped to tenant {negotiated}, but command belongs to tenant {command}"
    )]
    TenantMismatch {
        /// Tenant named by the offer.
        negotiated: TenantId,
        /// Tenant named by the command.
        command: TenantId,
    },
    /// The bounded pending set is full.
    #[error("command queue is full at {capacity}; retry after {retry_after_ticks} logical ticks")]
    Overloaded {
        /// Maximum queued command count.
        capacity: usize,
        /// Deterministic retry delay in logical ticks.
        retry_after_ticks: u32,
    },
}

/// The highest version a client offering `offered` and `capabilities` shares with a
/// host that speaks `supported`, without mutating state.
///
/// This is the version and capability check
/// [`Runtime::submit_protocol`](crate::runtime::Runtime::submit_protocol) makes, for a
/// door that must refuse a client before it opens anything for it (E47, larry#835). It
/// admits nothing: the tenant, principal and overload checks stay with the submission.
///
/// # Errors
///
/// A reversed or unsupported range, or an offer without `SubmitCommand`.
pub fn agreed_version(
    offered: ProtocolVersionRange,
    capabilities: &BTreeSet<ProtocolCapability>,
    supported: ProtocolVersionRange,
) -> Result<u16, ProtocolError> {
    let ProtocolVersionRange(offered_min, offered_max) = offered;
    let supported_min = supported.minimum();
    let supported_max = supported.maximum();
    let lower = offered_min.max(supported_min);
    let upper = offered_max.min(supported_max);
    if offered_min > offered_max {
        return Err(ProtocolError::InvalidVersionRange {
            min: offered_min,
            max: offered_max,
        });
    }
    if lower > upper {
        return Err(ProtocolError::UnsupportedVersion {
            offered_min,
            offered_max,
            supported_min,
            supported_max,
        });
    }
    if !capabilities.contains(&ProtocolCapability::SubmitCommand) {
        return Err(ProtocolError::CapabilityMissing {
            capability: ProtocolCapability::SubmitCommand,
        });
    }
    Ok(upper)
}

/// Selects the highest overlapping protocol version without mutating state.
///
/// `supported` is the range the runtime's settings name, so a host that pins a
/// narrower or wider range negotiates it rather than a constant (larry#212).
///
/// Crate-internal: external callers negotiate through
/// [`Runtime::submit_protocol`](crate::runtime::Runtime::submit_protocol),
/// which also applies the tenant and overload checks a bare negotiation
/// cannot.
///
/// # Errors
/// Returns typed errors for unsupported bounds, missing capabilities, and a
/// human question that cannot be answered headlessly.
pub(crate) fn negotiate(
    offer: &ProtocolOffer,
    supported: ProtocolVersionRange,
) -> Result<NegotiatedProtocol, ProtocolError> {
    let &ProtocolOffer(tenant_id, range, ref capabilities, headless, needs_answer, ..) = offer;
    let version = agreed_version(range, capabilities, supported)?;
    if needs_answer && !capabilities.contains(&ProtocolCapability::HumanQuestion) {
        return Err(ProtocolError::CapabilityMissing {
            capability: ProtocolCapability::HumanQuestion,
        });
    }
    if needs_answer && headless {
        return Err(ProtocolError::HeadlessQuestion);
    }
    Ok(NegotiatedProtocol {
        tenant: tenant_id,
        version,
    })
}
