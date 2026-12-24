//! Cell 05, E28/E30/E65, D48, larry#75/#182/#209: the admission seams the
//! public surface cannot reach — the global pending bound, display evidence
//! on a non-submit command, question-book passthrough, dispatch without a
//! durable intent, zero-identity keys, reaches without a live entry, the
//! memory-journal seam and a lost file acknowledgement.

use std::time::{Duration, SystemTime};

use crate::contracts::authority::{BudgetUnit, Scope};
use crate::contracts::binding::BindingError;
use crate::contracts::command::{Command, CommandAcceptance, CommandContent, CommandKind};
use crate::contracts::effect::{EffectIntent, EffectOutcome, ReconciliationStrategy};
use crate::contracts::error::IdError;
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId};
use lgwks_runtime::kernel::broker::Authority;
use lgwks_runtime::kernel::cap::Cap;

use super::{
    Ack, JOURNAL_KEY, Outcome, Rt, START_SECS, clock, command, ids, memory, offer, seeded_submit,
    settings, work_body,
};
use crate::admitted::admitted;
use crate::runtime::MAX_READY_WORK;
use crate::runtime::error::RuntimeError;
use crate::runtime::fence::{FenceRefusal, effect_key};
use crate::runtime::journal::Journal;
use crate::runtime::owner::fixture::ScriptedOwner;
use crate::runtime::projection::FoldProjection;
use crate::runtime::protocol::ProtocolError;
use crate::runtime::{Runtime, TickItem, TickReport, restore};

// Source: Cell 05 (one global bound beside the tenant shares) and CWE-400.
// The global bound fires only when no tenant is past its share: 257 tenants
// fill the set and the 257th is refused naming 256, writing nothing.
#[test]
fn sim_global_pending_set_refuses_past_its_bound() -> Outcome {
    let mut runtime = memory(ScriptedOwner::new())?;
    for seed in 0..256_u64 {
        let tenant = admitted(TenantId::from_bytes, ids(1, seed));
        let body = work_body(
            admitted(RunId::from_bytes, ids(2, seed)),
            tenant,
            admitted(OperationId::from_bytes, ids(3, seed)),
        );
        runtime.ack(command(
            admitted(CommandId::from_bytes, ids(4, seed)),
            CommandKind::Steer,
            &body,
        )?)?;
    }
    let before = runtime.journal().len();
    let tenant = admitted(TenantId::from_bytes, ids(1, 257));
    let body = work_body(
        admitted(RunId::from_bytes, ids(2, 257)),
        tenant,
        admitted(OperationId::from_bytes, ids(3, 257)),
    );
    let refused = runtime.ack(command(
        admitted(CommandId::from_bytes, ids(4, 257)),
        CommandKind::Steer,
        &body,
    )?);
    assert!(
        matches!(
            refused,
            Err(RuntimeError::ReadyWorkFull { capacity }) if capacity == MAX_READY_WORK
        ),
        "the 257th admission is refused: {refused:?}"
    );
    assert_eq!(
        runtime.journal().len(),
        before,
        "the refusal writes nothing"
    );
    Ok(())
}

// Source: E28 (a retry of an acknowledged command is a replay) and larry#491.
// A full set refuses a new command at the ingress; the retry of a held one,
// which takes no place, is answered.
#[test]
fn sim_a_full_set_answers_a_used_identity_at_the_ingress() -> Outcome {
    let steer = |index: u64| -> Result<Command, Box<dyn std::error::Error>> {
        let body = work_body(
            admitted(RunId::from_bytes, ids(2, index)),
            admitted(TenantId::from_bytes, ids(1, index)),
            admitted(OperationId::from_bytes, ids(3, index)),
        );
        command(
            admitted(CommandId::from_bytes, ids(4, index)),
            CommandKind::Steer,
            &body,
        )
    };
    for seed in 0..8_u64 {
        let mut runtime = memory(ScriptedOwner::new())?;
        for index in 0..256_u64 {
            let next = steer(index)?;
            runtime.submit_protocol(&offer(next.tenant()), next, None)?;
        }
        let held = steer(seed.wrapping_mul(31))?;
        let (retried, _) = runtime.submit_protocol(&offer(held.tenant()), held, None)?;
        assert_eq!(retried, CommandAcceptance::DuplicateReplay, "seed {seed}");
        let new = steer(seed.wrapping_add(256))?;
        let refused = runtime.submit_protocol(&offer(new.tenant()), new, None);
        assert!(
            matches!(
                refused,
                Err(RuntimeError::Protocol(ProtocolError::Overloaded { .. }))
            ),
            "seed {seed}: a new command needs room: {refused:?}"
        );
    }
    Ok(())
}

