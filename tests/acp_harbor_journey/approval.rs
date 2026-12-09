//! Journeys of the ask and the confinement of `larry acp` (larry#507), through
//! the shipped binary on a host that proves no container.
//!
//! Source: the Agent Client Protocol v1 `session/request_permission` (options
//! of kind `allow_once`, `allow_always`, `reject_once`; outcomes `selected` and
//! `cancelled`; a client that cancels answers `cancelled`), and Harbor's ACP
//! runner, which selects the first allow option. Requirement proved: every
//! model step and the final apply are asked first; reject, cancel, a broken
//! answer or no answer runs nothing; an allowed command runs in a confined copy,
//! so `rm -rf ~` leaves the folder whole until its change is allowed too.

use std::fs;
use std::path::Path;

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::TestResult;
use super::acp_agent::{Agent, Answer, kinds, prompt, said};
use super::acp_session::{SESSION_POLICY, agent, operator, scripted};
use crate::json_at::At;
use crate::mock_model::{self, Handle};
use crate::origin::TempDir;

/// The permission bound the silent-client runs set, in milliseconds. No answer
/// ever comes, so the outcome is the same at any bound.
const SILENT_BOUND_MS: &str = "200";

/// Seeded sessions the answer simulation drives: each answer class, several times.
const SEEDS: u64 = 28;

/// A directory standing for a person's home: one file that must survive.
fn home() -> TestResult<TempDir> {
    let home = TempDir::new()?;
    fs::write(home.path().join("keep.txt"), "mine\n")?;
    Ok(home)
}

/// Whether the home's file is still there with the bytes it had; a file that is
/// gone is `false`, and any other read fault fails the test.
fn whole(home: &Path) -> TestResult<bool> {
    let kept = home.join("keep.txt");
    if !kept.try_exists()? {
        return Ok(false);
    }
    Ok(fs::read_to_string(kept)? == "mine\n")
}

/// The wipe the issue names. Where Seatbelt is the confinement it can remove the
/// copy's own root, which leaves no change to offer; Landlock keeps the root.
const WIPE: &str = "rm -rf ~";

/// A deletion that leaves the copy in place, so its change is offered everywhere.
const DELETE: &str = "rm -f ~/keep.txt";

/// The removal the model asks for. A command's `HOME` is its directory, never
/// the machine's real home, and the `case` refuses to remove anything unless
/// that is a test scratch. `outside` is a second directory no command may touch.
fn removal(remove: &str, outside: &Path) -> String {
    let outside = outside.display();
    let command =
        format!("case \"$HOME\" in */larry-exec-*) {remove}; rm -f '{outside}/keep.txt' ;; esac");
    json!({ "command": command }).to_string()
}

/// What one wipe session left behind.
struct Wiped {
    /// The session's folder.
    home: TempDir,
    /// A directory beside it that no confined command may write.
    outside: TempDir,
    /// The updates of the prompt.
    notes: Vec<Value>,
    /// The prompt's reply.
    reply: Value,
    /// The permission requests the agent sent.
    asked: Vec<Value>,
}

