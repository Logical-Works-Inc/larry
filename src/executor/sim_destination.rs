//! Which door refuses a stored route that points inside this host's network (larry#627).
//! Source: CWE-918 (server-side request forgery). Requirement proved: only a remote door
//! refuses it, typed and before the key is read; the local door goes on to the key.

use std::error::Error;

use super::sim_tree::{scratch, settings};
use super::{ExecError, Route, Settings};
use crate::model::{Draft, Kind, RouteError, env_route};

/// The choice behind the door: the store and settings faults of `select_for` (larry#635).
#[path = "sim_route_select.rs"]
mod choice;

/// A stored route to `url`, checked as `larry route add` checks it.
fn stored(url: &str) -> Result<Route, RouteError> {
    Route::new(&Draft {
        id: "inward",
        kind: Kind::OpenAiChat,
        base_url: url,
        model: "model-1",
        key_env: "LARRY_KEY_X",
        temperature: None,
        request_bytes: None,
        residency: Some("CA"),
        prompt: None,
        describe: "",
    })
}

#[test]
fn sim_only_a_remote_door_refuses_a_private_destination() -> Result<(), Box<dyn Error>> {
    let state = scratch("destination-door")?;
    let local = settings(&state, None)?;
    let directory = state.to_string_lossy().into_owned();
    let path = std::env::var("PATH")?;
    let key = crate::executor::sim_tree::key_file(&state)?
        .display()
        .to_string();
    let remote = Settings::remote_from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(directory.clone()),
        "PATH" => Some(path.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        _ => None,
    })?;
    for (url, private) in [
        ("https://10.0.0.1/v1", true),
        ("https://vault.internal/v1", true),
        ("https://gateway.example/v1", false),
    ] {
        let route = stored(url)?;
        let refused = matches!(
            remote.model_config(&route),
            Err(ExecError::Route(RouteError::PrivateDestination { .. }))
        );
        assert_eq!(refused, private, "{url}: remote");
        assert!(
            !matches!(local.model_config(&route), Err(ExecError::Route(_))),
            "{url}: local"
        );
    }
    Ok(())
}

/// Which calls judge every dialled address (larry#510): only a stored route on a remote
/// door. The local door and the operator's `env` route dial what they resolve.
#[test]
fn sim_only_a_remote_stored_route_judges_its_answers() -> Result<(), Box<dyn Error>> {
    let state = scratch("destination-judged")?;
    let directory = state.to_string_lossy().into_owned();
    let path = std::env::var("PATH")?;
    let key = crate::executor::sim_tree::key_file(&state)?
        .display()
        .to_string();
    let read = move |name: &str| match name {
        "LARRY_STATE_DIR" => Some(directory.clone()),
        "PATH" => Some(path.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        "LARRY_KEY_X" | "LARRY_MODEL_KEY" => Some(String::from("sim-key")),
        "LARRY_MODEL_URL" => Some(String::from("https://gateway.example/v1")),
        "LARRY_MODEL" => Some(String::from("model-1")),
        _ => None,
    };
    let operator = env_route(&read)?.ok_or("the environment declares a route")?;
    let stored = stored("https://gateway.example/v1")?;
    let local = Settings::from_env(read.clone())?;
    let remote = Settings::remote_from_env(read)?;
    for (door, route, judged) in [
        (&remote, &stored, true),
        (&remote, &operator, false),
        (&local, &stored, false),
        (&local, &operator, false),
    ] {
        assert_eq!(
            door.model_config(route)?.is_public_only(),
            judged,
            "local {}: stored {}",
            door.is_local(),
            route.is_stored()
        );
    }
    Ok(())
}
