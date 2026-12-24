//! The rig of the turn loop's simulations: one turn driven against the scripted gateway with
//! a fence that runs every effect, since the loop's own behaviour is under test there and the
//! gate's refusals are `sim_session_intents`'s.

use lgwks_std::json::Value;

use super::super::super::command::Place;
use super::super::super::gate::steps::{Reach, Spec};
use super::super::super::rlimit::CommandLimits;
use super::super::super::session::Approval;
use super::super::super::sim_gateway::{Reply, Scripted, StubGateway, TestResult};
use super::super::super::sim_tree::scratch;
use super::super::super::{ExecError, Ledger, Settings};
use super::super::{Bench, Fence, Steps, Turn};
use crate::model::{ModelClient, ModelConfig};

/// A fence that runs every effect.
struct Ungated;

impl<'env> Fence<'env> for Ungated {
    fn reach<R: 'env>(
        &mut self,
        _spec: Spec,
        work: impl FnOnce() -> Result<R, ExecError> + 'env,
    ) -> Result<Reach<R>, ExecError> {
        work().map(Reach::Ran)
    }
}

/// What one driven turn left behind.
pub(super) struct Driven {
    /// What the turn returned.
    pub(super) steps: Result<Steps, ExecError>,
    /// What the person saw and answered.
    pub(super) observer: Scripted,
    /// Every request the gateway answered, in order.
    pub(super) requests: Vec<Value>,
}

/// Runs one turn of `replies` against the stub gateway, the person answering as
/// `observer`, in a fresh state directory over a work directory `setup` fills.
/// `extra` variables override the table the settings and the model read.
pub(super) fn drive_with(
    label: &str,
    replies: Vec<Reply>,
    mut observer: Scripted,
    extra: &[(&str, &str)],
    setup: impl FnOnce(&std::path::Path) -> TestResult<()>,
) -> TestResult<Driven> {
    let root = scratch(label)?;
    let state = root.join("state");
    let work = root.join("work");
    std::fs::create_dir_all(&work)?;
    setup(&work)?;
    let gateway = StubGateway::bind()?;
    let mut environment: Vec<(String, String)> = extra
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    let state_text = state.to_str().ok_or("the state directory is not text")?;
    for (name, value) in [
        ("LARRY_STATE_DIR", state_text),
        ("PATH", "/usr/bin:/bin"),
        ("LARRY_MODEL_KEY", "sim-turn"),
        ("LARRY_MODEL_URL", gateway.url()),
        ("LARRY_MODEL", "sim-turn"),
        ("LARRY_MODEL_ATTEMPTS", "1"),
        (
            "LARRY_JOURNAL_KEY_FILE",
            crate::executor::sim_tree::key_file(&state)?
                .to_str()
                .ok_or("the key file is not text")?,
        ),
    ] {
        environment.push((name.to_owned(), value.to_owned()));
    }
    let read = move |name: &str| {
        environment
            .iter()
            .find(|entry| entry.0.as_str() == name)
            .map(|entry| entry.1.clone())
    };
    let settings = Settings::from_env(read.clone())?;
    let client = ModelClient::new(
        ModelConfig::from_env(read)?,
        crate::runtime::live_clock().map_err(|cause| format!("clock: {cause}"))?,
        |_| false,
    );
    let ledger = Ledger::open(&state)?;
    let turn = Turn {
        bench: Bench {
            client: &client,
            settings: &settings,
            ledger: &ledger,
            limits: CommandLimits::SHIPPED,
            task_id: "sim-turn",
            tenant: "sim-turn-tenant",
            place: Place::Open(&work),
        },
        session: "sim-turn-session",
        island: None,
        origin: &work,
        redactor: settings.redactor(&ledger)?,
        template: None,
        skills: String::new(),
        observer: &mut observer,
    };
    let (steps, requests) =
        gateway.serve_while(replies, || Ok(turn.run("a simulated task", &mut Ungated)))?;
    Ok(Driven {
        steps,
        observer,
        requests,
    })
}

/// [`drive_with`] for a run that must not fail, with the default environment.
pub(super) fn drive(
    label: &str,
    replies: Vec<Reply>,
    approvals: Vec<Approval>,
    setup: impl FnOnce(&std::path::Path) -> TestResult<()>,
) -> TestResult<(Steps, Scripted, usize)> {
    let driven = drive_with(label, replies, Scripted::new(approvals), &[], setup)?;
    Ok((driven.steps?, driven.observer, driven.requests.len()))
}
