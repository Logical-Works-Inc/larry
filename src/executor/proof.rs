//! How strongly a receipt's run was proven (larry#701, larry#710, ADR 0179), and the floor a
//! repo sets for it (larry#711, ADR 0191).
//!
//! The report seals the evidence (the diff, each mutant's outcome, each journey's result, each
//! number measured before and after) and the strength derived from it. [`derive`] is the one
//! rule: the seal writes its answer, acceptance refuses a run under its floor, and `larry
//! verify` derives it again, so a strength the evidence does not show is `Inconsistent`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use lgwks_macros::Error;
use lgwks_std::json::{Value, json};

use super::receipt::{diff_cut, passed};
use super::{ExecError, Ledger, state_dir};
use crate::diff_lines::{DiffLine, DiffReader};
use crate::mutants::Outcome;

/// The report member that holds the proof.
pub(super) const PROOF: &str = "proof";

/// The member of [`PROOF`] that holds the derived strength.
const STRENGTH: &str = "strength";

/// Most mutants a floor may ask for per 100 changed lines.
const MAX_MUTANTS_PER_HUNDRED: u64 = 1_000;

/// The highest share of sampled mutants a floor may ask to be killed.
const MAX_PERCENT: u64 = 100;

/// Most journeys a floor may ask for: the most a task may name.
pub(super) const MAX_JOURNEYS: u64 = 16;

/// The least proof a repo accepts a delegated run with: its policy row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Floor {
    /// Viable mutants sampled per 100 changed lines, rounded up over the whole diff.
    mutants_per_100_lines: u64,
    /// Percent of the sampled mutants that must be killed.
    killed_percent: u64,
    /// Journeys that must pass.
    journeys: u64,
}

/// A floor outside its bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum FloorError {
    /// More mutants per 100 changed lines than a floor may ask for.
    #[error(
        "floor: mutants per 100 changed lines must be 0 to {}",
        MAX_MUTANTS_PER_HUNDRED
    )]
    Mutants,
    /// A killed share over 100 percent.
    #[error("floor: percent killed must be 0 to {}", MAX_PERCENT)]
    Killed,
    /// More journeys than a task may name.
    #[error("floor: journeys must be 0 to {}", MAX_JOURNEYS)]
    Journeys,
}

impl Floor {
    /// A floor of `mutants_per_100_lines` (at most 1000), `killed_percent` (at most 100) and
    /// `journeys` (at most 16).
    ///
    /// # Errors
    ///
    /// The [`FloorError`] of the first bound passed.
    pub fn new(
        mutants_per_100_lines: u64,
        killed_percent: u64,
        journeys: u64,
    ) -> Result<Floor, FloorError> {
        if mutants_per_100_lines > MAX_MUTANTS_PER_HUNDRED {
            return Err(FloorError::Mutants);
        }
        if killed_percent > MAX_PERCENT {
            return Err(FloorError::Killed);
        }
        if journeys > MAX_JOURNEYS {
            return Err(FloorError::Journeys);
        }
        Ok(Floor {
            mutants_per_100_lines,
            killed_percent,
            journeys,
        })
    }

    /// The three numbers, in the order [`Floor::new`] takes them.
    pub(super) const fn parts(self) -> (u64, u64, u64) {
        (
            self.mutants_per_100_lines,
            self.killed_percent,
            self.journeys,
        )
    }

    /// The floor as a report seals it and `larry floor` prints it.
    #[must_use]
    pub fn to_json(self) -> Value {
        json!({
            "mutants_per_100_lines": self.mutants_per_100_lines,
            "killed_percent": self.killed_percent,
            "journeys": self.journeys,
        })
    }

    /// The floor a report sealed: `None` when it is not three whole numbers, and an error
    /// when one is out of its bounds.
    fn from_json(value: &Value) -> Option<Result<Floor, FloorError>> {
        let number = |name| value.get(name).and_then(Value::as_u64);
        Some(Floor::new(
            number("mutants_per_100_lines")?,
            number("killed_percent")?,
            number("journeys")?,
        ))
    }
}