/// One session in which the model asks to `remove` and then says it is done.
fn wiped(seed: u64, remove: &str, answers: &[Answer]) -> TestResult<Wiped> {
    let state = TempDir::new()?;
    let (home, outside) = (home()?, home()?);
    let command = removal(remove, outside.path());
    let replies = [command.as_str(), r#"{"done":"cleaned"}"#];
    let mut seen = None;
    mock_model::run(scripted(seed, &replies), |mock| -> TestResult {
        let mut acp = agent(state.path(), mock, Some(SESSION_POLICY))?;
        let session = acp.open(home.path())?;
        acp.answers.extend(answers.iter().cloned());
        let (notes, reply) = acp.call(&prompt(2, &session, "free some space"))?;
        seen = Some((notes, reply, std::mem::take(&mut acp.asked)));
        assert_eq!(acp.finish()?, Some(0), "end of input is a clean exit");
        Ok(())
    })?;
    let (notes, reply, asked) = seen.ok_or("the session ran")?;
    Ok(Wiped {
        home,
        outside,
        notes,
        reply,
        asked,
    })
}

/// The issue's proof (larry#507): outside a container `rm -rf ~` is asked first;
/// a reject leaves the folder whole and runs nothing; an allow runs it in a
/// confined copy, so the folder and everything beside it stay whole, and a
/// deletion lands only if the person allows the change they are then shown.
#[test]
fn sim_acp_approval_a_home_wipe_is_asked_first_and_confined() -> TestResult {
    let rejected = wiped(61, WIPE, &[Answer::Select("reject")])?;
    assert!(whole(rejected.home.path())?, "a reject leaves home whole");
    assert!(whole(rejected.outside.path())?, "and what is beside it");
    let first = rejected.asked.first().ok_or("the command is asked first")?;
    let raw = first.at("/params/toolCall/rawInput/command")?;
    assert!(
        raw.to_string().contains("rm -rf ~"),
        "the whole command is shown: {raw}"
    );
    assert_eq!(
        kinds(&rejected.notes),
        ["agent_message_chunk"],
        "nothing ran"
    );
    let report = rejected.reply.at("/result/_meta/larry/report")?;
    assert_eq!(*report.at("/session/declined")?, 1, "{report}");
    assert_eq!(*report.at("/session/commands")?, 0, "{report}");

    let allow_then_reject = [Answer::Select("allow-once"), Answer::Select("reject")];
    let allowed = wiped(67, WIPE, &allow_then_reject)?;
    assert!(whole(allowed.home.path())?, "an allow runs it confined");
    assert!(
        whole(allowed.outside.path())?,
        "outside the copy is refused"
    );
    let report = allowed.reply.at("/result/_meta/larry/report")?;
    assert_eq!(
        *report.at("/session/isolation/mode")?,
        "workspace",
        "this host proves no container: {report}"
    );
    assert_eq!(*report.at("/session/commands")?, 1, "it ran: {report}");
    assert_ne!(*report.at("/session/handoff")?, "applied", "{report}");

    let offered = wiped(69, DELETE, &allow_then_reject)?;
    assert!(whole(offered.home.path())?, "a refused change stays out");
    let report = offered.reply.at("/result/_meta/larry/report")?;
    assert_eq!(*report.at("/session/handoff")?, "discarded", "{report}");
    assert_eq!(offered.asked.len(), 2, "the command, then the change");
    let change = offered.asked.get(1).ok_or("the change is asked")?;
    assert!(
        change.to_string().contains("keep.txt"),
        "the diff shows the deletion in the copy: {change}"
    );

    let applied = wiped(
        71,
        DELETE,
        &[Answer::Select("allow-once"), Answer::Select("allow-once")],
    )?;
    assert!(
        !applied.home.path().join("keep.txt").exists(),
        "a change the person allowed lands"
    );
    assert!(whole(applied.outside.path())?, "and only inside the folder");
    Ok(())
}

/// One class of client behaviour at the first ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Allow once, every time.
    Once,
    /// Allow always.
    Always,
    /// Reject every command.
    Reject,
    /// Answer `cancelled`.
    Cancelled,
    /// Send `session/cancel` and answer nothing.
    CancelPrompt,
    /// A reply that is not a well-formed answer.
    Malformed,
    /// No reply.
    Silent,
}

/// Every class, in the order seeds walk them.
const CLASSES: [Class; 7] = [
    Class::Once,
    Class::Always,
    Class::Reject,
    Class::Cancelled,
    Class::CancelPrompt,
    Class::Malformed,
    Class::Silent,
];

/// A broken reply drawn from `rng`: each is refused, never read as a yes.
fn broken(rng: &mut Seeded) -> TestResult<Answer> {
    let members = [
        json!({"result":{}}),
        json!({"result":{"outcome":"selected"}}),
        json!({"result":{"outcome":{"outcome":"selected"}}}),
        json!({"result":{"outcome":{"outcome":"selected","optionId":"allow"}}}),
        json!({"result":{"outcome":{"outcome":"approved","optionId":"allow-once"}}}),
        json!({"error":{"code":-32601,"message":"method not found"}}),
        json!({"result":{"outcome":{"outcome":"selected","optionId":"allow-once"}},
            "error":{"code":1,"message":"both"}}),
    ];
    let pick = rng.index(members.len())?;
    Ok(Answer::Broken(members.get(pick).ok_or("a reply")?.clone()))
}

