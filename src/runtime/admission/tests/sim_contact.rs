//! larry#1050: what a restored host holds until it first reaches its authority source.
//!
//! Source: E28 (an acknowledged command is reduced once), Cell 04 (a reservation precedes its
//! reach) and CWE-400 (a set nothing drains must not lock the stop control out).

use crate::contracts::authority::SecurityEpoch;
use crate::contracts::command::{Command, CommandAcceptance, CommandKind};
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId};

use super::{
    Ack, Outcome, Rt, clock, command, ids, memory, offer, pending, seeded_submit, settings,
    work_body,
};
use crate::admitted::admitted;
use crate::runtime::error::RuntimeError;
use crate::runtime::fence::FenceRefusal;
use crate::runtime::journal::{Journal, JournalEntry};
use crate::runtime::owner::fixture::ScriptedOwner;
use crate::runtime::protocol::ProtocolError;
use crate::runtime::{MAX_READY_WORK, restore};

/// The first `keep` entries of `journal` in a journal of `capacity`: what a crash leaves.
fn cut(journal: &Journal, keep: usize, capacity: usize) -> Result<Journal, RuntimeError> {
    let mut left = Journal::new(capacity)?;
    for entry in journal.entries().iter().take(keep) {
        match *entry {
            JournalEntry::Command(ref command) => {
                left.accept_command(command.clone())?;
            }
            JournalEntry::Event(ref event) => {
                left.record(event.clone())?;
            }
        }
    }
    Ok(left)
}

/// A command of `kind` for the run `index`, each of a tenant of its own.
fn of_run(index: u64, kind: CommandKind, slot: u8) -> Result<Command, Box<dyn std::error::Error>> {
    let body = work_body(
        admitted(RunId::from_bytes, ids(2, index)),
        admitted(TenantId::from_bytes, ids(1, index)),
        admitted(OperationId::from_bytes, ids(3, index)),
    );
    command(
        admitted(CommandId::from_bytes, ids(slot, index)),
        kind,
        &body,
    )
}

/// A submission cut right after its acceptance meets a journal with no room for its next record:
/// every tick refuses typed and it stays pending, so a restore with room still sends it once.
#[test]
fn sim_a_cut_submission_survives_a_full_journal_and_is_sent_once() -> Outcome {
    for seed in 0..8_u64 {
        let (_guard, _path, id, submit) = seeded_submit(seed, "contactfull")?;
        let mut whole = memory(ScriptedOwner::new())?;
        whole.ack(submit)?;
        whole.tick()?;
        let whole = whole.into_journal();

        let mut tight = settings()?;
        tight.journal_capacity = 2;
        let mut full: Rt = restore(tight, ScriptedOwner::new(), clock(), cut(&whole, 2, 2)?)?;
        full.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        for _ in 0..3 {
            let refused = full.tick();
            assert!(
                matches!(refused, Err(RuntimeError::JournalFull { .. })),
                "seed {seed}: {refused:?}"
            );
            assert_eq!(pending(&full), [id], "seed {seed}: it stays pending");
        }
        assert!(full.owner().dispatched().is_empty(), "seed {seed}");

        let room = cut(full.journal(), 2, settings()?.journal_capacity)?;
        let mut restored: Rt = restore(settings()?, ScriptedOwner::new(), clock(), room)?;
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        restored.tick()?;
        restored.tick()?;
        assert_eq!(restored.owner().dispatched().len(), 1, "seed {seed}: once");
    }
    Ok(())
}

/// A set full of submissions waiting for the first contact refuses another, and still takes the
/// cancel of one of them, which the next tick reduces; that run's work is never sent.
#[test]
fn sim_a_cancel_passes_a_set_full_of_work_waiting_for_contact() -> Outcome {
    let bound = u64::try_from(MAX_READY_WORK)?;
    for seed in 0..4_u64 {
        let mut before = memory(ScriptedOwner::new())?;
        for index in 0..bound {
            before.ack(of_run(index, CommandKind::Submit, 4)?)?;
        }
        let mut restored: Rt = restore(
            settings()?,
            ScriptedOwner::new(),
            clock(),
            before.into_journal(),
        )?;
        let waiting = restored.tick()?;
        assert!(waiting.admitted().is_empty(), "seed {seed}: {waiting:?}");
        assert!(
            !waiting.fenced().is_empty()
                && waiting
                    .fenced()
                    .iter()
                    .all(|held| matches!(held.1, FenceRefusal::OfflineExposureExhausted { .. })),
            "seed {seed}: each wait is named"
        );
        let more = of_run(bound, CommandKind::Submit, 4)?;
        let refused = restored.submit_protocol(&offer(more.tenant()), more, None);
        assert!(
            matches!(
                refused,
                Err(RuntimeError::Protocol(ProtocolError::Overloaded { .. }))
            ),
            "seed {seed}: {refused:?}"
        );

        let stopped = seed.wrapping_mul(61).wrapping_add(7);
        let cancel = of_run(stopped, CommandKind::Cancel, 5)?;
        let id = cancel.id();
        let (taken, _) = restored.submit_protocol(&offer(cancel.tenant()), cancel, None)?;
        assert_eq!(taken, CommandAcceptance::Initial, "seed {seed}");
        assert_eq!(restored.tick()?.admitted(), &[id], "seed {seed}: reduced");

        for _ in 0..8 {
            // Each contact renews the offline allowance the work spends.
            restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
            restored.tick()?;
        }
        let sent = restored.owner().dispatched();
        assert_eq!(
            sent.len(),
            MAX_READY_WORK.saturating_sub(1),
            "seed {seed}: contact sends the rest, each once"
        );
        let never = admitted(OperationId::from_bytes, ids(3, stopped));
        assert!(!sent.contains(&never), "seed {seed}: cancelled work ran");
    }
    Ok(())
}

/// A source that reports the last epoch closes a restored fence before any contact. The held
/// submission is named closed and stays unreserved, so a restart that reaches a good source
/// sends it once.
#[test]
fn sim_work_held_when_the_fence_closes_is_sent_once_after_a_restart() -> Outcome {
    for seed in 0..8_u64 {
        let (_guard, _path, id, submit) = seeded_submit(seed, "contactclosed")?;
        let mut before = memory(ScriptedOwner::new())?;
        before.ack(submit)?;
        let mut closed: Rt = restore(
            settings()?,
            ScriptedOwner::new(),
            clock(),
            before.into_journal(),
        )?;
        let refused = closed
            .fence_mut()
            .authenticate(SecurityEpoch::new(crate::runtime::fence::LAST_EPOCH));
        assert!(refused.is_err(), "seed {seed}: the last epoch closes it");
        for _ in 0..3 {
            let waiting = closed.tick()?;
            assert!(
                matches!(waiting.fenced(), [(_, FenceRefusal::Closed)]),
                "seed {seed}: {waiting:?}"
            );
            assert_eq!(pending(&closed), [id], "seed {seed}: it stays pending");
        }
        assert!(closed.owner().dispatched().is_empty(), "seed {seed}");

        let mut restored: Rt = restore(
            settings()?,
            ScriptedOwner::new(),
            clock(),
            closed.into_journal(),
        )?;
        restored.fence_mut().authenticate(SecurityEpoch::INITIAL)?;
        restored.tick()?;
        restored.tick()?;
        assert_eq!(restored.owner().dispatched().len(), 1, "seed {seed}: once");
    }
    Ok(())
}
