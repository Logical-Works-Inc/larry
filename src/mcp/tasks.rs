//! Task runs off the reader (larry#506, ADR 0165).
//!
//! The reader answers everything else at once and hands each task run to one of
//! [`RUNNERS`] runners over a bounded queue. At most [`MAX_HELD`] runs are held,
//! running and waiting; one past that is refused. Each held run is keyed by its
//! request id and owns one cancellation token, so `notifications/cancelled`
//! stops it and end of input stops them all. One lock owns the writer, so every
//! line is whole and nothing follows a cancel that must stay unanswered.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::mpsc::Receiver;
use std::sync::{Mutex, MutexGuard};

use lgwks_runtime::rt::sync::CancellationToken;
use lgwks_std::json::{Value, json};

use super::{modern, wire};
use crate::executor::{Settings, Task, Watch};
use crate::faults::Faults;

/// Task runs at once.
pub(super) const RUNNERS: usize = 4;
/// Task runs waiting for a runner.
const WAITING: usize = 16;
/// The most task runs a server holds, running and waiting.
pub(super) const MAX_HELD: usize = RUNNERS.saturating_add(WAITING);

/// How a request opened, which decides its result's shape and what its cancel is owed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Era {
    /// A session opened by `initialize`: a cancelled task answers `task_cancelled`.
    Initialized,
    /// A 2026-07-28 request: nothing more is sent for it once it is cancelled.
    Stateless,
}

impl Era {
    /// A tool result body in this era's shape.
    pub(super) fn shape(self, body: Value) -> Value {
        match self {
            Self::Initialized => body,
            Self::Stateless => modern::finish(body, false),
        }
    }
}

/// One validated task request, not yet admitted.
pub(super) struct Submission<'run> {
    /// The request id.
    pub(super) id: Value,
    /// How the request opened.
    pub(super) era: Era,
    /// The task to run.
    pub(super) task: Task,
    /// The executor's settings.
    pub(super) settings: &'run Settings,
    /// The `progressToken` the request named, when it asked for progress.
    pub(super) progress: Option<Value>,
}

/// An admitted run on its way to a runner.
pub(super) struct Job<'run> {
    /// What to run.
    pub(super) submission: Box<Submission<'run>>,
    /// Set when the client cancels, or is gone.
    pub(super) cancel: CancellationToken,
}

/// Why a run is or is not held.
pub(super) enum Admission {
    /// Held; the token cancels it.
    Held(CancellationToken),
    /// A run with this request id is still held.
    Reused,
    /// [`MAX_HELD`] runs are already held.
    Full,
}

/// The writer and the first fault it met.
struct Sink<W> {
    /// Where every line goes.
    writer: W,
    /// The first write fault; once set nothing more is written.
    fault: Option<io::Error>,
}

/// The one way out of the server, and the runs it holds. The writer's lock is
/// always taken before the registry's, never after.
pub(super) struct Outbox<W> {
    /// The writer.
    sink: Mutex<Sink<W>>,
    /// Each held run's token, by the compact text of its request id.
    held: Mutex<BTreeMap<String, CancellationToken>>,
    /// Where a reply that cannot be encoded is reported (larry#515).
    faults: Faults,
}

