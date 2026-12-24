//! What each effect of a terminal session does (larry#771): the model call, the command,
//! the read, the edit and the patch. The loop (`super`) asks the fence for each one, and
//! the work here runs only inside the gate's reach for it. Every observation is redacted
//! before it is cut or shown (larry#589).

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use lgwks_macros::Error;
use lgwks_std::json::{Value, json};

use super::super::ExecError;
use super::super::command::{CommandResult, Place, SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES};
use super::super::compact::Answer;
use super::super::edit::{Edit, EditError, FileView, apply_edit, read_file};
use super::super::outputs::Outputs;
use super::super::patch::{FileReceipt, Patch, Undo, apply_patch};
use super::super::redact::Redactor;
use super::super::run::{RunHooks, run_command};
use super::super::search::{self, Glob, Grep, Span};
use super::super::session::Observer;
use super::Bench;
use crate::model::{Completion, Request};

/// A read's, an edit's or a patch's record, and what the model is shown for it.
pub(super) type Closed = (Value, Answer);

/// What an effect's work holds, shared so each effect owns its copy while the loop keeps
/// its own.
#[derive(Clone)]
pub(super) struct Hands<'a> {
    /// What every effect works with.
    pub(super) bench: Bench<'a>,
    /// What is kept from the model.
    pub(super) redactor: Rc<Redactor>,
    /// Who hears the session's progress, borrowed only for the length of one call.
    pub(super) observer: Rc<RefCell<&'a mut dyn Observer>>,
    /// Each cut output kept whole, redacted, under its ref (larry#272).
    pub(super) outputs: Rc<RefCell<Outputs>>,
}

/// The status line the model is shown for one clipped command result.
fn status(result: &CommandResult) -> String {
    let ended = match (result.timed_out(), result.interrupted(), result.exit_code()) {
        (false, false, Some(code)) => format!("exit status {code}"),
        (false, false, None) => String::from("ended by a signal"),
        (true, false, _) => String::from("timed out; its process group was killed"),
        (_, true, _) => String::from("interrupted by the person; its process group was killed"),
    };
    let passed = result.exceeded();
    let ended = if passed.is_empty() {
        ended
    } else {
        format!("{ended}; it passed its limit: {}", passed.join(", "))
    };
    if result.truncated() {
        let shown = SHOWN_HEAD_BYTES.saturating_add(SHOWN_TAIL_BYTES);
        format!("{ended} (a stream over {shown} bytes was cut in the middle)")
    } else {
        ended
    }
}

/// The streams the model is shown for one clipped command result, under its status.
fn streams(result: &CommandResult) -> String {
    format!("stdout:\n{}\nstderr:\n{}", result.stdout(), result.stderr())
}

/// One file of a patch as the model is shown it.
fn receipt_line(receipt: &FileReceipt) -> String {
    let side = |digest: &Option<String>| match *digest {
        Some(ref digest) => digest.clone(),
        None => String::from("none"),
    };
    format!(
        "{} {} -> {}",
        receipt.path,
        side(&receipt.before_digest),
        side(&receipt.after_digest)
    )
}

/// What the model is shown for a file it read: the digest of the whole file and
/// which lines are shown, then those lines numbered, from the file redacted whole
/// (larry#948). The digest and length are the file's own, so an edit can name
/// them. `Err` names the line count when the window starts past the end.
fn render_view(view: &FileView, redactor: &Redactor, span: Span) -> Result<String, ReadRefusal> {
    let head = format!("digest {} ({} bytes)", view.digest, view.text.len());
    let text = redactor.observed(&view.text);
    match search::window(&text, span) {
        Ok(window) => Ok(format!("{head}; {}\n{}", window.heading(), window.text)),
        Err(total) => Err(ReadRefusal::PastEnd {
            head,
            offset: span.offset,
            total,
        }),
    }
}

/// Why a read showed the model no lines.
#[derive(Debug, Error)]
enum ReadRefusal {
    /// The file could not be read as the session's text.
    #[error("{0}")]
    File(#[from] EditError),
    /// The window starts past the file's last line.
    #[error("{head}; offset {offset} is past the file's {total} lines")]
    PastEnd {
        /// The file's digest and length, as a shown read opens.
        head: String,
        /// The first line asked for.
        offset: i64,
        /// The file's line count.
        total: usize,
    },
}

/// A search's record with the step it ran as.
fn stepped_record(step: usize, mut record: Value) -> Value {
    if let Some(object) = record.as_object_mut() {
        object.insert(String::from("step"), json!(step));
    }
    record
}

impl Hands<'_> {
    /// Whether the person has cancelled the session.
    pub(super) fn cancelled(&self) -> bool {
        self.observer.borrow().cancelled()
    }

