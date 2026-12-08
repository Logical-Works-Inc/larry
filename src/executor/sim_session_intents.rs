//! Seeded simulations of a session's steps and model calls as effects (larry#771, SD-4).
//!
//! Requirement proved: each approved command, read, patch and edit, each model call and the apply
//! of the change is its own effect; a withdrawal named for one runs nothing of it or after, and
//! the report names it; and the journal a kill -9 leaves during a step restores with the
//! finished effects completed, the open one unknown and no later one. Source: OWASP ASVS
//! 4.0.3 section 4.2.1 (access control enforced at the action's boundary) and CWE-367.

use std::path::Path;

use crate::contracts::state::RunState;
use crate::runtime::projection::{FoldProjection, ProjectionBackend as _};
use crate::runtime::restore;
use lgwks_std::json::{Value, json};

use super::super::super::edit::digest_of;
use super::super::super::sim_gateway::{Reply, Scripted, StubGateway, TestResult};
use super::super::super::sim_tree::{Scratch, scratch};
use super::super::super::{Platform, Settings, gate, identity};
use super::super::{Approval, Ended, Handoff, Isolation, Observer, SessionDoor, Stop, run_session};
use super::HOST_POLICY;
use crate::json_at::At;

/// Seeds each simulation sweeps; each puts the four step kinds in another order.
const SEEDS: usize = 4;

/// The file each run starts with, and what the edit step leaves in it.
const SEEN: &str = "seen\n";
const EDITED: &str = "edited\n";

/// Settings over `state` with the model at `url` and the host fence action `fence`.
/// The start names the key file beside its own tree (larry#913).
fn fenced(state: &Path, url: &str, fence: Option<String>) -> TestResult<Settings> {
    let key = crate::executor::sim_tree::key_file(state)?
        .display()
        .to_string();
    let table = [
        (
            "LARRY_STATE_DIR",
            Some(state.to_string_lossy().into_owned()),
        ),
        ("PATH", Some(String::from("/usr/bin:/bin"))),
        ("LARRY_POLICY", Some(String::from(HOST_POLICY))),
        ("LARRY_MODEL_URL", Some(url.to_owned())),
        ("LARRY_MODEL", Some(String::from("sim-intent"))),
        ("LARRY_MODEL_KEY", Some(String::from("sim-intent-key"))),
        ("LARRY_MODEL_ATTEMPTS", Some(String::from("1"))),
        ("LARRY_FENCE_CONTROL", fence),
        ("LARRY_JOURNAL_KEY_FILE", Some(key)),
    ];
    Ok(Settings::from_env(move |name| {
        table
            .iter()
            .find(|entry| entry.0 == name)
            .and_then(|entry| entry.1.clone())
    })?)
}

/// The four step kinds a session takes in its directory.
#[derive(Clone, Copy)]
enum Kind {
    /// A shell command that leaves a marker file.
    Command,
    /// A read of the file the run starts with.
    Read,
    /// A patch that adds a file.
    Patch,
    /// An edit of the file the run starts with.
    Edit,
}

/// The kinds of the steps under `seed`, in order.
fn kinds(seed: usize) -> [Kind; 4] {
    let mut order = [Kind::Command, Kind::Read, Kind::Patch, Kind::Edit];
    let places = order.len();
    order.rotate_left(seed.min(places));
    order
}

/// The reply that asks for the step of `kind` at `place`.
fn asks(kind: Kind, place: usize) -> Reply {
    let step = match kind {
        Kind::Command => json!({"command": format!("touch made{place}")}),
        Kind::Read => json!({"read": "seen.txt"}),
        Kind::Patch => json!({"patch": {
            "text": format!("*** Begin Patch\n*** Add File: made{place}\n+hi\n*** End Patch"),
            "expect_digests": {},
        }}),
        Kind::Edit => json!({"edit": {
            "path": "seen.txt",
            "old": "seen",
            "new": "edited",
            "expect_digest": digest_of(SEEN),
        }}),
    };
    Reply::from(step.to_string().as_str())
}

/// The replies of a session of `order`, then done.
fn replies(order: [Kind; 4]) -> Vec<Reply> {
    let mut replies: Vec<Reply> = order
        .into_iter()
        .enumerate()
        .map(|(place, kind)| asks(kind, place))
        .collect();
    replies.push(Reply::from("{\"done\":\"all four\"}"));
    replies
}

/// What one host session left behind.
struct Ran {
    /// How it ended, with its report.
    ended: Ended,
    /// The folder it worked in.
    work: Scratch,
    /// How many requests the gateway answered.
    requests: usize,
}

/// A host session of `order` under the fence action `fence`, every step approved.
fn session(order: [Kind; 4], fence: Option<String>) -> TestResult<Ran> {
    session_of(replies(order), fence)
}

