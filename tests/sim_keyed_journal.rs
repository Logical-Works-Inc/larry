//! A writer of the state directory cannot rewrite a run journal (larry#487).
//!
//! Sources: CWE-354 (improper validation of integrity check value), CWE-345
//! (insufficient verification of data authenticity), RFC 2104 (a keyed hash
//! proves its writer held the key, an unkeyed one proves nothing).
//!
//! Requirement proved: records that were edited, dropped, swapped, repeated or
//! stripped of their tag, then written back through the estate journal store so
//! its unkeyed chain is whole again, are refused at open, before replay. A
//! journal opened under another key is refused too.

#[cfg(unix)]
use crate::older_record;
use crate::sim_kit;
use crate::support;

use std::fs;
use std::path::Path;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::runtime::journal::Journal;
#[cfg(unix)]
use lgwks_larry::runtime::journal::JournalKey;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::restore;
use lgwks_runtime::kernel::journal::RecordJournal;
#[cfg(unix)]
use lgwks_std::seeded::Seeded;

use sim_kit::{JOURNAL_KEY, Offer, Sim, fresh_journal, read_work, remove, replay};
use support::{TestRuntime, clock, settings};

/// The raw records the estate store holds at `path`, in order. They are read from a copy: the
/// store's own lock is not claimed as the runtime's is, so a child another test forks could hold
/// it past this read and into the next open of `path` (larry#1057).
fn records(path: &Path) -> Sim<Vec<Vec<u8>>> {
    let aside = path.with_extension("aside");
    fs::copy(path, &aside)?;
    // The store and its lock go here: Windows lets no other handle read under one.
    let replay = RecordJournal::<Vec<u8>>::open(&aside)?.replay()?;
    let mut held = Vec::new();
    for item in replay {
        held.push(item?.record().clone());
    }
    remove(&aside)?;
    Ok(held)
}

/// Replaces the file at `path` with `held`, appended through the estate store,
/// which computes a whole chain over whatever it is given. The store writes it aside, for the
/// reason [`records`] gives.
#[cfg(unix)]
fn rewrite(path: &Path, held: &[Vec<u8>]) -> Sim<()> {
    let aside = path.with_extension("aside");
    let mut store = RecordJournal::<Vec<u8>>::open(&aside)?;
    let tail = store.tail();
    store.compare_and_append_all(tail, held)?;
    drop(store);
    fs::copy(&aside, path)?;
    remove(&aside)?;
    Ok(())
}

/// `record` with one byte added to its payload, so the entry still decodes and
/// says something the runtime never wrote.
#[cfg(unix)]
fn edited(record: &[u8]) -> Sim<Vec<u8>> {
    // A keyed record holds its payload raw, between its parts and its tag.
    if record.first() == Some(&1) {
        let end = record
            .len()
            .checked_sub(32)
            .ok_or("the record is shorter than its tag")?;
        let (head, tag) = record.split_at_checked(end).ok_or("short record")?;
        return Ok([head, b"7", tag].concat());
    }
    let key = b"\"payload\":[";
    let start = record
        .windows(key.len())
        .position(|window| window == key)
        .ok_or("the record carries no payload")?
        .saturating_add(key.len());
    let (head, rest) = record.split_at_checked(start).ok_or("short record")?;
    let added: &[u8] = if rest.first() == Some(&b']') {
        b"7"
    } else {
        b"7,"
    };
    Ok([head, added, rest].concat())
}

/// A journal file with one command taken and ticked.
fn written(path: &Path) -> Sim<()> {
    let settings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    let journal = Journal::open(path, settings.journal_capacity, &JOURNAL_KEY)?;
    let mut runtime: TestRuntime = restore(settings, ScriptedOwner::new(), clock()?, journal)?;
    runtime.offer(1, &read_work(1, 1, ReconciliationStrategy::RequiresHuman))?;
    runtime.tick()?;
    Ok(())
}

/// More than a record takes beside its payload: version, tag and other parts.
const BESIDE_PAYLOAD: usize = 512;

/// larry#493, ADR 0234: a record holds the payload bytes as they are, once, so the file
/// costs the payload and a bounded rest, not four bytes for each byte.
#[test]
fn sim_a_record_holds_its_payload_once() -> Sim<()> {
    replay(0_u64..20, |seed| -> Sim<(usize, usize)> {
        let (_guard, path) = fresh_journal("once", seed)?;
        written(&path)?;
        let payload =
            lgwks_std::json::to_vec(&read_work(1, 1, ReconciliationStrategy::RequiresHuman))?;
        let held = records(&path)?;
        let first = held.first().ok_or("no record")?;
        assert!(
            first
                .windows(payload.len())
                .any(|window| window == payload.as_slice()),
            "seed {seed}: the command's payload is in its record as it is"
        );
        assert!(
            first.len() <= payload.len().saturating_add(BESIDE_PAYLOAD),
            "seed {seed}: {} bytes for {} of payload",
            first.len(),
            payload.len()
        );
        remove(&path)?;
        Ok((first.len(), payload.len()))
    })
}

/// `held` with the record at position `at` left out.
#[cfg(unix)]
fn without(held: &[Vec<u8>], at: usize) -> Vec<Vec<u8>> {
    let before = held.iter().take(at);
    before
        .chain(held.iter().skip(at.saturating_add(1)))
        .cloned()
        .collect()
}

/// One forgery of `held` at position `at`: edit, drop, swap, repeat or strip.
#[cfg(unix)]
fn forged(held: &[Vec<u8>], kind: u64, at: usize) -> Sim<Vec<Vec<u8>>> {
    let mut out = held.to_vec();
    match kind {
        0 => {
            // The command record carries the payload the edit lands in.
            let first = out.first_mut().ok_or("no record")?;
            *first = edited(first)?;
        }
        1 => out = without(held, at),
        2 => out.swap(at, at.saturating_add(1)),
        3 => {
            let copy = out.get(at).ok_or("no record")?.clone();
            out.push(copy);
        }
        _ => {
            for record in &mut out {
                record.truncate(record.len().saturating_sub(32));
            }
        }
    }
    Ok(out)
}

