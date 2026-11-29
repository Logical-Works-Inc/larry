//! The `proof` member of a task document: the commands whose results the receipt seals as the
//! run's proof strength (larry#701, larry#710, ADR 0179). Each command is bounded as an
//! acceptance command is, and runs the same way.

use lgwks_std::json::Value;

use super::{Task, TaskError, check_acceptance, owned_argvs};
use crate::executor::author::is_writable_path;

/// Most numbers one task may have measured.
const MAX_NUMBERS: usize = 8;

/// Most bytes in a number's name.
const MAX_NAME_BYTES: usize = 64;

/// The two kinds of claim a number can back.
const CLAIMS: [&str; 2] = ["speed", "cost"];

/// The mutation run a task names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::executor) struct Mutation {
    /// The command that mutates the change and writes the outcomes file.
    pub(in crate::executor) command: Vec<String>,
    /// The repo-relative path of the cargo-mutants `outcomes.json` it writes.
    pub(in crate::executor) outcomes: String,
}

/// One number measured before and after the change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::executor) struct Number {
    /// The claim it backs: `speed` or `cost`.
    pub(in crate::executor) claim: &'static str,
    /// What is measured.
    pub(in crate::executor) name: String,
    /// The command whose last printed line is the number.
    pub(in crate::executor) command: Vec<String>,
}

/// What a task asks the receipt to prove.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::executor) struct ProofPlan {
    /// The mutation run, when the task names one.
    pub(in crate::executor) mutants: Option<Mutation>,
    /// Journeys through the built program.
    pub(in crate::executor) journeys: Vec<Vec<String>>,
    /// Numbers to measure before and after.
    pub(in crate::executor) numbers: Vec<Number>,
    /// The speed or cost claims the change makes.
    pub(in crate::executor) claims: Vec<&'static str>,
}

impl ProofPlan {
    /// Whether proving this plan starts any command after the acceptance commands.
    pub(in crate::executor) fn runs_commands(&self) -> bool {
        self.mutants.is_some() || !self.journeys.is_empty() || !self.numbers.is_empty()
    }
}

/// The refusal naming the member at fault.
const fn bad(member: &'static str) -> TaskError {
    TaskError::BadProof { member }
}

/// Refuses an object of `member` holding a key outside `keys`.
fn only(value: &Value, keys: &[&str], member: &'static str) -> Result<(), TaskError> {
    let object = value.as_object().ok_or_else(|| bad(member))?;
    for (key, _) in object {
        if !keys.contains(&key) {
            return Err(bad(member));
        }
    }
    Ok(())
}

/// The argv arrays `commands` holds, within the acceptance command bounds; none is refused.
fn argvs(commands: &[Value], member: &'static str) -> Result<Vec<Vec<String>>, TaskError> {
    owned_argvs(commands)
        .and_then(|owned| check_acceptance(&owned).map(|()| owned))
        .map_err(|source| TaskError::BadProofCommand {
            member,
            source: Box::new(source),
        })
}

/// The one argv array `value` holds.
fn argv(value: Option<&Value>, member: &'static str) -> Result<Vec<String>, TaskError> {
    let command = value.ok_or_else(|| bad(member))?;
    argvs(std::slice::from_ref(command), member)?
        .pop()
        .ok_or_else(|| bad(member))
}

/// The claim `value` names.
fn claim(value: Option<&Value>, member: &'static str) -> Result<&'static str, TaskError> {
    let named = value.and_then(Value::as_str);
    CLAIMS
        .into_iter()
        .find(|claim| named == Some(*claim))
        .ok_or_else(|| bad(member))
}

/// The list member `name` of `proof`: empty when absent, refused when it is not a list or is
/// longer than `most`.
fn list<'value>(
    proof: &'value Value,
    name: &'static str,
    most: usize,
) -> Result<&'value [Value], TaskError> {
    match proof.get(name) {
        None => Ok(&[]),
        Some(value) => value
            .as_array()
            .map(|items| items.as_slice())
            .filter(|items| items.len() <= most)
            .ok_or_else(|| bad(name)),
    }
}

/// The mutation run `value` names.
fn mutation(value: &Value) -> Result<Mutation, TaskError> {
    only(value, &["command", "outcomes"], "mutants")?;
    let outcomes = value
        .get("outcomes")
        .and_then(Value::as_str)
        .filter(|path| is_writable_path(path))
        .ok_or_else(|| bad("mutants"))?;
    Ok(Mutation {
        command: argv(value.get("command"), "mutants")?,
        outcomes: outcomes.to_owned(),
    })
}

/// The number `value` names.
fn number(value: &Value) -> Result<Number, TaskError> {
    only(value, &["claim", "name", "command"], "numbers")?;
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| {
            !name.is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control)
        })
        .ok_or_else(|| bad("numbers"))?;
    Ok(Number {
        claim: claim(value.get("claim"), "numbers")?,
        name: name.to_owned(),
        command: argv(value.get("command"), "numbers")?,
    })
}

