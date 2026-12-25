//! What `larry serve` says it did (larry#727, larry#504): one JSON line on standard output and
//! one count for each refused bearer and each answer the app edge writes, a count for each
//! reload, the counts a tenant reads about itself and the host's totals. The operator owns:
//!
//! | Metric | Unit | Alert |
//! |---|---|---|
//! | `auth_refused_total` | refused bearers of a keyed tenant, by reason | over 10 a minute |
//! | `served_total` | requests a Larry route answered, by tenant and route | none |
//! | `requests_total` | answers the edge wrote, by route template and status | 5xx over 1 in 100 for 5 minutes |
//! | `request_seconds` | seconds from request head to answer: buckets, p50, p95, p99 | p99 over 0.5 for 5 minutes |
//! | `answers_missed_total` | answers never heard, the edge's queue of 4,096 being full | over 0 |
//! | `reload_total` | reloads, by result; a retry that fails as before is not counted | any `failed` |
//! | `events_dropped_total` | event lines not written | over 0 |
//!
//! `App::observe` tells of every answer on one thread of the edge's own, after the caller may
//! have it. A refused bearer and a route's own answer have their line from the authenticator
//! and the handler, so only the other answers get an `answered` line. A submit, a cancel, a
//! receipt ask and a workspace ask are those others: the door counts each and its `answered`
//! line carries the status the client got, the edge's own included (larry#835, larry#836,
//! larry#837, larry#484, larry#504). The host's totals are
//! one `request_totals` line on each reload and at the stop; a tenant's metrics count only the
//! answers the edge admitted it for.
//!
//! The authenticator, the handlers, the door and the observer do no I/O: each takes one short
//! lock, counts and queues its line, and one named thread writes the lines. When the log
//! reader stops reading the queue fills; further event lines are dropped and counted, and the
//! last [`RELOAD_ROOM`] places stay for reload and host lines. A stop waits [`DRAIN_GRACE`]
//! for the queue, then leaves the writer to the process exit.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use lgwks_runtime::app::Answered;
use lgwks_std::json::json;

use super::keys::{MAX_TENANT_KEYS, is_tenant};
use super::receipts::{LIST_PATH as RECEIPTS_PATH, READ_PATH as RECEIPT_PATH};
use super::requests::Requests;
use super::submit::{CANCEL_PATH, PATH as TASKS_PATH};
use super::workspace::PATH as WORKSPACE_PATH;
use super::{HEALTH_PATH, METRICS_PATH, ServeError, WHOAMI_PATH};

/// The routes answered on the command pool: their status is the door's or the
/// edge's, so only the observer's line says it.
const ON_POOL: [&str; 5] = [
    TASKS_PATH,
    CANCEL_PATH,
    RECEIPTS_PATH,
    RECEIPT_PATH,
    WORKSPACE_PATH,
];

/// Event lines that may wait for the writer.
const EVENT_ROOM: usize = 4_096;

/// Places a reload line still has when event lines have taken theirs.
const RELOAD_ROOM: usize = 64;

/// How long a stop waits for the lines still queued.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// The label of an answer whose verb and path name no route.
const UNMATCHED: &str = "unmatched";

/// One answer the edge wrote, as `App::observe` tells it. It holds no raw path,
/// header or body.
#[derive(Debug, Clone, Copy)]
pub(super) struct Heard<'answer> {
    /// The request's verb, from a closed set.
    method: &'static str,
    /// The matched route's registered path.
    route: Option<&'answer str>,
    /// The status written.
    status: u16,
    /// The tenant the edge admitted.
    tenant: Option<&'answer str>,
    /// The body bytes written.
    bytes: u64,
    /// From the request head to the answer.
    elapsed: Duration,
    /// Answers the edge dropped before this one.
    missed: u64,
}

