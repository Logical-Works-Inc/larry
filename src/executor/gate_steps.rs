//! One external effect of a run is one gated effect on the run's runtime
//! (larry#768): its own run id, display, intent, fence check and outcome in the
//! journal. The task's own effect (the clone), each model call of its brief
//! (larry#769), each acceptance command and each proof command (larry#770) goes
//! through [`Commands::effect`], so the work runs only inside the owner's bound
//! reach for that operation, and a withdrawal between two effects stops the second
//! before anything leaves or spawns.

use std::collections::BTreeSet;

use crate::contracts::authority::{
    AttenuationRequest, Budget, BudgetUnit, Grant, ResourcePolicy, Scope, attenuate,
};
use crate::contracts::binding::BindingError;
use crate::contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use crate::contracts::effect::ReconciliationStrategy;
use crate::contracts::error::AuthorityError;
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId, WorkerId};
use crate::runtime::Runtime;
use crate::runtime::error::RuntimeError;
use crate::runtime::owner::EffectOwner;
use crate::runtime::payload::WorkProposal;
use crate::runtime::projection::{FoldProjection, ProjectionBackend};
use crate::runtime::protocol::{PrincipalProof, ProtocolCapability, ProtocolOffer};

use super::owner::{Finished, Next, Step, TaskOwner};
use super::{EXECUTOR_CAPABILITIES, ExecError, TASK_COST, first_missing, identity, scope_name};
use crate::executor::fence_control::{self, FenceControl, Slot};
use crate::executor::ledger::runs::{WITHDRAWN, Withdrawal};
use crate::faults::{Fault, Faults};

/// What one effect is admitted as.
pub(in crate::executor) struct Spec {
    /// The text its run, operation and command ids are derived from.
    id: String,
    /// The scopes it needs.
    scopes: BTreeSet<Scope>,
    /// The adapter contract its binding names.
    adapter: &'static [u8],
    /// The bytes its payload binds to.
    bytes: Vec<u8>,
    /// Where it stands among the run's effects.
    slot: Slot,
}

impl Spec {
    /// The task's own effect, bound to its document.
    pub(super) fn task(task_id: &str, scopes: BTreeSet<Scope>, bytes: Vec<u8>) -> Spec {
        Spec {
            id: task_id.to_owned(),
            scopes,
            adapter: b"larry.executor/v1",
            bytes,
            slot: Slot::Task,
        }
    }

    /// The brief's model call at `at`, bound to the task digest and the bytes it sends. It
    /// invokes a model over the network and writes the reply as a file.
    pub(in crate::executor) fn model(task_id: &str, at: usize, bytes: Vec<u8>) -> Spec {
        Spec {
            id: format!("{task_id}/model/{at}"),
            scopes: BTreeSet::from([Scope::ModelInvoke, Scope::NetworkEgress, Scope::FileWrite]),
            adapter: b"larry.executor.model/v1",
            bytes,
            slot: Slot::Model(at),
        }
    }

    /// A session's model call at `at` (larry#771), bound to the session digest and the bytes
    /// it sends.
    pub(in crate::executor) fn asked(task_id: &str, at: usize, bytes: Vec<u8>) -> Spec {
        Spec {
            id: format!("{task_id}/model/{at}"),
            scopes: BTreeSet::from([Scope::ModelInvoke, Scope::NetworkEgress]),
            adapter: b"larry.executor.model/v1",
            bytes,
            slot: Slot::Model(at),
        }
    }

    /// A session's step `at` (larry#771): a command, read, edit or patch, bound to the
    /// session digest and what the person approved.
    pub(in crate::executor) fn step(
        task_id: &str,
        at: usize,
        scopes: BTreeSet<Scope>,
        bytes: Vec<u8>,
    ) -> Spec {
        Spec {
            id: format!("{task_id}/step/{at}"),
            scopes,
            adapter: b"larry.executor.step/v1",
            bytes,
            slot: Slot::Command(at),
        }
    }

    /// The apply of a session's change to the person's folder, after `steps` steps
    /// (larry#771), bound to the session digest and the diff the person read.
    pub(in crate::executor) fn apply(task_id: &str, steps: usize, bytes: Vec<u8>) -> Spec {
        Spec {
            id: format!("{task_id}/apply"),
            scopes: BTreeSet::from([Scope::FileWrite]),
            adapter: b"larry.executor.step/v1",
            bytes,
            slot: Slot::Command(steps),
        }
    }

    /// The acceptance command at `ordinal`, bound to the task digest and its argv.
    pub(in crate::executor) fn command(
        task_id: &str,
        ordinal: usize,
        scopes: BTreeSet<Scope>,
        bytes: Vec<u8>,
    ) -> Spec {
        Spec {
            id: format!("{task_id}/command/{ordinal}"),
            scopes,
            adapter: b"larry.executor.command/v1",
            bytes,
            slot: Slot::Command(ordinal),
        }
    }

