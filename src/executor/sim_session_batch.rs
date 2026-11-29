//! Several calls in one reply (larry#715, ADR 0203): each runs in order behind
//! its own approval and is answered under its id, a declined or refused member
//! holds back the `done` after it, a cancel and the step bound end the batch,
//! and a batch that cannot be answered call by call runs nothing. Source: the
//! OpenAI `tool_calls` and Anthropic `tool_use` shapes with several calls,
//! CWE-20 (hostile input) and CWE-770 (every bound holds).

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::super::super::sim_gateway::{Cancel, Reply, Scripted, TestResult};
use super::super::super::{Approval, Stop};
use super::super::{HOST_POLICY, Ran, member, session_of};
use super::messages::{block, message};
use super::responses::{function_call, input, response};
use super::{completion, turns};

/// The route kinds that speak tools.
const KINDS: [&str; 3] = ["openai-chat", "anthropic-messages", "openai-responses"];

/// What a call of a tool the session does not offer is answered.
const UNKNOWN: &str = "refused: the tool is not shell, read, edit, apply_patch or done\n";

/// What a declined command is answered.
const DECLINED: &str = "not run: the person declined this command\n";

/// What a `done` after a withheld member is answered.
const HELD: &str =
    "not run: an earlier call of this reply was declined or refused; read its result first\n";

/// One reply of `kind` making `calls`, each a tool name and its arguments.
fn batch(kind: &str, calls: &[(&str, Value)]) -> Reply {
    if kind == "openai-chat" {
        let calls: Vec<(&str, String)> = calls
            .iter()
            .map(|call| (call.0, call.1.to_string()))
            .collect();
        return completion(&calls, "tool_calls");
    }
    if kind == "openai-responses" {
        let items: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(at, call)| function_call(&id(kind, at), call.0, &call.1.to_string()))
            .collect();
        return response(&Value::Array(items));
    }
    let blocks: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(at, call)| block(&id(kind, at), call.0, &call.1))
        .collect();
    message(&Value::Array(blocks), "tool_use")
}

/// The id [`batch`] gives the call at `at`.
fn id(kind: &str, at: usize) -> String {
    let prefix = if kind == "anthropic-messages" {
        "toolu"
    } else {
        "call"
    };
    format!("{prefix}_{at}")
}

/// The turns of the request at `at`, under whichever member `kind` sends them.
fn history<'r>(kind: &str, ran: &'r Ran, at: usize) -> TestResult<&'r Vec<Value>> {
    if kind == "openai-responses" {
        input(ran, at)
    } else {
        turns(ran, at)
    }
}

/// A single `done` call.
fn done(kind: &str, summary: &str) -> Reply {
    batch(kind, &[("done", json!({"summary": summary}))])
}

/// A `shell` call of `command`.
fn shell(command: &str) -> (&'static str, Value) {
    ("shell", json!({"command": command}))
}

/// A session of `replies` on a route of `kind`, over a `notes.txt`.
fn run(kind: &str, label: &str, replies: Vec<Reply>, observer: Scripted) -> TestResult<Ran> {
    session_of(kind, label, replies, observer, HOST_POLICY, |work| {
        Ok(std::fs::write(work.join("notes.txt"), "alpha\n")?)
    })
}

