//! A session's verification gate (larry#559, part 1 of larry#271, ADR 0268): the typed
//! `finish` step ends a session only on proof the work was checked, decided in code and
//! not in the prompt.
//!
//! A `finish` names its one-line summary, the exact check command and the artifact paths
//! the task asks for. It is accepted only when the last command the session ran is that
//! exact check, the check exited 0 (not timed out, not interrupted), no edit or patch
//! landed after it, and every named artifact is a regular file in the tree. The first
//! accepted `finish` answers with a checklist; only the identical `finish` again, with no
//! command, edit or patch between, ends the session. No text the model writes lifts the
//! gate: there is no override token. A refusal says exactly which condition failed, so
//! the model retries from it. `done` still ends at once and is sealed unverified.
//!
//! Sources: the agentic-harness-engineering ablation (prompt alone -2.3 pp, an enforcing
//! tool +3.3 pp), Meta-Harness's second `task_complete` and Codelia's UNVERIFIED label
//! (larry#271). Codex, opencode and gemini-cli end a turn when the model stops calling
//! tools and check nothing (read 2026-12-12). Nothing here reads a clock or a random
//! source.

use lgwks_std::json::{Value, json};

/// Most artifact paths one `finish` names.
pub(crate) const MAX_ARTIFACTS: usize = 32;

/// A `finish` the model asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finish {
    /// The one line for the person.
    pub(crate) summary: String,
    /// The exact command whose passing run proves the work.
    pub(crate) check: String,
    /// The repo-relative paths that must be regular files when the session ends.
    pub(crate) artifacts: Vec<String>,
}

/// The last command the session ran.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ran {
    /// Its step.
    step: usize,
    /// Its exact text.
    command: String,
    /// How it ended, as the model was shown it, or `None` when it exited 0.
    failed: Option<String>,
}

/// What the gate says to one `finish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The finish is refused; the reason, which names what to do.
    Refused(String),
    /// The checks hold; the checklist the model confirms by calling the same finish again.
    Checklist(String),
    /// The same finish again: the session ends verified.
    Accepted {
        /// The check that proved the work.
        check: String,
        /// The step it ran as.
        step: usize,
    },
}

impl Verdict {
    /// The status the model is shown with the verdict's text.
    pub(crate) const fn status(&self) -> &'static str {
        match *self {
            Self::Refused(_) => "refused",
            Self::Checklist(_) => "checklist",
            Self::Accepted { .. } => "finished",
        }
    }
}

/// What the gate has seen of a session.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    /// The last command that ran.
    last_command: Option<Ran>,
    /// The step and first path of the last edit or patch that landed.
    last_change: Option<(usize, String)>,
    /// The finish whose checklist was shown, and the model reply that asked it, while
    /// nothing has voided it.
    pending: Option<(Finish, usize)>,
    /// The model replies heard so far.
    replies: usize,
}

impl Gate {
    /// A new model reply was heard. A checklist is confirmed only from a later reply
    /// than the one that asked it, so the model has read it (and the check's output)
    /// before the session ends: one reply cannot run the check and finish twice.
    pub(crate) fn replied(&mut self) {
        self.replies = self.replies.saturating_add(1);
    }

    /// A command ran as `step`; `failed` names how it ended when it did not exit 0. It
    /// voids a checklist already shown: the check must be the last command.
    pub(crate) fn command(&mut self, step: usize, command: &str, failed: Option<String>) {
        self.pending = None;
        self.last_command = Some(Ran {
            step,
            command: command.to_owned(),
            failed,
        });
    }

    /// An edit or patch landed as `step`, changing `path` first. It voids a checklist
    /// already shown and every check that ran before it.
    pub(crate) fn changed(&mut self, step: usize, path: &str) {
        self.pending = None;
        self.last_change = Some((step, path.to_owned()));
    }

