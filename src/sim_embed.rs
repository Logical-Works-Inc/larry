//! The embedding adapter (larry#882, ADR 0241), driven by seeds: every call the session makes
//! on its observer reaches the host in order, an approval is the host's answer, the hand-off
//! offers the diff the session showed, and a cancel is the host's. The oracle is the call
//! list the seed draws. Source: the Agent Client Protocol's session updates, which the same
//! observer calls feed (ADR 0035).

#![cfg(test)]

use std::collections::VecDeque;

use lgwks_std::seeded::Seeded;

use super::{Adapter, Event, Host};
use crate::executor::{Approval, Handoff, Observer};

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A host that writes down every call and answers from a script.
#[derive(Default)]
struct Recorder {
    /// Each call, as one line.
    heard: Vec<String>,
    /// What each approval answers, in order; an approval past the script declines.
    answers: VecDeque<bool>,
    /// Whether the hand-off applies.
    apply: bool,
    /// Whether the person cancelled.
    stopped: bool,
}

impl Host for Recorder {
    fn approve(&mut self, step: usize, command: &str) -> bool {
        self.heard.push(format!("approve {step} {command}"));
        matches!(self.answers.pop_front(), Some(true))
    }

    fn event(&mut self, event: Event<'_>) {
        self.heard.push(match event {
            Event::Started { step, command } => format!("started {step} {command}"),
            Event::Finished {
                step,
                observation,
                passed,
            } => format!("finished {step} {observation} {passed}"),
            Event::Drafted(text) => format!("drafted {text}"),
            Event::Message(text) => format!("message {text}"),
            Event::Handed { line, applied } => format!("handed {line} {applied}"),
        });
    }

    fn apply(&mut self, diff: &str, summary: &[String]) -> bool {
        self.heard
            .push(format!("apply {diff} {}", summary.join(",")));
        self.apply
    }

    fn cancelled(&self) -> bool {
        self.stopped
    }
}

/// For every seed, a drawn run of observer calls reaches the host as the same calls in the
/// same order, each approval and the hand-off answered by the host.
#[test]
fn sim_the_adapter_hands_the_host_every_call_in_order() -> TestResult {
    for seed in 0..64_u64 {
        let mut rng = Seeded::from_seed(seed);
        let steps = usize::try_from(rng.below(12)?)?.saturating_add(1);
        let answers: Vec<bool> = (0..steps)
            .map(|_| rng.below(2).map(|bit| bit == 1))
            .collect::<Result<_, _>>()?;
        let apply = rng.below(2)? == 1;
        let mut host = Recorder {
            answers: answers.iter().copied().collect(),
            apply,
            ..Recorder::default()
        };
        let mut want = Vec::new();
        {
            let mut adapter = Adapter::new(&mut host);
            for (step, answer) in answers.iter().enumerate() {
                let command = format!("echo {seed}-{step}");
                let approval = adapter.approve(step, &command);
                want.push(format!("approve {step} {command}"));
                if *answer {
                    assert_eq!(approval, Approval::Run, "seed {seed} step {step}");
                    adapter.drafted("next");
                    adapter.started(step, &command);
                    adapter.finished(step, "exit status 0", true);
                    want.push(String::from("drafted next"));
                    want.push(format!("started {step} {command}"));
                    want.push(format!("finished {step} exit status 0 true"));
                } else {
                    assert_eq!(approval, Approval::Decline, "seed {seed} step {step}");
                }
            }
            adapter.message("done");
            adapter.diff("+a");
            let handed = adapter.review(&[String::from("a.txt")]);
            adapter.handed("applied", apply);
            want.push(String::from("message done"));
            want.push(String::from("apply +a a.txt"));
            want.push(format!("handed applied {apply}"));
            let expected = if apply {
                Handoff::Apply
            } else {
                Handoff::Discard
            };
            assert_eq!(handed, expected, "seed {seed}");
            assert!(!adapter.cancelled(), "seed {seed}");
        }
        assert_eq!(host.heard, want, "seed {seed}");
    }
    Ok(())
}

/// A host that answers only approvals keeps every default: the change is discarded, the
/// session is never cancelled, and an event reaches nothing.
#[test]
fn a_host_that_answers_only_approvals_discards_the_change() {
    /// A host with nothing but `approve`.
    struct Bare;
    impl Host for Bare {
        fn approve(&mut self, _step: usize, _command: &str) -> bool {
            true
        }
    }
    let mut host = Bare;
    let mut adapter = Adapter::new(&mut host);
    adapter.message("hi");
    adapter.diff("+a");
    assert_eq!(adapter.approve(0, "ls"), Approval::Run, "its own answer");
    assert_eq!(
        adapter.review(&[String::from("a.txt")]),
        Handoff::Discard,
        "the folder changes only on a yes"
    );
    assert!(!adapter.cancelled(), "never cancelled by default");
}

/// A host that says the person cancelled stops the session's model call and its next step.
#[test]
fn a_cancel_is_the_hosts() {
    let mut host = Recorder {
        stopped: true,
        ..Recorder::default()
    };
    let adapter = Adapter::new(&mut host);
    assert!(adapter.cancelled() && adapter.interrupts_call());
}