// Source: E65 (a display is only ever made for a submission). Admitting a
// non-submit command with display evidence is refused before any journal
// write, naming the unsupported kind.
#[test]
fn sim_admit_with_display_on_non_submit_is_refused() -> Outcome {
    struct ResolvingOwner;
    impl crate::runtime::owner::EffectOwner for ResolvingOwner {
        fn resolve(
            &mut self,
            _intent: &crate::contracts::effect::EffectIntent,
        ) -> Result<
            Option<crate::contracts::binding::ResolvedEffect>,
            crate::contracts::binding::BindingError,
        > {
            let body = crate::contracts::binding::PayloadHasher::start().chunk(b"e")?;
            let target = crate::contracts::binding::EffectTarget::new(
                b"a",
                b"b",
                b"c",
                b"d",
                body.finish(),
                b"f",
            )?;
            Ok(Some(crate::contracts::binding::ResolvedEffect::new(
                target,
                1,
                crate::contracts::authority::SecurityEpoch::INITIAL,
            )))
        }
        fn reconcile(
            &mut self,
            intent: &crate::contracts::effect::EffectIntent,
            _at: SystemTime,
        ) -> EffectOutcome {
            EffectOutcome::Unknown {
                operation: intent.operation(),
            }
        }
    }
    let tenant = admitted(TenantId::from_bytes, [0xA1; 16]);
    let holder = admitted(crate::contracts::ids::WorkerId::from_bytes, [0xB2; 16]);
    let mut runtime: Runtime<FoldProjection, ResolvingOwner> =
        Runtime::new(settings()?, ResolvingOwner, clock())?;
    let body = work_body(
        admitted(RunId::from_bytes, [1; 16]),
        tenant,
        admitted(OperationId::from_bytes, [1; 16]),
    );
    let submit = command(
        admitted(CommandId::from_bytes, [2; 16]),
        CommandKind::Submit,
        &body,
    )?;
    let grant = crate::contracts::authority::Grant::new(
        tenant,
        holder,
        [Scope::FileRead].into_iter().collect(),
        crate::contracts::authority::Budget::new(10, BudgetUnit::Requests),
        epoch_plus(3_600)?,
        0,
    )?;
    let shown = runtime.display(&submit, holder, &[grant])?;
    let cancel = command(
        admitted(CommandId::from_bytes, [3; 16]),
        CommandKind::Cancel,
        &body,
    )?;
    let before = runtime.journal().len();
    let refused = runtime.admit(cancel, Some(shown), None);
    assert!(
        matches!(
            refused,
            Err(RuntimeError::UnsupportedCommand(CommandKind::Cancel))
        ),
        "a display on a non-submit is refused: {refused:?}"
    );
    assert_eq!(
        runtime.journal().len(),
        before,
        "the refusal writes nothing"
    );
    Ok(())
}

