//! What `larry serve` says it did (larry#727): one JSON line on standard
//! output and one count for each refused bearer and each request a Larry route
//! answers, a count for each reload, and the counts a tenant reads about itself.
//!
//! The operator of `larry serve` owns these:
//!
//! | Metric | Unit | Alert |
//! |---|---|---|
//! | `auth_refused_total` | refused bearers of a keyed tenant, by reason | over 10 a minute |
//! | `served_total` | requests a Larry route answered, by tenant and route | none |
//! | `reload_total` | SIGHUP reloads, by result | any `failed` |
//! | `events_dropped_total` | event lines not written | over 0 |
//!
//! The authenticator and the handlers do no I/O: each takes one short lock, counts
//! and queues its line, and one named thread writes the lines. A log reader that
//! stops reading fills the queue; further event lines are dropped and counted, and
//! the last [`RELOAD_ROOM`] places stay for reload lines. A stop waits
//! [`DRAIN_GRACE`] for the queue and then leaves the writer to the process exit.
//!
//! A submit's line carries the status the door answered with (larry#835). What the edge
//! answers itself, such as 404, 405, 413 and 431, has no line here (larry#504).

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use lgwks_std::json::json;

use super::receipts::{LIST_PATH as RECEIPTS_PATH, READ_PATH as RECEIPT_PATH};
use super::submit::PATH as TASKS_PATH;
use super::{HEALTH_PATH, MAX_TENANT_KEYS, METRICS_PATH, ServeError, WHOAMI_PATH, is_tenant};

/// Event lines that may wait for the writer.
const EVENT_ROOM: usize = 4_096;

/// Places a reload line still has when event lines have taken theirs.
const RELOAD_ROOM: usize = 64;

/// How long a stop waits for the lines still queued.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// A route Larry answers.
#[derive(Debug, Clone, Copy)]
pub(super) enum Route {
    /// The tenant's health probe.
    Health,
    /// Who the key names.
    Whoami,
    /// The tenant's own counts.
    Metrics,
    /// A submitted task.
    Tasks,
    /// A list of the tenant's receipts.
    Receipts,
    /// A read of one of them.
    Receipt,
}

impl Route {
    /// The route's path below the tenant prefix.
    const fn path(self) -> &'static str {
        match self {
            Self::Health => HEALTH_PATH,
            Self::Whoami => WHOAMI_PATH,
            Self::Metrics => METRICS_PATH,
            Self::Tasks => TASKS_PATH,
            Self::Receipts => RECEIPTS_PATH,
            Self::Receipt => RECEIPT_PATH,
        }
    }
}

/// Why a request's bearer was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// A keyed tenant, and the request carried no bearer token.
    MissingBearer,
    /// A keyed tenant, and the token is not its key.
    WrongKey,
    /// The tenant holds no key, so no token admits it.
    NoKeyHeld,
}

impl Refusal {
    /// The reason for a tenant that is `keyed` or not, on a request that carried a
    /// `bearer` token or not.
    pub(super) const fn of(keyed: bool, bearer: bool) -> Self {
        match (keyed, bearer) {
            (false, _) => Self::NoKeyHeld,
            (true, false) => Self::MissingBearer,
            (true, true) => Self::WrongKey,
        }
    }

    /// The reason as an event line names it.
    const fn name(self) -> &'static str {
        match self {
            Self::MissingBearer => "missing_bearer",
            Self::WrongKey => "wrong_key",
            Self::NoKeyHeld => "no_key_held",
        }
    }
}

/// One keyed tenant's counts since the host started.
#[derive(Debug, Clone, Copy, Default)]
struct Tenant {
    /// Requests refused for carrying no bearer token.
    missing_bearer: u64,
    /// Requests refused for a token that is not the tenant's key.
    wrong_key: u64,
    /// Health probes answered.
    health: u64,
    /// Whoami requests answered.
    whoami: u64,
    /// Metrics requests answered.
    metrics: u64,
    /// Submits answered, whatever the status.
    tasks: u64,
    /// Receipt lists answered, whatever the status.
    receipts: u64,
    /// Receipt reads answered, whatever the status.
    receipt: u64,
}

/// One line for the writer.
#[derive(Debug)]
struct Line {
    /// The line without its newline.
    text: String,
    /// Whether it acknowledges a reload, whose loss the operator is told of.
    reload: bool,
}

