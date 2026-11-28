//! Runs the commands a task's proof names and records what each did (larry#701, ADR 0175).
//!
//! "Before" numbers are measured on a second clone of the base, nested under the run's own
//! workspace so the run's sweep covers it and nothing it leaves enters the diff. Journeys and
//! "after" numbers happen once the diff is taken, so their artifacts are not the change
//! either. Each runs as an acceptance command does, under the same deadline and the same
//! cancel.

use std::time::Duration;

use lgwks_std::json::{Value, json};

use super::ceiling::Deadline;
use super::run::{Place, RunHooks, run_command};
use super::task::{Number, ProofPlan};
use super::{ExecError, Ledger, Settings, Task, Watch};

/// Most bytes of one stream a proof command's result keeps: its end, where a failure is told.
const MAX_STREAM_BYTES: usize = 4_096;

/// Longest number read from a command.
const MAX_NUMBER_BYTES: usize = 32;

/// What running one proof command needs, and whether the task's deadline is spent.
pub(super) struct Runner<'run> {
    /// The task, for the shell its commands run under.
    pub(super) task: &'run Task,
    /// The executor's settings.
    pub(super) settings: &'run Settings,
    /// The ledger each process group is recorded in.
    pub(super) ledger: &'run Ledger,
    /// The run's id.
    pub(super) task_id: &'run str,
    /// The whole-task deadline.
    pub(super) deadline: &'run Deadline<'run>,
    /// The longest one command may run.
    pub(super) limit: Duration,
    /// Set once the deadline is spent: no later command starts.
    pub(super) spent: bool,
    /// The run's owner, whose cancel ends a proof command and seals nothing (larry#506).
    pub(super) watch: Watch<'run>,
}

impl Runner<'_> {
    /// Runs `argv` in `place` and returns its result, or `None` when the task's deadline was
    /// spent before it could start. A cancelled run is [`ExecError::Cancelled`].
    fn run(&mut self, argv: &[String], place: Place<'_>) -> Result<Option<Value>, ExecError> {
        self.watch.check()?;
        if self.spent {
            return Ok(None);
        }
        let (timeout, capped) = match self.deadline.cap(self.limit) {
            Ok(next) => next,
            Err(ExecError::DeadlinePassed { .. }) => {
                self.spent = true;
                return Ok(None);
            }
            Err(other) => return Err(other),
        };
        let result = run_command(
            &self.task.argv_for(argv),
            place,
            &self.settings.path,
            timeout,
            self.ledger,
            self.task_id,
            RunHooks::new(self.watch.cancelled, None),
        )?;
        // A cancelled command's group is already reaped; a run cut short is never sealed.
        if result.interrupted() {
            return Err(ExecError::Cancelled);
        }
        self.spent = self.deadline.after(capped, result.timed_out()).is_err();
        let mut result = result.into_json();
        keep_tail(&mut result, "stdout");
        keep_tail(&mut result, "stderr");
        Ok(Some(result))
    }

    /// Measures each number of `numbers` in `place`, in order.
    pub(super) fn measure(
        &mut self,
        numbers: &[Number],
        place: Place<'_>,
    ) -> Result<Vec<Option<String>>, ExecError> {
        let mut measured = Vec::with_capacity(numbers.len());
        for number in numbers {
            let result = self.run(&number.command, place)?;
            measured.push(result.as_ref().and_then(number_of));
        }
        Ok(measured)
    }

    /// Runs the journeys and the "after" numbers over the changed tree, and returns the
    /// report's proof member beside `before`.
    pub(super) fn after(
        &mut self,
        plan: &ProofPlan,
        before: &[Option<String>],
        place: Place<'_>,
    ) -> Result<Value, ExecError> {
        let mut journeys = Vec::with_capacity(plan.journeys.len());
        for journey in &plan.journeys {
            if let Some(result) = self.run(journey, place)? {
                journeys.push(result);
            }
        }
        let after = self.measure(&plan.numbers, place)?;
        let numbers: Vec<Value> = plan
            .numbers
            .iter()
            .zip(before.iter().zip(after))
            .map(|(number, (before, after))| {
                json!({
                    "claim": number.claim,
                    "name": number.name,
                    "command": number.command,
                    "before": before,
                    "after": after,
                })
            })
            .collect();
        Ok(json!({
            "journeys": journeys,
            "numbers": numbers,
            "claims": plan.claims,
        }))
    }
}

