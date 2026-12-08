//! `larry run <instruction>`: the headless session, built only on `lgwks_larry::embed`
//! (larry#882, ADR 0241). One JSON line per event on stdout; each approval and the hand-off
//! read as one line on stdin, where `y` or `yes` runs and anything else, or end of input,
//! declines. The sealed report is the last line; exit 0 only on `end_turn`.

use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;

use lgwks_larry::embed::{self, Event, Host};
use lgwks_larry::executor::{ExecError, Settings, process_env};
use lgwks_std::json::{Value, json};

use super::{Refusal, failed};

/// Most bytes of one answer line read from stdin; past it the answer declines.
const MAX_ANSWER_BYTES: u64 = 64;

/// The host a shell drives: stdout hears, stdin answers.
struct Shell<In: BufRead, Out: Write> {
    /// Where answers come from.
    answers: In,
    /// Where each line goes.
    out: Out,
    /// The first write that failed; once set, every ask declines.
    broken: Option<io::Error>,
}

impl<In: BufRead, Out: Write> Shell<In, Out> {
    /// Writes `line` as one JSON line; a failure is kept and every later ask declines.
    fn say(&mut self, line: &Value) {
        if self.broken.is_some() {
            return;
        }
        if let Err(cause) = writeln!(self.out, "{line}").and_then(|()| self.out.flush()) {
            self.broken = Some(cause);
        }
    }

    /// Says `line`, then reads one answer: `y` or `yes` is a yes.
    fn ask(&mut self, line: &Value) -> bool {
        self.say(line);
        if self.broken.is_some() {
            return false;
        }
        let mut answer = String::new();
        let read = Read::take(self.answers.by_ref(), MAX_ANSWER_BYTES).read_line(&mut answer);
        match read {
            Ok(_) => matches!(answer.trim(), "y" | "yes"),
            Err(cause) => {
                self.broken = Some(cause);
                false
            }
        }
    }
}

impl<In: BufRead, Out: Write> Host for Shell<In, Out> {
    fn approve(&mut self, step: usize, command: &str) -> bool {
        self.ask(&json!({"event": "approve", "step": step, "command": command}))
    }

    fn event(&mut self, event: Event<'_>) {
        let line = match event {
            Event::Started { step, command } => {
                json!({"event": "started", "step": step, "command": command})
            }
            Event::Finished {
                step,
                observation,
                passed,
            } => json!({"event": "finished", "step": step, "observation": observation,
                        "passed": passed}),
            Event::Drafted(text) => json!({"event": "drafted", "text": text}),
            Event::Message(text) => json!({"event": "message", "text": text}),
            Event::Handed { line, applied } => {
                json!({"event": "handed", "line": line, "applied": applied})
            }
            _ => json!({"event": "other"}),
        };
        self.say(&line);
    }

    fn apply(&mut self, diff: &str, summary: &[String]) -> bool {
        self.ask(&json!({"event": "apply", "summary": summary, "diff": diff}))
    }
}

/// `larry run <instruction>` in the current directory; any other shape is refused.
pub(super) fn run_run(rest: &[OsString]) -> Result<ExitCode, Refusal> {
    let [ref instruction] = *rest else {
        return Err(Refusal::Unknown);
    };
    let instruction = instruction.to_str().ok_or(Refusal::Unknown)?;
    headless(instruction).map_err(failed("run"))
}

/// Runs the session with this process's stdin and stdout as its host.
fn headless(instruction: &str) -> Result<ExitCode, ExecError> {
    let settings = Settings::from_env(process_env()?)?;
    let cwd = std::env::current_dir().map_err(ExecError::Input)?;
    let mut shell = Shell {
        answers: io::stdin().lock(),
        out: io::stdout().lock(),
        broken: None,
    };
    let outcome = embed::run(instruction, &cwd, &settings, &mut shell)?;
    shell.say(&json!({"stop": outcome.stop, "refusal": outcome.refusal,
                      "report": outcome.report.json()}));
    if let Some(cause) = shell.broken {
        return Err(ExecError::Output(cause));
    }
    Ok(if outcome.stop == "end_turn" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
#[path = "sim_run_cli.rs"]
mod sim;