    /// Sends `request`; the person's cancel ends the call in flight, not only the next one
    /// (larry#522).
    pub(super) fn send(&self, request: &Request) -> Result<Completion, ExecError> {
        let interrupts = || self.observer.borrow().interrupts_call();
        // The model's text reaches the person as it lands, any key in it masked; the model
        // was never shown one (larry#589), so this is the second fence (larry#508).
        let mut heard = |said: &str| {
            self.observer
                .borrow_mut()
                .drafted(&self.redactor.masked(said));
        };
        self.bench
            .client
            .send_heard(request, Some(&interrupts), &mut heard)
            .map_err(ExecError::Call)
    }

    /// Runs `command` as step `step` and observes it: live output streams while the
    /// command runs (larry#252), and the person's cancel ends its whole group (larry#242).
    pub(super) fn run_step(
        &self,
        step: usize,
        command: String,
    ) -> Result<(Answer, CommandResult), ExecError> {
        self.observer.borrow_mut().started(step, &command);
        let argv = [String::from("sh"), String::from("-c"), command.clone()];
        let stream = self.observer.borrow_mut().stream_callback();
        let result = run_command(
            &argv,
            self.bench.place,
            &self.bench.settings.path,
            self.bench.settings.timeout,
            self.bench.ledger,
            self.bench.task_id,
            RunHooks::new(
                &|| self.cancelled(),
                stream.as_ref(),
                self.bench.limits,
                self.bench.tenant,
            ),
        );
        self.observer.borrow_mut().stream_dropped();
        let result = result?;
        // The model's view is redacted from the whole capture and cut after, so
        // a cut never leaves part of a key; the report keeps the real bytes.
        let redacted = result
            .clone()
            .rewritten(|stream| self.redactor.observed(stream));
        let whole = streams(&redacted);
        let shown = redacted.clipped()?;
        let result = result.clipped()?;
        let mut said = status(&shown);
        // A cut output is kept whole under its ref, so the model reads its middle with
        // read_output instead of running the command again (larry#272).
        if shown.truncated() {
            let bytes = whole.len();
            let reference = self.outputs.borrow_mut().keep(whole);
            said = format!(
                "{said}; the whole output, {bytes} bytes, is kept as ref {reference}: read_output shows any range"
            );
        }
        let answer = Answer::Observed {
            step,
            command,
            status: said,
            output: Some(streams(&shown)),
        };
        self.observer
            .borrow_mut()
            .finished(step, &answer.text(), result.passed());
        Ok((answer, result))
    }

    /// The directory reads and edits happen in: the folder itself, or its confined copy.
    pub(super) fn tree(&self) -> &Path {
        match self.bench.place {
            Place::Open(path) | Place::Server(path) => path,
            Place::Confined(confine) => confine.tree(),
        }
    }

    /// Reads one approved file and shows the model its digest and text, or the
    /// typed refusal. The report keeps the digest and length, never the file.
    pub(super) fn run_read(&self, step: usize, command: String, path: &str, span: Span) -> Closed {
        self.observer.borrow_mut().started(step, &command);
        let outcome = read_file(self.tree(), path)
            .map_err(ReadRefusal::from)
            .and_then(|view| {
                let shown = render_view(&view, &self.redactor, span)?;
                let mut record = json!({
                    "step": step,
                    "kind": "read",
                    "path": path,
                    "digest": view.digest.as_str(),
                    "bytes": view.text.len(),
                });
                if span != Span::WHOLE
                    && let Some(object) = record.as_object_mut()
                {
                    object.insert(String::from("offset"), json!(span.offset));
                    object.insert(String::from("limit"), json!(span.limit));
                }
                Ok((record, "read", shown))
            });
        let refused = json!({"step": step, "kind": "read", "path": path});
        self.close(step, command, outcome, refused)
    }

    /// Shows a range of an output this session kept whole, or the typed refusal. The
    /// report keeps the ref and the range asked, never the text.
    pub(super) fn run_read_output(
        &self,
        step: usize,
        reference: &str,
        offset: usize,
        length: usize,
    ) -> Closed {
        let command = format!("read_output {reference} {offset}+{length}");
        self.observer.borrow_mut().started(step, &command);
        let mut record = json!({"step": step, "kind": "read_output", "ref": reference,
                                "offset": offset, "length": length});
        let (status, output, passed) = match self.outputs.borrow().range(reference, offset, length)
        {
            Ok(shown) => ("read", shown, true),
            Err(refusal) => {
                if let Some(object) = record.as_object_mut() {
                    object.insert(String::from("refusal"), json!(refusal.to_string()));
                }
                ("refused", refusal.to_string(), false)
            }
        };
        (record, self.answered(step, command, status, output, passed))
    }

