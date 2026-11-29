//! The runtime's one ingress (E47, larry#485): a command is journaled and held
//! only after its client's offer negotiates a version and the capabilities the
//! command needs, so a refusal mutates neither the pending set nor the journal.

use larry_contracts::command::{Command, CommandAcceptance, CommandKind};

use super::DisplayedEffect;
use super::Runtime;
use crate::MAX_READY_WORK;
use crate::error::RuntimeError;
use crate::owner::EffectOwner;
use crate::projection::ProjectionBackend;
use crate::protocol::{
    MAX_PROTOCOL_BACKOFF_TICKS, PrincipalIssuer, ProtocolError, ProtocolOffer, negotiate,
};

impl<P, O> Runtime<P, O>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    /// Hands out this runtime's one [`PrincipalIssuer`] (larry#488, CWE-290).
    ///
    /// The host's authentication layer takes it as soon as it builds or restores
    /// the runtime. Every later call is refused, so code that is handed the
    /// runtime afterwards cannot name a principal. A restored runtime issues its
    /// own: proofs of the runtime before it are foreign here.
    ///
    /// # Errors
    ///
    /// [`ProtocolError::IssuerTaken`] after the first call.
    pub fn principal_issuer(&mut self) -> Result<PrincipalIssuer, ProtocolError> {
        self.principals.issue()
    }

    /// Negotiates protocol version and capabilities, then durably admits a
    /// command.
    ///
    /// This is the only way a command enters the runtime (larry#485, ADR
    /// 0184): every caller presents an offer, and the payload ceiling and the
    /// tenant's share of the pending set are judged before anything is held, so
    /// a refusal cannot mutate the pending set or the journal. The command,
    /// with its displayed effect when present, is durably admitted before this
    /// returns (E28, ADR 0025).
    ///
    /// Returns the negotiated protocol version and how the command was accepted:
    /// a retry under one identity and one content is
    /// [`CommandAcceptance::DuplicateReplay`], which the caller can see instead of
    /// an acknowledgement that hides it (larry#182 defect 3).
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Protocol`] for unsupported versions, absent
    /// capabilities, headless questions, tenant mismatch, a principal proof this
    /// runtime did not issue for the tenant or overload, and the
    /// admission refusals ([`RuntimeError::Command`],
    /// [`RuntimeError::RunTenantMismatch`], [`RuntimeError::Binding`], the
    /// journal's) from the durable write itself.
    pub fn submit_protocol(
        &mut self,
        offer: &ProtocolOffer,
        command: Command,
        display: Option<DisplayedEffect>,
    ) -> Result<(CommandAcceptance, u16), RuntimeError> {
        let negotiated = negotiate(offer, self.settings.protocol_range())?;
        if matches!(
            command.content().kind(),
            CommandKind::Ask | CommandKind::Answer
        ) {
            // A question or an answer needs a human at the other end; a
            // headless client is refused, never a silent wait (E30).
            offer.serves_questions()?;
        }
        if negotiated.tenant != command.tenant() {
            return Err(ProtocolError::TenantMismatch {
                negotiated: negotiated.tenant,
                command: command.tenant(),
            }
            .into());
        }
        // A principal counts only on the proof this runtime issued for this
        // tenant. Any other is refused for every kind, before anything is held
        // (larry#488).
        let principal = offer
            .proof()
            .map(|proof| self.principals.admit(proof, negotiated.tenant))
            .transpose()?;
        // A retry or a reuse of a used identity takes no place, so a full set
        // answers it as at any other time and refuses only new work
        // (larry#491).
        if self.admitted.len() >= MAX_READY_WORK && self.needs_room(command.id())? {
            // A full set needs at least MAX_PROTOCOL_BACKOFF_TICKS ticks to
            // drain (asserted in `protocol`), so the capped delay is exact.
            return Err(ProtocolError::Overloaded {
                capacity: MAX_READY_WORK,
                retry_after_ticks: MAX_PROTOCOL_BACKOFF_TICKS,
            }
            .into());
        }
        // The command is acknowledged only once it is durable (E28): the version
        // returned is the acknowledgement, and the acceptance says whether this
        // request was already recorded (larry#182 defect 3). An answer carries
        // the offer's proven principal, never a client's claim (E30, larry#331).
        let acceptance = self.admit(command, display, principal)?;
        Ok((acceptance, negotiated.version))
    }
}
