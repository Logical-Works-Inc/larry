//! larry#485: the runtime has one ingress.
//!
//! `submit` here is the test client of `support`, which goes through
//! `Runtime::submit_protocol`. A second way in would skip negotiation, the
//! payload ceiling and the tenant's share of the pending set, so one tenant
//! could fill the queue for every other (CWE-770) and a payload of any size
//! could reach the journal (CWE-400).

mod sim_kit;
mod support;

use larry_contracts::authority::Scope;
use larry_contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use larry_contracts::effect::ReconciliationStrategy;
use larry_contracts::ids::{CommandId, ContentDigest, TenantId};
use larry_runtime::MAX_READY_WORK;
use larry_runtime::error::RuntimeError;
use larry_runtime::owner::fixture::ScriptedOwner;
use larry_runtime::runtime::Runtime;

use sim_kit::{Sim, replay, trace, work};
use support::admitted::admitted;
use support::{
    Client, TestRuntime, clock, command_id, operation, proposal, run, settings, submit, tenant,
};

/// A correction of `who`'s run `target`, numbered `index` under `tag`: no
/// effect, so it only takes a place in the pending set.
fn correction(who: TenantId, target: u8, index: usize, tag: u8) -> Sim<Command> {
    let mut id = [tag; 16];
    for (slot, byte) in id.iter_mut().zip(u32::try_from(index)?.to_be_bytes()) {
        *slot = byte;
    }
    let body = proposal(
        run(target),
        who,
        operation(target),
        &[],
        0,
        ReconciliationStrategy::RequiresHuman,
    );
    Ok(Command::new(
        admitted(CommandId::from_bytes, id),
        who,
        Vec::new(),
        CommandContent::new(
            CommandKind::Steer,
            lgwks_std::json::to_vec(&body)?.into_boxed_slice(),
        ),
    )?)
}

/// A payload one byte past the ceiling is refused at the door: nothing is
/// journaled, nothing is admitted and the owner is never reached. One at the
/// ceiling is admitted.
#[test]
fn an_oversized_payload_through_submit_is_refused() -> Sim<()> {
    let command = submit(
        command_id(1),
        &work(1, 1, 1, 1, ReconciliationStrategy::Queryable),
    )?;
    let size = command.content().payload().len();
    let mut capped = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    capped.max_payload_bytes = size.checked_sub(1).ok_or("the payload is empty")?;
    let mut runtime: TestRuntime = Runtime::new(capped.clone(), ScriptedOwner::new(), clock()?)?;

    let refused = runtime.submit(command.clone());
    let tick = runtime.tick()?;
    assert!(
        matches!(refused, Err(RuntimeError::PayloadTooLarge { bytes, ceiling })
            if bytes == size && ceiling == capped.max_payload_bytes),
        "one byte past the ceiling is refused: {refused:?}, then {tick:?}"
    );
    assert!(tick.admitted().is_empty(), "nothing is admitted: {tick:?}");
    assert!(runtime.journal().is_empty(), "nothing is journaled");
    assert!(
        runtime.owner().dispatched().is_empty(),
        "the owner is never reached"
    );

    capped.max_payload_bytes = size;
    let mut exact: TestRuntime = Runtime::new(capped, ScriptedOwner::new(), clock()?)?;
    exact.submit(command.clone())?;
    let journaled = exact.journal().len();
    let retried = exact.submit(command)?;
    assert_eq!(retried, CommandAcceptance::DuplicateReplay);
    assert_eq!(exact.journal().len(), journaled, "a retry journals nothing");
    assert_eq!(exact.tick()?.admitted(), &[command_id(1)]);
    Ok(())
}

/// For 1,000 seeds, tenant A offers more than the whole pending set and is held
/// at its share, and tenant B's commands are still admitted and reduced.
#[test]
fn sim_tenant_a_fills_ready_and_tenant_b_still_admits() -> Sim<()> {
    replay(0..1_000, |seed| -> Sim<(usize, usize, ContentDigest)> {
        let mut shared = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
        shared.max_tenants = usize::try_from(seed % 7)?.saturating_add(2);
        let share = MAX_READY_WORK
            .checked_div(shared.max_tenants)
            .ok_or("no tenant shares the pending set")?;
        let mut runtime: TestRuntime = Runtime::new(shared, ScriptedOwner::new(), clock()?)?;
        let (flood, other) = (tenant(1), tenant(2));

        let attempts = MAX_READY_WORK.saturating_add(usize::try_from(seed % 17)?);
        let mut held = 0_usize;
        for index in 0..attempts {
            match runtime.submit(correction(flood, 1, index, 0x41)?) {
                Ok(_) => held = held.saturating_add(1),
                Err(RuntimeError::ReadyWorkFull { .. }) => {}
                Err(error) => return Err(format!("seed {seed}: {error}").into()),
            }
        }

        let wanted = usize::try_from(seed % 5)?.saturating_add(1);
        let mut theirs = Vec::new();
        for index in 0..wanted {
            let command = correction(other, 2, index, 0x42)?;
            theirs.push(command.id());
            runtime
                .submit(command)
                .map_err(|error| format!("seed {seed}: tenant B is refused: {error}"))?;
        }
        assert_eq!(held, share, "seed {seed}: tenant A holds its share only");

        let mut admitted = Vec::new();
        for _ in 0..MAX_READY_WORK {
            let tick = runtime.tick()?;
            if tick.admitted().is_empty() {
                break;
            }
            admitted.extend_from_slice(tick.admitted());
        }
        assert!(
            theirs.iter().all(|id| admitted.contains(id)),
            "seed {seed}: every command of tenant B is reduced"
        );
        assert_eq!(
            admitted.len(),
            share.saturating_add(wanted),
            "seed {seed}: only what the door accepted is reduced"
        );
        Ok((held, admitted.len(), trace(runtime.journal())))
    })
}