// Source: E30 (questions enter only through Ask and Answer). Every other
// command kind carries no question: the check passes it through without
// touching the book or the journal.
#[test]
fn sim_check_question_ignores_non_question_commands() -> Outcome {
    let mut runtime = memory(ScriptedOwner::new())?;
    let tenant = admitted(TenantId::from_bytes, [0xA3; 16]);
    for kind in [CommandKind::Submit, CommandKind::Steer, CommandKind::Cancel] {
        let body = work_body(
            admitted(RunId::from_bytes, [4; 16]),
            tenant,
            admitted(OperationId::from_bytes, [5; 16]),
        );
        let command = command(admitted(CommandId::from_bytes, [6; 16]), kind, &body)?;
        assert!(
            runtime
                .check_question(&command, SystemTime::UNIX_EPOCH, None)
                .is_ok(),
            "{kind:?} carries no question"
        );
    }
    Ok(())
}

// Source: E30 (a pending question holds only its submit). Awaiting an answer
// is false for any command that is not a submit, and for a submit whose
// body does not decode: neither invents a wait.
#[test]
fn sim_awaits_answer_refuses_non_submit_and_garbage() -> Outcome {
    let runtime = memory(ScriptedOwner::new())?;
    let tenant = admitted(TenantId::from_bytes, [0xA4; 16]);
    let body = work_body(
        admitted(RunId::from_bytes, [7; 16]),
        tenant,
        admitted(OperationId::from_bytes, [8; 16]),
    );
    let cancel = command(
        admitted(CommandId::from_bytes, [9; 16]),
        CommandKind::Cancel,
        &body,
    )?;
    assert!(
        !runtime.awaits_answer(
            admitted(RunId::from_bytes, [7; 16]),
            &cancel,
            SystemTime::UNIX_EPOCH
        ),
        "only a submit waits on an answer"
    );
    let garbage = Command::new(
        admitted(CommandId::from_bytes, [10; 16]),
        tenant,
        Vec::new(),
        CommandContent::new(CommandKind::Submit, Box::from(&b"not json"[..])),
    )?;
    assert!(
        !runtime.awaits_answer(
            admitted(RunId::from_bytes, [7; 16]),
            &garbage,
            SystemTime::UNIX_EPOCH
        ),
        "an undecodable submit waits on nothing"
    );
    Ok(())
}

// Source: Cell 04 (reservation is persisted before dispatch). Dispatching an
// effect with no durable intent is refused naming the operation, before any
// fence check, owner reach or journal write.
#[test]
fn sim_dispatch_without_a_durable_intent_is_refused() -> Outcome {
    use crate::runtime::TickReport;
    let mut runtime = memory(ScriptedOwner::new())?;
    let operation = admitted(OperationId::from_bytes, [0xB1; 16]);
    let intent = crate::contracts::effect::EffectIntent::new(
        admitted(crate::contracts::ids::EffectId::from_bytes, [0xB2; 16]),
        operation,
        admitted(RunId::from_bytes, [0xB3; 16]),
        admitted(TenantId::from_bytes, [0xB4; 16]),
        ReconciliationStrategy::Queryable,
        crate::contracts::authority::SecurityEpoch::INITIAL,
    );
    let mut report = TickReport::default();
    let refused = runtime.dispatch(
        admitted(RunId::from_bytes, [0xB3; 16]),
        intent,
        SystemTime::UNIX_EPOCH,
        &mut report,
    );
    assert!(
        matches!(
            refused,
            Err(RuntimeError::IntentNotDurable { operation: op }) if op == operation
        ),
        "dispatch without a reservation is refused: {refused:?}"
    );
    assert!(report.outcomes().is_empty(), "nothing was observed");
    assert!(
        runtime.owner().dispatched().is_empty(),
        "the owner is never reached without a reservation"
    );
    Ok(())
}

