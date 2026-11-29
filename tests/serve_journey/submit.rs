//! A module of `serve_journey`: a task submitted to the shipped `larry serve` over HTTP
//! (larry#835, part of larry#90, E47).
//!
//! Source: RFC 9110 sections 15.3.1 (200), 15.5.1 (400), 15.5.4 (403) and 15.5.10 (409),
//! RFC 6585 section 4 (429), the Idempotent Receiver pattern, CWE-639 (a tenant reaching
//! another's record by naming it) and CWE-770 (unbounded work per caller). Requirement
//! proved: two tenants submit over HTTP and each reads only its own runs; a `kill -9` of
//! the host and a restart run nothing a second time; a request the protocol, the task, the
//! tenant's allowlist or the running cap refuses is refused with a typed body and writes
//! nothing.

#[path = "../support/deadline.rs"]
mod deadline;

use std::error::Error;
use std::io::{self, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use deadline::{PATIENCE, await_group_exit, await_retrying};
use lgwks_deps::storefront::rusqlite::{Connection, OpenFlags};
use lgwks_std::json::{self, Value, json};

use super::events::ps;
use super::serve_cli::{Serving, TempDir, exchange, get, issue_key};
use super::{TestResult, origin, percentile_line};

/// The scopes each tenant is provisioned with.
const POLICY: &str = "file.read,file.write,process.spawn";

/// Runs one tenant may have at once, the host's own cap.
const TENANT_RUNS: usize = 8;

/// Requests the load journey sends.
const LOAD: usize = 10_000;

/// Connections the load journey holds open at once, spread evenly over its tenants.
const CLIENTS: usize = 16;

/// Every how many load requests one is a new run rather than a retry.
const FRESH_EVERY: usize = 1_000;

/// Keyed and provisioned tenants over one origin repository.
pub(super) struct World {
    /// The host's state directory.
    state: TempDir,
    /// The repository every tenant may name.
    origin: TempDir,
    /// A directory outside the state directory and outside every allowlist; it holds the
    /// host's journal key.
    outside: TempDir,
    /// Each tenant and its bearer key.
    keys: Vec<(&'static str, String)>,
}

impl World {
    /// A world in which each of `tenants` has a policy, the origin and a key.
    pub(super) fn new(tenants: &[&'static str]) -> Result<Self, Box<dyn Error>> {
        let (state, origin) = origin::fixture()?;
        let dir = state.display().to_string();
        let mut keys = Vec::with_capacity(tenants.len());
        for &tenant in tenants {
            larry_demo::executor::provision_tenant(
                |name| match name {
                    "LARRY_STATE_DIR" => Some(dir.clone()),
                    "LARRY_TENANT" => Some(String::from(tenant)),
                    _ => None,
                },
                POLICY,
                &[origin.path()],
            )?;
            keys.push((tenant, issue_key(&state, tenant)?));
        }
        Ok(Self {
            state,
            origin,
            outside: TempDir::new()?,
            keys,
        })
    }

    /// The host over this world, on a free loopback port. Its journal key is kept in
    /// `outside`, so a run never writes under the home of whoever runs the suite.
    pub(super) fn serve(&self) -> Result<Serving, Box<dyn Error>> {
        let state = self.state.display().to_string();
        let journal_key = self.journal_key().display().to_string();
        Serving::start(&[
            ("LARRY_SERVE_ADDR", "127.0.0.1:0"),
            ("LARRY_STATE_DIR", state.as_str()),
            ("LARRY_JOURNAL_KEY_FILE", journal_key.as_str()),
        ])
    }

    /// The host's state directory.
    pub(super) fn state_dir(&self) -> &Path {
        &self.state
    }

    /// The file the host's key is kept in.
    pub(super) fn journal_key(&self) -> PathBuf {
        self.outside.join("journal.key")
    }

    /// The bearer key of `tenant`.
    pub(super) fn key(&self, tenant: &str) -> Result<&str, Box<dyn Error>> {
        self.keys
            .iter()
            .find(|held| held.0 == tenant)
            .map(|held| held.1.as_str())
            .ok_or_else(|| format!("{tenant} holds no key").into())
    }

    /// A task over the origin that runs `argv` once under `idempotency_key`.
    fn task(&self, idempotency_key: &str, argv: &[&str]) -> Value {
        json!({
            "repo": self.origin.display().to_string(),
            "base": "HEAD",
            "acceptance": [argv],
            "idempotency_key": idempotency_key,
        })
    }

    /// [`World::task`] under the protocol this host speaks.
    pub(super) fn document(&self, idempotency_key: &str, argv: &[&str]) -> Vec<u8> {
        offered(
            (1, 1),
            &["submit_command"],
            &self.task(idempotency_key, argv),
        )
    }

    /// Submits `body` as `tenant`: the status and the answer's bytes.
    pub(super) fn submit(
        &self,
        addr: SocketAddr,
        tenant: &str,
        body: &[u8],
    ) -> Result<(u16, String), Box<dyn Error>> {
        exchange(
            addr,
            "POST",
            &tasks_of(tenant),
            body,
            Some(self.key(tenant)?),
        )
    }

    /// A read-only handle on the host's ledger.
    fn ledger(&self) -> Result<Connection, Box<dyn Error>> {
        Ok(Connection::open_with_flags(
            self.state.join("executor.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?)
    }

    /// The pids of the process groups the executor has live.
    fn live_groups(&self) -> Result<Vec<i32>, Box<dyn Error>> {
        let ledger = self.ledger()?;
        let mut statement = ledger.prepare("SELECT pid FROM live_groups")?;
        let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
        let mut pids = Vec::new();
        for pid in rows {
            pids.push(i32::try_from(pid?)?);
        }
        Ok(pids)
    }

    /// Waits until `count` commands are running.
    fn await_commands(&self, count: usize) -> Result<Vec<i32>, Box<dyn Error>> {
        await_retrying("the held commands are running", PATIENCE, || {
            let live = self.live_groups()?;
            Ok((live.len() >= count).then_some(live))
        })
    }

    /// The report rows the store keeps for every tenant.
    fn kept_rows(&self) -> Result<i64, Box<dyn Error>> {
        Ok(self
            .ledger()?
            .query_row("SELECT COUNT(*) FROM reports", [], |row| row.get(0))?)
    }
}

/// The submit route of `tenant`.
fn tasks_of(tenant: &str) -> String {
    format!("/t/{tenant}/tasks")
}

/// One submission: the version range and capabilities the client offers, and its task.
fn offered(versions: (u16, u16), capabilities: &[&str], task: &Value) -> Vec<u8> {
    json!({
        "protocol": {"min": versions.0, "max": versions.1, "capabilities": capabilities},
        "task": task,
    })
    .to_string()
    .into_bytes()
}

/// The member `name` of the JSON `body`, as text.
pub(super) fn text_of(body: &str, name: &str) -> Result<String, Box<dyn Error>> {
    let answer: Value = json::from_str(body)?;
    answer
        .get(name)
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| format!("no text member {name}: {body}").into())
}

/// The host's peak resident set in KiB: `VmHWM` where `/proc` has it, else the set now.
pub(super) fn peak_rss_kib(pid: u32) -> Result<u64, Box<dyn Error>> {
    let path = format!("/proc/{pid}/status");
    if Path::new(&path).exists() {
        let status = std::fs::read_to_string(&path)?;
        return status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .and_then(|rest| rest.split_whitespace().next())
            .ok_or("no VmHWM line")?
            .parse()
            .map_err(Into::into);
    }
    let (_, rss) = ps::sample(&pid.to_string()).ok_or("ps reported nothing for the host")?;
    Ok(rss)
}

#[test]
fn two_tenants_submit_over_http_and_a_kill_runs_nothing_twice() -> TestResult {
    let world = World::new(&["acme", "globex"])?;
    let mut serving = world.serve()?;
    let addr = serving.addr();
    let quick = world.document("once", &["sh", "-c", "echo $$"]);
    let (status, acme_first) = world.submit(addr, "acme", &quick)?;
    assert_eq!(status, 200, "acme's task runs: {acme_first}");
    let (status, globex_first) = world.submit(addr, "globex", &quick)?;
    assert_eq!(status, 200, "globex's task runs: {globex_first}");
    assert_ne!(
        text_of(&acme_first, "task_id")?,
        text_of(&globex_first, "task_id")?,
        "one document and one key name a run per tenant"
    );
    let trespass = exchange(
        addr,
        "POST",
        &tasks_of("globex"),
        &quick,
        Some(world.key("acme")?),
    )?;
    assert_eq!(trespass.0, 401, "acme's key opens nothing of globex");

    let slow = world.document("held", &["sleep", "300"]);
    let group = std::thread::scope(|scope| -> Result<i32, Box<dyn Error>> {
        let held = scope.spawn(|| {
            world
                .submit(addr, "acme", &slow)
                .map_err(|cause| cause.to_string())
        });
        let group = *world
            .await_commands(1)?
            .first()
            .ok_or("one command is running")?;
        let (status, body) = world.submit(addr, "acme", &slow)?;
        assert_eq!(
            (status, text_of(&body, "error")?),
            (409, String::from("still_running")),
            "a retry beside the live run starts nothing"
        );
        serving.signal_and_wait("KILL")?;
        let answered = held.join().map_err(|panic| format!("{panic:?}"))?;
        assert!(
            answered.is_err(),
            "a killed host answers no held submit: {answered:?}"
        );
        Ok(group)
    })?;

    let mut serving = world.serve()?;
    let addr = serving.addr();
    let (status, recovered) = world.submit(addr, "acme", &slow)?;
    assert_eq!(status, 200, "the retry is answered: {recovered}");
    let report: Value = json::from_str(&recovered)?;
    assert_eq!(
        report.get("accepted"),
        Some(&Value::from(false)),
        "a run the kill cut is never accepted"
    );
    assert!(
        report
            .get("denied")
            .is_some_and(|lines| lines.to_string().contains("recovered")),
        "the retry answers from the journal and runs nothing: {recovered}"
    );
    await_group_exit(group)?;
    assert_eq!(
        world.live_groups()?,
        Vec::<i32>::new(),
        "no command is running after the retry"
    );
    assert_eq!(
        world.submit(addr, "acme", &slow)?,
        (200, recovered),
        "the recovered answer is kept"
    );
    assert_eq!(
        world.submit(addr, "acme", &quick)?,
        (200, acme_first),
        "acme reads its own report back, byte for byte"
    );
    assert_eq!(
        world.submit(addr, "globex", &quick)?,
        (200, globex_first),
        "globex reads its own report back, byte for byte"
    );
    let (_, metrics) = get(addr, "/t/acme/metrics", Some(world.key("acme")?))?;
    let counted: Value = json::from_str(&metrics)?;
    assert_eq!(
        counted
            .get("served_total")
            .and_then(|served| served.get("/tasks")),
        Some(&Value::from(3)),
        "acme counts its own three submits since the restart: {metrics}"
    );
    let (stopped, stderr) = serving.signal_and_wait("TERM")?;
    assert!(stopped.success(), "the host stops clean: {stderr}");
    Ok(())
}

#[test]
fn a_submission_the_door_refuses_writes_nothing() -> TestResult {
    let world = World::new(&["acme"])?;
    let mut serving = world.serve()?;
    let addr = serving.addr();
    let task = world.task("refused", &["true"]);
    let mut outside = world.task("refused", &["true"]);
    if let Some(object) = outside.as_object_mut() {
        object.insert(
            String::from("repo"),
            Value::from(world.outside.display().to_string()),
        );
    }
    let unkeyed = json!({
        "repo": world.origin.display().to_string(),
        "base": "HEAD",
        "acceptance": [["true"]],
    });
    let submit = &["submit_command"][..];
    // A body that is not JSON is the edge's own refusal: it never reaches Larry.
    let (status, text) = world.submit(addr, "acme", b"{")?;
    assert_eq!(
        (status, text.contains("does not decode")),
        (400, true),
        "not JSON: {text}"
    );
    let cases: [(&str, Vec<u8>, u16, &str); 8] = [
        (
            "no protocol",
            json!({ "task": task }).to_string().into_bytes(),
            400,
            "bad_request",
        ),
        (
            "a newer client",
            offered((2, 3), submit, &task),
            400,
            "protocol",
        ),
        (
            "a reversed range",
            offered((3, 1), submit, &task),
            400,
            "protocol",
        ),
        (
            "no capability",
            offered((1, 1), &[], &task),
            400,
            "protocol",
        ),
        (
            "another capability only",
            offered((1, 1), &["human_question"], &task),
            400,
            "protocol",
        ),
        (
            "no repo",
            offered((1, 1), submit, &json!({"base": "HEAD"})),
            400,
            "task",
        ),
        (
            "no idempotency key",
            offered((1, 1), submit, &unkeyed),
            400,
            "task",
        ),
        (
            "a repository outside the allowlist",
            offered((1, 1), submit, &outside),
            403,
            "repository_refused",
        ),
    ];
    for (what, body, status, error) in cases {
        let (answered, text) = world.submit(addr, "acme", &body)?;
        assert_eq!(
            (answered, text_of(&text, "error")?),
            (status, String::from(error)),
            "{what}: {text}"
        );
    }
    assert_eq!(world.kept_rows()?, 0, "a refused submission keeps no row");
    assert_eq!(
        world.live_groups()?,
        Vec::<i32>::new(),
        "and starts no command"
    );
    let spoken = offered((1, 9), &["submit_command", "time_travel"], &task);
    let (status, body) = world.submit(addr, "acme", &spoken)?;
    assert_eq!(
        status, 200,
        "an overlapping range and an unknown extra capability are served: {body}"
    );
    assert_eq!(world.kept_rows()?, 1, "the served submission keeps its row");
    // The edge's refusal, the eight of the door and the served run: one line each.
    assert_eq!(
        submit_statuses(&mut serving, 10)?,
        [400, 400, 400, 400, 400, 400, 400, 400, 403, 200],
        "each line carries the status its client got, the served run's 200 too"
    );
    Ok(())
}

/// The statuses of the next `count` lines, each of which must be the observer's line for
/// a submit.
fn submit_statuses(serving: &mut Serving, count: usize) -> Result<Vec<u64>, Box<dyn Error>> {
    let mut statuses = Vec::with_capacity(count);
    for _ in 0..count {
        let line: Value = json::from_str(&serving.next_raw_line()?)?;
        assert_eq!(
            (line.get("event"), line.get("route")),
            (Some(&json!("answered")), Some(&json!("/tasks"))),
            "the observer says each submit, the door none: {line}"
        );
        statuses.push(
            line.get("status")
                .and_then(Value::as_u64)
                .ok_or("a status")?,
        );
    }
    Ok(statuses)
}

#[test]
fn a_tenant_at_its_running_cap_is_told_when_to_retry() -> TestResult {
    let world = World::new(&["acme", "globex"])?;
    let serving = world.serve()?;
    let addr = serving.addr();
    let held: Vec<Vec<u8>> = (0..TENANT_RUNS)
        .map(|at| world.document(&format!("held-{at}"), &["sleep", "300"]))
        .collect();
    let over = world.document("over", &["true"]);
    std::thread::scope(|scope| -> TestResult {
        let running: Vec<_> = held
            .iter()
            .map(|body| {
                let world = &world;
                scope.spawn(move || {
                    world
                        .submit(addr, "acme", body)
                        .map_err(|cause| cause.to_string())
                })
            })
            .collect();
        let groups = world.await_commands(TENANT_RUNS)?;
        let (status, body) = world.submit(addr, "acme", &over)?;
        assert_eq!(
            (status, json::from_str::<Value>(&body)?),
            (
                429,
                json!({"error": "overloaded", "capacity": TENANT_RUNS, "retry_after_ticks": 4})
            ),
            "one past the cap is refused with its delay: {body}"
        );
        let (status, body) = world.submit(addr, "globex", &over)?;
        assert_eq!(status, 200, "another tenant is not held back: {body}");
        for group in groups {
            let ended = Command::new("kill")
                .args(["-KILL", "--", &format!("-{group}")])
                .status()?;
            assert!(ended.success(), "group {group} is ended: {ended}");
        }
        for run in running {
            let answered = run.join().map_err(|panic| format!("{panic:?}"))??;
            assert_eq!(answered.0, 200, "a held run is answered: {}", answered.1);
        }
        Ok(())
    })?;
    let (status, body) = world.submit(addr, "acme", &over)?;
    assert_eq!(status, 200, "the freed tenant is served: {body}");
    Ok(())
}

/// What one load client saw: each exchange's latency, and how many answers were wrong.
type Seen = (Vec<Duration>, usize);

/// Load client `client`: `rounds` submits as `tenant`, retries of `once` except one new run
/// every [`FRESH_EVERY`] requests. A retry whose answer is not `kept` is wrong.
fn load_client(
    world: &World,
    addr: SocketAddr,
    (tenant, kept): (&str, &(u16, String)),
    (client, rounds): (usize, usize),
    once: &[u8],
) -> Result<Seen, Box<dyn Error>> {
    let mut latencies = Vec::with_capacity(rounds);
    let mut errors = 0_usize;
    for round in 0..rounds {
        let index = client.saturating_mul(rounds).saturating_add(round);
        let new_run = index
            .is_multiple_of(FRESH_EVERY)
            .then(|| world.document(&format!("{index}"), &["true"]));
        let body = match new_run {
            Some(ref fresh) => fresh.as_slice(),
            None => once,
        };
        let sent = Instant::now();
        let answered = world.submit(addr, tenant, body)?;
        latencies.push(sent.elapsed());
        let wrong = answered.0 != 200 || (new_run.is_none() && &answered != kept);
        errors = errors.saturating_add(usize::from(wrong));
    }
    Ok((latencies, errors))
}

#[test]
fn ten_thousand_submits_are_served_with_no_error() -> TestResult {
    let tenants = ["acme", "globex", "initech", "umbrella"];
    let world = World::new(&tenants)?;
    let serving = world.serve()?;
    let addr = serving.addr();
    let once = world.document("load", &["true"]);
    let mut first = Vec::with_capacity(tenants.len());
    for tenant in tenants {
        let answered = world.submit(addr, tenant, &once)?;
        assert_eq!(answered.0, 200, "{tenant}'s first run: {}", answered.1);
        first.push((tenant, answered));
    }
    let rounds = LOAD.div_ceil(CLIENTS);
    let started = Instant::now();
    let measured = std::thread::scope(|scope| {
        // Every client is running before the first is joined.
        let mut clients = Vec::with_capacity(CLIENTS);
        for (client, &(tenant, ref kept)) in (0..CLIENTS).zip(first.iter().cycle()) {
            let (world, once) = (&world, &once);
            clients.push(scope.spawn(move || {
                load_client(world, addr, (tenant, kept), (client, rounds), once)
                    .map_err(|cause| cause.to_string())
            }));
        }
        clients
            .into_iter()
            .map(|client| client.join().map_err(|panic| format!("{panic:?}"))?)
            .collect::<Result<Vec<Seen>, String>>()
    })?;
    let wall = started.elapsed();
    let errors: usize = measured.iter().map(|client| client.1).sum();
    let latencies: Vec<Duration> = measured.into_iter().flat_map(|client| client.0).collect();
    assert!(latencies.len() >= LOAD, "{} requests sent", latencies.len());
    let line = format!(
        "{}larry serve submit: errors {errors}, wall {wall:?}, peak rss {} KiB\n",
        percentile_line("larry serve submit", latencies),
        peak_rss_kib(serving.pid())?
    );
    io::stderr().lock().write_all(line.as_bytes())?;
    assert_eq!(errors, 0, "every submit is answered with its own report");
    Ok(())
}