    /// The proof command `name` (a "before" or "after" measure, a journey or the mutation
    /// run), standing at `slot`.
    pub(in crate::executor) fn proof(
        task_id: &str,
        name: &str,
        slot: Slot,
        scopes: BTreeSet<Scope>,
        bytes: Vec<u8>,
    ) -> Spec {
        Spec {
            id: format!("{task_id}/proof/{name}"),
            scopes,
            adapter: b"larry.executor.proof/v1",
            bytes,
            slot,
        }
    }
}

/// What one effect came to.
pub(in crate::executor) enum Reach<R> {
    /// The work ran inside the owner's reach and answered.
    Ran(R),
    /// Nothing ran; the line says what refused it.
    Refused(String),
}

/// The ids of one effect.
#[derive(Clone, Copy)]
struct Ids {
    /// The run the journal records it as.
    run: RunId,
    /// The operation the fence withdraws by name.
    operation: OperationId,
    /// The `Submit` command.
    command: CommandId,
}

/// The effects of one admitted run, submitted one at a time on its runtime.
pub(in crate::executor) struct Commands<'env, 'run> {
    /// The run's one runtime and journal.
    pub(super) runtime: &'run mut Runtime<FoldProjection, TaskOwner<'env>>,
    /// The step the owner's next bound reach may run.
    pub(super) next: Next<'env>,
    /// The state directory's tenant.
    pub(super) tenant: TenantId,
    /// The worker each grant is held by.
    pub(super) holder: WorkerId,
    /// The proof each effect's offer presents for that worker.
    pub(super) principal: PrincipalProof,
    /// The operator's policy every grant is attenuated by.
    pub(super) policy: &'run BTreeSet<Scope>,
    /// The operator's one host fence action.
    pub(super) fence_control: Option<FenceControl>,
    /// Where a fault beside an effect's outcome goes.
    pub(super) faults: &'run Faults,
    /// The row a person withdraws the run by (larry#772).
    pub(in crate::executor) withdrawal: Option<Withdrawal<'run>>,
}

