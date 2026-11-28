//! A session thread that panics still ends for the frame (larry#412). Before this, the worker
//! sent `Ended` only when `run_session` returned, so a panic left the frame showing a running
//! task forever and `Drop` kept the panic only as `join().is_err()`. The worker's one read now
//! joins a thread whose channel closed with no `Ended` and names its panic, and `finish` hands
//! the panic of a session still running at quit to the caller, typed.
//!
//! Each job hands its step to the test over a channel of one, so every read below sees a fixed
//! channel state: no sleep, no clock, and the same events for every run.

use std::sync::mpsc::sync_channel;
use std::time::Duration;

use super::super::TuiError;
use super::super::worker::{Ended, Event, Relay, Worker};
use crate::executor::{ExecError, Observer, Stop};

/// The bound one event wait may take. The wait is the channel's own; the bound only turns a
/// session that never answers into a named failure.
const PATIENCE: Duration = Duration::from_secs(120);

/// The bound on a stop of a session that cannot end: three times the quit bound. A stop that
/// waits on the job instead fails here and the test lets the job go, so it never hangs.
const ANSWERED: Duration = Duration::from_secs(15);

/// What a test job returns once it did not break.
type Outcome = Result<Stop, ExecError>;

/// A session thread that panics mid-step still ends: the event it sent first arrives through
/// the frame's own `next`, a running session with nothing new reads as nothing, then
/// `Ended::Failed` naming the panic is the last event and nothing follows it. Catches a frame
/// that shows a running task forever because no `Ended` came, and a panic message lost to a
/// bare `join().is_err()`.
#[test]
fn sim_tui_worker_a_panicked_session_ends_failed_with_its_message() -> Result<(), String> {
    let (said_tx, said) = sync_channel::<()>(1);
    let (go, go_rx) = sync_channel::<()>(1);
    let mut worker = Worker::start(false, move |relay: &mut Relay| -> Outcome {
        relay.message("step one");
        // Both ends live: the step breaks. A test that went away ends the turn instead.
        let live = said_tx.send(()).is_ok() && go_rx.recv().is_ok();
        assert!(!live, "the step broke after step one");
        Ok(Stop::EndTurn)
    })
    .map_err(|cause| cause.to_string())?;
    said.recv_timeout(PATIENCE)
        .map_err(|cause| format!("the job never said its step: {cause}"))?;
    assert_eq!(
        worker.next(),
        Some(Event::Said(String::from("step one"))),
        "the event in the channel is read at once"
    );
    assert_eq!(
        worker.next(),
        None,
        "a session blocked on its step has nothing new"
    );
    go.send(())
        .map_err(|cause| format!("the job is gone: {cause}"))?;
    assert_eq!(
        worker.wait(PATIENCE),
        Some(Event::Ended(Ended::Failed(String::from(
            "the session stopped on a panic: the step broke after step one"
        )))),
        "the panic is the last event, named"
    );
    assert_eq!(worker.wait(PATIENCE), None, "nothing follows the end");
    assert_eq!(worker.next(), None, "a reaped worker stays quiet");
    Ok(())
}

/// A worker dropped while its session waits for the person's answer wakes the session to a
/// decline and joins its thread before the drop returns, so no session outlives the frame that
/// started it. The job holds one end of a channel until its thread ends, so the test sees the
/// join as that channel closed the moment `drop` returns. Catches a drop that only cancels.
#[test]
fn sim_tui_worker_drop_joins_the_session_before_it_returns() -> Result<(), String> {
    let (alive_tx, alive) = sync_channel::<bool>(1);
    let (asked_tx, asked) = sync_channel::<()>(1);
    let worker = Worker::start(false, move |relay: &mut Relay| -> Outcome {
        let held = alive_tx;
        let told = asked_tx.send(()).is_ok();
        let answer = relay.approve(0, "ls");
        assert!(told, "the test went away before the question");
        // The drop cancels before it closes the answer channel, so the woken session reads
        // the cancel at once, before any later send of its own could set it.
        assert!(
            held.try_send(relay.cancelled()).is_ok(),
            "the test reads the end, not a send"
        );
        assert!(
            matches!(answer, crate::executor::Approval::Decline),
            "a dropped frame declines"
        );
        Ok(Stop::EndTurn)
    })
    .map_err(|cause| cause.to_string())?;
    asked
        .recv_timeout(PATIENCE)
        .map_err(|cause| format!("the session never asked: {cause}"))?;
    drop(worker);
    assert_eq!(
        alive.try_recv(),
        Ok(true),
        "the session ran to its decline and saw the cancel"
    );
    assert_eq!(
        alive.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected),
        "the thread had ended when the drop returned"
    );
    Ok(())
}

