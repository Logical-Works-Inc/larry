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

/// Filters whose exit is their own, not the command's they read: a check that ends in
/// one passes whatever the command before it did.
const PASS_THROUGH: [&str; 9] = [
    "tail", "head", "tee", "cat", "less", "more", "sort", "uniq", "wc",
];

/// The program a simple command runs: its first word, without a directory.
fn program(command: &str) -> &str {
    let word = command.split_whitespace().next().unwrap_or_default();
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether the simple command `command` passes whatever came before it.
fn passes_anyway(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    match *words.as_slice() {
        [] => false,
        ["exit"] | ["exit", "0"] => true,
        _ => matches!(program(command), "true" | ":" | "echo" | "printf"),
    }
}

/// The byte offsets of `text` that sit at the top level of `sh -c`: outside quotes,
/// backticks and parentheses, so an operator inside `$( … )` or `'a|b'` is not one.
fn top_level(text: &str) -> Vec<usize> {
    let mut depth: usize = 0;
    let mut quote: Option<u8> = None;
    let mut top = Vec::new();
    for (at, &byte) in text.as_bytes().iter().enumerate() {
        match (quote, byte) {
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'\'' | b'"' | b'`') => quote = Some(byte),
            (None, b'(') => depth = depth.saturating_add(1),
            (None, b')') => depth = depth.saturating_sub(1),
            (None, _) if depth == 0 => top.push(at),
            (None, _) => {}
        }
    }
    top
}

/// The last list element of `text` and the operator before it (`;`, `&&` or `||`), at
/// the top level.
fn last_element(text: &str) -> (Option<&'static str>, &str) {
    let bytes = text.as_bytes();
    for at in top_level(text).into_iter().rev() {
        let before = at
            .checked_sub(1)
            .and_then(|index| bytes.get(index))
            .copied();
        let operator = match (bytes.get(at).copied(), before) {
            (Some(b';'), _) => ";",
            (Some(b'&'), Some(b'&')) => "&&",
            (Some(b'|'), Some(b'|')) => "||",
            _ => continue,
        };
        // `at` is the operator's last byte: the element starts after it.
        return (
            Some(operator),
            text.get(at.saturating_add(1)..).unwrap_or_default(),
        );
    }
    (None, text)
}

/// The last stage of the pipeline `element`, split at each single top-level `|`.
fn last_stage(element: &str) -> Option<&str> {
    let bytes = element.as_bytes();
    let pipe = top_level(element).into_iter().rev().find(|&at| {
        bytes.get(at) == Some(&b'|')
            && at.checked_sub(1).and_then(|index| bytes.get(index)) != Some(&b'|')
            && bytes.get(at.saturating_add(1)) != Some(&b'|')
    })?;
    element.get(pipe.saturating_add(1)..)
}

/// Why `check` cannot fail whatever the work did, or `None`. Read from the text alone,
/// as `sh -c` would run it: a no-op or a bare `echo`; a last list element after `||` or
/// `;` that passes anyway (`|| true`, `; echo done`); a pipeline whose last stage is a
/// pass-through filter (`| tail`), unless `pipefail` is set; or a trailing `&` that
/// sends the command to the background. It names the plain ways, not every way (ADR 0268).
fn vacuous(check: &str) -> Option<&'static str> {
    let text = check.trim();
    let text = text
        .find(" #")
        .map_or(text, |at| text.get(..at).unwrap_or(text))
        .trim();
    if text.ends_with('&') && !text.ends_with("&&") {
        return Some("sends its command to the background");
    }
    let (operator, element) = last_element(text);
    match operator {
        Some(";" | "||") if passes_anyway(element) => {
            return Some("ends by passing whatever came before");
        }
        None if passes_anyway(element) && !element.contains(['|', '>', '<']) => {
            return Some(if matches!(program(element), "echo" | "printf") {
                "only prints"
            } else {
                "does nothing"
            });
        }
        _ => {}
    }
    let filtered = last_stage(element).is_some_and(|stage| PASS_THROUGH.contains(&program(stage)));
    if filtered && !text.contains("pipefail") {
        return Some(
            "exits as its last filter does, not as the command it reads; drop the filter or set -o pipefail",
        );
    }
    None
}

/// Seeded simulations of the gate against an independent rule (larry#559).
#[cfg(test)]
#[path = "sim_finish.rs"]
mod sim;