impl<'env> Commands<'env, '_> {
    /// Admits `spec` and runs `work` inside its bound reach, or says what refused it.
    ///
    /// # Errors
    ///
    /// The work's own failure, a runtime failure, or [`ExecError::Unsealed`] when the work ran
    /// and its record could not be made durable.
    pub(in crate::executor) fn effect<R: 'env>(
        &mut self,
        spec: Spec,
        work: impl FnOnce() -> Result<R, ExecError> + 'env,
    ) -> Result<Reach<R>, ExecError> {
        let (run, operation, command) = identity::ids_of(&spec.id)?;
        let ids = Ids {
            run,
            operation,
            command,
        };
        let (step, finished) = Step::new(operation, spec.adapter, spec.bytes, work);
        *self.next.borrow_mut() = Some(step);
        let reached = self.submit(ids, &spec.scopes, spec.slot, &finished);
        // The step goes with the effect it was set for: one never reached is dropped unrun.
        self.next.borrow_mut().take();
        reached
    }

    /// Displays, negotiates, ticks and reads back the effect `ids`.
    fn submit<R>(
        &mut self,
        ids: Ids,
        required: &BTreeSet<Scope>,
        slot: Slot,
        finished: &Finished<R>,
    ) -> Result<Reach<R>, ExecError> {
        // Each effect is judged under its own admission lease, from the instant it is asked
        // for: a long command never leaves the next one expired.
        let expiry = self.runtime.renew_validity().map_err(ExecError::Gate)?;
        let proposal = WorkProposal::new(
            ids.run,
            self.tenant,
            ids.operation,
            required.clone(),
            TASK_COST,
            BudgetUnit::Requests,
            ReconciliationStrategy::RequiresHuman,
        );
        let payload = lgwks_std::json::to_vec(&proposal).map_err(RuntimeError::from)?;
        let command = Command::new(
            ids.command,
            self.tenant,
            Vec::new(),
            CommandContent::new(CommandKind::Submit, payload.into_boxed_slice()),
        )
        .map_err(RuntimeError::from)?;
        let grant = self.grant(expiry)?;
        let shown = match self
            .runtime
            .display(&command, self.holder, grant.as_slice())
        {
            Ok(shown) => shown,
            Err(RuntimeError::Binding(BindingError::NoCoveringGrant)) => {
                // The policy does not admit what the effect needs (the executor is
                // capable of every required scope, so the refusal is the policy's).
                // Nothing is cloned, written, spawned or invoked: the refusal comes
                // before any tick, and the owner is never reached.
                return Ok(Reach::Refused(match first_missing(required, self.policy) {
                    Some(scope) => format!("gate: policy_refuses: {}", scope_name(scope)),
                    None => String::from("gate: no covering grant"),
                }));
            }
            Err(other) => return Err(ExecError::Gate(other)),
        };
        // The ingress negotiates before the command is queued (E47): the
        // executor offers the runtime's own configured version range and the
        // SubmitCommand capability only, and it is headless — a task's question can
        // wait for no human here. It binds the proof of the worker it holds, the
        // same identity the display carries.
        let offer = ProtocolOffer::new(
            self.tenant,
            self.runtime.settings().protocol_range(),
            BTreeSet::from([ProtocolCapability::SubmitCommand]),
            true,
            false,
        )
        .authenticated(self.principal.clone());
        // The batch door with one step; a host grouping steps shares one sync (larry#817).
        let answered = match self
            .runtime
            .submit_protocol_all(vec![(&offer, command, Some(shown))])
        {
            Ok(mut each) => each.pop(),
            Err(refused) => Some(Err(refused)),
        };
        let acceptance = match answered {
            Some(Ok((acceptance, _version))) => acceptance,
            // A protocol refusal, or no answer, is a sealed denial: nothing ran.
            Some(Err(RuntimeError::Protocol(refusal))) => {
                return Ok(Reach::Refused(format!("gate: protocol: {refusal}")));
            }
            None => return Ok(Reach::Refused("gate: the door answered no step".to_owned())),
            Some(Err(other)) => return Err(ExecError::Gate(other)),
        };
        if let Some(control) = self.fence_control {
            fence_control::apply(self.runtime, control, ids.operation, slot)?;
        }
        // A run withdrawn from outside has this effect's operation fenced before the tick can
        // reach the owner (larry#772).
        let withdrawn = match self.withdrawal {
            Some(row) => row.asked()?,
            None => false,
        };
        if withdrawn {
            self.runtime
                .fence_mut()
                .revoke(ids.operation)
                .map_err(RuntimeError::from)?;
        }
        // A duplicate is this request already recorded under this one run id (E28,
        // larry#182 defect 3). The work must not run again, so the caller is answered
        // from the journal's own evidence: a settled run keeps its sealed report in
        // the ledger, and one whose executor died mid-task settles as unknown here.
        if acceptance == CommandAcceptance::DuplicateReplay {
            return Ok(Reach::Refused(settled_line(
                self.runtime,
                self.tenant,
                ids.run,
            )?));
        }
        let tick = match self.runtime.tick() {
            Ok(tick) => tick,
            Err(error) => {
                // The work may already have run. A tick whose sync refuses would
                // otherwise throw that away, so the caller is told it finished and
                // its record could not be made durable (larry#182). Work that failed
                // keeps its own failure, which is the more specific one, and the
                // refused record is an event beside it (larry#515).
                return Err(match finished.borrow_mut().take() {
                    Some(Ok(_)) => ExecError::Unsealed(error),
                    Some(Err(failure)) => {
                        self.faults.emit(Fault::RecordUnsealed {
                            refused: error.to_string(),
                        });
                        failure
                    }
                    None => ExecError::Gate(error),
                });
            }
        };
        match finished.borrow_mut().take() {
            // The work ran inside the bound reach; its answer is the effect's.
            Some(answer) => answer.map(Reach::Ran),
            // The gate refused: the line names the withdrawal, else the first reason.
            None => Ok(Reach::Refused(if withdrawn {
                String::from(WITHDRAWN)
            } else {
                fence_control::report_line(&tick)
            })),
        }
    }

    /// The one grant the policy leaves of what the executor holds until `expiry`: the worker
    /// gets it attenuated by the current policy (Cell 04's authority equation, larry#477). A
    /// policy that admits nothing the executor can do leaves none.
    fn grant(&self, expiry: std::time::SystemTime) -> Result<Option<Grant>, ExecError> {
        let capabilities = EXECUTOR_CAPABILITIES
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        let budget = Budget::new(TASK_COST, BudgetUnit::Requests);
        let held = Grant::new(
            self.tenant,
            self.holder,
            capabilities.clone(),
            budget,
            expiry,
            0,
        )
        .map_err(RuntimeError::from)?;
        let request = AttenuationRequest::new(self.holder, capabilities, budget, expiry);
        match attenuate(&held, &ResourcePolicy::new(self.policy.clone()), &request) {
            Ok(child) => Ok(Some(child)),
            Err(AuthorityError::EmptyAttenuation) => Ok(None),
            Err(refused) => Err(ExecError::Gate(refused.into())),
        }
    }
}

/// The one denial line a duplicate answers with, from the journal's own evidence:
/// what the run this request names settled as. A run nobody here can observe any
/// more reports `recovered`, so the caller can tell an earlier run's evidence from
/// work this call refused (larry#182 defect 3).
fn settled_line<P, O>(
    runtime: &Runtime<P, O>,
    tenant: TenantId,
    run: RunId,
) -> Result<String, ExecError>
where
    P: ProjectionBackend + Default,
    O: EffectOwner,
{
    Ok(
        match runtime.status(tenant, run).map_err(ExecError::Gate)? {
            Some(crate::contracts::state::RunState::OutcomeUnknown) => {
                String::from("gate: the run was recovered from its journal as unknown")
            }
            Some(state) => format!("gate: the run is already recorded as {state:?}"),
            None => String::from("gate: the request is already recorded under this run id"),
        },
    )
}