/// How an open of `path` under `key` ends, as text.
#[cfg(unix)]
fn opened(path: &Path, key: &JournalKey) -> String {
    format!("{:?}", Journal::open(path, 4096, key).map(|j| j.len()))
}

/// `held` as the build before the key wrote it: each entry alone as one JSON
/// object, with no version byte ahead of it and no tag behind it.
#[cfg(unix)]
fn unkeyed(held: &[Vec<u8>]) -> Sim<Vec<Vec<u8>>> {
    held.iter()
        .map(|record| {
            let body = record
                .get(1..record.len().saturating_sub(32))
                .ok_or("the record is shorter than its tag")?;
            Ok(lgwks_std::json::to_vec(&older_record::older(body)?)?)
        })
        .collect()
}

/// A journal written before records were keyed is refused by a strict open and
/// restores whole when adopted. Adopting rewrites nothing, what is appended is
/// keyed, and from then on neither the old records can be edited nor an
/// unkeyed one added behind a keyed one.
#[cfg(unix)]
#[test]
fn a_journal_written_before_the_key_restores_only_while_it_is_adopted() -> Sim<()> {
    replay(0_u64..20, |seed| -> Sim<(usize, usize, String, String)> {
        let (_guard, path) = fresh_journal("unkeyed", seed)?;
        written(&path)?;
        let before = unkeyed(&records(&path)?)?;
        rewrite(&path, &before)?;
        assert_eq!(
            opened(&path, &JOURNAL_KEY),
            "Err(JournalUnauthenticated { index: 0 })",
            "seed {seed}: only an adoption reads an unkeyed record"
        );

        let settings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
        let journal = Journal::adopt(&path, settings.journal_capacity, &JOURNAL_KEY)?;
        assert_eq!(
            journal.len(),
            before.len(),
            "seed {seed}: every record written before the key restores"
        );
        let mut runtime: TestRuntime = restore(settings, ScriptedOwner::new(), clock()?, journal)?;
        runtime.offer(2, &read_work(2, 1, ReconciliationStrategy::RequiresHuman))?;
        runtime.tick()?;
        let total = runtime.journal().len();
        drop(runtime);

        let after = records(&path)?;
        assert!(
            total > before.len(),
            "seed {seed}: the next command appended"
        );
        assert_eq!(
            after.get(..before.len()),
            Some(before.as_slice()),
            "seed {seed}: adopting rewrites nothing"
        );
        assert!(
            after
                .iter()
                .skip(before.len())
                .all(|record| record.first() == Some(&1)),
            "seed {seed}: what is appended is keyed"
        );
        assert_eq!(
            Journal::adopt(&path, 4096, &JOURNAL_KEY)?.len(),
            total,
            "seed {seed}: the mixed file opens again"
        );

        let mut older = after.clone();
        let first = older.first_mut().ok_or("no record")?;
        *first = edited(first)?;
        rewrite(&path, &older)?;
        let edit = format!(
            "{:?}",
            Journal::adopt(&path, 4096, &JOURNAL_KEY).map(|journal| journal.len())
        );
        assert_eq!(
            edit,
            format!("Err(JournalUnauthenticated {{ index: {} }})", before.len()),
            "seed {seed}: the first keyed record binds everything ahead of it"
        );

        let mut mixed = after.clone();
        mixed.push(before.first().ok_or("no record")?.clone());
        rewrite(&path, &mixed)?;
        let late = format!(
            "{:?}",
            Journal::adopt(&path, 4096, &JOURNAL_KEY).map(|journal| journal.len())
        );
        assert_eq!(
            late,
            format!("Err(JournalUnauthenticated {{ index: {} }})", after.len()),
            "seed {seed}: no unkeyed record follows a keyed one"
        );
        remove(&path)?;
        Ok((before.len(), total, edit, late))
    })
}

/// Every forgery of a written journal is refused as unauthenticated, as is an
/// open under another key, and the same records written back unchanged still
/// open.
#[cfg(unix)]
#[test]
fn a_rewritten_journal_with_a_recomputed_chain_is_refused() -> Sim<()> {
    replay(0_u64..40, |seed| -> Sim<(u64, usize, String)> {
        let (_guard, path) = fresh_journal("keyed", seed)?;
        written(&path)?;
        let held = records(&path)?;
        assert!(held.len() >= 2, "seed {seed}: the run wrote {}", held.len());
        let span = u64::try_from(held.len().saturating_sub(1))?;
        let at = usize::try_from(Seeded::from_seed(seed).below(span)?)?;

        rewrite(&path, &held)?;
        assert_eq!(
            Journal::open(&path, 4096, &JOURNAL_KEY)?.len(),
            held.len(),
            "seed {seed}: the untouched records open after a rewrite"
        );
        let other = JournalKey::new([u8::try_from(seed)?.wrapping_add(6); 32]);
        assert_eq!(
            opened(&path, &other),
            "Err(JournalUnauthenticated { index: 0 })",
            "seed {seed}: another key opens nothing"
        );

        let kind = seed % 5;
        rewrite(&path, &forged(&held, kind, at)?)?;
        let refused = opened(&path, &JOURNAL_KEY);
        assert!(
            refused.starts_with("Err(JournalUnauthenticated"),
            "seed {seed}: forgery {kind} at {at} must be refused, got {refused}"
        );
        remove(&path)?;
        Ok((kind, at, refused))
    })
}
