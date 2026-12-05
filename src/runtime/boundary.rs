//! The effect boundary's authority check (Cell 04, larry#477): the grant a
//! displayed effect was admitted under is judged again, with the current
//! resource policy, before every mutating reach.

use std::time::SystemTime;

use crate::contracts::authority::{
    Budget, EffectClaim, Grant, ResourcePolicy, validate_at_effect_boundary,
};
use crate::contracts::effect::EffectIntent;
use crate::contracts::error::AuthorityError;
use crate::contracts::ids::WorkerId;
use crate::contracts::replay::EffectRequest;

use super::Runtime;
use crate::runtime::error::RuntimeError;
use crate::runtime::owner::EffectOwner;
use crate::runtime::payload::Presentation;
use crate::runtime::projection::ProjectionBackend;

/// What one displayed effect presents at its effect boundary.
#[derive(Debug, Clone)]
pub(super) struct Boundary {
    /// The one grant the effect was displayed under.
    grant: Grant,
    /// The worker that presented it.
    holder: WorkerId,
    /// The authorized request: its scopes and its cost in its unit.
    request: EffectRequest,
}

impl Boundary {
    /// Binds a presented grant to the request it was authorized for.
    pub(super) const fn new(grant: Grant, holder: WorkerId, request: EffectRequest) -> Self {
        Self {
            grant,
            holder,
            request,
        }
    }

    /// The part of this record the journal keeps beside the request.
    pub(super) fn presentation(&self) -> Presentation {
        Presentation {
            grant: self.grant.clone(),
            holder: self.holder,
        }
    }
}

impl<P, O> Runtime<P, O>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    /// Judges the effect's grant at `at` before a mutating reach. An effect
    /// bound to a displayed target with no grant on record is refused; one
    /// with no displayed target was admitted under no grant.
    pub(super) fn check_boundary(
        &self,
        intent: &EffectIntent,
        at: SystemTime,
    ) -> Result<(), RuntimeError> {
        let held = self
            .live
            .get(&intent.operation())
            .and_then(|live| live.boundary.as_ref());
        if let Some(held) = held {
            let request = &held.request;
            let claim = EffectClaim::new(
                intent.tenant(),
                held.holder,
                request.required_scopes(),
                Budget::new(request.cost(), request.unit()),
            );
            let policy = ResourcePolicy::new(self.settings.policy.allowed_scopes().clone());
            validate_at_effect_boundary(&held.grant, &claim, &policy, at)?;
        } else if intent.binding().is_some() {
            return Err(AuthorityError::GrantNotRecorded {
                operation: intent.operation(),
            }
            .into());
        }
        Ok(())
    }
}