// Source: larry#182 (the dispatch budget is a fold), larry#480 and CWE-20. An all-zero tenant,
// run or operation from a hostile generator names no effect. The id type refuses it at
// construction and at decode, so no intent carrying one reaches a key or an owner.
#[test]
fn sim_zero_identity_key_is_refused_before_the_live_check() {
    let nil = "\"00000000-0000-0000-0000-000000000000\"";
    assert!(
        matches!(TenantId::from_bytes([0; 16]), Err(IdError::Nil))
            && lgwks_std::json::from_str::<TenantId>(nil).is_err(),
        "an all-zero tenant names no effect key"
    );
    assert!(
        matches!(RunId::from_bytes([0; 16]), Err(IdError::Nil))
            && lgwks_std::json::from_str::<RunId>(nil).is_err(),
        "an all-zero run names no effect key"
    );
    assert!(
        matches!(OperationId::from_bytes([0; 16]), Err(IdError::Nil))
            && lgwks_std::json::from_str::<OperationId>(nil).is_err(),
        "an all-zero operation names no effect key"
    );
}

// Source: D48 (freshness is live state, never a journaled decision). A reach
// for an effect the live table does not hold is denied as expired authority
// without calling any owner: the journal cannot prove the reservation was
// ever dispatched.
#[test]
fn sim_reach_without_live_entry_is_denied() -> Outcome {
    use crate::runtime::TickReport;
    let mut runtime = memory(ScriptedOwner::new())?;
    let operation = admitted(OperationId::from_bytes, [0xD1; 16]);
    let run = admitted(RunId::from_bytes, [0xD2; 16]);
    let intent = crate::contracts::effect::EffectIntent::new(
        admitted(crate::contracts::ids::EffectId::from_bytes, [0xD3; 16]),
        operation,
        run,
        admitted(TenantId::from_bytes, [0xD4; 16]),
        ReconciliationStrategy::Queryable,
        crate::contracts::authority::SecurityEpoch::INITIAL,
    );
    let record = crate::runtime::gate::authorize(&authorized_pinned(operation)?)?;
    runtime.track_run(run, admitted(TenantId::from_bytes, [0xD4; 16]))?;
    runtime.record_intent(run, intent, record, None)?;
    let mut report = TickReport::default();
    runtime.dispatch(run, intent, SystemTime::UNIX_EPOCH, &mut report)?;
    assert_eq!(report.denied().len(), 1, "exactly the denial is recorded");
    assert!(
        matches!(
            report.denied().first(),
            Some((
                op,
                crate::contracts::replay::DenialReason::AuthorityExpired
            )) if *op == operation
        ),
        "the reach is denied as expired authority: {:?}",
        report.denied()
    );
    assert!(
        runtime.owner().dispatched().is_empty(),
        "no owner is reached without a live witness"
    );
    Ok(())
}

// Source: D48 (observation resolves only what this runtime sent). A status
// query for an effect the live table does not hold touches no witness and
// still asks the endpoint, so a crash inside the dispatch window stays
// resolvable.
#[test]
fn sim_observe_without_live_entry_reconciles_nothing() -> Outcome {
    use crate::runtime::TickReport;
    use crate::runtime::live::OwnerReach;
    let mut runtime = memory(ScriptedOwner::scripted([EffectOutcome::Unknown {
        operation: admitted(OperationId::from_bytes, [0xE1; 16]),
    }]))?;
    let intent = crate::contracts::effect::EffectIntent::new(
        admitted(crate::contracts::ids::EffectId::from_bytes, [0xE2; 16]),
        admitted(OperationId::from_bytes, [0xE1; 16]),
        admitted(RunId::from_bytes, [0xE3; 16]),
        admitted(TenantId::from_bytes, [0xE4; 16]),
        ReconciliationStrategy::Queryable,
        crate::contracts::authority::SecurityEpoch::INITIAL,
    );
    let mut report = TickReport::default();
    let outcome = runtime.reach_owner(
        intent,
        OwnerReach::Observe,
        SystemTime::UNIX_EPOCH,
        &mut report,
    )?;
    assert!(
        matches!(outcome, Some(EffectOutcome::Unknown { .. })),
        "the observation is asked and recorded: {outcome:?}"
    );
    Ok(())
}