/// The plan the document's `proof` member names, or an empty plan when it has none.
pub(super) fn plan_of(value: Option<&Value>) -> Result<ProofPlan, TaskError> {
    let Some(proof) = value else {
        return Ok(ProofPlan::default());
    };
    only(
        proof,
        &["mutants", "journeys", "numbers", "claims"],
        "proof",
    )?;
    let journeys = list(proof, "journeys", super::MAX_COMMANDS)?;
    let journeys = if journeys.is_empty() {
        Vec::new()
    } else {
        argvs(journeys, "journeys")?
    };
    Ok(ProofPlan {
        mutants: proof.get("mutants").map(mutation).transpose()?,
        journeys,
        numbers: list(proof, "numbers", MAX_NUMBERS)?
            .iter()
            .map(number)
            .collect::<Result<Vec<Number>, TaskError>>()?,
        claims: list(proof, "claims", CLAIMS.len())?
            .iter()
            .map(|value| claim(Some(value), "claims"))
            .collect::<Result<Vec<&'static str>, TaskError>>()?,
    })
}

impl Task {
    /// What the task asks the receipt to prove.
    pub(in crate::executor) const fn proof_plan(&self) -> &ProofPlan {
        &self.proof
    }
}

#[cfg(test)]
mod tests {
    use lgwks_std::json::{Value, json};

    use super::{MAX_NUMBERS, plan_of};
    use crate::executor::TaskError;

    /// Every malformed or oversized proof member is refused naming it, and nothing is dropped
    /// silently: an unknown key is never ignored (larry#701).
    #[test]
    fn sim_each_bad_proof_member_is_refused_naming_it() {
        let number = json!({"claim": "speed", "name": "p99_ms", "command": ["true"]});
        let many: Vec<Value> = vec![number; MAX_NUMBERS.saturating_add(1)];
        let journeys = vec![json!(["true"]); 17];
        let named = |name: String| json!({"numbers": [{"claim": "cost", "name": name, "command": ["true"]}]});
        for (proof, member) in [
            (named("p99\u{7}ms".to_owned()), "numbers"),
            (named("n".repeat(65)), "numbers"),
            (json!(1), "proof"),
            (json!({"extra": 1}), "proof"),
            (json!({"mutants": {"command": ["true"]}}), "mutants"),
            (json!({"mutants": {"outcomes": "o.json"}}), "mutants"),
            (
                json!({"mutants": {"command": ["true"], "outcomes": "../o.json"}}),
                "mutants",
            ),
            (
                json!({"mutants": {"command": ["true"], "outcomes": "/o.json"}}),
                "mutants",
            ),
            (json!({"journeys": "true"}), "journeys"),
            (json!({"journeys": ["true"]}), "journeys"),
            (json!({"journeys": journeys}), "journeys"),
            (json!({"numbers": many}), "numbers"),
            (
                json!({"numbers": [{"claim": "size", "name": "n", "command": ["true"]}]}),
                "numbers",
            ),
            (
                json!({"numbers": [{"claim": "cost", "name": "", "command": ["true"]}]}),
                "numbers",
            ),
            (json!({"claims": ["faster"]}), "claims"),
            (json!({"claims": ["speed", "cost", "speed"]}), "claims"),
        ] {
            let refused = plan_of(Some(&proof));
            assert!(
                matches!(
                    refused,
                    Err(TaskError::BadProof { member: named }
                        | TaskError::BadProofCommand { member: named, .. }) if named == member
                ),
                "{proof}: {refused:?}"
            );
        }
    }

    /// Each bound is inside the plan: the most numbers, journeys and claims, and the longest
    /// name, are all read.
    #[test]
    fn sim_a_proof_plan_at_each_bound_is_read() -> Result<(), TaskError> {
        let number = json!({"claim": "cost", "name": "n".repeat(64), "command": ["true"]});
        let plan = plan_of(Some(&json!({
            "numbers": vec![number; MAX_NUMBERS],
            "journeys": vec![json!(["true"]); 16],
            "claims": ["speed", "cost"],
        })))?;
        assert_eq!(plan.numbers.len(), MAX_NUMBERS);
        assert_eq!(plan.journeys.len(), 16);
        assert_eq!(plan.claims, ["speed", "cost"]);
        Ok(())
    }

    /// A whole plan reads back as written, and a document with none asks for nothing.
    #[test]
    fn a_proof_plan_reads_back() -> Result<(), TaskError> {
        let plan = plan_of(Some(&json!({
            "mutants": {"command": ["cargo", "mutants"], "outcomes": "out/outcomes.json"},
            "journeys": [["./run"]],
            "numbers": [{"claim": "cost", "name": "rss", "command": ["./rss"]}],
            "claims": ["cost"],
        })))?;
        assert_eq!(
            plan.mutants.map(|mutants| mutants.outcomes),
            Some(String::from("out/outcomes.json"))
        );
        assert_eq!(plan.journeys, [vec![String::from("./run")]]);
        assert_eq!(plan.numbers.len(), 1);
        assert_eq!(plan.claims, ["cost"]);
        assert_eq!(plan_of(None)?, super::ProofPlan::default());
        Ok(())
    }
}
