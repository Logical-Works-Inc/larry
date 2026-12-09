//! larry#869: the `journal_bytes` quota counts what an entry holds.
//!
//! The setting advertises decoded bytes (ADR 0202): the payload, the causal
//! citations and the fixed fields of the entry's kind (identity, tenant, run
//! or sequence, kind tag and digests). It never counts an in-memory struct's
//! size, and never a consumer page record the journal does not retain. The
//! count was `size_of::<JournalEntry>() + size_of::<ConsumerRecord>()` per
//! entry, so a journal of one-byte facts tripped far below the byte count the
//! host set.
//!
//! A journal held to exactly the bytes its entries hold admits every one of
//! them and refuses the next, naming the quota and the bytes it needed.

use crate::support;

use std::mem::size_of;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::event::{CausalRef, Event, EventKind, EventSequence};
use lgwks_larry::contracts::ids::{CommandId, ContentDigest, RunId, TenantId};
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::Journal;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::projection::FoldProjection;
use lgwks_larry::runtime::{Runtime, RuntimeSettings, restore};
use support::admitted::admitted;
use support::{clock, seeded, settings, tenant};

/// A fallible simulation.
type Sim<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The bytes a content digest holds: its BLAKE3 bytes and the rule it names.
const DIGEST_BYTES: usize = size_of::<ContentDigest>();
/// The bytes a kind's tag holds.
const TAG_BYTES: usize = size_of::<u8>();
/// How many one-byte entries each quota is stated for.
const ENTRIES: u64 = 100;

/// Sixteen bytes that order by `index` and carry `tag` in the low half.
fn id_bytes(tag: u8, index: u64) -> [u8; 16] {
    let mut bytes = [tag; 16];
    for (slot, byte) in bytes.iter_mut().skip(8).zip(index.to_be_bytes()) {
        *slot ^= byte;
    }
    bytes
}

/// The fixed bytes a command entry holds: identity, tenant, kind tag, content
/// digest and envelope digest. This is the documented count, never a struct's
/// size.
fn command_fixed() -> usize {
    size_of::<CommandId>()
        .saturating_add(size_of::<TenantId>())
        .saturating_add(TAG_BYTES)
        .saturating_add(DIGEST_BYTES)
        .saturating_add(DIGEST_BYTES)
}

/// The fixed bytes an event entry holds: tenant, run, sequence, kind tag and
/// payload digest.
fn event_fixed() -> usize {
    size_of::<TenantId>()
        .saturating_add(size_of::<RunId>())
        .saturating_add(size_of::<EventSequence>())
        .saturating_add(TAG_BYTES)
        .saturating_add(DIGEST_BYTES)
}

/// The bytes one causal citation holds: the run it names and its sequence.
fn citation() -> usize {
    size_of::<RunId>().saturating_add(size_of::<EventSequence>())
}

/// A memory journal of `capacity` entries held to `quota` bytes, through the
/// public restore path the host uses.
fn held_to(quota: usize, capacity: usize) -> Sim<Journal> {
    let mut limits: RuntimeSettings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    limits.journal_bytes = quota;
    limits.journal_capacity = capacity;
    let runtime: Runtime<FoldProjection, ScriptedOwner> = restore(
        limits,
        ScriptedOwner::new(),
        clock()?,
        Journal::new(capacity)?,
    )?;
    Ok(runtime.into_journal())
}

/// The `index`th one-byte command of tenant one with `parents` causal citations.
fn one_byte_command(index: u64, parents: usize) -> Sim<Command> {
    let mut cited = Vec::with_capacity(parents);
    for slot in 0..parents {
        let tag = u8::try_from(slot)?.saturating_add(1);
        let run = admitted(RunId::from_bytes, id_bytes(tag, index));
        cited.push(CausalRef::new(run, EventSequence::new(index)));
    }
    Ok(Command::new(
        admitted(CommandId::from_bytes, id_bytes(0xC1, index)),
        tenant(1),
        cited,
        CommandContent::new(CommandKind::Submit, Box::from([0xA5_u8])),
    )?)
}