// Source: Cell 05 (every bound refuses past its ceiling) and the test-only
// inspection seam. A memory-only journal stages nothing, so unsynced reads
// zero; the one-line assertion pins the seam for the durable tests.
#[test]
fn sim_memory_journal_stages_nothing() -> Outcome {
    let journal = Journal::new(4)?;
    let unsynced = std::hint::black_box(Journal::unsynced);
    assert_eq!(unsynced(&journal), 0, "a memory journal stages nothing");
    Ok(())
}

// Source: larry#75 (a refused file fails closed) and larry#209 (the latch).
// The store reports the lost acknowledgment of its own append: the bytes
// reached the file and the caller was told nothing was durable. The tick
// that would reach the owner on that entry fails typed instead, and the
// owner is never reached.
#[test]
fn sim_lost_acknowledgement_at_the_reach_fails_the_tick() -> Outcome {
    for seed in 0..8_u64 {
        let (_guard, path, _id, command) = seeded_submit(seed, "reachsync")?;
        let settings = settings()?;
        let mut journal = Journal::open(&path, settings.journal_capacity, &JOURNAL_KEY)?;
        journal.accept_command(command)?;
        let journal = journal.lost_acknowledgement();
        let mut runtime: Rt = restore(settings, ScriptedOwner::new(), clock(), journal)?;
        let tick = runtime.tick();
        assert!(
            matches!(tick, Err(RuntimeError::Durable(_))),
            "seed {seed}: a refused sync fails the tick: {tick:?}"
        );
        assert!(
            runtime.owner().dispatched().is_empty(),
            "seed {seed}: the owner is never reached past a refused sync"
        );
    }
    Ok(())
}

/// A runtime holding one seeded effect it has sent once and still counts as open, and the
/// warrant the runtime would mint for that effect's second attempt.
fn minted_after_one_send(
    seed: u64,
) -> Result<(Rt, EffectIntent, Authority), Box<dyn std::error::Error>> {
    let operation = admitted(OperationId::from_bytes, ids(3, seed));
    let body = work_body(
        admitted(RunId::from_bytes, ids(1, seed)),
        admitted(TenantId::from_bytes, ids(2, seed)),
        operation,
    );
    let mut runtime = memory(ScriptedOwner::new())?;
    runtime.ack(command(
        admitted(CommandId::from_bytes, ids(4, seed)),
        CommandKind::Submit,
        &body,
    )?)?;
    runtime.tick()?;
    assert_eq!(
        runtime.owner().dispatched(),
        [operation],
        "seed {seed}: sent"
    );
    let intent = runtime.live.get(&operation).ok_or("a live effect")?.intent;
    let warrant = runtime.fence.authorize(effect_key(&intent, 2)?, &intent)?;
    Ok((runtime, intent, warrant))
}

/// Withdraws the minted authority one of the two ways the fence can, and names the refusal.
fn withdraw(
    runtime: &mut Rt,
    intent: &EffectIntent,
    by_name: bool,
) -> Result<FenceRefusal, Box<dyn std::error::Error>> {
    if by_name {
        assert!(
            runtime.fence.revoke(intent.operation())?,
            "first withdrawal"
        );
        return Ok(FenceRefusal::Revoked {
            operation: intent.operation(),
        });
    }
    let current = runtime.fence.advance_epoch()?;
    Ok(FenceRefusal::StaleEpoch {
        admitted: intent.admission_epoch(),
        current,
    })
}