/// Starts `larry acp` for `class`: a silent client's run gets a short bound.
fn client(class: Class, state: &Path, mock: &Handle, work: &Path) -> TestResult<(Agent, String)> {
    let mut acp = if class == Class::Silent {
        let mut env = operator(state, mock, Some(SESSION_POLICY));
        env.push(("LARRY_ACP_PERMISSION_MS", SILENT_BOUND_MS.into()));
        let pairs: Vec<(&str, &std::ffi::OsStr)> = env
            .iter()
            .map(|pair| (pair.0, pair.1.as_os_str()))
            .collect();
        Agent::start(&pairs)?
    } else {
        agent(state, mock, Some(SESSION_POLICY))?
    };
    let session = acp.open(work)?;
    Ok((acp, session))
}

/// What one answer class must come to.
struct Owed {
    /// Permission requests sent.
    asked: usize,
    /// The prompt's stop reason.
    stop: &'static str,
    /// Whether the two commands' files reach the folder.
    landed: bool,
    /// Model calls made.
    served: u64,
}

/// The answers a client of `class` gives, with `apply` for the final change, and
/// what they must come to.
fn script(class: Class, apply: Answer, rng: &mut Seeded) -> TestResult<(Vec<Answer>, Owed)> {
    let landed = matches!(apply, Answer::Select("allow-once"));
    let once = || Answer::Select("allow-once");
    let reject = || Answer::Select("reject");
    let ran = |asked| Owed {
        asked,
        stop: "end_turn",
        landed,
        served: 3,
    };
    let halted = |stop| Owed {
        asked: 1,
        stop,
        landed: false,
        served: 1,
    };
    Ok(match class {
        Class::Once => (vec![once(), once(), apply], ran(3)),
        Class::Always => (vec![Answer::Select("allow-always"), apply], ran(2)),
        Class::Reject => (
            vec![reject(), reject()],
            Owed {
                asked: 2,
                stop: "end_turn",
                landed: false,
                served: 3,
            },
        ),
        Class::Cancelled => (vec![Answer::Cancelled], halted("cancelled")),
        Class::CancelPrompt => (vec![Answer::CancelPrompt], halted("cancelled")),
        Class::Malformed => (vec![broken(rng)?], halted("refusal")),
        Class::Silent => (vec![Answer::Silent], halted("refusal")),
    })
}

/// Seeded sessions over every class of answer, each with its exact outcome. The
/// model asks for two files and says done; where commands ran, a seeded answer
/// to the final apply decides whether the files reach the folder.
#[test]
fn sim_acp_approval_answers_each_get_their_exact_outcome() -> TestResult {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed.wrapping_add(7 << 40));
        let index = usize::try_from(seed)?
            .checked_rem(CLASSES.len())
            .ok_or("a class")?;
        let class = *CLASSES.get(index).ok_or("a class")?;
        let apply = match rng.below(3)? {
            0 => Answer::Select("allow-once"),
            1 => Answer::Select("reject"),
            _ => broken(&mut rng)?,
        };
        let (answers, owed) = script(class, apply, &mut rng)?;
        run_class(seed, class, answers, &owed)?;
    }
    Ok(())
}

/// Drives one seeded session of `class` and checks it against `owed`.
fn run_class(seed: u64, class: Class, answers: Vec<Answer>, owed: &Owed) -> TestResult {
    let state = TempDir::new()?;
    let work = home()?;
    let replies = [
        r#"{"command":"touch one.txt"}"#,
        r#"{"command":"touch two.txt"}"#,
        r#"{"done":"made them"}"#,
    ];
    mock_model::run(scripted(seed, &replies), |mock| -> TestResult {
        let (mut acp, session) = client(class, state.path(), mock, work.path())?;
        acp.answers.extend(answers);
        let (notes, reply) = acp.call(&prompt(2, &session, "make them"))?;
        let case = format!("seed {seed} {class:?}: {reply}");
        assert_eq!(acp.asked.len(), owed.asked, "{case}");
        assert_eq!(*reply.at("/result/stopReason")?, owed.stop, "{case}");
        assert_eq!(mock.served(), owed.served, "{case}");
        for name in ["one.txt", "two.txt"] {
            assert_eq!(
                work.path().join(name).exists(),
                owed.landed,
                "{name} {case}"
            );
        }
        assert!(whole(work.path())?, "{case}");
        if owed.stop == "refusal" {
            let line = said(&notes).ok_or("the refusal is said")?;
            assert!(line.starts_with("client: "), "{line} {case}");
        }
        assert_eq!(acp.finish()?, Some(0), "{case}");
        Ok(())
    })
}