/// The counts and the queue, behind one lock.
#[derive(Debug)]
struct State {
    /// The queue to the writer; `None` once the host stops.
    lines: Option<SyncSender<Line>>,
    /// Lines queued and not yet taken by the writer.
    waiting: usize,
    /// Lines not written since the host started.
    dropped: u64,
    /// Reloads that read the store.
    reloads_ok: u64,
    /// Reloads that closed the host to every key.
    reloads_failed: u64,
    /// Each counted tenant's counts.
    tenants: BTreeMap<Box<str>, Tenant>,
}

impl State {
    /// Queues `line` while fewer than `room` lines wait, else counts it dropped.
    fn push(&mut self, line: Line, room: usize) {
        let queued = self.waiting < room
            && match self.lines {
                Some(ref lines) => lines.try_send(line).is_ok(),
                None => false,
            };
        if queued {
            self.waiting = self.waiting.saturating_add(1);
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
}

/// What the running host counted and has still to write.
#[derive(Debug)]
pub(super) struct Observed {
    /// The counts and the queue.
    state: Mutex<State>,
    /// Event lines that may wait.
    event_room: usize,
    /// Tenants that may be counted.
    tenant_room: u32,
}

impl Observed {
    /// Counts for at most `tenant_room` tenants and a queue of `event_room` event
    /// lines, with the queue's reading end.
    fn new(event_room: usize, tenant_room: u32) -> (Arc<Self>, Receiver<Line>) {
        let (lines, queued) = mpsc::sync_channel(event_room.saturating_add(RELOAD_ROOM));
        let observed = Self {
            state: Mutex::new(State {
                lines: Some(lines),
                waiting: 0,
                dropped: 0,
                reloads_ok: 0,
                reloads_failed: 0,
                tenants: BTreeMap::new(),
            }),
            event_room,
            tenant_room,
        };
        (Arc::new(observed), queued)
    }

    /// The counts and the queue. Every holder only adds to a count or the queue, so
    /// a state left by a panicked holder is still whole.
    fn lock(&self) -> MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Adds one to `tenant`'s count that `slot` picks. A new tenant past the room
    /// is not counted; its line is still queued.
    fn count(&self, state: &mut State, tenant: &str, slot: fn(&mut Tenant) -> &mut u64) {
        let room = match u32::try_from(state.tenants.len()) {
            Ok(held) => held < self.tenant_room,
            Err(std::num::TryFromIntError { .. }) => false,
        };
        if room || state.tenants.contains_key(tenant) {
            let count = slot(state.tenants.entry(Box::from(tenant)).or_default());
            *count = count.saturating_add(1);
        }
    }

    /// One refused bearer of `tenant`: counted for a keyed tenant, and one line. A
    /// name that holds no key is a stranger's choice, so it is counted for no one.
    pub(super) fn refused(&self, tenant: &str, why: Refusal) {
        let text =
            json!({ "event": "auth_refused", "tenant": tenant, "reason": why.name() }).to_string();
        let mut state = self.lock();
        match why {
            Refusal::MissingBearer => {
                self.count(&mut state, tenant, |own| &mut own.missing_bearer);
            }
            Refusal::WrongKey => self.count(&mut state, tenant, |own| &mut own.wrong_key),
            Refusal::NoKeyHeld => {}
        }
        state.push(
            Line {
                text,
                reload: false,
            },
            self.event_room,
        );
    }

    /// One request `route` answered for `tenant` with `status`: counted, and one line.
    /// The app's own check calls every handler with a name no tenant can hold; that is
    /// not a request.
    pub(super) fn served(&self, tenant: &str, route: Route, status: u16) {
        if !is_tenant(tenant) {
            return;
        }
        let text = json!({
            "event": "served",
            "tenant": tenant,
            "route": route.path(),
            "status": status,
        })
        .to_string();
        let slot: fn(&mut Tenant) -> &mut u64 = match route {
            Route::Health => |own| &mut own.health,
            Route::Whoami => |own| &mut own.whoami,
            Route::Metrics => |own| &mut own.metrics,
            Route::Tasks => |own| &mut own.tasks,
            Route::Receipts => |own| &mut own.receipts,
            Route::Receipt => |own| &mut own.receipt,
        };
        let mut state = self.lock();
        self.count(&mut state, tenant, slot);
        state.push(
            Line {
                text,
                reload: false,
            },
            self.event_room,
        );
    }

    /// One line of the TLS front: a refused accept, or at the stop how its
    /// connections ended. It has the reload's room, so event lines never crowd it
    /// out, and one that cannot be written is counted.
    pub(super) fn front(&self, line: &lgwks_std::json::Value) {
        let room = self.event_room.saturating_add(RELOAD_ROOM);
        self.lock().push(
            Line {
                text: line.to_string(),
                reload: false,
            },
            room,
        );
    }

    /// One reload: counted by its result, and the line that says how many tenants
    /// hold a key now, or why none do.
    pub(super) fn reloaded(&self, outcome: &Result<usize, ServeError>) {
        let mut state = self.lock();
        let line = match *outcome {
            Ok(count) => {
                state.reloads_ok = state.reloads_ok.saturating_add(1);
                json!({ "reloaded": true, "keyed_tenants": count })
            }
            Err(ref cause) => {
                state.reloads_failed = state.reloads_failed.saturating_add(1);
                json!({ "reloaded": false, "keyed_tenants": 0, "refused": cause.to_string() })
            }
        };
        let room = self.event_room.saturating_add(RELOAD_ROOM);
        state.push(
            Line {
                text: line.to_string(),
                reload: true,
            },
            room,
        );
    }

    /// The metrics body `tenant` reads: its own counts, and the host's reloads and
    /// dropped lines.
    pub(super) fn metrics(&self, tenant: &str) -> Vec<u8> {
        let state = self.lock();
        let own = match state.tenants.get(tenant) {
            Some(counted) => *counted,
            None => Tenant::default(),
        };
        json!({
            "tenant": tenant,
            "auth_refused_total": {
                "missing_bearer": own.missing_bearer,
                "wrong_key": own.wrong_key,
            },
            "served_total": {
                HEALTH_PATH: own.health,
                WHOAMI_PATH: own.whoami,
                METRICS_PATH: own.metrics,
                TASKS_PATH: own.tasks,
                RECEIPTS_PATH: own.receipts,
                RECEIPT_PATH: own.receipt,
            },
            "reload_total": { "ok": state.reloads_ok, "failed": state.reloads_failed },
            "events_dropped_total": state.dropped,
        })
        .to_string()
        .into_bytes()
    }

    /// Closes the queue, so the writer ends once it has written what waits.
    fn close(&self) {
        self.lock().lines = None;
    }
}

/// Writes each queued line to `out` until the queue closes. An event line that
/// cannot be written is counted; a reload line that cannot is reported on stderr,
/// and the host keeps serving (larry#338).
fn write_lines(lines: Receiver<Line>, observed: &Observed, mut out: impl Write) {
    for line in lines {
        {
            let mut state = observed.lock();
            state.waiting = state.waiting.saturating_sub(1);
        }
        if let Err(cause) = writeln!(out, "{}", line.text).and_then(|()| out.flush()) {
            if line.reload {
                report(&format_args!("reload line could not be written: {cause}"));
            } else {
                let mut state = observed.lock();
                state.dropped = state.dropped.saturating_add(1);
            }
        }
    }
}

/// Says `what` on standard error, the operator's channel. A stderr that also failed
/// leaves no channel to report on.
pub(super) fn report(what: &std::fmt::Arguments<'_>) {
    let mut err = io::stderr().lock();
    let written = writeln!(err, "larry serve: {what}");
    drop(written);
}

/// The thread writing the lines to standard output.
#[derive(Debug)]
pub(super) struct Writer {
    /// Disconnected once the thread has written every line.
    done: Receiver<()>,
    /// The thread.
    handle: JoinHandle<()>,
}

/// The counts of a starting host and the thread that writes its lines.
///
/// # Errors
///
/// [`ServeError::Writer`] when the thread cannot start.
pub(super) fn start() -> Result<(Arc<Observed>, Writer), ServeError> {
    let (observed, lines) = Observed::new(EVENT_ROOM, MAX_TENANT_KEYS);
    let (finished, done) = mpsc::sync_channel::<()>(1);
    let writing = Arc::clone(&observed);
    let handle = std::thread::Builder::new()
        .name(String::from("serve-lines"))
        .spawn(move || {
            write_lines(lines, &writing, io::stdout());
            drop(finished);
        })
        .map_err(|cause| ServeError::Writer {
            cause: cause.to_string(),
        })?;
    Ok((observed, Writer { done, handle }))
}

impl Writer {
    /// Closes the queue and waits [`DRAIN_GRACE`] for the lines in it. A reader
    /// that has stopped reading holds the thread in its write: the host says how
    /// many lines it left and exits, which ends the thread.
    ///
    /// # Errors
    ///
    /// [`ServeError::Writer`] when the thread panicked.
    pub(super) fn finish(self, observed: &Observed) -> Result<(), ServeError> {
        observed.close();
        if matches!(
            self.done.recv_timeout(DRAIN_GRACE),
            Err(RecvTimeoutError::Timeout)
        ) {
            let left = observed.lock().waiting;
            report(&format_args!(
                "{left} queued event lines were still unwritten at the stop"
            ));
            return Ok(());
        }
        self.handle.join().map_err(|panic| ServeError::Writer {
            cause: crate::panic_text(&*panic),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io;

    use lgwks_std::json::{self, Value};

    use super::{Observed, RELOAD_ROOM, Refusal, Route, write_lines};

    /// A writer that refuses every byte.
    struct Closed;

    impl io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The member `name` of `tenant`'s metrics.
    fn read(observed: &Observed, tenant: &str, name: &str) -> Result<Value, Box<dyn Error>> {
        let body: Value = json::from_slice(&observed.metrics(tenant))?;
        Ok(body.get(name).ok_or("a metrics member")?.clone())
    }

    #[test]
    fn a_full_queue_drops_event_lines_and_keeps_room_for_a_reload() -> Result<(), Box<dyn Error>> {
        let (observed, lines) = Observed::new(2, 8);
        for _ in 0..3 {
            observed.served("acme", Route::Whoami, 200);
        }
        assert_eq!(read(&observed, "acme", "events_dropped_total")?, 1);
        for _ in 0..RELOAD_ROOM {
            observed.reloaded(&Ok(1));
        }
        assert_eq!(
            read(&observed, "acme", "events_dropped_total")?,
            1,
            "every reload line found its place beside the full event queue"
        );
        observed.reloaded(&Ok(1));
        assert_eq!(
            read(&observed, "acme", "events_dropped_total")?,
            2,
            "one past the reload room is counted"
        );
        observed.close();
        let mut out = Vec::new();
        write_lines(lines, &observed, &mut out);
        let written = String::from_utf8(out)?;
        assert_eq!(written.lines().count(), RELOAD_ROOM.saturating_add(2));
        assert_eq!(observed.lock().waiting, 0, "the writer freed every place");
        Ok(())
    }

    #[test]
    fn an_event_line_that_cannot_be_written_is_counted() -> Result<(), Box<dyn Error>> {
        let (observed, lines) = Observed::new(8, 8);
        observed.served("acme", Route::Health, 200);
        observed.refused("acme", Refusal::WrongKey);
        observed.close();
        write_lines(lines, &observed, Closed);
        assert_eq!(read(&observed, "acme", "events_dropped_total")?, 2);
        Ok(())
    }

    #[test]
    fn a_tenant_past_the_room_is_not_counted_and_a_known_one_still_is() -> Result<(), Box<dyn Error>>
    {
        let (observed, _lines) = Observed::new(8, 1);
        observed.served("acme", Route::Whoami, 200);
        observed.served("beta", Route::Whoami, 200);
        observed.served("acme", Route::Whoami, 200);
        assert_eq!(observed.lock().tenants.len(), 1);
        let answers = read(&observed, "acme", "served_total")?;
        assert_eq!(answers.get("/whoami"), Some(&Value::from(2)));
        Ok(())
    }

    #[test]
    fn an_unkeyed_name_is_counted_for_no_one() {
        for (keyed, bearer, why) in [
            (false, false, Refusal::NoKeyHeld),
            (false, true, Refusal::NoKeyHeld),
            (true, false, Refusal::MissingBearer),
            (true, true, Refusal::WrongKey),
        ] {
            assert_eq!(Refusal::of(keyed, bearer), why, "{keyed} {bearer}");
        }
        let (observed, _lines) = Observed::new(8, 8);
        observed.refused("ghost", Refusal::NoKeyHeld);
        assert!(
            observed.lock().tenants.is_empty(),
            "a stranger's name takes no memory"
        );
    }
}