// Source: CWE-367 (the check and the use are two moments), larry#76 and the INVARIANTS fence
// rule "re-checks it with revalidate immediately before the owner". The runtime holds the fence
// exclusively through one reach, so no public call can land between the mint and the handoff:
// each seed runs the real mint, withdraws, then runs the real handoff. A withdrawal stops it with
// the owner not called, no attempt and no offline unit spent, the key of the send that did happen
// kept (the retry rule reads it as the sent key, larry#197), and the refusal reported fenced.
// The same handoff with no withdrawal reaches the owner once, counts one unit and keeps its key.
#[test]
fn sim_a_withdrawal_after_the_mint_refuses_the_handoff_and_counts_nothing() -> Outcome {
    for seed in 0..32_u64 {
        for withdrawn in [None, Some(true), Some(false)] {
            let case = format!("seed {seed} {withdrawn:?}");
            let (mut runtime, intent, warrant) = minted_after_one_send(seed)?;
            let expected = match withdrawn {
                Some(by_name) => Some(withdraw(&mut runtime, &intent, by_name)?),
                None => None,
            };
            let spent = runtime.fence.offline_spent()?;
            let live = runtime.live.get(&intent.operation()).ok_or("live")?;
            let (sends, sent_key) = (live.dispatches, live.dispatched);
            let auth = live
                .proof
                .checked_auth()
                .map_err(|reason| format!("{case}: the lease holds: {reason:?}"))?;
            let mut report = TickReport::default();
            let key = effect_key(&intent, 2)?;
            let at = epoch_plus(0)?;
            let outcome = runtime.hand_off(intent, key, &warrant, auth, at, &mut report)?;
            let reached = u8::from(expected.is_none());
            assert_eq!(outcome.is_some(), expected.is_none(), "{case}: outcome");
            assert_eq!(
                runtime.owner().dispatched().len(),
                usize::from(reached.saturating_add(1)),
                "{case}: the owner is called only with live authority"
            );
            let live = runtime.live.get(&intent.operation()).ok_or("live")?;
            assert_eq!(
                live.dispatches.saturating_sub(sends),
                reached,
                "{case}: a refused handoff spends no attempt"
            );
            let kept = if expected.is_none() {
                Some(key)
            } else {
                sent_key
            };
            assert_eq!(
                live.dispatched, kept,
                "{case}: a refused handoff keeps the key that was sent"
            );
            assert_eq!(
                runtime.fence.offline_spent()?,
                spent.saturating_add(u32::from(reached)),
                "{case}: a refused handoff counts nothing"
            );
            let fenced: Vec<_> = expected
                .into_iter()
                .map(|refusal| (intent.operation(), refusal))
                .collect();
            assert_eq!(report.fenced(), fenced, "{case}: fenced");
            assert!(report.refused().is_empty(), "{case}: nothing refused");
        }
    }
    Ok(())
}

// Source: CWE-613 (authority that outlives its withdrawal) and the INVARIANTS retry rule "a
// spend refusal after the owner ran is the tick refusal Unspent, never fenced". The reach
// happened, so a count the fence refuses names the effect and the fence's own cause, and counts
// nothing.
#[test]
fn sim_a_count_refused_after_the_reach_is_unspent_and_never_fenced() -> Outcome {
    for seed in 0..32_u64 {
        let (mut runtime, intent, warrant) = minted_after_one_send(seed)?;
        let refusal = withdraw(&mut runtime, &intent, seed & 1 == 0)?;
        let spent = runtime.fence.offline_spent()?;
        let mut report = TickReport::default();
        runtime.count_reach(&intent, &warrant, &mut report);
        let &[
            (
                ref item,
                RuntimeError::Unspent {
                    ref operation,
                    refusal: ref cause,
                },
            ),
        ] = report.refused()
        else {
            return Err(format!("seed {seed}: {:?}", report.refused()).into());
        };
        assert_eq!(*item, TickItem::Effect(intent.operation()), "seed {seed}");
        assert_eq!(*operation, intent.operation(), "seed {seed}");
        assert_eq!(*cause, refusal, "seed {seed}: the fence's own cause");
        assert!(report.fenced().is_empty(), "seed {seed}: never fenced");
        assert_eq!(runtime.fence.offline_spent()?, spent, "seed {seed}");
    }
    Ok(())
}

