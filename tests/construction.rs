//! Cross-crate construction and canonical identity regression tests.

#[path = "support/admitted.rs"]
mod admitted;

use std::collections::BTreeSet;
use std::io::Write;
use std::time::SystemTime;

use admitted::admitted;
use lgwks_larry::contracts::authority::{BudgetUnit, Scope, SecurityEpoch};
use lgwks_larry::contracts::command::{CommandContent, CommandKind};
use lgwks_larry::contracts::effect::{
    EffectIntent, ReconciliationStrategy, TerminalDisposition, TerminalReceipt,
};
use lgwks_larry::contracts::event::{CausalRef, Event, EventKind, EventSequence};
use lgwks_larry::contracts::ids::{
    ContentDigest, DigestKind, EffectId, OperationId, RunId, TenantId,
};
use lgwks_larry::contracts::replay::{
    BudgetSnapshot, CapabilitySnapshot, Decision, DenialReason, EffectRequest, PinnedInputs,
    PolicySnapshot, ReplayRecord, ValiditySnapshot, replay_log,
};

#[test]
fn canonical_kind_tags_preserve_existing_command_and_event_digests()
-> Result<(), Box<dyn std::error::Error>> {
    for (kind, tag) in [
        (CommandKind::Submit, 0u8),
        (CommandKind::Steer, 1),
        (CommandKind::Cancel, 2),
    ] {
        let content = CommandContent::new(kind, Box::from(b"payload".as_slice()));
        assert_eq!(kind.tag(), tag, "command tags must remain stable");
        assert_eq!(
            content.digest(),
            ContentDigest::of(DigestKind::CommandContent, &[&[tag], b"payload"])
        );
    }
    let run = admitted(RunId::from_bytes, [1; 16]);
    let tenant = admitted(TenantId::from_bytes, [2; 16]);
    let parent = CausalRef::new(run, EventSequence::FIRST);
    assert_eq!(parent.run, run);
    assert_eq!(parent.sequence, EventSequence::FIRST);
    for (kind, tag) in [
        (EventKind::CommandAccepted, 0u8),
        (EventKind::StateTransition, 1),
        (EventKind::EffectIntentRecorded, 2),
        (EventKind::EffectOutcomeRecorded, 3),
        (EventKind::TerminalReceiptPublished, 4),
        // larry#371, ADR 0078: a durably accepted command's refusal is its own
        // recorded fact, appended after the existing vocabulary.
        (EventKind::CommandRefused, 5),
    ] {
        let event = Event::new(
            tenant,
            run,
            EventSequence::FIRST,
            vec![parent],
            kind,
            Box::from(b"payload".as_slice()),
        )?;
        assert_eq!(kind.tag(), tag, "event tags must remain stable");
        assert_eq!(
            event.payload_digest(),
            ContentDigest::of(DigestKind::EventPayload, &[&[tag], b"payload"])
        );
        assert_eq!(event.causal_parents(), &[parent]);
    }
    Ok(())
}

/// Writes what framing and the domain cost: BLAKE3 over a concatenated command content
/// (the rule before larry#479) beside [`ContentDigest::of`] over the same two parts.
/// Nothing is asserted on time; it writes nearest-rank percentiles of 1,000 batches of
/// 100 digests.
#[test]
fn the_cost_of_a_framed_digest_is_reported_beside_the_old_one()
-> Result<(), Box<dyn std::error::Error>> {
    const BATCH: u32 = 100;
    let payload = vec![7_u8; 256];
    let parts: [&[u8]; 2] = [&[CommandKind::Submit.tag()], &payload];
    let timed = |digest: &dyn Fn() -> [u8; 32]| {
        let mut samples = Vec::new();
        for _ in 0..1_000 {
            let started = std::time::Instant::now();
            for _ in 0..BATCH {
                std::hint::black_box(digest());
            }
            samples.push(started.elapsed().as_nanos());
        }
        samples.sort_unstable();
        let at = |rank: usize| samples.get(rank).copied().ok_or("1,000 samples");
        Ok::<_, &str>([at(499)?, at(949)?, at(989)?])
    };
    let before =
        timed(&|| *lgwks_std::hash::blake3(&std::hint::black_box(parts).concat()).as_bytes())?;
    let after = timed(&|| {
        *ContentDigest::of(DigestKind::CommandContent, &std::hint::black_box(parts)).as_bytes()
    })?;
    writeln!(
        std::io::stdout().lock(),
        "{BATCH} 256-byte content digests, ns p50/p95/p99: before {before:?}, after {after:?}"
    )?;
    Ok(())
}

