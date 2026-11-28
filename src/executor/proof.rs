//! What a receipt's run tried beside its acceptance commands (larry#701, larry#710, ADR 0179).
//!
//! The report seals the evidence (the diff, each mutant's outcome, each journey's result, each
//! number measured before and after) and the strength derived from it. [`derive`] is the one
//! rule: the seal writes its answer and `larry verify` derives it again, so a strength the
//! evidence does not show is `Inconsistent`.

use std::collections::{BTreeMap, BTreeSet};

use lgwks_std::json::{Value, json};

use super::receipt::{diff_cut, passed};
use crate::diff_lines::{DiffLine, DiffReader};
use crate::mutants::Outcome;

/// The report member that holds the proof.
pub(super) const PROOF: &str = "proof";

/// The member of [`PROOF`] that holds the derived strength.
const STRENGTH: &str = "strength";

/// The lines a whole diff changed.
struct Changed {
    /// Lines added and removed.
    lines: u64,
    /// Each added line, by file and the number it has after the change.
    added: BTreeSet<(String, u64)>,
}

/// What `body`'s diff changed, or `None` when it holds no whole diff.
fn changed(body: &Value) -> Option<Changed> {
    let diff = body.get("diff").and_then(Value::as_str)?;
    if diff_cut(body) {
        return None;
    }
    let mut reader = DiffReader::default();
    let mut file: Option<&str> = None;
    let mut changed = Changed {
        lines: 0,
        added: BTreeSet::new(),
    };
    for line in diff.lines() {
        match reader.read(line) {
            DiffLine::File(_) => file = None,
            DiffLine::NewName(name) => file = name,
            DiffLine::Added(number) => {
                changed.lines = changed.lines.saturating_add(1);
                if let Some(name) = file {
                    changed.added.insert((name.to_owned(), number));
                }
            }
            DiffLine::Removed => changed.lines = changed.lines.saturating_add(1),
            DiffLine::Header | DiffLine::Hunk | DiffLine::Note | DiffLine::Context => {}
        }
    }
    Some(changed)
}

/// The elements of the array member `name` of `value`: none when it holds no array.
fn items<'value>(value: &'value Value, name: &str) -> impl Iterator<Item = &'value Value> {
    value
        .get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flat_map(|items| items.iter())
}

/// How many `items` there are.
fn tally<T>(items: impl Iterator<Item = T>) -> u64 {
    items.fold(0_u64, |count, _| count.saturating_add(1))
}

/// The viable mutants on added lines, each once, and how many of them were killed. A mutant
/// listed with two outcomes is killed only when every one of them says so.
fn sampled(proof: &Value, changed: Option<&Changed>) -> (u64, u64) {
    let (Some(changed), Some(mutants)) = (changed, proof.get("mutants")) else {
        return (0, 0);
    };
    let mut seen: BTreeMap<(&str, u64, &str), bool> = BTreeMap::new();
    for entry in items(mutants, "outcomes") {
        let text = |name| entry.get(name).and_then(Value::as_str);
        let (Some(file), Some(line), Some(name), Some(outcome)) = (
            text("file"),
            entry.get("line").and_then(Value::as_u64),
            text("name"),
            text("outcome").and_then(Outcome::parse),
        ) else {
            continue;
        };
        let killed = match outcome {
            Outcome::Caught => true,
            Outcome::Missed => false,
            // A build that failed or a run that timed out judged nothing, as in the
            // estate's own verdict (ADR 0098).
            Outcome::Unviable | Outcome::Timeout => continue,
        };
        if changed.added.contains(&(file.to_owned(), line)) {
            let held = seen.entry((file, line, name)).or_insert(killed);
            *held = *held && killed;
        }
    }
    (
        tally(seen.values()),
        tally(seen.values().filter(|killed| **killed)),
    )
}

/// Whether the number member `name` of `entry` was measured.
fn measured(entry: &Value, name: &str) -> bool {
    entry.get(name).is_some_and(Value::is_string)
}

/// The strength `body`'s evidence shows, or `None` when the body holds no proof: the changed
/// lines, the mutants sampled and killed on them, the journeys that passed, the numbers
/// measured on both sides, and each claim no such number backs.
fn derive(body: &Value) -> Option<Value> {
    let proof = body.get(PROOF)?;
    let changed = changed(body);
    let lines = changed.as_ref().map(|changed| changed.lines);
    let mutants = sampled(proof, changed.as_ref());
    let journeys = tally(items(proof, "journeys").filter(|result| passed(result)));
    let numbers: Vec<&Value> = items(proof, "numbers")
        .filter(|entry| measured(entry, "before") && measured(entry, "after"))
        .collect();
    let bare: Vec<&Value> = items(proof, "claims")
        .filter(|claim| {
            !numbers
                .iter()
                .any(|entry| entry.get("claim") == Some(*claim))
        })
        .collect();
    let milli = lines.and_then(|lines| mutants.0.saturating_mul(100_000).checked_div(lines));
    Some(json!({
        "changed_lines": lines,
        "mutants_sampled": mutants.0,
        "mutants_killed": mutants.1,
        "milli_mutants_per_100_lines": milli,
        "journeys_passed": journeys,
        "numbers_measured": numbers.len(),
        "bare_claims": bare,
    }))
}

/// Writes the derived strength into `body`'s proof, when it has one.
pub(super) fn stamp(body: &mut Value) {
    let Some(strength) = derive(body) else {
        return;
    };
    if let Some(proof) = body.get_mut(PROOF).and_then(Value::as_object_mut) {
        proof.insert(String::from(STRENGTH), strength);
    }
}

/// Whether the sealed strength is the one the evidence shows: a run with a proof seals
/// exactly the derived strength, and a run without one derives none.
pub(super) fn consistent(body: &Value) -> bool {
    strength(body) == derive(body).as_ref()
}

/// The sealed strength of `body`, when it carries one.
pub(super) fn strength(body: &Value) -> Option<&Value> {
    body.get(PROOF)?.get(STRENGTH)
}