// Source: CWE-285 (an effect that needs more than the proof covers), E65 and larry#197 ("a typed
// owner refusal ... spends none"). The owner refuses the handoff before any effect, so the live
// witness is what it was before the call: the same attempt count and the same dispatched key. No
// offline unit is counted and the refusal is the caller's typed error, never a fenced reach.
#[test]
fn sim_an_owner_refusal_at_the_handoff_restores_the_witness_and_counts_nothing() -> Outcome {
    for seed in 0..32_u64 {
        let (mut runtime, intent, warrant) = minted_after_one_send(seed)?;
        let spent = runtime.fence.offline_spent()?;
        let live = runtime.live.get(&intent.operation()).ok_or("live")?;
        let before = (live.dispatches, live.dispatched, live.sent);
        let (auth, mut required) = live
            .proof
            .checked_auth()
            .map_err(|reason| format!("seed {seed}: the lease holds: {reason:?}"))?;
        required.push(Cap::new(format!("larry.missing.{seed}")));
        let mut report = TickReport::default();
        let key = effect_key(&intent, 2)?;
        let at = epoch_plus(0)?;
        let refused = runtime.hand_off(intent, key, &warrant, (auth, required), at, &mut report);
        assert!(
            matches!(
                refused,
                Err(RuntimeError::Binding(BindingError::NoCoveringGrant))
            ),
            "seed {seed}: the owner's typed refusal: {refused:?}"
        );
        let live = runtime.live.get(&intent.operation()).ok_or("live")?;
        assert_eq!(
            (live.dispatches, live.dispatched, live.sent),
            before,
            "seed {seed}: the witness is restored"
        );
        assert_eq!(
            runtime.owner().dispatched(),
            [intent.operation()],
            "seed {seed}: only the first send reached the owner"
        );
        assert_eq!(runtime.fence.offline_spent()?, spent, "seed {seed}");
        assert!(report.fenced().is_empty(), "seed {seed}: never fenced");
        assert!(report.refused().is_empty(), "seed {seed}: never unspent");
    }
    Ok(())
}

// Source: Cell 05 (every bound refuses past its ceiling and writes nothing) and larry#863. The
// per-run effect ceiling is checked before the run advances, so effect N+1 on a run already
// holding the maximum is refused as `EffectLimitReached` and the journal is unchanged. On
// origin/main the advances ran first, journaling `Start` and `EnterReconciling` before the check,
// so the "journals nothing" assertion fails there.
#[test]
fn sim_the_effect_ceiling_refuses_before_the_run_advances() -> Outcome {
    use crate::contracts::authority::SecurityEpoch;
    use crate::contracts::state::TransitionEvent;
    use crate::runtime::MAX_EFFECTS_PER_RUN;
    use crate::runtime::projection::ProjectionBackend;

    for seed in 0..4_u64 {
        let tenant = admitted(TenantId::from_bytes, ids(1, seed));
        let run = admitted(RunId::from_bytes, ids(2, seed));
        let mut runtime = memory(ScriptedOwner::new())?;
        runtime.track_run(run, tenant)?;
        runtime.advance(run, TransitionEvent::Admit)?;
        for slot in 0..MAX_EFFECTS_PER_RUN {
            let offset = u64::try_from(slot)?.saturating_add(1);
            let operation = admitted(OperationId::from_bytes, ids(3, offset));
            let intent = EffectIntent::new(
                admitted(crate::contracts::ids::EffectId::from_bytes, ids(5, offset)),
                operation,
                run,
                tenant,
                ReconciliationStrategy::Queryable,
                SecurityEpoch::INITIAL,
            );
            let record = crate::runtime::gate::authorize(&authorized_pinned(operation)?)?;
            runtime.record_intent(run, intent, record, None)?;
        }
        assert_eq!(
            runtime.projection().effect_count(run),
            MAX_EFFECTS_PER_RUN,
            "seed {seed}: the run holds the ceiling before the refusing effect"
        );
        let operation = admitted(OperationId::from_bytes, ids(3, 9_999));
        let body = work_body(run, tenant, operation);
        let next = command(
            admitted(CommandId::from_bytes, ids(4, 9_999)),
            CommandKind::Submit,
            &body,
        )?;
        let before = runtime.journal().len();
        let at = epoch_plus(0)?;
        let mut report = TickReport::default();
        let refused = runtime.admit_work(&next, &body, None, false, at, &mut report);
        assert!(
            matches!(
                refused,
                Err(RuntimeError::EffectLimitReached { run: got, capacity })
                    if got == run && capacity == MAX_EFFECTS_PER_RUN
            ),
            "seed {seed}: effect N+1 is refused as the effect limit: {refused:?}"
        );
        assert_eq!(
            runtime.journal().len(),
            before,
            "seed {seed}: the refusal journals nothing"
        );
    }
    Ok(())
}

