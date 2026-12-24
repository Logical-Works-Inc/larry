//! The records of a journal file, read and rewritten as a writer of the state directory
//! would: each one is JSON, and the file written back chains over whatever it now says
//! (larry#486).

use std::fs;
use std::path::Path;

use lgwks_larry::contracts::event::{EventKind, EventSequence};
use lgwks_larry::contracts::ids::{CommandId, RunId};
use lgwks_runtime::kernel::journal::RecordJournal;
use lgwks_std::json::Value;
use lgwks_std::json::serde::Serialize;
use lgwks_std::json::serde::de::DeserializeOwned;

use super::Outcome;
use super::older_record::older;

/// Bytes of the keyed tag the runtime closes each record with (larry#487).
const TAG_BYTES: usize = 32;

/// Every record the file at `path` holds, in commit order, without the version byte and
/// tag a keyed record carries, each in the shape from before its payload was framed. They are
/// read from a copy: the store's own lock is not claimed as the runtime's is, so a child another
/// test forks could hold it past this read and into the next open of `path` (larry#1057).
pub(crate) fn read(path: &Path) -> Outcome<Vec<Value>> {
    let aside = path.with_extension("aside");
    fs::copy(path, &aside)?;
    // The store and its lock go here: Windows lets no other handle read under one.
    let replay = RecordJournal::<Vec<u8>>::open(&aside)?.replay()?;
    let mut held = Vec::new();
    for item in replay {
        let item = item?;
        let body = match item.record().split_first() {
            Some((&1, rest)) => rest.split_last_chunk::<TAG_BYTES>().ok_or("a tag")?.0,
            _ => item.record().as_slice(),
        };
        held.push(older(body)?);
    }
    fs::remove_file(&aside)?;
    Ok(held)
}

/// Writes `records` to a fresh file at `path` through the record store, so the chain
/// over them is valid. They carry no tag, as a file from before the key does, so only
/// `Journal::adopt` reads them. The store writes them aside, for the reason [`read`] gives.
pub(crate) fn write(path: &Path, records: &[Value]) -> Outcome {
    let bytes: Vec<Vec<u8>> = records
        .iter()
        .map(lgwks_std::json::to_vec)
        .collect::<Result<_, _>>()?;
    let aside = path.with_extension("aside");
    let mut store = RecordJournal::<Vec<u8>>::open(&aside)?;
    let tail = store.tail();
    store.compare_and_append_all(tail, &bytes)?;
    drop(store);
    fs::copy(&aside, path)?;
    fs::remove_file(&aside)?;
    Ok(())
}

pub(crate) fn json<T: Serialize>(value: &T) -> Outcome<Value> {
    Ok(lgwks_std::json::to_value(value)?)
}

/// The member `name` of the `outer` record.
fn member<'a>(record: &'a Value, outer: &str, name: &str) -> Option<&'a Value> {
    record.get(outer).and_then(|held| held.get(name))
}

/// The members of the `outer` record.
pub(crate) fn members<'a>(
    record: &'a mut Value,
    outer: &str,
) -> Outcome<&'a mut lgwks_std::json::Map> {
    record
        .get_mut(outer)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("no {outer} record").into())
}

pub(crate) fn set(record: &mut Value, outer: &str, name: &str, value: Value) -> Outcome {
    members(record, outer)?.insert(name.to_owned(), value);
    Ok(())
}

pub(crate) fn body<T: DeserializeOwned>(record: &Value, outer: &str) -> Outcome<T> {
    let bytes = member(record, outer, "payload").ok_or("the record holds a payload")?;
    let bytes: Vec<u8> = lgwks_std::json::from_value(bytes.clone())?;
    Ok(lgwks_std::json::from_slice(&bytes)?)
}

pub(crate) fn set_body<T: Serialize>(record: &mut Value, outer: &str, value: &T) -> Outcome {
    let bytes = lgwks_std::json::to_vec(value)?;
    set(record, outer, "payload", json(&bytes)?)
}

/// The first `kind` event of `run`.
pub(crate) fn event(records: &[Value], kind: EventKind, run: RunId) -> Outcome<usize> {
    let (kind_text, run_text) = (json(&kind)?, json(&run)?);
    records
        .iter()
        .position(|record| {
            member(record, "Event", "kind") == Some(&kind_text)
                && member(record, "Event", "run") == Some(&run_text)
        })
        .ok_or_else(|| format!("run {run} recorded no {kind:?}").into())
}

/// The command record accepted under `id`.
pub(crate) fn command(records: &[Value], id: CommandId) -> Outcome<usize> {
    let id_text = json(&id)?;
    records
        .iter()
        .position(|record| member(record, "Command", "id") == Some(&id_text))
        .ok_or_else(|| "no such command record".into())
}

pub(crate) fn at(records: &mut [Value], index: usize) -> Outcome<&mut Value> {
    records.get_mut(index).ok_or_else(|| "no record".into())
}

/// A copy of the event at `index`, appended with the next sequence of `run`.
pub(crate) fn append_event(records: &mut Vec<Value>, index: usize, run: RunId) -> Outcome {
    let run_text = json(&run)?;
    let last = records
        .iter()
        .rev()
        .find(|record| member(record, "Event", "run") == Some(&run_text))
        .and_then(|record| member(record, "Event", "sequence"))
        .ok_or("the run has events")?;
    let last: EventSequence = lgwks_std::json::from_value(last.clone())?;
    let mut copy = at(records, index)?.clone();
    let next = EventSequence::new(last.value().saturating_add(1));
    set(&mut copy, "Event", "sequence", json(&next)?)?;
    records.push(copy);
    Ok(())
}

/// A copy of the command accepted under `id`, appended under the identity `copied`.
pub(crate) fn append_command(
    records: &mut Vec<Value>,
    id: CommandId,
    copied: CommandId,
) -> Outcome {
    let index = command(records, id)?;
    let mut copy = at(records, index)?.clone();
    set(&mut copy, "Command", "id", json(&copied)?)?;
    records.push(copy);
    Ok(())
}