/// A host session of `asked` under the fence action `fence`, its four steps approved.
fn session_of(asked: Vec<Reply>, fence: Option<String>) -> TestResult<Ran> {
    let (state, work) = (scratch("session-intent")?, scratch("session-intent")?);
    std::fs::write(work.join("seen.txt"), SEEN)?;
    let gateway = StubGateway::bind()?;
    let settings = fenced(&state, gateway.url(), fence)?;
    let mut observer = Scripted::new(vec![Approval::Run; 4]);
    let (ended, requests) = gateway.serve_while(asked, || {
        Ok(run_session(
            "take four steps",
            &work,
            &settings,
            Isolation::Host,
            &mut observer,
            SessionDoor::Tenant,
        )?)
    })?;
    Ok(Ran {
        ended,
        work,
        requests: requests.len(),
    })
}

/// How many steps the report of `ran` records.
fn recorded(ran: &Ran) -> TestResult<usize> {
    let count = |pointer: &str| -> TestResult<usize> {
        Ok(ran
            .ended
            .report
            .json()
            .at(pointer)?
            .as_array()
            .ok_or("an array")?
            .len())
    };
    Ok(count("/results")?.saturating_add(count("/changes")?))
}

/// Asserts the session stopped on the withdrawal and its rejected report names it.
fn assert_withdrawn(ran: &Ran, context: &str) -> TestResult {
    let report = ran.ended.report.json();
    assert!(
        matches!(ran.ended.stop, Stop::Refusal(ref line) if line.contains("revoked by name")),
        "{context}: {:?}",
        ran.ended.stop
    );
    assert!(
        report
            .at("/denied/0")?
            .as_str()
            .is_some_and(|line| line.contains("revoked by name")),
        "{context}: {report}"
    );
    assert_eq!(
        report.get("accepted").and_then(Value::as_bool),
        Some(false),
        "{context}: {report}"
    );
    Ok(())
}

/// A withdrawal named for one step runs the steps before it and nothing of it or after: no
/// later file is made or edited, the model is asked nothing more, and the report names the
/// withdrawal.
#[test]
fn sim_a_withdrawal_at_each_session_step_stops_the_next() -> TestResult {
    for seed in 0..SEEDS {
        let order = kinds(seed);
        for at in 0..order.len() {
            let context = format!("seed {seed} step {at}");
            let ran = session(order, Some(format!("revoke-after:{at}")))?;
            for (place, kind) in order.into_iter().enumerate() {
                let ran_it = place < at;
                let context = format!("{context}: place {place}");
                match kind {
                    Kind::Command | Kind::Patch => assert_eq!(
                        ran.work.join(format!("made{place}")).exists(),
                        ran_it,
                        "{context}"
                    ),
                    Kind::Edit => assert_eq!(
                        std::fs::read_to_string(ran.work.join("seen.txt"))?,
                        if ran_it { EDITED } else { SEEN },
                        "{context}"
                    ),
                    Kind::Read => {}
                }
            }
            assert_eq!(recorded(&ran)?, at, "{context}");
            assert_eq!(ran.requests, at.saturating_add(1), "{context}");
            assert_withdrawn(&ran, &context)?;
        }
    }
    Ok(())
}

/// A reply that calls `shell` once for each of `commands`, in order.
fn shells(commands: &[String]) -> Reply {
    let calls: Vec<Value> = commands
        .iter()
        .enumerate()
        .map(|(at, command)| {
            let arguments = json!({"command": command}).to_string();
            json!({"id": format!("call_{at}"), "type": "function",
                   "function": {"name": "shell", "arguments": arguments}})
        })
        .collect();
    Reply::Document(
        json!({"choices": [{
            "message": {"role": "assistant", "content": null, "tool_calls": calls},
            "finish_reason": "tool_calls",
        }]})
        .to_string(),
    )
}

/// Each call of one reply is its own effect: a withdrawal after some of them runs those and no
/// later call of that reply, asks the model nothing more and names itself (larry#771,
/// larry#715).
#[test]
fn sim_a_withdrawal_between_the_calls_of_one_reply_runs_no_later_call() -> TestResult {
    let commands: Vec<String> = (0..SEEDS)
        .map(|place| format!("touch made{place}"))
        .collect();
    for at in 0..commands.len() {
        let asked = vec![shells(&commands), Reply::from("{\"done\":\"all four\"}")];
        let ran = session_of(asked, Some(format!("revoke-after:{at}")))?;
        for place in 0..commands.len() {
            assert_eq!(
                ran.work.join(format!("made{place}")).exists(),
                place < at,
                "call {at}: place {place}"
            );
        }
        let context = format!("call {at}");
        assert_eq!(recorded(&ran)?, at, "{context}");
        assert_eq!(ran.requests, 1, "{context}");
        assert_withdrawn(&ran, &context)?;
    }
    Ok(())
}