/// Every call the history of request `at` holds: its id, name and arguments.
fn called(kind: &str, ran: &Ran, at: usize) -> TestResult<Vec<(String, String, Value)>> {
    let mut calls = Vec::new();
    for turn in history(kind, ran, at)? {
        if turn.get("type") == Some(&json!("function_call")) {
            let member = |name: &str| turn.get(name).and_then(Value::as_str);
            calls.push((
                member("call_id").ok_or("an id")?.into(),
                member("name").ok_or("a name")?.into(),
                lgwks_std::json::from_str(member("arguments").ok_or("arguments")?)?,
            ));
        }
        let chat = turn.get("tool_calls").and_then(Value::as_array);
        for call in chat.into_iter().flatten() {
            let function = call.get("function").ok_or("a function")?;
            let arguments = function.get("arguments").and_then(Value::as_str);
            calls.push((
                call.get("id")
                    .and_then(Value::as_str)
                    .ok_or("an id")?
                    .into(),
                function
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("a name")?
                    .into(),
                lgwks_std::json::from_str(arguments.ok_or("arguments")?)?,
            ));
        }
        let blocks = turn.get("content").and_then(Value::as_array);
        for used in blocks.into_iter().flatten() {
            if used.get("type") == Some(&json!("tool_use")) {
                calls.push((
                    used.get("id")
                        .and_then(Value::as_str)
                        .ok_or("an id")?
                        .into(),
                    used.get("name")
                        .and_then(Value::as_str)
                        .ok_or("a name")?
                        .into(),
                    used.get("input").cloned().ok_or("an input")?,
                ));
            }
        }
    }
    Ok(calls)
}

/// Every result the history of request `at` holds: the id it answers and its
/// text, and, for Messages, in how many user turns they ride.
fn answered(kind: &str, ran: &Ran, at: usize) -> TestResult<(Vec<(String, String)>, usize)> {
    let mut results = Vec::new();
    let mut carriers = 0_usize;
    let pair = |turn: &Value, id: &str, text: &str| -> TestResult<(String, String)> {
        let id = turn.get(id).and_then(Value::as_str).ok_or("an id")?;
        let text = turn.get(text).and_then(Value::as_str).ok_or("a text")?;
        Ok((id.into(), text.into()))
    };
    for turn in history(kind, ran, at)? {
        if turn.get("role") == Some(&json!("tool")) {
            results.push(pair(turn, "tool_call_id", "content")?);
        }
        if turn.get("type") == Some(&json!("function_call_output")) {
            results.push(pair(turn, "call_id", "output")?);
        }
        let blocks = turn.get("content").and_then(Value::as_array);
        let before = results.len();
        for block in blocks.into_iter().flatten() {
            if block.get("type") == Some(&json!("tool_result")) {
                results.push(pair(block, "tool_use_id", "content")?);
            }
        }
        carriers = carriers.saturating_add(usize::from(results.len() > before));
    }
    Ok((results, carriers))
}

/// Seeded batches with a declined and a refused member among commands that run:
/// the commands run in order, the declined and the refused run nothing, every
/// call id is answered in order with its own result, a Messages request carries
/// them in one user turn, and the refused call is kept with no arguments.
#[test]
fn sim_a_batch_with_a_decline_and_a_refused_member_answers_each_call() -> TestResult {
    #[derive(Clone, Copy, PartialEq)]
    enum Fate {
        Runs,
        Declined,
        Refused,
    }
    for seed in 0..6_u64 {
        let mut rng = Seeded::from_seed(seed);
        let mut fates = vec![Fate::Runs, Fate::Declined, Fate::Refused, Fate::Runs];
        for _ in 0..rng.below(4)? {
            let fate = [Fate::Runs, Fate::Declined, Fate::Refused];
            let fate = *fate.get(rng.index(3)?).ok_or("a fate")?;
            fates.insert(rng.index(fates.len())?, fate);
        }
        let calls: Vec<(&str, Value)> = fates
            .iter()
            .enumerate()
            .map(|(at, &fate)| match fate {
                Fate::Refused => ("rm", json!({"path": "/"})),
                Fate::Runs | Fate::Declined => shell(&format!("printf m{at}")),
            })
            .collect();
        let approvals: Vec<Approval> = fates
            .iter()
            .filter_map(|&fate| match fate {
                Fate::Runs => Some(Approval::Run),
                Fate::Declined => Some(Approval::Decline),
                Fate::Refused => None,
            })
            .collect();
        for kind in KINDS {
            let ran = run(
                kind,
                "sim-batch-mixed",
                vec![batch(kind, &calls), done(kind, "ok")],
                Scripted::new(approvals.clone()),
            )?;
            let case = format!("seed {seed} {kind}");
            assert!(
                matches!(ran.ended.stop, Stop::EndTurn),
                "{case}: {:?}",
                ran.ended.stop
            );
            assert_eq!(ran.requests.len(), 2, "{case}: one request for the batch");
            let ran_commands: Vec<String> = fates
                .iter()
                .enumerate()
                .filter(|&(_, &fate)| fate == Fate::Runs)
                .map(|(at, _)| format!("printf m{at}"))
                .collect();
            assert_eq!(ran.observer.started, ran_commands, "{case}: in order");
            let declined = fates.iter().filter(|&&fate| fate == Fate::Declined);
            assert_eq!(member(&ran, "/session/declined")?, &json!(declined.count()));
            assert_eq!(
                member(&ran, "/session/commands")?,
                &json!(ran_commands.len())
            );

            let (results, carriers) = answered(kind, &ran, 1)?;
            let mut observed = ran.observer.observations.iter();
            let mut expected = Vec::new();
            for (at, &fate) in fates.iter().enumerate() {
                let text = match fate {
                    Fate::Runs => observed.next().ok_or("an observation")?.clone(),
                    Fate::Declined => String::from(DECLINED),
                    Fate::Refused => String::from(UNKNOWN),
                };
                expected.push((id(kind, at), text));
            }
            assert_eq!(results, expected, "{case}: each id, in order");
            assert_eq!(
                carriers,
                usize::from(kind == "anthropic-messages"),
                "{case}"
            );
            let kept: Vec<(String, String, Value)> = calls
                .iter()
                .enumerate()
                .map(|(at, call)| {
                    let arguments = if call.0 == "rm" {
                        json!({})
                    } else {
                        call.1.clone()
                    };
                    (id(kind, at), call.0.to_owned(), arguments)
                })
                .collect();
            assert_eq!(called(kind, &ran, 1)?, kept, "{case}: the calls as made");
        }
    }
    Ok(())
}

