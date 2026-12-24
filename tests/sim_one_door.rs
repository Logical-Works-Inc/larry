//! larry#485: the runtime has one ingress.
//!
//! `submit` here is the test client of `support`, which goes through
//! `Runtime::submit_protocol`. A second way in would skip negotiation, the
//! payload ceiling and the tenant's share of the pending set, so one tenant
//! could fill the queue for every other (CWE-770) and a payload of any size
//! could reach the journal (CWE-400).

use crate::sim_kit;
use crate::support;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::contracts::ids::{CommandId, ContentDigest, TenantId};
#[cfg(unix)]
use lgwks_larry::runtime::DisplayedEffect;
use lgwks_larry::runtime::MAX_READY_WORK;
use lgwks_larry::runtime::error::RuntimeError;
#[cfg(unix)]
use lgwks_larry::runtime::journal::{Journal, JournalKey};
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::protocol::ProtocolError;
use lgwks_larry::runtime::{Runtime, restore};

use sim_kit::{Sim, replay, trace, work};
use support::admitted::admitted;
#[cfg(unix)]
use support::headless;
use support::{
    Client, TestRuntime, clock, command_id, operation, proposal, run, settings, submit, succeeded,
    tenant,
};

/// A `Steer` of `who`'s run `target` under `id`: no effect, so it only takes a
/// place in the pending set.
fn steer(id: CommandId, who: TenantId, target: u8) -> Sim<Command> {
    let body = proposal(
        run(target),
        who,
        operation(target),
        &[],
        0,
        ReconciliationStrategy::RequiresHuman,
    );
    let payload = lgwks_std::json::to_vec(&body)?.into_boxed_slice();
    let content = CommandContent::new(CommandKind::Steer, payload);
    Ok(Command::new(id, who, Vec::new(), content)?)
}