/// The floor that binds the selected tenant's runs in `repo`, from the state directory.
///
/// # Errors
///
/// An unreadable `repo`, and the state directory, tenant and store refusals.
pub fn floor_of(
    read: impl Fn(&str) -> Option<String>,
    repo: &Path,
) -> Result<Option<Floor>, ExecError> {
    let state = state_dir(&read)?;
    let ledger = Ledger::open(&state)?;
    let (_, tenant) = ledger.selected_tenant(&state, &read)?;
    let canonical = std::fs::canonicalize(repo).map_err(|cause| ExecError::RepoPath {
        repo: repo.to_path_buf(),
        cause,
    })?;
    ledger.proof_floor(&tenant, &canonical)
}

/// Sets the floor of the selected tenant's runs under the absolute directory `repo`.
///
/// # Errors
///
/// A relative or unreadable `repo`, the per-tenant bound, and the state directory, tenant and
/// store refusals.
pub fn set_floor(
    read: impl Fn(&str) -> Option<String>,
    repo: &Path,
    floor: Floor,
) -> Result<(), ExecError> {
    let state = state_dir(&read)?;
    let ledger = Ledger::open(&state)?;
    let (_, tenant) = ledger.selected_tenant(&state, &read)?;
    ledger.set_proof_floor(&tenant, repo, floor)
}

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

/// Every reason the strength is under `floor`.
fn shortfalls(
    floor: Floor,
    lines: Option<u64>,
    (sampled, killed): (u64, u64),
    journeys: u64,
) -> Vec<String> {
    let mut short = Vec::new();
    let per = floor.mutants_per_100_lines;
    match lines {
        None if per > 0 => short.push(String::from(
            "mutants: the diff is not whole, so its changed lines cannot be counted",
        )),
        None => {}
        Some(lines) => {
            let needed = lines.saturating_mul(per).div_ceil(100);
            if sampled < needed {
                short.push(format!(
                    "mutants: {sampled} sampled over {lines} changed lines; the repo floor of {per} per 100 changed lines needs {needed}"
                ));
            }
        }
    }
    let percent = floor.killed_percent;
    if killed.saturating_mul(100) < percent.saturating_mul(sampled) {
        short.push(format!(
            "mutants killed: {killed} of {sampled}; the repo floor needs {percent}%"
        ));
    }
    if journeys < floor.journeys {
        short.push(format!(
            "journeys: {journeys} passed; the repo floor needs {}",
            floor.journeys
        ));
    }
    short
}

/// The strength `body`'s evidence shows and the reasons it is under its sealed floor, or
/// `None` when the body holds no proof.
pub(super) fn derive(body: &Value) -> Option<Value> {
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
    let short = match proof.get("floor") {
        None | Some(&Value::Null) => Vec::new(),
        Some(sealed) => match Floor::from_json(sealed) {
            Some(Ok(floor)) => shortfalls(floor, lines, mutants, journeys),
            Some(Err(fault)) => vec![format!("the sealed floor is not readable: {fault}")],
            None => vec![String::from("the sealed floor is not readable")],
        },
    };
    let milli = lines.and_then(|lines| mutants.0.saturating_mul(100_000).checked_div(lines));
    Some(json!({
        "changed_lines": lines,
        "mutants_sampled": mutants.0,
        "mutants_killed": mutants.1,
        "milli_mutants_per_100_lines": milli,
        "journeys_passed": journeys,
        "numbers_measured": numbers.len(),
        "bare_claims": bare,
        "short": short,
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

/// Whether `body` meets its floor: a body with no proof, or no shortfall.
pub(super) fn met(body: &Value) -> bool {
    derive(body).is_none_or(|strength| items(&strength, "short").next().is_none())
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