    /// Runs one approved grep over the session tree, each file redacted before it is
    /// matched, and shows the model what it found, or the typed refusal. The report
    /// keeps the counts, never a matched line (larry#948).
    pub(super) fn run_grep(&self, step: usize, command: String, grep: &Grep) -> Closed {
        self.observer.borrow_mut().started(step, &command);
        let observe = |text: &str| self.redactor.observed(text);
        let cancelled = || self.observer.borrow().interrupts_call();
        let outcome = search::grep(self.tree(), grep, &observe, &cancelled)
            .map(|found| (stepped_record(step, found.record), "searched", found.text));
        let refused = json!({"step": step, "kind": "grep", "pattern": grep.pattern.as_str()});
        self.close(step, command, outcome, refused)
    }

    /// Runs one approved glob over the session tree and shows the model the paths it
    /// matched, or the typed refusal (larry#948).
    pub(super) fn run_glob(&self, step: usize, command: String, glob: &Glob) -> Closed {
        self.observer.borrow_mut().started(step, &command);
        let cancelled = || self.observer.borrow().interrupts_call();
        let outcome = search::glob(self.tree(), glob, &cancelled).map(|found| {
            let text = self.redactor.observed(&found.text);
            (stepped_record(step, found.record), "searched", text)
        });
        let refused = json!({"step": step, "kind": "glob", "pattern": glob.pattern.as_str()});
        self.close(step, command, outcome, refused)
    }

    /// The answer a closed step shows the model; the observer hears the step end once.
    pub(super) fn answered(
        &self,
        step: usize,
        command: String,
        status: &str,
        output: String,
        passed: bool,
    ) -> Answer {
        let answer = Answer::Observed {
            step,
            command,
            status: status.to_owned(),
            output: Some(output),
        };
        self.observer
            .borrow_mut()
            .finished(step, &answer.text(), passed);
        answer
    }

    /// Applies one approved edit to the session tree and shows the model the
    /// digest it left, or the typed refusal, which wrote nothing. The report
    /// keeps both digests, never the texts.
    pub(super) fn run_edit(&self, step: usize, edit: &Edit) -> Closed {
        let path = edit.path.as_str();
        let command = format!("edit {path}");
        self.observer.borrow_mut().started(step, &command);
        let outcome = apply_edit(self.tree(), edit).map(|receipt| {
            let record = json!({
                "step": step,
                "kind": "edit",
                "path": path,
                "before_digest": receipt.before_digest.as_str(),
                "after_digest": receipt.after_digest.as_str(),
            });
            let shown = format!(
                "digest {} -> {}",
                receipt.before_digest, receipt.after_digest
            );
            (record, "edited", shown)
        });
        let refused = json!({"step": step, "kind": "edit", "path": path});
        self.close(step, command, outcome, refused)
    }

    /// Applies one approved patch to the session tree and shows the model each
    /// file's digests, or the typed refusal, which wrote nothing. The report
    /// keeps one record with a receipt per file, never the patch text.
    pub(super) fn run_patch(&self, step: usize, patch: &Patch) -> Closed {
        let command = String::from("patch");
        self.observer.borrow_mut().started(step, &command);
        let log = Undo {
            ledger: self.bench.ledger,
            task_id: self.bench.task_id,
        };
        let outcome = apply_patch(self.tree(), patch, &log).map(|receipts| {
            let files: Vec<Value> = receipts
                .iter()
                .map(|receipt| {
                    json!({
                        "path": receipt.path.as_str(),
                        "before_digest": receipt.before_digest.as_deref(),
                        "after_digest": receipt.after_digest.as_deref(),
                    })
                })
                .collect();
            let record = json!({"step": step, "kind": "patch", "files": files});
            let shown: Vec<String> = receipts.iter().map(receipt_line).collect();
            (record, "patched", shown.join("\n"))
        });
        let refused = json!({"step": step, "kind": "patch"});
        self.close(step, command, outcome, refused)
    }

    /// Ends a read's, an edit's or a patch's step: its record is `refused` with
    /// the reason when it was refused, and the observer hears the step end once.
    fn close(
        &self,
        step: usize,
        command: String,
        outcome: Result<(Value, &str, String), impl std::fmt::Display>,
        mut refused: Value,
    ) -> Closed {
        let passed = outcome.is_ok();
        let (record, status, output) = match outcome {
            Ok(done) => done,
            Err(cause) => {
                let refusal = cause.to_string();
                if let Some(record) = refused.as_object_mut() {
                    record.insert(String::from("refusal"), json!(refusal.as_str()));
                }
                // A refusal can name a path of this host; the report keeps it.
                (refused, "refused", self.redactor.observed(&refusal))
            }
        };
        let closed = self.answered(step, command, status, output, passed);
        (record, closed)
    }
}