/// A cancel that lands during the first member ends the session before the next
/// one: nothing more runs and the model is not asked again.
#[test]
fn sim_a_cancel_mid_batch_runs_nothing_after_it() -> TestResult {
    for kind in KINDS {
        let calls = [
            ("read", json!({"path": "notes.txt"})),
            shell("touch after.txt"),
            shell("true"),
        ];
        let ran = run(
            kind,
            "sim-batch-cancel",
            vec![batch(kind, &calls), done(kind, "never")],
            Scripted::cancelling(vec![Approval::Run; 3], Cancel::OnStart),
        )?;
        assert_eq!(ran.ended.stop, Stop::Cancelled, "{kind}");
        assert_eq!(ran.requests.len(), 1, "{kind}");
        assert_eq!(ran.observer.started, ["read notes.txt"], "{kind}");
        assert_eq!(member(&ran, "/results")?, &json!([]), "{kind}");
        assert_eq!(member(&ran, "/session/reads")?, &json!(1), "{kind}");
        assert_eq!(member(&ran, "/session/commands")?, &json!(0), "{kind}");
    }
    Ok(())
}

/// A `done` after a declined or a refused member is not taken, so the model sees
/// that result before it ends; a `done` after members that ran ends the session
/// and the calls behind it never run.
#[test]
fn sim_a_done_in_a_batch_ends_only_after_calls_that_ran() -> TestResult {
    let end = ("done", json!({"summary": "early"}));
    for kind in KINDS {
        for held in [shell("true"), ("rm", json!({}))] {
            let ran = run(
                kind,
                "sim-batch-held",
                vec![batch(kind, &[held, end.clone()]), done(kind, "late")],
                Scripted::new(vec![Approval::Decline]),
            )?;
            assert!(matches!(ran.ended.stop, Stop::EndTurn), "{kind}");
            assert_eq!(ran.requests.len(), 2, "{kind}: the early done is not taken");
            assert_eq!(ran.observer.messages, ["late"], "{kind}");
            let (results, _) = answered(kind, &ran, 1)?;
            assert_eq!(results.get(1), Some(&(id(kind, 1), String::from(HELD))));
        }
        let ran = run(
            kind,
            "sim-batch-done",
            vec![batch(kind, &[shell("true"), end.clone(), shell("touch x")])],
            Scripted::new(vec![Approval::Run; 2]),
        )?;
        assert!(matches!(ran.ended.stop, Stop::EndTurn), "{kind}");
        assert_eq!(ran.requests.len(), 1, "{kind}");
        assert_eq!(ran.observer.started, ["true"], "{kind}");
        assert_eq!(ran.observer.messages, ["early"], "{kind}");
    }
    Ok(())
}

