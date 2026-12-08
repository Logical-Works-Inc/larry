//! A module of `serve_journey`: a tenant withdraws its own running task over HTTP
//! (larry#837, part of larry#90).
//!
//! Source: RFC 9110 sections 15.3.1 (200), 15.5.1 (400), 15.5.2 (401) and 15.5.5
//! (404), CWE-639 (a tenant reaching another's record by naming it) and the one
//! fence action `larry withdraw` uses. Requirement proved: a tenant cancels its
//! running task mid run over HTTP and no later effect is dispatched while the
//! receipt reads rejected; a foreign tenant's cancel changes nothing and is
//! refused typed.

use std::error::Error;
use std::io::{self, Write as _};
use std::net::SocketAddr;
use std::time::Instant;

use crate::deadline::{PATIENCE, await_retrying};
use lgwks_std::json::{self, Value};

use super::serve_cli::exchange;
use super::submit::{World, peak_rss_kib, text_of};
use super::{TestResult, percentile_line};

/// The cancel route of `tenant`.
fn cancel_of(tenant: &str) -> String {
    format!("/t/{tenant}/tasks/cancel")
}

/// `tenant`'s cancel of `body`: the status and the answer's bytes.
fn cancel(
    world: &World,
    addr: SocketAddr,
    tenant: &str,
    body: &[u8],
) -> Result<(u16, String), Box<dyn Error>> {
    exchange(
        addr,
        "POST",
        &cancel_of(tenant),
        body,
        Some(world.key(tenant)?),
    )
}

/// The report of `answered` reads rejected and names the withdrawal.
fn rejected(answered: &str) -> Result<(), Box<dyn Error>> {
    let report: Value = json::from_str(answered)?;
    if report.get("accepted") != Some(&Value::from(false)) {
        return Err(format!("the withdrawn run is never accepted: {answered}").into());
    }
    let denied = report
        .get("denied")
        .ok_or("the withdrawn report names its denial")?;
    if !denied.to_string().contains("withdrawn") {
        return Err(format!("the denial names the withdrawal: {answered}").into());
    }
    Ok(())
}

/// Runs `during` while acme's submit of `document` holds its command, then answers the
/// held submit's report, which must read rejected.
fn while_held(
    world: &World,
    addr: SocketAddr,
    document: &[u8],
    during: impl FnOnce() -> TestResult,
) -> Result<String, Box<dyn Error>> {
    std::thread::scope(|scope| -> Result<String, Box<dyn Error>> {
        let running = scope.spawn(|| {
            world
                .submit(addr, "acme", document)
                .map_err(|cause| cause.to_string())
        });
        world.await_commands(1)?;
        during()?;
        let (status, report) = running
            .join()
            .map_err(|panic| format!("the held submit panicked: {panic:?}"))?
            .map_err(|cause| format!("the held submit answers: {cause}"))?;
        if status != 200 {
            return Err(format!("the withdrawn run is answered: {status} {report}").into());
        }
        rejected(&report)?;
        Ok(report)
    })
}

/// Waits until the executor holds no live command group.
fn await_no_commands(world: &World) -> Result<(), Box<dyn Error>> {
    await_retrying("the withdrawn command is reaped", PATIENCE, || {
        let live = world.live_groups()?;
        Ok(live.is_empty().then_some(()))
    })?;
    Ok(())
}

#[test]
fn a_tenant_cancels_its_running_task_over_http() -> TestResult {
    let world = World::new(&["acme"])?;
    let serving = world.serve()?;
    let addr = serving.addr();
    let slow = world.document("cancel-me", &["sleep", "300"]);
    let mut withdrawn = String::new();
    let report = while_held(&world, addr, &slow, || {
        let (status, body) = cancel(&world, addr, "acme", &slow)?;
        if status != 200 {
            return Err(format!("the cancel is answered 200: {status} {body}").into());
        }
        withdrawn = text_of(&body, "withdrawn")?;
        Ok(())
    })?;
    if text_of(&report, "task_id")? != withdrawn {
        return Err(format!("the cancel names the run it stopped: {withdrawn} {report}").into());
    }
    await_no_commands(&world)?;
    let mut latencies = Vec::with_capacity(24);
    for _ in 0..24 {
        let started = Instant::now();
        let (status, _) = cancel(&world, addr, "acme", &slow)?;
        latencies.push(started.elapsed());
        if status != 404 {
            return Err("a cancel past the run is 404".into());
        }
    }
    latencies.sort_unstable();
    let line = format!(
        "{}larry serve cancel: peak rss {} KiB\n",
        percentile_line("larry serve cancel", latencies),
        peak_rss_kib(serving.pid())?
    );
    io::stderr().lock().write_all(line.as_bytes())?;
    Ok(())
}

#[test]
fn a_foreign_tenant_cancel_changes_nothing_and_is_refused_typed() -> TestResult {
    let world = World::new(&["acme", "globex"])?;
    let slow = world.document("held", &["sleep", "300"]);
    let serving = world.serve()?;
    let addr = serving.addr();
    while_held(&world, addr, &slow, || {
        let (status, body) = cancel(&world, addr, "globex", &slow)?;
        if (status, text_of(&body, "error")?) != (404, String::from("not_running")) {
            return Err(
                format!("another tenant's run id is unknown to globex: {status} {body}").into(),
            );
        }
        let trespass = exchange(
            addr,
            "POST",
            &cancel_of("globex"),
            &slow,
            Some(world.key("acme")?),
        )?;
        if trespass.0 != 401 {
            return Err(format!("acme's key opens nothing of globex: {trespass:?}").into());
        }
        if world.live_groups()?.len() != 1 {
            return Err("the foreign cancel killed nothing".into());
        }
        let (status, body) = cancel(&world, addr, "acme", b"{}")?;
        if (status, text_of(&body, "error")?) != (400, String::from("bad_request")) {
            return Err(format!("no task is refused typed: {status} {body}").into());
        }
        let mut parsed: Value = json::from_slice(&slow)?;
        parsed
            .get_mut("task")
            .and_then(Value::as_object_mut)
            .ok_or("the document holds a task")?
            .remove("idempotency_key");
        let unkeyed = parsed.to_string().into_bytes();
        let (status, body) = cancel(&world, addr, "acme", &unkeyed)?;
        if (status, text_of(&body, "error")?) != (400, String::from("task")) {
            return Err(format!("no idempotency key is refused typed: {status} {body}").into());
        }
        let (status, _) = cancel(&world, addr, "acme", &slow)?;
        if status != 200 {
            return Err(format!("acme cancels its own run: {status}").into());
        }
        Ok(())
    })?;
    await_no_commands(&world)?;
    Ok(())
}