#[test]
fn intent_construction_preserves_scope_and_receipt_identity() {
    let operation = admitted(OperationId::from_bytes, [3; 16]);
    let run = admitted(RunId::from_bytes, [1; 16]);
    let tenant = admitted(TenantId::from_bytes, [2; 16]);
    let identity = admitted(EffectId::from_bytes, [4; 16]);
    let epoch = SecurityEpoch::new(9);
    let intent = EffectIntent::new(
        identity,
        operation,
        run,
        tenant,
        ReconciliationStrategy::Queryable,
        epoch,
    );
    assert_eq!(intent.id(), identity);
    assert_eq!(intent.operation(), operation);
    assert_eq!(intent.run(), run);
    assert_eq!(intent.tenant(), tenant);
    assert_eq!(intent.strategy(), ReconciliationStrategy::Queryable);
    assert_eq!(intent.admission_epoch(), epoch);
    for (disposition, tag) in [
        (TerminalDisposition::Succeeded, 0u8),
        (TerminalDisposition::Failed, 1),
        (TerminalDisposition::UnknownPermanent, 2),
        (TerminalDisposition::Compensated, 3),
    ] {
        let receipt = TerminalReceipt::publish(operation, run, tenant, disposition);
        assert_eq!(disposition.tag(), tag);
        assert_eq!(
            receipt.digest(),
            ContentDigest::of(
                DigestKind::TerminalReceipt,
                &[
                    operation.as_bytes(),
                    run.as_bytes(),
                    tenant.as_bytes(),
                    &[tag]
                ]
            )
        );
    }
}

#[test]
fn constructed_snapshots_still_deny_expired_authority_and_replay_divergence()
-> Result<(), Box<dyn std::error::Error>> {
    let request = EffectRequest::new(
        admitted(OperationId::from_bytes, [3; 16]),
        BTreeSet::from([Scope::FileRead]),
        1,
        BudgetUnit::Requests,
        SystemTime::UNIX_EPOCH,
    )?;
    let pinned = PinnedInputs::new(
        request,
        PolicySnapshot::new(7, BTreeSet::from([Scope::FileRead])),
        BudgetSnapshot::new(10, BudgetUnit::Requests),
        CapabilitySnapshot::new(BTreeSet::from([Scope::FileRead])),
        ValiditySnapshot::new(SystemTime::UNIX_EPOCH),
    );
    assert_eq!(pinned.policy.revision(), 7);
    assert_eq!(pinned.budget.remaining, 10);
    assert_eq!(
        pinned.decide(),
        Decision::Denied {
            reason: DenialReason::AuthorityExpired
        }
    );
    let report = replay_log(&[ReplayRecord::new(pinned, Decision::Authorized)]);
    assert_eq!(report.divergences(), 1);
    assert!(
        !report.is_bit_identical(),
        "an authorized recording must diverge from expired authority"
    );
    Ok(())
}

#[test]
fn unrecognized_wire_variants_are_rejected_instead_of_authorized() {
    let command = lgwks_std::json::from_str::<CommandKind>("\"FutureCommand\"");
    let event = lgwks_std::json::from_str::<EventKind>("\"FutureEvent\"");
    let decision = lgwks_std::json::from_str::<Decision>("\"FutureAuthorization\"");
    assert!(command.is_err(), "unsupported commands must not decode");
    assert!(
        event.is_err(),
        "unsupported journal vocabulary must not decode"
    );
    assert!(
        decision.is_err(),
        "unsupported authorization must not decode"
    );
}

#[test]
fn contracts_keep_no_dead_supersession_or_entropy_surface() {
    let ids = include_str!("../src/contracts/ids.rs");
    assert!(
        !ids.contains("new_v4"),
        "contract identifiers draw no OS entropy"
    );
    let effect = include_str!("../src/contracts/effect.rs");
    assert!(
        !effect.contains("SupersedingResolution"),
        "no dead supersession type"
    );
    assert!(
        !effect.contains("fn supersede"),
        "no dead supersession method"
    );
    let authority = include_str!("../src/contracts/authority.rs");
    assert!(
        !authority.contains("fn later_of"),
        "no dead epoch later_of helper"
    );
    assert!(
        !authority.contains("fn is_later_than"),
        "no dead epoch is_later_than helper"
    );
}