/// A quit never waits on a session that cannot end (larry#522): the job blocks on a gate the
/// test holds shut until `finish` has answered, as a hung git or a held store would, and
/// `finish` answers anyway, naming the session it left. Catches an unbounded join, which froze
/// the screen until the call in flight returned.
#[test]
fn finish_returns_before_blocked_job_is_released() -> Result<(), String> {
    let (gate, blocked) = sync_channel::<()>(1);
    let worker = Worker::start(false, move |_relay: &mut Relay| -> Outcome {
        // Returns when the test drops the gate, after `finish` has answered.
        match blocked.recv() {
            Ok(()) | Err(_) => Ok(Stop::EndTurn),
        }
    })
    .map_err(|cause| cause.to_string())?;
    let (answered_tx, answered) = sync_channel(1);
    let got = std::thread::scope(|owner| {
        let finisher = owner.spawn(move || answered_tx.send(worker.finish()));
        let got = answered.recv_timeout(ANSWERED);
        drop(gate);
        finisher
            .join()
            .map_err(|panic| crate::panic_text(&*panic))?
            .map_err(|cause| cause.to_string())?;
        Ok::<_, String>(got)
    })?;
    let why = got
        .map_err(|cause| format!("finish waited for the blocked job: {cause}"))?
        .ok_or("finish named nothing for a session it left behind")?;
    assert!(why.contains("did not stop"), "{why}");
    Ok(())
}

/// A session left at the bound is waited for once (larry#522): `finish` consumes the worker, so
/// its `drop` stops it again, and that second stop answers with the longest bound there is while
/// the job is still blocked. Catches a quit that waited the whole bound twice.
#[test]
fn sim_a_session_left_behind_is_never_waited_for_twice() -> Result<(), String> {
    let (gate, blocked) = sync_channel::<()>(1);
    let mut worker = Worker::start(false, move |_relay: &mut Relay| -> Outcome {
        // Returns when the test drops the gate, after the second stop has answered.
        match blocked.recv() {
            Ok(()) | Err(_) => Ok(Stop::EndTurn),
        }
    })
    .map_err(|cause| cause.to_string())?;
    let (answered_tx, answered) = sync_channel(2);
    let (first, second) = std::thread::scope(|owner| {
        let stopper = owner.spawn(move || {
            answered_tx.send(worker.stop_within(Duration::ZERO))?;
            answered_tx.send(worker.stop_within(Duration::MAX))
        });
        let first = answered.recv_timeout(ANSWERED);
        let second = answered.recv_timeout(ANSWERED);
        drop(gate);
        stopper
            .join()
            .map_err(|panic| crate::panic_text(&*panic))?
            .map_err(|cause| cause.to_string())?;
        Ok::<_, String>((first, second))
    })?;
    let why = first
        .map_err(|cause| format!("the first stop never answered: {cause}"))?
        .ok_or("the first stop named nothing for a session it left behind")?;
    assert!(why.contains("did not stop"), "{why}");
    assert_eq!(second, Ok(None), "the second stop waits for nothing");
    Ok(())
}

/// Quit gives the screen back before it waits on the session (larry#522): the job ends only once
/// the screen is restored, so a wait that came first would leave it behind and name it.
#[test]
fn sim_quit_restores_the_screen_before_it_waits_on_the_session() -> Result<(), String> {
    let (restored, screen) = sync_channel::<()>(1);
    let worker = Worker::start(false, move |_relay: &mut Relay| -> Outcome {
        match screen.recv() {
            Ok(()) => Ok(Stop::EndTurn),
            Err(_closed) => Ok(Stop::Cancelled),
        }
    })
    .map_err(|cause| cause.to_string())?;
    let (left, why) = super::super::close(|| restored.send(()), Some(worker));
    left.map_err(|cause| cause.to_string())?;
    assert_eq!(why, None, "the session ended once the screen was back");
    Ok(())
}

/// A session that ends its turn says `Ended::Done` once and nothing after it, and its `finish`
/// names no panic; a session that panics before its first event is reaped by `finish`, which
/// names the panic, so a quit with a broken session reports it as `TuiError::Session`.
#[test]
fn sim_tui_worker_finish_names_a_panic_and_only_a_panic() -> Result<(), String> {
    let mut clean = Worker::start(true, |relay: &mut Relay| -> Outcome {
        relay.message("all good");
        Ok(Stop::EndTurn)
    })
    .map_err(|cause| cause.to_string())?;
    assert_eq!(
        clean.wait(PATIENCE),
        Some(Event::Said(String::from("all good")))
    );
    assert_eq!(clean.wait(PATIENCE), Some(Event::Ended(Ended::Done)));
    assert_eq!(clean.wait(PATIENCE), None, "a clean end adds no failure");
    assert_eq!(clean.finish(), None, "a clean session names no panic");

    let broken = Worker::start(false, |_relay: &mut Relay| -> Outcome {
        assert!(!std::hint::black_box(true), "the step broke before a word");
        Ok(Stop::EndTurn)
    })
    .map_err(|cause| cause.to_string())?;
    let why = broken
        .finish()
        .ok_or("finish named no panic for a session that panicked")?;
    assert_eq!(
        why,
        "the session stopped on a panic: the step broke before a word"
    );
    let quit = TuiError::Session(why);
    assert_eq!(
        quit.to_string(),
        "session: the session stopped on a panic: the step broke before a word"
    );
    assert!(
        std::error::Error::source(&quit).is_none(),
        "a panic has no source error"
    );
    Ok(())
}
