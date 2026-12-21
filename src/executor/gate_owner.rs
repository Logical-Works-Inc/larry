//! The owner boundary the executor presents: one step of a run is one external
//! effect. This is the runtime side of the admission gate's second job —
//! `super` admits the run and seals the report, while this module is the owner
//! the bound reach calls: the resolved target identity, the tenant check and
//! the step's work, run at most once and only for the operation it was set for
//! (larry#768). An unbound dispatch or a reconciliation reports unknown, a fact
//! the proposal's `RequiresHuman` strategy records as such rather than a success
//! it never observed.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;

use crate::contracts::authority::SecurityEpoch;
use crate::contracts::binding::{BindingError, EffectTarget, PayloadHasher, ResolvedEffect};
use crate::contracts::effect::{EffectIntent, EffectOutcome};
use crate::contracts::ids::{OperationId, TenantId};
use crate::runtime::owner::{EffectOwner, validate_proof};
use lgwks_runtime::kernel::cap::{Auth, Cap};

use super::super::{ExecError, repo_identity};

/// The schema version of the executor's own adapter contract, which a resolved
/// effect records.
const ADAPTER_SCHEMA: u64 = 1;

/// Where a step's work leaves its answer for the gate.
pub(in crate::executor) type Finished<R> = Rc<RefCell<Option<Result<R, ExecError>>>>;

/// The step the next bound reach may run, shared by the gate that sets it and the
/// owner the runtime holds.
pub(in crate::executor) type Next<'env> = Rc<RefCell<Option<Step<'env>>>>;

/// One external effect of a run: the operation it is admitted as, what its
/// binding names, and the work, held until the bound reach runs it at most once.
pub(in crate::executor) struct Step<'env> {
    /// The only operation whose reach may run the work.
    operation: OperationId,
    /// The adapter contract the binding names: task, command or proof.
    adapter: &'static [u8],
    /// The bytes the effect's payload binds to.
    bytes: Vec<u8>,
    /// The work, which answers whether it succeeded.
    work: Option<Box<dyn FnOnce() -> bool + 'env>>,
}

impl<'env> Step<'env> {
    /// A step that runs `work` for `operation`, and the place its answer is left.
    pub(in crate::executor) fn new<R: 'env>(
        operation: OperationId,
        adapter: &'static [u8],
        bytes: Vec<u8>,
        work: impl FnOnce() -> Result<R, ExecError> + 'env,
    ) -> (Self, Finished<R>) {
        let finished: Finished<R> = Rc::new(RefCell::new(None));
        let kept = Rc::clone(&finished);
        let step = Step {
            operation,
            adapter,
            bytes,
            work: Some(Box::new(move || {
                let answer = work();
                let succeeded = answer.is_ok();
                *kept.borrow_mut() = Some(answer);
                succeeded
            })),
        };
        (step, finished)
    }
}

/// The owner boundary the executor presents. The executor cannot be queried
/// after an unbound dispatch, so both unbound dispatch and reconciliation
/// report unknown — a fact the proposal's `RequiresHuman` strategy records as
/// such rather than a success it never observed.
pub(in crate::executor) struct TaskOwner<'env> {
    /// The repository path the run binds to.
    pub(in crate::executor) repo: &'env std::path::Path,
    /// The tenant the run belongs to; one state directory is one tenant.
    pub(in crate::executor) tenant: TenantId,
    /// The security generation the runtime's fence starts at: the epoch a
    /// resolved effect names, read from the runtime's own settings rather than
    /// a constant (larry#212).
    pub(in crate::executor) epoch: SecurityEpoch,
    /// The step the next bound reach may run.
    pub(in crate::executor) next: Next<'env>,
}

impl EffectOwner for TaskOwner<'_> {
    fn resolve(&mut self, _intent: &EffectIntent) -> Result<Option<ResolvedEffect>, BindingError> {
        let next = self.next.borrow();
        // With no step set there is nothing this owner would run, so nothing binds.
        let Some(step) = next.as_ref() else {
            return Ok(None);
        };
        // The identity is the path the kernel resolves, never the spelling: one that
        // cannot be resolved, or no longer resolves to itself, binds nothing (larry#496).
        let identity = repo_identity::bound(self.repo)?;
        let identity = identity.as_os_str().as_encoded_bytes();
        // The document is bound by its streamed identity: a session's document
        // holds an escaped instruction and passes the field bound (larry#481).
        let payload = PayloadHasher::start().chunk(&step.bytes)?.finish();
        let target = EffectTarget::new(
            identity,
            identity,
            b"",
            self.tenant.as_bytes(),
            payload,
            step.adapter,
        )?;
        // The schema version of the executor's own adapter contract, and the
        // generation the runtime's fence was built at.
        Ok(Some(ResolvedEffect::new(
            target,
            ADAPTER_SCHEMA,
            self.epoch,
        )))
    }

    fn dispatch_bound(
        &mut self,
        intent: &EffectIntent,
        proof: &Auth,
        required: &[Cap],
        _at: SystemTime,
    ) -> Result<EffectOutcome, BindingError> {
        validate_proof(proof, required)?;
        if intent.tenant() != self.tenant {
            return Err(BindingError::Changed {
                field: crate::contracts::binding::BindingField::Command,
            });
        }
        // The work is taken before it runs, so a second reach never re-runs it, and a
        // reach for any other operation never runs it at all.
        let work = match self.next.borrow_mut().as_mut() {
            Some(step) if step.operation == intent.operation() => step.work.take(),
            _ => None,
        };
        let Some(work) = work else {
            return Ok(EffectOutcome::Unknown {
                operation: intent.operation(),
            });
        };
        Ok(match work() {
            true => EffectOutcome::Succeeded {
                operation: intent.operation(),
            },
            false => EffectOutcome::Failed {
                operation: intent.operation(),
            },
        })
    }

    fn reconcile(&mut self, intent: &EffectIntent, _at: SystemTime) -> EffectOutcome {
        EffectOutcome::Unknown {
            operation: intent.operation(),
        }
    }
}