/// Pinned inputs that authorize one unit of `FileRead` for `operation`.
fn authorized_pinned(
    operation: OperationId,
) -> Result<crate::contracts::replay::PinnedInputs, Box<dyn std::error::Error>> {
    use crate::contracts::replay::{
        BudgetSnapshot, CapabilitySnapshot, EffectRequest, PinnedInputs, PolicySnapshot,
        ValiditySnapshot,
    };
    Ok(PinnedInputs::new(
        EffectRequest::new(
            operation,
            [Scope::FileRead].into_iter().collect(),
            1,
            BudgetUnit::Requests,
            SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_secs(START_SECS))
                .ok_or("fixture time overflow")?,
        )?,
        PolicySnapshot::new(1, [Scope::FileRead].into_iter().collect()),
        BudgetSnapshot::new(100, BudgetUnit::Requests),
        CapabilitySnapshot::new([Scope::FileRead].into_iter().collect()),
        ValiditySnapshot::new(
            SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_secs(START_SECS + 3_600))
                .ok_or("fixture time overflow")?,
        ),
    ))
}

// Source: SQLite's `sqlite3_stmt_status` with `SQLITE_STMTSTATUS_RUN`
// (sqlite.org/c3ref/c_stmtstatus_counter.html) and larry#909: under perf the
// SQL parser was 9-10% of the 100k-run sims while every retired-run lookup the
// door makes prepared its statement afresh. Each lookup reuses the statement
// its connection parsed once, so a seeded count of hits and one miss are that
// many runs of the one statement.
#[test]
fn every_lookup_runs_the_one_parsed_statement() -> Outcome {
    use crate::contracts::state::RunState;
    use crate::runtime::journal::retired::{Sealed, Tombstone};
    for seed in 0..4_u64 {
        let tenant = admitted(TenantId::from_bytes, ids(1, seed));
        let run = admitted(RunId::from_bytes, ids(2, seed));
        let accepted = admitted(CommandId::from_bytes, ids(3, seed));
        let never = admitted(CommandId::from_bytes, ids(4, seed));
        let mut journal = Journal::new(8)?;
        let sealed = Sealed {
            tenant,
            state: RunState::Completed,
        };
        let kept = Tombstone {
            sealed,
            commands: vec![accepted],
            operations: Vec::new(),
            spent: 0,
        };
        journal.retire(&[(run, kept)])?;
        let retired = journal.retired();
        let hits = seed.saturating_add(32);
        for _ in 0..hits {
            assert_eq!(
                retired.command(accepted)?,
                Some((run, tenant)),
                "seed {seed}"
            );
            assert_eq!(retired.owner(run)?, Some(tenant), "seed {seed}");
        }
        assert_eq!(retired.command(never)?, None, "seed {seed}");
        let runs = i32::try_from(hits.saturating_mul(2).saturating_add(1))?;
        assert_eq!(retired.lookups_run()?, runs, "seed {seed}");
    }
    Ok(())
}

/// The validity end the settings pin, one hour after the start instant.
fn epoch_plus(secs: u64) -> Result<SystemTime, Box<dyn std::error::Error>> {
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(secs.saturating_add(START_SECS)))
        .ok_or_else(|| "fixture time overflow".into())
}
