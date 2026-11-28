//! What a receipt's run tried beside its acceptance commands (larry#701, ADR 0175).
//!
//! The report seals the evidence (each journey's result, each number measured before and
//! after, each speed or cost claim) and the strength derived from it. [`derive`] is the one
//! rule: the seal writes its answer and `larry verify` derives it again, so a strength the
//! evidence does not show is `Inconsistent`.

use lgwks_std::json::{Value, json};

use super::receipt::passed;

/// The report member that holds the proof.
pub(super) const PROOF: &str = "proof";

/// The member of [`PROOF`] that holds the derived strength.
const STRENGTH: &str = "strength";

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

/// Whether the number member `name` of `entry` was measured.
fn measured(entry: &Value, name: &str) -> bool {
    entry.get(name).is_some_and(Value::is_string)
}

/// The strength `body`'s evidence shows, or `None` when the body holds no proof: the journeys
/// that passed, the numbers measured on both sides, and each claim no such number backs.
fn derive(body: &Value) -> Option<Value> {
    let proof = body.get(PROOF)?;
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
    Some(json!({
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