/// Sixteen calls run; a reply with more, or whose calls cannot each be answered,
/// runs nothing and is refused by name; three replies with no member the session
/// can read end it.
#[test]
fn sim_a_batch_that_cannot_be_answered_runs_nothing() -> TestResult {
    for kind in KINDS {
        let sixteen: Vec<(&str, Value)> = (0..16).map(|_| shell("true")).collect();
        let ran = run(
            kind,
            "sim-batch-bound",
            vec![batch(kind, &sixteen), done(kind, "ok")],
            Scripted::new(vec![Approval::Run; 16]),
        )?;
        assert_eq!(member(&ran, "/session/commands")?, &json!(16), "{kind}");

        let seventeen: Vec<(&str, Value)> = (0..17).map(|_| shell("true")).collect();
        let many = "the reply made more than 16 calls; none ran";
        let unfit = "the calls of one reply need distinct ids and tool names; none ran";
        let cases = [
            (batch(kind, &seventeen), many),
            (batch(kind, &[shell("true"), ("a b", json!({}))]), unfit),
        ];
        for (bad, fault) in cases {
            let ran = run(
                kind,
                "sim-batch-unfit",
                vec![bad, done(kind, "ok")],
                Scripted::new(vec![Approval::Run; 2]),
            )?;
            assert!(ran.observer.started.is_empty(), "{kind} {fault}");
            assert!(
                called(kind, &ran, 1)?.is_empty(),
                "{kind} {fault}: no call kept"
            );
            let last = history(kind, &ran, 1)?.last().ok_or("a last turn")?;
            let told = last.get("content").and_then(Value::as_str);
            assert_eq!(
                told,
                Some(format!("Your reply was refused: {fault}. Call a tool.").as_str()),
                "{kind}"
            );
        }

        let rm = ("rm", json!({}));
        let ran = run(
            kind,
            "sim-batch-three",
            vec![batch(kind, &[rm.clone(), rm.clone()]); 4],
            Scripted::new(Vec::new()),
        )?;
        assert_eq!(ran.requests.len(), 3, "{kind}");
        assert!(matches!(ran.ended.stop, Stop::Refusal(_)), "{kind}");
    }
    let twice = |id: &str| {
        json!({"type": "tool_use", "id": id, "name": "shell",
        "input": {"command": "true"}})
    };
    let ran = run(
        "anthropic-messages",
        "sim-batch-ids",
        vec![
            message(&json!([twice("same"), twice("same")]), "tool_use"),
            message(&json!([twice("one"), twice("")]), "tool_use"),
            done("anthropic-messages", "ok"),
        ],
        Scripted::new(vec![Approval::Run; 4]),
    )?;
    assert!(
        ran.observer.started.is_empty(),
        "no shared or empty id runs"
    );
    Ok(())
}

/// The step bound holds inside a batch: the 256th step is the last that runs.
#[test]
fn sim_the_step_bound_ends_a_batch_part_way() -> TestResult {
    let read = ("read", json!({"path": "notes.txt"}));
    let sixteen = vec![read.clone(); 16];
    let mut replies = vec![batch("openai-chat", &[read])];
    replies.extend(vec![batch("openai-chat", &sixteen); 16]);
    let ran = run(
        "openai-chat",
        "sim-batch-steps",
        replies,
        Scripted::new(vec![Approval::Run; 258]),
    )?;
    assert_eq!(ran.ended.stop, Stop::MaxTurnRequests);
    assert_eq!(ran.requests.len(), 17);
    assert_eq!(member(&ran, "/session/reads")?, &json!(256));
    Ok(())
}