/// The `index`th one-byte event of `run`, in tenant one.
fn one_byte_event(run: RunId, index: u64) -> Sim<Event> {
    Ok(Event::new(
        tenant(1),
        run,
        EventSequence::new(index),
        Vec::new(),
        EventKind::StateTransition,
        Box::from([0x5A_u8]),
    )?)
}

/// The bytes an entry holds under the documented rule, for the `index`th
/// command: its payload, its citation and its kind's fixed fields.
fn held_command(index: u64) -> Sim<usize> {
    let parents = usize::try_from(index.rem_euclid(2))?;
    Ok(1_usize
        .saturating_add(command_fixed())
        .saturating_add(parents.saturating_mul(citation())))
}

/// A journal seeded with one-byte commands, half citing one run, held to
/// exactly the bytes they hold: every one is admitted and the next is refused
/// naming the quota and its bytes. The setting is the journal's stated bound.
#[test]
fn sim_journal_quota_admits_the_held_bytes_and_refuses_the_next() -> Sim {
    for seed in 0..4_u64 {
        seeded(seed, || -> Sim {
            let entries = usize::try_from(ENTRIES)?;
            let mut quota = 0_usize;
            for index in 0..ENTRIES {
                quota = quota.saturating_add(held_command(index)?);
            }
            let mut journal = held_to(quota, entries.saturating_add(8))?;
            for index in 0..ENTRIES {
                let parents = usize::try_from(index.rem_euclid(2))?;
                journal.accept_command(one_byte_command(index, parents)?)?;
            }
            assert_eq!(
                journal.len(),
                entries,
                "seed {seed}: every entry the quota states is admitted"
            );
            let refused = journal.accept_command(one_byte_command(ENTRIES, 0)?);
            let needed = quota.saturating_add(held_command(ENTRIES)?);
            assert!(
                matches!(
                    refused,
                    Err(RuntimeError::JournalBytesFull { limit, needed: reported })
                        if limit == quota && reported == needed
                ),
                "seed {seed}: the next entry is refused naming the quota and its bytes: {refused:?}"
            );
            assert_eq!(
                journal.len(),
                entries,
                "seed {seed}: a refusal appends nothing"
            );
            Ok(())
        })?;
    }
    Ok(())
}

/// A journal seeded with one-byte events held to exactly the bytes they hold:
/// every one is admitted and the next is refused. This pins the event's fixed
/// fields, which a command's entry never exercises.
#[test]
fn sim_journal_quota_counts_the_fixed_fields_of_an_event() -> Sim {
    for seed in 0..4_u64 {
        seeded(seed, || -> Sim {
            let entries = usize::try_from(ENTRIES)?;
            let held = 1_usize.saturating_add(event_fixed());
            let mut quota = 0_usize;
            for _ in 0..entries {
                quota = quota.saturating_add(held);
            }
            let mut journal = held_to(quota, entries.saturating_add(8))?;
            let run = admitted(RunId::from_bytes, id_bytes(0xB2, seed));
            for index in 0..ENTRIES {
                journal.record(one_byte_event(run, index)?)?;
            }
            assert_eq!(
                journal.len(),
                entries,
                "seed {seed}: every event the quota states is admitted"
            );
            let refused = journal.record(one_byte_event(run, ENTRIES)?);
            let needed = quota.saturating_add(held);
            assert!(
                matches!(
                    refused,
                    Err(RuntimeError::JournalBytesFull { limit, needed: reported })
                        if limit == quota && reported == needed
                ),
                "seed {seed}: the next event is refused naming the quota and its bytes: {refused:?}"
            );
            assert_eq!(
                journal.len(),
                entries,
                "seed {seed}: a refusal appends nothing"
            );
            Ok(())
        })?;
    }
    Ok(())
}