impl<'answer> From<&Answered<'answer>> for Heard<'answer> {
    fn from(answered: &Answered<'answer>) -> Self {
        Self {
            method: answered.method(),
            route: answered.route(),
            status: answered.status(),
            tenant: answered.tenant(),
            bytes: answered.bytes(),
            elapsed: answered.elapsed(),
            missed: answered.missed(),
        }
    }
}

/// An inline route Larry answers itself behind the key check.
#[derive(Debug, Clone, Copy)]
pub(super) enum Route {
    /// The tenant's health probe.
    Health,
    /// Who the key names.
    Whoami,
    /// The tenant's own counts.
    Metrics,
}

impl Route {
    /// The route's path below the tenant prefix.
    pub(super) const fn path(self) -> &'static str {
        match self {
            Self::Health => HEALTH_PATH,
            Self::Whoami => WHOAMI_PATH,
            Self::Metrics => METRICS_PATH,
        }
    }
}

/// A route answered on the command pool, never by the inline handler.
#[derive(Debug, Clone, Copy)]
pub(super) enum PoolRoute {
    /// A submitted task.
    Tasks,
    /// A list of the tenant's receipts.
    Receipts,
    /// A read of one of them.
    Receipt,
    /// The tenant's work board and its continues.
    Workspace,
    /// A cancel of a running task.
    Cancel,
}