    /// Judges `finish` as `step`; `present` says whether an artifact path is a regular
    /// file in the tree now.
    pub(crate) fn judge(&mut self, finish: &Finish, present: &dyn Fn(&str) -> bool) -> Verdict {
        let replies = self.replies;
        let repeated = self
            .pending
            .take()
            .is_some_and(|(shown, asked)| shown == *finish && asked < replies);
        let verdict = self.checked(finish, present);
        match (verdict, self.last_command.as_ref()) {
            // The checks are judged again on the repeat, so nothing the checklist saw can
            // have gone in between.
            (Verdict::Checklist(_), Some(ran)) if repeated => Verdict::Accepted {
                check: ran.command.clone(),
                step: ran.step,
            },
            (Verdict::Checklist(text), _) => {
                self.pending = Some((finish.clone(), replies));
                Verdict::Checklist(text)
            }
            (other, _) => other,
        }
    }

    /// The first judgement of `finish`: the refusal of the first condition that fails,
    /// else the checklist.
    fn checked(&self, finish: &Finish, present: &dyn Fn(&str) -> bool) -> Verdict {
        let refuse = |why: String| Verdict::Refused(format!("finish refused: {why}"));
        if let Some(why) = vacuous(&finish.check) {
            return refuse(format!(
                "the check {:?} {why}; name the command that proves the work: its tests, its build or the task's own check",
                finish.check
            ));
        }
        let Some(ref ran) = self.last_command else {
            return refuse(format!(
                "no command has run; run `{}` and call finish again",
                finish.check
            ));
        };
        if ran.command != finish.check {
            return refuse(format!(
                "the last command, at step {}, was {:?}, not the check {:?} byte for byte; run the check last",
                ran.step, ran.command, finish.check
            ));
        }
        if let Some(ref how) = ran.failed {
            return refuse(format!(
                "the check `{}` at step {} {how}; make it pass",
                ran.command, ran.step
            ));
        }
        if let Some((step, ref path)) = self.last_change
            && step > ran.step
        {
            return refuse(format!(
                "{path} changed at step {step}, after the check at step {}; run the check again",
                ran.step
            ));
        }
        let missing: Vec<&str> = finish
            .artifacts
            .iter()
            .map(String::as_str)
            .filter(|path| !present(path))
            .collect();
        if !missing.is_empty() {
            return refuse(format!(
                "no regular file in the folder at {}",
                missing.join(", ")
            ));
        }
        let artifacts = if finish.artifacts.is_empty() {
            String::new()
        } else {
            format!("; present: {}", finish.artifacts.join(", "))
        };
        let after = if self.last_change.is_some() {
            " after your last change"
        } else {
            ""
        };
        Verdict::Checklist(format!(
            "the check `{}` passed at step {}{after}{artifacts}. Before the \
             session ends, confirm: every file and output the task asks for is where it asks; \
             no server or process the task needs was stopped; nothing temporary you made is \
             left behind. Confirm with read, grep or glob: any command, edit or patch means \
             running the check again last. Then call finish again with the same arguments to end.",
            ran.command, ran.step
        ))
    }

    /// The sealed report's `verification`: verified, with the check and its step, when the
    /// session ended by an accepted finish, else unverified.
    pub(crate) fn report(accepted: Option<(&str, usize)>) -> Value {
        match accepted {
            Some((check, step)) => json!({"verified": true, "check": check, "step": step}),
            None => json!({"verified": false}),
        }
    }
}

/// Why `check` cannot fail whatever the work did, or `None`: a no-op, an `echo`, a
/// trailing `|| true` or `; true`, an `exit 0`, or a trailing `&` that sends the real
/// command to the background. A judgement of the text alone: it names the plain ways,
/// not every way (ADR 0268).
fn vacuous(check: &str) -> Option<&'static str> {
    let text = check.trim();
    let squeezed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if matches!(squeezed.as_str(), "true" | ":" | "exit" | "exit 0") {
        return Some("does nothing");
    }
    if squeezed == "echo" || squeezed.starts_with("echo ") || squeezed.starts_with("printf ") {
        return Some("only prints");
    }
    let tails = [
        "|| true",
        "||true",
        "|| :",
        "||:",
        "; true",
        ";true",
        "; :",
        "; exit 0",
        "|| exit 0",
    ];
    if tails.iter().any(|tail| squeezed.ends_with(tail)) {
        return Some("ends by passing whatever came before");
    }
    if text.ends_with('&') && !text.ends_with("&&") {
        return Some("sends its command to the background");
    }
    None
}

/// Seeded simulations of the gate against an independent rule (larry#559).
#[cfg(test)]
#[path = "sim_finish.rs"]
mod sim;