/// A withdrawal named for one model call sends the calls before it and not that one: the steps
/// those replies asked for ran, and nothing later did.
#[test]
fn sim_a_withdrawal_at_each_session_model_call_sends_no_further_request() -> TestResult {
    for seed in 0..SEEDS {
        let order = kinds(seed);
        for at in 0..=order.len() {
            let context = format!("seed {seed} call {at}");
            let ran = session(order, Some(format!("revoke-model:{at}")))?;
            assert_eq!(ran.requests, at, "{context}");
            assert_eq!(recorded(&ran)?, at, "{context}");
            assert_withdrawn(&ran, &context)?;
        }
    }
    Ok(())
}

/// An observer that approves every step and applies the change it is shown.
struct Applies;

impl Observer for Applies {
    fn approve(&mut self, _step: usize, _command: &str) -> Approval {
        Approval::Run
    }

    fn review(&mut self, _summary: &[String]) -> Handoff {
        Handoff::Apply
    }
}

/// The apply is its own effect: a withdrawal after the last step leaves the person's folder as
/// it was although they said yes, and the same session unfenced changes it.
#[test]
fn sim_a_withdrawal_of_the_apply_leaves_the_folder_unchanged() -> TestResult {
    for (fence, applied) in [(Some(String::from("revoke-after:1")), false), (None, true)] {
        let (state, work) = (scratch("session-apply")?, scratch("session-apply")?);
        let gateway = StubGateway::bind()?;
        let settings = fenced(&state, gateway.url(), fence)?;
        let asked = vec![asks(Kind::Command, 0), Reply::from("{\"done\":\"made\"}")];
        let (ended, _) = gateway.serve_while(asked, || {
            Ok(run_session(
                "make a file",
                &work,
                &settings,
                Isolation::Workspace(Platform::host()),
                &mut Applies,
                SessionDoor::Tenant,
            )?)
        })?;
        let report = ended.report.json();
        assert_eq!(work.join("made0").exists(), applied, "{report}");
        let handoff = if applied { "applied" } else { "failed" };
        assert_eq!(report.at("/session/handoff")?, &json!(handoff), "{report}");
        assert_eq!(
            matches!(ended.stop, Stop::Refusal(ref line) if line.contains("revoked by name")),
            !applied,
            "{:?}",
            ended.stop
        );
    }
    Ok(())
}

/// The journal a kill -9 leaves while the second command runs restores with the setup, both
/// calls before it and the first command completed, that command unknown (its intent was
/// durable before it spawned) and no later effect.
#[test]
fn sim_a_journal_cut_during_a_session_command_restores_its_finished_steps() -> TestResult {
    let (state, work) = (scratch("session-cut")?, scratch("session-cut")?);
    let gateway = StubGateway::bind()?;
    let settings = fenced(&state, gateway.url(), None)?;
    let copy = format!("cp '{}'/journals/*.journal .", state.display());
    let asked = vec![
        Reply::from("{\"command\":\"true\"}"),
        Reply::from(json!({"command": copy}).to_string().as_str()),
        Reply::from("{\"done\":\"copied\"}"),
    ];
    let mut observer = Scripted::new(vec![Approval::Run; 2]);
    let (ended, _) = gateway.serve_while(asked, || {
        Ok(run_session(
            "copy the journal",
            &work,
            &settings,
            Isolation::Host,
            &mut observer,
            SessionDoor::Tenant,
        )?)
    })?;
    let task_id = ended
        .report
        .json()
        .at("/task_id")?
        .as_str()
        .ok_or("a task id")?
        .to_owned();
    let path = work.join(format!("{task_id}.journal"));
    let clock = crate::runtime::live_clock()?;
    let runtime = gate::with_expiry(
        gate::session_settings(&settings.policy),
        gate::lease_start(&clock)?,
    )?;
    let owner = gate::owner::TaskOwner {
        repo: &work,
        tenant: crate::executor::prepared::prepare(&settings)?.tenant,
        epoch: runtime.security_epoch,
        next: std::rc::Rc::default(),
    };
    let journal = settings.host_key()?.open(&path, runtime.journal_capacity)?;
    let mut restored = restore::<FoldProjection, _>(runtime, owner, clock, journal)?;
    restored.tick()?;
    let mut states = Vec::new();
    for effect in ["", "/model/0", "/step/0", "/model/1", "/step/1", "/model/2"] {
        let id = format!("{task_id}{effect}");
        states.push(restored.projection().run_state(identity::ids_of(&id)?.0));
    }
    let done = Some(RunState::Completed);
    assert_eq!(
        states,
        [done, done, done, done, Some(RunState::OutcomeUnknown), None]
    );
    Ok(())
}