/// The label `requests_total` names `template` by: a Larry route's own path, else
/// [`UNMATCHED`].
fn label(template: Option<&str>) -> &'static str {
    match template {
        Some(HEALTH_PATH) => HEALTH_PATH,
        Some(WHOAMI_PATH) => WHOAMI_PATH,
        Some(METRICS_PATH) => METRICS_PATH,
        Some(TASKS_PATH) => TASKS_PATH,
        Some(RECEIPTS_PATH) => RECEIPTS_PATH,
        Some(RECEIPT_PATH) => RECEIPT_PATH,
        Some(WORKSPACE_PATH) => WORKSPACE_PATH,
        Some(CANCEL_PATH) => CANCEL_PATH,
        Some(_) | None => UNMATCHED,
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
#[derive(Debug, Default)]
struct Tenant {
    /// The answers the edge admitted this tenant for.
    requests: Requests,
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
    /// Workspace reads and continues answered, whatever the status.
    workspace: u64,
    /// Cancels answered, whatever the status.
    cancel: u64,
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
    /// Every answer the edge wrote.
    requests: Requests,
    /// Answers the edge dropped before the observer heard them.
    missed: u64,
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
                requests: Requests::default(),
                missed: 0,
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

    /// `tenant`'s counts. A new tenant past the room has none.
    fn counted<'state>(
        &self,
        state: &'state mut State,
        tenant: &str,
    ) -> Option<&'state mut Tenant> {
        let room = match u32::try_from(state.tenants.len()) {
            Ok(held) => held < self.tenant_room,
            Err(std::num::TryFromIntError { .. }) => false,
        };
        (room || state.tenants.contains_key(tenant))
            .then(|| state.tenants.entry(Box::from(tenant)).or_default())
    }

    /// Adds one to `tenant`'s count that `slot` picks. A tenant with no counts is
    /// not counted; its line is still queued.
    fn count(&self, state: &mut State, tenant: &str, slot: fn(&mut Tenant) -> &mut u64) {
        if let Some(own) = self.counted(state, tenant) {
            let count = slot(own);
            *count = count.saturating_add(1);
        }
    }

    /// One answer the edge wrote: counted for the host and for the tenant it
    /// admitted, with one line unless the authenticator (a 401) or the route's
    /// handler (an admitted 200, which the command pool's door never says) has
    /// said it.
    pub(super) fn heard(&self, answer: &Heard<'_>) {
        let route = label(answer.route);
        let said = answer.status == 401
            || (answer.status == 200 && answer.tenant.is_some() && !ON_POOL.contains(&route));
        let line = (!said).then(|| {
            let micros = answer
                .elapsed
                .as_secs()
                .saturating_mul(1_000_000)
                .saturating_add(u64::from(answer.elapsed.subsec_micros()));
            json!({
                "event": "answered",
                "method": answer.method,
                "route": route,
                "status": answer.status,
                "tenant": answer.tenant,
                "bytes": answer.bytes,
                "elapsed_us": micros,
            })
            .to_string()
        });
        let mut state = self.lock();
        state.missed = state.missed.saturating_add(answer.missed);
        state.requests.record(route, answer.status, answer.elapsed);
        if let Some(tenant) = answer.tenant
            && let Some(own) = self.counted(&mut state, tenant)
        {
            own.requests.record(route, answer.status, answer.elapsed);
        }
        if let Some(text) = line {
            state.push(
                Line {
                    text,
                    reload: false,
                },
                self.event_room,
            );
        }
    }

    /// The line that counts every answer since the host started, printed on each
    /// reload and at the stop.
    pub(super) fn totals(&self) {
        let line = {
            let state = self.lock();
            json!({
                "event": "request_totals",
                "requests_total": state.requests.total(),
                "request_seconds": state.requests.seconds(),
                "answers_missed_total": state.missed,
            })
        };
        self.host_line(&line);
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

    /// One inline request `route` answered for `tenant`: counted, and one line saying the
    /// `200` its handler writes. The app's own check calls every handler with a name no
    /// tenant can hold; that is not a request.
    pub(super) fn served(&self, tenant: &str, route: Route) {
        if !is_tenant(tenant) {
            return;
        }
        let text = json!({
            "event": "served",
            "tenant": tenant,
            "route": route.path(),
            "status": 200,
        })
        .to_string();
        let slot: fn(&mut Tenant) -> &mut u64 = match route {
            Route::Health => |own| &mut own.health,
            Route::Whoami => |own| &mut own.whoami,
            Route::Metrics => |own| &mut own.metrics,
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

    /// One command-pool request `route` answered for `tenant`: counted only, its status
    /// line coming from the door or the edge.
    pub(super) fn served_pool(&self, tenant: &str, route: PoolRoute) {
        if !is_tenant(tenant) {
            return;
        }
        let slot: fn(&mut Tenant) -> &mut u64 = match route {
            PoolRoute::Tasks => |own| &mut own.tasks,
            PoolRoute::Receipts => |own| &mut own.receipts,
            PoolRoute::Receipt => |own| &mut own.receipt,
            PoolRoute::Workspace => |own| &mut own.workspace,
            PoolRoute::Cancel => |own| &mut own.cancel,
        };
        let mut state = self.lock();
        self.count(&mut state, tenant, slot);
    }

    /// One line of the host's own, the request totals. It has the reload's room, so
    /// event lines never crowd it out, and one that cannot be written is counted.
    pub(super) fn host_line(&self, line: &lgwks_std::json::Value) {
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

    /// The metrics body `tenant` reads: its own counts, and the host's reloads,
    /// dropped lines and missed answers.
    pub(super) fn metrics(&self, tenant: &str) -> Vec<u8> {
        let state = self.lock();
        let unseen = Tenant::default();
        let own = match state.tenants.get(tenant) {
            Some(counted) => counted,
            None => &unseen,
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
                CANCEL_PATH: own.cancel,
                RECEIPTS_PATH: own.receipts,
                RECEIPT_PATH: own.receipt,
                WORKSPACE_PATH: own.workspace,
            },
            "requests_total": own.requests.total(),
            "request_seconds": own.requests.seconds(),
            "reload_total": { "ok": state.reloads_ok, "failed": state.reloads_failed },
            "events_dropped_total": state.dropped,
            "answers_missed_total": state.missed,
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
            observed.served("acme", Route::Whoami);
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
        observed.served("acme", Route::Health);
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
        observed.served("acme", Route::Whoami);
        observed.served("beta", Route::Whoami);
        observed.served("acme", Route::Whoami);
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