/// Cuts the stream member `name` of `result` to its last [`MAX_STREAM_BYTES`], counting what
/// was cut with what the capture had already dropped.
fn keep_tail(result: &mut Value, name: &str) {
    let Some(text) = result.get(name).and_then(Value::as_str) else {
        return;
    };
    let Some(excess) = text.len().checked_sub(MAX_STREAM_BYTES) else {
        return;
    };
    let mut start = excess;
    while !text.is_char_boundary(start) {
        start = start.saturating_add(1);
    }
    let Some(tail) = text.get(start..).map(str::to_owned) else {
        return;
    };
    let dropped = format!("{name}_dropped");
    let cut = match (
        result.get(&dropped).and_then(Value::as_u64),
        u64::try_from(start),
    ) {
        (Some(before), Ok(now)) => before.saturating_add(now),
        (None, Ok(now)) => now,
        (_, Err(_past_any_stream)) => u64::MAX,
    };
    if let Some(object) = result.as_object_mut() {
        object.insert(String::from(name), json!(tail));
        object.insert(dropped, json!(cut));
        if cut > 0 {
            object.insert(String::from("truncated"), json!(true));
        }
    }
}

/// The number a command measured: it exited 0 inside its time and the last line it printed
/// that is not blank is a decimal number.
fn number_of(result: &Value) -> Option<String> {
    if !super::receipt::passed(result) {
        return None;
    }
    let printed = result.get("stdout")?.as_str()?;
    let line = printed
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    is_decimal(line).then(|| line.to_owned())
}

/// Whether `text` is a decimal number of at most [`MAX_NUMBER_BYTES`]: an optional `-`, digits,
/// and optionally a point and more digits.
fn is_decimal(text: &str) -> bool {
    let unsigned = match text.strip_prefix('-') {
        Some(rest) => rest,
        None => text,
    };
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (unsigned, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    text.len() <= MAX_NUMBER_BYTES && digits(whole) && fraction.is_none_or(digits)
}

#[cfg(test)]
mod tests {
    use lgwks_std::json::{Value, json};

    use super::{MAX_STREAM_BYTES, is_decimal, keep_tail, number_of};

    /// A number is the last printed line of a passing command, written as a decimal; words,
    /// units, a failed command and a timed-out one measure nothing (larry#701).
    #[test]
    fn a_number_is_a_passing_commands_last_decimal_line() {
        for yes in ["0", "12.5", "-3", "  7 "] {
            assert!(is_decimal(yes.trim()), "{yes}");
        }
        assert!(is_decimal(&"1".repeat(32)), "the bound itself is a number");
        let long = "1".repeat(33);
        for no in [
            "",
            "-",
            ".5",
            "5.",
            "1.2.3",
            "12ms",
            "NaN",
            "inf",
            "1e9",
            long.as_str(),
        ] {
            assert!(!is_decimal(no), "{no}");
        }
        let ran = |code: i64, timed_out: bool, stdout: &str| {
            number_of(&json!({"exit_code": code, "timed_out": timed_out, "stdout": stdout}))
        };
        assert_eq!(ran(0, false, "warming\n 41\n\n"), Some(String::from("41")));
        assert_eq!(ran(0, false, "41\ndone\n"), None);
        assert_eq!(ran(1, false, "41\n"), None);
        assert_eq!(ran(0, true, "41\n"), None);
    }

    /// A long stream keeps only its end, on a character boundary, and says what it cut.
    #[test]
    fn a_long_stream_keeps_its_end() {
        let text = format!("{}é{}", "a".repeat(100), "b".repeat(MAX_STREAM_BYTES - 1));
        let mut result = json!({"stdout": text, "stdout_dropped": 5, "truncated": false});
        keep_tail(&mut result, "stdout");
        assert_eq!(
            result.get("stdout").and_then(Value::as_str),
            Some("b".repeat(MAX_STREAM_BYTES - 1).as_str())
        );
        assert_eq!(result.get("stdout_dropped"), Some(&json!(107)));
        assert_eq!(result.get("truncated"), Some(&json!(true)));
        for stream in [String::from("ok"), "c".repeat(MAX_STREAM_BYTES)] {
            let whole = json!({"stderr": stream, "stderr_dropped": 0, "truncated": false});
            let mut kept = whole.clone();
            keep_tail(&mut kept, "stderr");
            assert_eq!(
                kept,
                whole,
                "nothing past the bound, so nothing is cut: {}",
                stream.len()
            );
        }
    }
}
