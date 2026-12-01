//! A session's checkpoint row (larry#886, part 1 of larry#302), driven by seeds: a session the
//! person halts at any step leaves the row of exactly the steps before it, read back through
//! `task_checkpoint`, the door `larry task` uses. The oracle is the script the seed draws: each
//! command, whether it passed, each refused reply and the order they came in. Source: the
//! Agent Client Protocol prompt turn, whose stop at any request a resumed turn must continue
//! from.

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::{Approval, HOST_POLICY, member, session};
use crate::executor::sim_gateway::{Reply, Scripted, TestResult};
use crate::executor::task_checkpoint;
use crate::json_at::At;

/// One reply the seed draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drawn {
    /// A command that passes.
    Pass,
    /// A command that fails.
    Fail,
    /// A reply that cannot be read.
    Unread,
}

impl Drawn {
    /// The reply the gateway sends for it.
    fn reply(self) -> Reply {
        Reply::Said(String::from(match self {
            Self::Pass => "{\"command\":\"true\"}",
            Self::Fail => "{\"command\":\"false\"}",
            Self::Unread => "not one json object",
        }))
    }

    /// The command it runs, if it runs one.
    fn command(self) -> Option<&'static str> {
        match self {
            Self::Pass => Some("true"),
            Self::Fail => Some("false"),
            Self::Unread => None,
        }
    }
}

/// A script of `steps` commands, each pass or fail, with at most two unread replies in a row
/// before each, so no script stops at the refused-reply bound.
fn draw(rng: &mut Seeded, steps: usize) -> TestResult<Vec<Drawn>> {
    let mut script = Vec::new();
    for _ in 0..steps {
        for _ in 0..rng.below(3)? {
            script.push(Drawn::Unread);
        }
        script.push(if rng.below(2)? == 0 {
            Drawn::Pass
        } else {
            Drawn::Fail
        });
    }
    Ok(script)
}

/// The checkpoint the selected tenant holds for the session `ran` sealed.
fn checkpoint_of(state: &std::path::Path, task_id: &str) -> TestResult<Value> {
    let state = state
        .to_str()
        .ok_or("the state directory is not text")?
        .to_owned();
    let read = move |name: &str| (name == "LARRY_STATE_DIR").then(|| state.clone());
    Ok(task_checkpoint(read, task_id)?.ok_or("the session left no checkpoint")?)
}

/// For every seed and every step, a session halted at that step's approval leaves a checkpoint
/// of the steps before it: their count, each command and its exit status in order, each refused
/// reply, the run of refusals still open, the pinned last pass and open failure, and the task.
/// A host session has no copy, so the base and the tree are null.
#[test]
fn sim_a_halt_at_every_step_leaves_that_steps_checkpoint() -> TestResult {
    for seed in 0..12_u64 {
        let mut rng = Seeded::from_seed(seed);
        let steps = usize::try_from(rng.below(4)?)?.saturating_add(1);
        let script = draw(&mut rng, steps)?;
        for halt in 0..=steps {
            let label = format!("sim-checkpoint-{seed}-{halt}");
            let mut approvals = vec![Approval::Run; halt];
            approvals.push(Approval::Halt(String::from("halted by the simulation")));
            let ran = session(
                &label,
                script.iter().map(|drawn| drawn.reply()).collect(),
                Scripted::new(approvals),
                HOST_POLICY,
            )?;
            let task_id = member(&ran, "/task_id")?
                .as_str()
                .ok_or("the report names no task")?;
            let row = checkpoint_of(&ran.state, task_id)?;
            // The replies the session took before the halted one.
            let mut taken = Vec::new();
            let mut commands = 0_usize;
            for drawn in &script {
                if drawn.command().is_some() {
                    if commands == halt {
                        break;
                    }
                    commands = commands.saturating_add(1);
                }
                taken.push(*drawn);
            }
            let open = taken
                .iter()
                .rev()
                .take_while(|drawn| **drawn == Drawn::Unread)
                .count();
            let at = format!("seed {seed} halt {halt}");
            assert_eq!(row.at("/task_id")?, &json!(task_id), "{at}");
            assert_eq!(row.at("/step")?, &json!(halt), "{at}");
            assert_eq!(
                row.at("/base")?,
                &Value::Null,
                "{at}: a host session has no copy"
            );
            assert_eq!(row.at("/tree")?, &Value::Null, "{at}");
            assert_eq!(row.at("/state/step")?, &json!(halt), "{at}");
            assert_eq!(row.at("/state/refused")?, &json!(open), "{at}");
            let conversation = row.at("/state/conversation")?;
            let task = conversation.at("/head/1")?.as_str().ok_or("no task turn")?;
            assert!(task.contains("a simulated session"), "{at}: {task}");
            let answers: Vec<&Value> = conversation
                .at("/exchanges")?
                .as_array()
                .ok_or("no exchanges")?
                .iter()
                .map(|exchange| exchange.at("/answers/0"))
                .collect::<Result<_, _>>()?;
            assert_eq!(
                answers.len(),
                taken.len(),
                "{at}: one exchange a reply taken"
            );
            let mut step = 0_usize;
            for (answer, drawn) in answers.iter().zip(&taken) {
                match drawn.command() {
                    Some(command) => {
                        assert_eq!(answer.at("/command")?, &json!(command), "{at}");
                        assert_eq!(answer.at("/step")?, &json!(step), "{at}");
                        let status = answer.at("/status")?.as_str().ok_or("no status")?;
                        let code = if *drawn == Drawn::Pass { "0" } else { "1" };
                        assert_eq!(status, format!("exit status {code}"), "{at}");
                        step = step.saturating_add(1);
                    }
                    None => assert!(answer.at("/refused").is_ok(), "{at}: {answer}"),
                }
            }
            let passed = taken.contains(&Drawn::Pass);
            let failed = taken.contains(&Drawn::Fail);
            let pins = conversation.at("/pins")?;
            assert_eq!(!pins.at("/passed")?.is_null(), passed, "{at}: {pins}");
            assert_eq!(
                pins.at("/failing")?.as_array().map(Vec::len),
                Some(usize::from(failed)),
                "{at}"
            );
        }
    }
    Ok(())
}
