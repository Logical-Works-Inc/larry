//! The runtime's one ingress (E47, larry#485): a command is journaled and held
//! only after its client's offer negotiates a version and the capabilities the
//! command needs, so a refusal mutates neither the pending set nor the journal.

use crate::contracts::command::{Command, CommandAcceptance, CommandKind};
use crate::contracts::ids::{TenantId, WorkerId};

use super::DisplayedEffect;
use super::Runtime;
use crate::runtime::MAX_READY_WORK;
use crate::runtime::error::RuntimeError;
use crate::runtime::owner::EffectOwner;
use crate::runtime::projection::ProjectionBackend;
use crate::runtime::protocol::{
    MAX_PROTOCOL_BACKOFF_TICKS, PrincipalIssuer, ProtocolError, ProtocolOffer, negotiate,
};

/// How the door answered one command of a batch: its acceptance and the
/// negotiated protocol version, or its typed refusal.
pub type Admission = Result<(CommandAcceptance, u16), RuntimeError>;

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
        let (version, tenant, principal) = self.negotiate_offer(offer)?;
        self.door(offer, tenant, &command)?;
        let acceptance = self.admit(command, display, principal)?;
        Ok((acceptance, version))
    }

    /// [`Runtime::submit_protocol`] for a batch from any number of clients,
    /// with one journal sync for all of it: group commit (larry#817). An
    /// admission is one device flush, so one command at a time caps a runtime
    /// at one admission per flush.
    ///
    /// Each command is judged under its own offer as the one-command door
    /// judges it and answered in its place: a refused one takes no place and
    /// the rest still enter. Every command answered `Ok` is durable when this
    /// returns. A question or an answer is admitted on its own sync, since the
    /// question book folds it only once it is durable.
    ///
    /// # Errors
    ///
    /// [`ProtocolError::Overloaded`] for a batch longer than `MAX_READY_WORK`
    /// (nothing is held), and the journal's sync refusal, after which no
    /// command of the batch is held in memory and a restore admits each one the
    /// file took, once.
    pub fn submit_protocol_all(
        &mut self,
        batch: Vec<(&ProtocolOffer, Command, Option<DisplayedEffect>)>,
    ) -> Result<Vec<Admission>, RuntimeError> {
        if batch.len() > MAX_READY_WORK {
            return Err(overloaded().into());
        }
        let mut answers = Vec::with_capacity(batch.len());
        let mut staged = self.staging();
        for (offer, command, display) in batch {
            let (version, tenant, principal) = match self.negotiate_offer(offer) {
                Ok(agreed) => agreed,
                Err(refused) => {
                    answers.push(Err(refused));
                    continue;
                }
            };
            if let Err(refused) = self.door(offer, tenant, &command) {
                answers.push(Err(refused));
                continue;
            }
            let question = matches!(
                command.content().kind(),
                CommandKind::Ask | CommandKind::Answer
            );
            let answer = if question {
                self.commit(staged)?;
                let answer = self.admit(command, display, principal);
                staged = self.staging();
                answer
            } else {
                self.stage(&mut staged, command, display, principal)
            };
            answers.push(answer.map(|acceptance| (acceptance, version)));
        }
        self.commit(staged)?;
        Ok(answers)
    }

    /// The version the offer agrees and the principal its proof names. A
    /// principal counts only on the proof this runtime issued for the offer's
    /// tenant; any other is refused before anything is held (larry#488).
    fn negotiate_offer(
        &mut self,
        offer: &ProtocolOffer,
    ) -> Result<(u16, TenantId, Option<WorkerId>), RuntimeError> {
        let negotiated = negotiate(offer, self.settings.protocol_range())?;
        let principal = offer
            .proof()
            .map(|proof| self.principals.admit(proof, negotiated.tenant))
            .transpose()?;
        Ok((negotiated.version, negotiated.tenant, principal))
    }

    /// The door's judgement of one command under `offer`, before anything is
    /// held: a question needs a human at the other end (E30), the command is
    /// the offer's tenant's, and a full pending set refuses new work while a
    /// retry or a reuse of a used identity takes no place (larry#491).
    fn door(
        &self,
        offer: &ProtocolOffer,
        tenant: TenantId,
        command: &Command,
    ) -> Result<(), RuntimeError> {
        if matches!(
            command.content().kind(),
            CommandKind::Ask | CommandKind::Answer
        ) {
            offer.serves_questions()?;
        }
        if tenant != command.tenant() {
            return Err(ProtocolError::TenantMismatch {
                negotiated: tenant,
                command: command.tenant(),
            }
            .into());
        }
        if self.pending_beside(command.content().kind(), None) >= MAX_READY_WORK
            && self.needs_room(command.id())?
        {
            return Err(overloaded().into());
        }
        Ok(())
    }
}

/// A full pending set: it needs at least `MAX_PROTOCOL_BACKOFF_TICKS` ticks to
/// drain (asserted in `protocol`), so the capped delay is exact.
const fn overloaded() -> ProtocolError {
    ProtocolError::Overloaded {
        capacity: MAX_READY_WORK,
        retry_after_ticks: MAX_PROTOCOL_BACKOFF_TICKS,
    }
}
