//! larry#817, ADR 0246: group commit at the one door. A batch is answered per
//! command in its place and made durable with one sync; a refused sync leaves
//! nothing in memory.

use std::collections::BTreeSet;

use crate::contracts::command::{Command, CommandAcceptance, CommandKind};
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId};

use super::{
    JOURNAL_KEY, Outcome, Rt, clock, command, durable, ids, journal_file, offer, pending, settings,
    sync_refused, work_body,
};
use crate::admitted::admitted;
use crate::runtime::journal::Journal;
use crate::runtime::owner::fixture::ScriptedOwner;
use crate::runtime::protocol::{
    MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, ProtocolCapability, ProtocolOffer,
    ProtocolVersionRange,
};
use crate::runtime::{DisplayedEffect, restore};

/// One batch item: its offer, its command and no displayed effect.
type Item<'offer> = (&'offer ProtocolOffer, Command, Option<DisplayedEffect>);

/// A batch and the ids the door admits from it, in order.
type Batch<'offer> = (Vec<Item<'offer>>, Vec<CommandId>);

/// Sixteen submits under `seed`, the one at `seed * 2` presented under
/// `refused`.
fn batch_of<'offer>(
    seed: u8,
    door: &'offer ProtocolOffer,
    refused: &'offer ProtocolOffer,
    tenant: TenantId,
) -> Result<Batch<'offer>, Box<dyn std::error::Error>> {
    let wide = u64::from(seed);
    let (mut batch, mut wanted) = (Vec::new(), Vec::new());
    for index in 0..16_u8 {
        let run = admitted(RunId::from_bytes, ids(index.saturating_add(16), wide));
        let operation = admitted(OperationId::from_bytes, ids(index.saturating_add(48), wide));
        let id = admitted(CommandId::from_bytes, ids(index.saturating_add(80), wide));
        let held = command(id, CommandKind::Submit, &work_body(run, tenant, operation))?;
        if index == seed.saturating_mul(2) {
            batch.push((refused, held, None));
        } else {
            batch.push((door, held, None));
            wanted.push(id);
        }
    }
    Ok((batch, wanted))
}

/// An offer the door refuses: it wants a human answer and is headless.
fn refusing(tenant: TenantId) -> ProtocolOffer {
    ProtocolOffer::new(
        tenant,
        ProtocolVersionRange::new(MIN_PROTOCOL_VERSION, MAX_PROTOCOL_VERSION),
        BTreeSet::from([ProtocolCapability::SubmitCommand]),
        true,
        true,
    )
}

/// A batch through `submit_protocol_all` is answered per command in its place,
/// a refused offer anywhere in it takes no place while every later command
/// still enters, the rest are pending in order once the call returns, and a
/// restore holds each once.
#[test]
fn sim_a_batch_is_admitted_with_one_sync_and_a_refused_sync_admits_none() -> Outcome {
    for seed in 0..8_u8 {
        let (_guard, path) = journal_file("batch", u64::from(seed))?;
        let tenant = admitted(TenantId::from_bytes, ids(2, u64::from(seed)));
        let (door, refused) = (offer(tenant), refusing(tenant));
        let (batch, wanted) = batch_of(seed, &door, &refused, tenant)?;
        let mut runtime: Rt = durable(ScriptedOwner::new(), &path)?;
        let each = runtime.submit_protocol_all(batch)?;
        let accepted: Vec<_> = each
            .iter()
            .map(|one| one.as_ref().ok().map(|pair| pair.0))
            .collect();
        let expected: Vec<_> = (0..16_u8)
            .map(|index| (index != seed.saturating_mul(2)).then_some(CommandAcceptance::Initial))
            .collect();
        assert_eq!(accepted, expected, "seed {seed}: {each:?}");
        assert_eq!(pending(&runtime), wanted, "seed {seed}: in order");
        drop(runtime);
        let restored = durable(ScriptedOwner::new(), &path)?;
        assert_eq!(pending(&restored), wanted, "seed {seed}: each once");
    }
    Ok(())
}

/// A batch whose one sync is refused leaves nothing pending, and a restore
/// admits each command the file took exactly once.
#[test]
fn sim_a_batch_whose_sync_is_refused_leaves_nothing_pending() -> Outcome {
    for seed in 0..8_u8 {
        let (_guard, path) = journal_file("lost-batch", u64::from(seed))?;
        let tenant = admitted(TenantId::from_bytes, ids(2, u64::from(seed)));
        let (door, refused) = (offer(tenant), refusing(tenant));
        let (batch, wanted) = batch_of(seed, &door, &refused, tenant)?;
        let settings = settings()?;
        let journal = Journal::open(&path, settings.journal_capacity, &JOURNAL_KEY)?;
        let lost = journal.lost_acknowledgement();
        let mut runtime: Rt = restore(settings, ScriptedOwner::new(), clock(), lost)?;
        let answered = runtime.submit_protocol_all(batch);
        assert!(sync_refused(&answered), "seed {seed}: {answered:?}");
        assert!(pending(&runtime).is_empty(), "seed {seed}: none pending");
        drop(runtime);
        let restored = durable(ScriptedOwner::new(), &path)?;
        assert_eq!(pending(&restored), wanted, "seed {seed}: each once");
    }
    Ok(())
}