/// A correction of `who`'s run `target`, numbered `index` under `tag`.
fn correction(who: TenantId, target: u8, index: usize, tag: u8) -> Sim<Command> {
    let mut id = [tag; 16];
    for (slot, byte) in id.iter_mut().zip(u32::try_from(index)?.to_be_bytes()) {
        *slot = byte;
    }
    steer(admitted(CommandId::from_bytes, id), who, target)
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

/// larry#817, group commit at the one door: a batch through `submit_protocol_all`
/// is answered per command in its order, a command the door refuses takes no
/// place while the rest enter, the batch is durable when the call returns (a
/// restore of the file admits each once, in order), and a batch past the
/// pending bound is refused whole with nothing journaled.
#[cfg(unix)]
#[test]
fn sim_a_batch_through_the_door_is_answered_in_order_and_durable_on_return() -> Sim<()> {
    for seed in 1..=8_u8 {
        let guard = support::temp_dir::TempDir::new()?;
        let path = guard.path().join("batch.journal");
        let key = JournalKey::new([seed; 32]);
        let base = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
        let open = || Journal::open(&path, base.journal_capacity, &key);
        let mut runtime: TestRuntime =
            restore(base.clone(), ScriptedOwner::new(), clock()?, open()?)?;
        let who = tenant(seed);
        let offer = headless(who);
        let stranger = tenant(seed.saturating_add(100));
        let (mut batch, mut wanted) = (Vec::new(), Vec::new());
        for index in 1..=16_u8 {
            let owner = if index == 8 { stranger } else { who };
            let command = correction(owner, index, usize::from(index), seed)?;
            if index != 8 {
                wanted.push(command.id());
            }
            batch.push((&offer, command, None::<DisplayedEffect>));
        }
        let each = runtime.submit_protocol_all(batch)?;
        for (index, answer) in (1..=16_u8).zip(&each) {
            if index == 8 {
                assert!(
                    matches!(
                        answer,
                        Err(RuntimeError::Protocol(ProtocolError::TenantMismatch { .. }))
                    ),
                    "seed {seed}: the stranger's command is refused: {answer:?}"
                );
            } else {
                assert!(
                    matches!(answer, Ok((CommandAcceptance::Initial, 1))),
                    "seed {seed}: command {index}: {answer:?}"
                );
            }
        }
        let too_many = (0..=MAX_READY_WORK)
            .map(|index| Ok((&offer, correction(who, 1, index, 0xB0)?, None)))
            .collect::<Sim<Vec<_>>>()?;
        let held = runtime.journal().len();
        assert!(
            matches!(
                runtime.submit_protocol_all(too_many),
                Err(RuntimeError::Protocol(ProtocolError::Overloaded { .. }))
            ),
            "seed {seed}: a batch past the bound is refused whole"
        );
        assert_eq!(
            runtime.journal().len(),
            held,
            "seed {seed}: nothing journaled"
        );
        drop(runtime);
        let mut restored: TestRuntime =
            restore(base.clone(), ScriptedOwner::new(), clock()?, open()?)?;
        assert_eq!(
            restored.tick()?.admitted(),
            wanted.as_slice(),
            "seed {seed}"
        );
    }
    Ok(())
}

/// Each of `tenants` offers corrections until the door refuses it. Returns what
/// was taken, in order.
fn fill(runtime: &mut TestRuntime, tenants: u8, offered: &mut usize) -> Sim<Vec<Command>> {
    let mut taken = Vec::new();
    for who in 1..=tenants {
        for _ in 0..=MAX_READY_WORK {
            *offered = offered.saturating_add(1);
            let command = correction(tenant(who), who, *offered, 0x43)?;
            match runtime.submit(command.clone()) {
                Ok(_) => taken.push(command),
                Err(RuntimeError::ReadyWorkFull { .. } | RuntimeError::Protocol(_)) => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(taken)
}

/// A full pending set, and one command of each kind of used identity.
struct Full {
    /// The runtime holding the full set.
    runtime: TestRuntime,
    /// The command of a run that finished and retired.
    retired: Command,
    /// A command still in the pending set.
    waiting: Command,
    /// A command a tick has accepted.
    accepted: Command,
    /// How many commands that tick accepted.
    reduced: usize,
}

/// One run finishes and retires. Then up to sixteen tenants fill the pending
/// set, one tick accepts some, and the tenants fill it again.
fn full_set(seed: u64) -> Sim<Full> {
    let tenants = u8::try_from(2_u64 << (seed % 4))?;
    let mut shared = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    shared.max_tenants = usize::from(tenants);
    let mut single = shared.clone();
    single.run_capacity = 1;
    let owner = ScriptedOwner::scripted([succeeded(operation(201))]);
    let mut first_life: TestRuntime = Runtime::new(single, owner, clock()?)?;
    let body = work(201, 1, 201, 1, ReconciliationStrategy::Queryable);
    let retired = submit(command_id(201), &body)?;
    first_life.submit(retired.clone())?;
    let sealed = first_life.tick()?.receipts().len();
    // The next tick finds the run table full, so the sealed run retires. A
    // restore with the default table keeps what the retired run answers.
    first_life.tick()?;
    let journal = first_life.into_journal();
    let mut runtime: TestRuntime = restore(shared, ScriptedOwner::new(), clock()?, journal)?;

    let mut offered = 0_usize;
    let first = fill(&mut runtime, tenants, &mut offered)?;
    let reduced = runtime.tick()?.admitted().to_vec();
    let held = fill(&mut runtime, tenants, &mut offered)?;
    assert_eq!(
        (sealed, first.len(), held.len()),
        (1, MAX_READY_WORK, reduced.len()),
        "seed {seed}: one run sealed, the set full, then full again"
    );
    let index = usize::try_from(seed)?
        .checked_rem(held.len())
        .ok_or("the tick accepted nothing")?;
    let waiting = held.get(index).ok_or("past the fill")?.clone();
    let accepted = first
        .into_iter()
        .find(|command| reduced.first() == Some(&command.id()))
        .ok_or("the tick accepted no command of the first fill")?;
    Ok(Full {
        runtime,
        retired,
        waiting,
        accepted,
        reduced: reduced.len(),
    })
}

/// For 256 seeds, a full pending set of up to sixteen tenants answers every used
/// identity before any tick: a held and an accepted command replay, a retired
/// one and its reuse are named retired, a changed or stolen one is a conflict.
/// Nothing is written and only a new command is refused as overload (larry#491).
#[test]
fn sim_a_duplicate_behind_a_full_pending_set_is_answered_this_tick() -> Sim<()> {
    replay(0..256, |seed| -> Sim<(usize, usize, ContentDigest)> {
        let mut full = full_set(seed)?;
        let journaled = full.runtime.journal().len();

        for command in [full.waiting.clone(), full.accepted.clone()] {
            let retried = full.runtime.submit(command);
            assert!(
                matches!(retried, Ok(CommandAcceptance::DuplicateReplay)),
                "seed {seed}: a retry: {retried:?}"
            );
        }
        let other_work = work(30, 1, 30, 1, ReconciliationStrategy::Queryable);
        for command in [
            full.retired.clone(),
            submit(full.retired.id(), &other_work)?,
        ] {
            let answered = full.runtime.submit(command);
            assert!(
                matches!(answered, Err(RuntimeError::RunRetired { run: gone }) if gone == run(201)),
                "seed {seed}: a retired identity: {answered:?}"
            );
        }
        let (id, holder) = (full.waiting.id(), full.waiting.tenant());
        let stranger = if holder == tenant(1) {
            tenant(2)
        } else {
            tenant(1)
        };
        // Another tenant gets no retired identity either: run 201 was tenant 1's.
        let taken_back = steer(full.retired.id(), tenant(2), 100)?;
        for command in [
            steer(id, holder, 100)?,
            steer(id, stranger, 100)?,
            taken_back,
        ] {
            let answered = full.runtime.submit(command);
            assert!(
                matches!(answered, Err(RuntimeError::Command(_))),
                "seed {seed}: a changed or stolen identity: {answered:?}"
            );
        }
        let new = full.runtime.submit(correction(holder, 100, 0, 0x99)?);
        assert!(
            matches!(
                new,
                Err(RuntimeError::Protocol(ProtocolError::Overloaded { .. }))
            ),
            "seed {seed}: a new command needs room: {new:?}"
        );
        assert_eq!(
            full.runtime.journal().len(),
            journaled,
            "seed {seed}: no answer above writes anything"
        );

        let mut drained = 0_usize;
        for _ in 0..MAX_READY_WORK {
            let tick = full.runtime.tick()?;
            if tick.admitted().is_empty() {
                break;
            }
            drained = drained.saturating_add(tick.admitted().len());
        }
        assert_eq!(
            drained, MAX_READY_WORK,
            "seed {seed}: each held command is reduced once"
        );
        Ok((journaled, full.reduced, trace(full.runtime.journal())))
    })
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