/// The guard of `mutex`. A holder cannot leave these values torn (every update
/// is one insert, remove or write), so a poisoned lock is still read.
pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl<W: Write> Outbox<W> {
    /// An outbox over `writer` holding nothing, on the server's channel of
    /// secondary faults.
    pub(super) fn new(writer: W, faults: Faults) -> Self {
        Self {
            sink: Mutex::new(Sink {
                writer,
                fault: None,
            }),
            held: Mutex::new(BTreeMap::new()),
            faults,
        }
    }

    /// Writes one line under `sink`'s lock. A fault is kept and cancels every
    /// held run: nobody can read what they would answer.
    fn write(&self, sink: &mut Sink<W>, value: &Value) {
        if sink.fault.is_some() {
            return;
        }
        let written = sink
            .writer
            .write_all(&wire::encode(value, &self.faults))
            .and_then(|()| sink.writer.flush());
        if let Err(fault) = written {
            sink.fault = Some(fault);
            self.cancel_all();
        }
    }

    /// Writes a reply the reader answered itself.
    pub(super) fn send(&self, value: &Value) {
        self.write(&mut locked(&self.sink), value);
    }

    /// Holds one more run under `id`, unless `id` is held or the bound is reached.
    pub(super) fn admit(&self, id: &Value) -> Admission {
        let mut held = locked(&self.held);
        let key = id.to_string();
        if held.contains_key(&key) {
            return Admission::Reused;
        }
        if held.len() >= MAX_HELD {
            return Admission::Full;
        }
        let token = CancellationToken::new();
        held.insert(key, token.clone());
        Admission::Held(token)
    }

    /// Cancels the run held under `id`; an unknown or finished id is ignored.
    pub(super) fn cancel(&self, id: &Value) {
        if let Some(token) = locked(&self.held).get(&id.to_string()) {
            token.cancel();
        }
    }

    /// Cancels every held run.
    pub(super) fn cancel_all(&self) {
        for token in locked(&self.held).values() {
            token.cancel();
        }
    }

    /// Writes a progress notification, unless its run is cancelled.
    pub(super) fn progress(&self, cancel: &CancellationToken, note: &Value) {
        let mut sink = locked(&self.sink);
        if !cancel.is_cancelled() {
            self.write(&mut sink, note);
        }
    }

    /// Ends the run held under `id` and writes its reply. The run leaves the
    /// registry under the writer's lock, so a cancel handled after this one
    /// finds nothing and its next reply follows this line.
    pub(super) fn finish(&self, id: &Value, era: Era, cancel: &CancellationToken, reply: &Value) {
        let mut sink = locked(&self.sink);
        locked(&self.held).remove(&id.to_string());
        // MCP 2026-07-28, Cancellation: nothing more is sent for a cancelled request.
        if era == Era::Stateless && cancel.is_cancelled() {
            return;
        }
        self.write(&mut sink, reply);
    }

    /// Whether a write has failed.
    pub(super) fn broken(&self) -> bool {
        locked(&self.sink).fault.is_some()
    }

    /// The first write fault, once every runner has ended.
    pub(super) fn close(self) -> io::Result<()> {
        let sink = match self.sink.into_inner() {
            Ok(sink) => sink,
            Err(poisoned) => poisoned.into_inner(),
        };
        match sink.fault {
            Some(fault) => Err(fault),
            None => Ok(()),
        }
    }
}

/// What a runner does with one task: `tools::run` in `larry mcp`.
pub(super) trait TaskRun: Fn(&Task, &Settings, Watch<'_>) -> Value + Sync {}

impl<F: Fn(&Task, &Settings, Watch<'_>) -> Value + Sync> TaskRun for F {}

/// What the runners share: the queue they take from and what runs each task.
pub(super) struct Waiting<'run, 'with, F> {
    /// Admitted runs, oldest first.
    queue: Mutex<Receiver<Job<'run>>>,
    /// What runs one.
    task_run: &'with F,
}

impl<'run, 'with, F: TaskRun> Waiting<'run, 'with, F> {
    /// The runners' side of `queue`, each run done by `task_run`.
    pub(super) fn new(queue: Receiver<Job<'run>>, task_run: &'with F) -> Self {
        Self {
            queue: Mutex::new(queue),
            task_run,
        }
    }
}

/// One runner: takes admitted runs until the reader drops its end of the queue.
pub(super) fn work<W: Write, F: TaskRun>(waiting: &Waiting<'_, '_, F>, outbox: &Outbox<W>) {
    loop {
        let next = locked(&waiting.queue).recv();
        let Ok(job) = next else {
            return;
        };
        run(job, outbox, waiting.task_run);
    }
}

/// Runs one task and answers it. A run cancelled while it waited never starts:
/// the executor reads the cancel before its first step.
fn run<W: Write, F: TaskRun>(job: Job<'_>, outbox: &Outbox<W>, task_run: &F) {
    let Job { submission, cancel } = job;
    let cancelled = || cancel.is_cancelled();
    let ran = |finished: usize, total: usize| {
        if let Some(ref token) = submission.progress {
            let message = format!("command {finished} of {total} finished");
            let note = wire::notification(
                "notifications/progress",
                json!({ "progressToken": token, "progress": finished, "total": total, "message": message }),
            );
            outbox.progress(&cancel, &note);
        }
    };
    let watch = Watch {
        cancelled: &cancelled,
        ran: &ran,
    };
    let body = task_run(&submission.task, submission.settings, watch);
    let reply = wire::result(&submission.id, submission.era.shape(body));
    outbox.finish(&submission.id, submission.era, &cancel, &reply);
}

/// Seeded simulations of the registry and the writer (larry#506).
#[cfg(test)]
#[path = "sim_tasks.rs"]
mod sim;
