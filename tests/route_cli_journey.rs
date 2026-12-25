//! Journeys of the per-tenant route table (larry#201) as an operator lives them:
//! `larry route add` stores where a tenant's model calls go, `larry exec` sends
//! a briefed task there, and the sealed report names the route, the gateway's
//! host and the residency it ran under. Every run drives the shipped binary with
//! a cleared environment against the seeded mock model endpoint, so no test
//! makes a paid model call.
//!
//! Source: the Director's 2026-11-14 ruling that routing is a semantic feature
//! of the end user, not a compiled-in choice; the product rule that customer
//! data never takes a path to a host outside the tenant's residency, so the
//! residency a run used is sealed in its receipt; RFC 6750 section 2.1 (the
//! bearer key travels only in the `Authorization` header); POSIX exit status.
//! Requirement proved: two tenants running at once each reach their own gateway
//! with their own key and each receipt names its own route; an unknown route, no
//! route and an unset key variable send nothing; a key is never stored; a repo
//! file cannot redirect a tenant; a keyed retry answers with the route it sealed.

use crate::route_journey;
use crate::route_tenant;

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::process::Output;

use lgwks_deps::storefront::rusqlite::Connection;
use lgwks_std::json::{self, Value, json};
use route_journey::json_at::At;
use route_journey::larry_cli::stderr_of;
#[cfg(unix)]
use route_journey::mock_model::Fault;
use route_journey::mock_model::{Config, run};
#[cfg(unix)]
use route_journey::origin::commit_all;
use route_journey::origin::{TempDir, fixture};
use route_journey::route_key::key_env;
#[cfg(unix)]
use route_journey::sealed_report::{flag_of, report_of};
use route_journey::{TestResult, host_of, larry_route};
use route_tenant::Tenant;

/// Two tenants who both call their route `main` run at once. Each report's
/// authored record names the route id, its own model, its own gateway's host and
/// its own residency; each gateway saw only its own tenant's model and key; no
/// report carries a key or the name of a key variable.
#[cfg(unix)]
#[test]
fn two_tenants_at_once_each_receipt_names_its_own_route_and_host() -> TestResult {
    let (state_a, origin_a) = fixture()?;
    let (state_b, origin_b) = fixture()?;
    run(Config::seeded(1), |mock_a| {
        run(Config::seeded(2), |mock_b| -> TestResult {
            let one = Tenant::standard(&state_a, &origin_a, mock_a);
            let two = Tenant {
                model: "model-b",
                residency: "DE",
                suffix: "B",
                key: "secret-b",
                ..Tenant::standard(&state_b, &origin_b, mock_b)
            };
            one.add_route("main")?;
            two.add_route("main")?;
            let (task_one, task_two) = (one.briefed(None, None)?, two.briefed(None, None)?);
            let (child_one, child_two) = (one.start(&task_one, &[])?, two.start(&task_two, &[])?);
            let (out_one, out_two) = std::thread::scope(|scope| {
                let first = scope.spawn(move || child_one.wait_with_output());
                let second = scope.spawn(move || child_two.wait_with_output());
                (first.join(), second.join())
            });
            let Ok(waited_one) = out_one else {
                return Err("tenant one panicked".into());
            };
            let Ok(waited_two) = out_two else {
                return Err("tenant two panicked".into());
            };
            let (out_one, out_two) = (waited_one?, waited_two?);
            one.assert_sealed_under(&out_one, "main")?;
            two.assert_sealed_under(&out_two, "main")?;
            assert_ne!(
                host_of(mock_a),
                host_of(mock_b),
                "the two tenants reached two different gateways"
            );
            Ok(())
        })
    })
}

/// A task naming a route the tenant does not have is refused before any byte
/// leaves the host, with the id named, even though the tenant has a default: a
/// typo never falls through to it.
#[cfg(unix)]
#[test]
fn an_unknown_route_is_refused_and_the_mock_counts_zero_requests() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(3), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        tenant.add_route("main")?;
        let output = tenant.exec(&tenant.briefed(Some("typo"), None)?)?;
        assert!(!output.status.success(), "an unknown route fails the task");
        assert!(
            stderr_of(&output).contains("no route has the id typo"),
            "the refusal names the id: {}",
            stderr_of(&output)
        );
        assert_eq!(mock.served(), 0, "nothing reached the gateway");
        Ok(())
    })
}

/// With no stored route and no `LARRY_MODEL_*` environment, a briefed task is
/// refused naming `larry route add` and sends nothing, while a task with no
/// brief never reaches a model and runs. Bug caught: a compiled-in default
/// gateway that quietly takes the prompt.
#[cfg(unix)]
#[test]
fn no_route_refuses_a_brief_task_and_runs_a_task_without_one() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(4), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        let refused = tenant.exec(&tenant.briefed(None, None)?)?;
        assert!(
            !refused.status.success(),
            "a briefed task with no route fails"
        );
        assert!(
            stderr_of(&refused).contains("larry route add"),
            "the refusal says how to add a route: {}",
            stderr_of(&refused)
        );
        assert_eq!(mock.served(), 0, "nothing reached any gateway");
        let plain = json!({
            "repo": origin.path().display().to_string(),
            "base": "HEAD",
            "acceptance": [["true"]],
        })
        .to_string();
        let ran = tenant.exec(&plain)?;
        assert!(
            flag_of(&report_of(&ran)?, "accepted")?,
            "a task with no brief needs no route: {}",
            stderr_of(&ran)
        );
        Ok(())
    })
}

/// Whether `haystack` holds `needle` as a run of bytes.
fn holds(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// A route is added, listed, resolved and removed through the binary; the key
/// sits in the child's environment while the route is added, and no file in the
/// state directory holds a byte of it. Bug caught: a route store that keeps the
/// key it was given a name for.
#[test]
fn route_add_list_remove_round_trips_and_no_key_bytes_appear() -> TestResult {
    let state = TempDir::new()?;
    let secret = OsStr::new("topsecret-key-bytes");
    let key_env = key_env(state.path(), "ROUTE")?;
    let added = larry_route(
        state.path(),
        &[(&key_env, secret)],
        &[
            "add",
            "main",
            "--url",
            "https://gateway.test:8443/v1",
            "--model",
            "model-a",
            "--key-env",
            &key_env,
            "--residency",
            "CA",
            "--describe",
            "cheap drafts",
            "--default",
        ],
    )?;
    assert!(added.status.success(), "route add: {}", stderr_of(&added));
    let saved: Value = json::from_slice(&added.stdout)?;
    assert_eq!(
        saved.at("/key_env")?.as_str(),
        Some(key_env.as_str()),
        "route add prints the exact variable name to export"
    );
    assert_eq!(saved.at("/saved")?, &json!(true), "the add reports saved");
    let listed = larry_route(state.path(), &[], &["list", "--json"])?;
    let value: Value = json::from_slice(&listed.stdout)?;
    assert_eq!(
        value.at("/default")?.as_str(),
        Some("main"),
        "main is the default"
    );
    assert_eq!(
        value.at("/routes/0/host")?.as_str(),
        Some("gateway.test:8443"),
        "the listing shows the gateway's host and port"
    );
    assert_eq!(
        value.at("/routes/0/key_env")?.as_str(),
        Some(key_env.as_str()),
        "the listing names the key's variable, not its value"
    );
    let text = larry_route(state.path(), &[], &["list"])?;
    assert!(
        String::from_utf8_lossy(&text.stdout).contains("\tCA\tdefault"),
        "the plain listing marks the default and its residency"
    );
    let mut files = 0_u32;
    for entry in fs::read_dir(state.path())? {
        let path = entry?.path();
        if path.is_file() {
            files = files.saturating_add(1);
            assert!(
                !holds(&fs::read(&path)?, secret.as_encoded_bytes()),
                "{} must hold no byte of the key",
                path.display()
            );
        }
    }
    assert!(
        files > 0,
        "the store is on disk, so the scan looked at something"
    );
    for output in [&listed, &text] {
        assert!(
            !holds(&output.stdout, secret.as_encoded_bytes()),
            "no listing shows the key"
        );
    }
    let removed = larry_route(state.path(), &[], &["remove", "main"])?;
    assert!(
        removed.status.success(),
        "route remove: {}",
        stderr_of(&removed)
    );
    let after = larry_route(state.path(), &[], &["resolve"])?;
    assert!(
        !after.status.success(),
        "with the route gone nothing resolves"
    );
    assert!(
        stderr_of(&after).contains("no model route"),
        "the refusal says there is no route: {}",
        stderr_of(&after)
    );
    Ok(())
}

/// A keyed task is run, the tenant then makes another route its default, and the
/// same document is sent again as a fresh process after a restart. The retry
/// answers with the bytes the first run sealed, naming the first route, and the
/// gateway serves nothing more.
#[cfg(unix)]
#[test]
fn a_keyed_retry_after_restart_seals_the_same_route() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(5), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        tenant.add_route("main")?;
        let task = tenant.briefed(None, Some("retry-me"))?;
        let first = tenant.exec(&task)?;
        tenant.assert_sealed_under(&first, "main")?;
        let served = mock.served();
        tenant.add_route("other")?;
        let retry = tenant.exec(&task)?;
        assert_eq!(
            retry.stdout, first.stdout,
            "the retry answers with the sealed bytes of the first run"
        );
        assert_eq!(mock.served(), served, "the retry reached no gateway");
        Ok(())
    })
}

/// A repository can carry any file it likes; none of them is a route. The origin
/// gains a commit holding decoy route files that point at a dead address, and the
/// task, run from an empty state directory with an empty environment, still goes
/// to the tenant's stored route.
#[cfg(unix)]
#[test]
fn a_route_runs_from_a_clean_directory() -> TestResult {
    let (state, origin) = fixture()?;
    fs::write(
        origin.path().join("routes.toml"),
        "url = \"http://127.0.0.1:1/v1\"\nmodel = \"decoy\"\n",
    )?;
    fs::write(
        origin.path().join(".env"),
        "LARRY_MODEL_URL=http://127.0.0.1:1/v1\nLARRY_MODEL=decoy\nLARRY_MODEL_KEY=decoy\n",
    )?;
    commit_all(origin.path(), "decoy route files")?;
    run(Config::seeded(6), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        tenant.add_route("main")?;
        let output = tenant.exec(&tenant.briefed(None, None)?)?;
        tenant.assert_sealed_under(&output, "main")
    })
}

/// A route names a key variable the child does not have: the task is refused
/// naming the variable (never a value) and sends nothing.
#[cfg(unix)]
#[test]
fn a_route_whose_key_variable_is_unset_is_refused_naming_it() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(7), |mock| -> TestResult {
        let tenant = Tenant {
            suffix: "UNSET",
            key: "",
            ..Tenant::standard(&state, &origin, mock)
        };
        tenant.add_route("main")?;
        let output = tenant.exec(&tenant.briefed(None, None)?)?;
        assert!(
            !output.status.success(),
            "an unset key variable fails the task"
        );
        assert!(
            stderr_of(&output).contains(&key_env(state.path(), "UNSET")?),
            "the refusal names the variable: {}",
            stderr_of(&output)
        );
        assert_eq!(mock.served(), 0, "nothing reached the gateway");
        Ok(())
    })
}

/// A tenant's route is data, so it cannot make the executor send a secret the
/// operator never set aside for routes. `larry route add` naming the operator's
/// `LARRY_MODEL_KEY`, a cloud token or the bare prefix is refused (exit 1) naming
/// the `LARRY_KEY_` rule and never the value, nothing is stored, and a task
/// naming that route afterwards is refused with the operator's secrets in the
/// child's environment: the gateway counts zero requests and sees no
/// `Authorization` header. Bug caught: a stored `--key-env GH_TOKEN` whose value
/// is sent as the bearer token to the tenant's chosen host (CWE-200).
#[cfg(unix)]
#[test]
fn a_stored_route_cannot_name_a_variable_outside_its_namespace() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(9), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        let url = format!("http://{}/v1", host_of(mock));
        let secret = OsStr::new("operator-secret-bytes");
        for variable in ["LARRY_MODEL_KEY", "GH_TOKEN", "LARRY_KEY_"] {
            let refused = larry_route(
                state.path(),
                &[(variable, secret)],
                &[
                    "add",
                    "x",
                    "--url",
                    &url,
                    "--model",
                    "model-a",
                    "--key-env",
                    variable,
                    "--residency",
                    "CA",
                    "--default",
                ],
            )?;
            assert_eq!(
                refused.status.code(),
                Some(1),
                "{variable} is refused: {}",
                stderr_of(&refused)
            );
            assert!(
                stderr_of(&refused).contains("must start with LARRY_KEY_"),
                "{variable}: the refusal names the namespace: {}",
                stderr_of(&refused)
            );
            assert!(
                !holds(stderr_of(&refused).as_bytes(), secret.as_encoded_bytes()),
                "{variable}: the refusal shows no value"
            );
        }
        let stored = larry_route(state.path(), &[], &["list"])?;
        assert!(stored.stdout.is_empty(), "no refused route was stored");
        let task = tenant.briefed(Some("x"), None)?;
        let output = tenant.exec_with(
            &task,
            &[
                ("LARRY_MODEL_KEY", secret),
                ("GH_TOKEN", secret),
                ("LARRY_KEY_", secret),
            ],
        )?;
        assert!(!output.status.success(), "a route nobody stored fails");
        assert!(
            stderr_of(&output).contains("no route has the id x"),
            "the task names no stored route: {}",
            stderr_of(&output)
        );
        assert_eq!(mock.served(), 0, "nothing reached the gateway");
        assert!(
            mock.authorizations().is_empty(),
            "no bearer header left the host"
        );
        Ok(())
    })
}

/// A tenant's route may name only its own `LARRY_KEY_<TAG>_*` variable: A's add
/// naming B's variable is refused typed and stores nothing, and a task naming it
/// sends nothing even with B's key in the child's environment (CWE-200, larry#328).
#[test]
fn a_route_cannot_name_another_tenants_key_variable() -> TestResult {
    let (state_a, origin_a) = fixture()?;
    let state_b = TempDir::new()?;
    run(Config::seeded(10), |mock| -> TestResult {
        let tenant = Tenant::standard(&state_a, &origin_a, mock);
        let theirs = key_env(state_b.path(), "A")?;
        let url = format!("http://{}/v1", host_of(mock));
        let mut args = vec!["add", "steal", "--url", url.as_str()];
        args.extend(["--model", "model-a", "--key-env", theirs.as_str()]);
        args.extend(["--residency", "CA", "--default"]);
        let refused = larry_route(state_a.path(), &[], &args)?;
        let named = stderr_of(&refused);
        assert_eq!(refused.status.code(), Some(1), "refused: {named}");
        assert!(named.contains(&theirs), "the refusal names it: {named}");
        assert!(named.contains("must start with LARRY_KEY_"), "{named}");
        let stored = larry_route(state_a.path(), &[], &["list"])?;
        assert!(stored.stdout.is_empty(), "nothing was stored");
        let secret = OsStr::new("tenant-bs-secret-bytes");
        let task = tenant.briefed(Some("steal"), None)?;
        let output = tenant.exec_with(&task, &[(theirs.as_str(), secret)])?;
        assert!(!output.status.success(), "a route nobody stored fails");
        assert_eq!(mock.served(), 0, "nothing reached the gateway");
        assert!(mock.authorizations().is_empty(), "no header left the host");
        let shown = stderr_of(&output);
        assert!(!holds(shown.as_bytes(), secret.as_encoded_bytes()));
        Ok(())
    })
}

/// Rewrites every route row's key variable in `state`'s store, the way a row
/// stored before the tenant binding, or a saboteur with the file, leaves it.
fn set_key_env(state: &Path, name: &str) -> Result<(), Box<dyn Error>> {
    Connection::open(state.join("executor.db"))?
        .execute("UPDATE routes SET key_env = ?1", [name])?;
    Ok(())
}

/// A route stored before the tenant binding names a variable no tenant tag
/// bounds: `larry route resolve` refuses it typed before the variable is read,
/// and a task that would use it sends nothing (larry#328).
#[test]
fn a_route_stored_before_the_binding_is_refused_at_resolve() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(11), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        tenant.add_route("main")?;
        set_key_env(state.path(), "LARRY_KEY_LEGACY")?;
        let secret = OsStr::new("legacy-secret-bytes");
        let resolved = larry_route(state.path(), &[("LARRY_KEY_LEGACY", secret)], &["resolve"])?;
        let named = stderr_of(&resolved);
        assert_eq!(resolved.status.code(), Some(1), "refused: {named}");
        assert!(named.contains("LARRY_KEY_LEGACY"), "{named}");
        let task = tenant.briefed(None, None)?;
        let output = tenant.exec_with(&task, &[("LARRY_KEY_LEGACY", secret)])?;
        assert!(!output.status.success(), "a task over it fails");
        for shown in [&named, &stderr_of(&output)] {
            assert!(!holds(shown.as_bytes(), secret.as_encoded_bytes()));
        }
        assert_eq!(mock.served(), 0, "nothing reached the gateway");
        assert!(mock.authorizations().is_empty(), "no header left the host");
        Ok(())
    })
}

/// Copies the one stored route `count` times under the ids `zz000` upward, the way an
/// edited or damaged store holds more rows than `route add` would ever write.
fn add_rows(state: &Path, count: u32) -> Result<(), Box<dyn Error>> {
    Connection::open(state.join("executor.db"))?.execute(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?1) \
         INSERT INTO routes (tenant, id, kind, base_url, key_env, model, temperature, \
         request_bytes, residency, describe, is_default, price_version, price_input, \
         price_output) SELECT tenant, printf('zz%03d', i), kind, base_url, key_env, model, \
         temperature, request_bytes, residency, describe, 0, price_version, price_input, \
         price_output FROM routes, n WHERE routes.id = 'main'",
        [count],
    )?;
    Ok(())
}

/// A tenant may hold 256 routes. A store that holds 257 is refused by `route list`,
/// `route list --json` and `route resolve`, naming the count, the bound and one route to
/// remove, with no row printed; a briefed task is refused the same way and sends nothing;
/// removing that route lists all 256 again. Bug caught: the listing silently dropping every
/// row past the bound, the default among them (larry#518).
#[cfg(unix)]
#[test]
fn a_store_past_the_route_bound_is_refused_naming_it() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(12), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        tenant.add_route("main")?;
        add_rows(state.path(), 256)?;
        for args in [&["list"][..], &["list", "--json"], &["resolve"]] {
            let refused = larry_route(state.path(), &[], args)?;
            let said = stderr_of(&refused);
            assert_eq!(refused.status.code(), Some(1), "{args:?}: {said}");
            assert!(refused.stdout.is_empty(), "{args:?}: no partial table");
            assert!(
                said.contains(
                    "this tenant holds 257 stored routes, past the bound of 256; \
                     remove one with `larry route remove zz255`"
                ),
                "{args:?}: {said}"
            );
        }
        let run = tenant.exec(&tenant.briefed(None, None)?)?;
        assert!(!run.status.success(), "a task over the store fails");
        assert!(
            stderr_of(&run).contains("holds 257 stored routes, past the bound of 256"),
            "{}",
            stderr_of(&run)
        );
        assert_eq!(mock.served(), 0, "nothing reached the gateway");
        let removed = larry_route(state.path(), &[], &["remove", "zz255"])?;
        assert!(removed.status.success(), "{}", stderr_of(&removed));
        let listed = larry_route(state.path(), &[], &["list"])?;
        assert!(listed.status.success(), "{}", stderr_of(&listed));
        let rows = String::from_utf8(listed.stdout)?;
        assert_eq!(
            rows.lines().count(),
            256,
            "every row at the bound is listed"
        );
        Ok(())
    })
}

/// Over a store of 257 routes, `route price`, `route add` (a held id made default, and a new
/// id), `route default` and a remove of an id the tenant does not hold each exit 1, print no
/// success line and leave `executor.db` byte for byte as it was. Bug caught: `route price`
/// writing the rate and then reporting the refusal (larry#671).
#[test]
fn a_store_past_the_route_bound_is_changed_by_no_refused_command() -> TestResult {
    let (state, origin) = fixture()?;
    run(Config::seeded(13), |mock| -> TestResult {
        let tenant = Tenant::standard(&state, &origin, mock);
        tenant.add_route("main")?;
        add_rows(state.path(), 256)?;
        let url = format!("http://{}/v1", host_of(mock));
        let variable = key_env(state.path(), "A")?;
        let add = |id: &'static str| {
            [
                "add",
                id,
                "--url",
                &url,
                "--model",
                "model-z",
                "--key-env",
                &variable,
                "--residency",
                "CA",
                "--default",
            ]
        };
        let database = state.path().join("executor.db");
        let before = fs::read(&database)?;
        let held = add("main");
        let fresh = add("fresh");
        let over = "holds 257 stored routes, past the bound of 256";
        for (args, says) in [
            (&["price", "main", "--in", "0.3", "--out", "1.2"][..], over),
            (&held[..], over),
            (&fresh[..], over),
            (&["default", "main"][..], over),
            (&["remove", "absent"][..], "absent"),
        ] {
            let refused = larry_route(state.path(), &[], args)?;
            let said = stderr_of(&refused);
            assert_eq!(refused.status.code(), Some(1), "{args:?}: {said}");
            assert!(refused.stdout.is_empty(), "{args:?}: no success line");
            assert!(said.contains(says), "{args:?}: {said}");
            assert!(
                fs::read(&database)? == before,
                "{args:?}: the store changed"
            );
            assert!(
                fs::metadata(state.path().join("executor.db-wal")).map_or(0, |log| log.len()) == 0,
                "{args:?}: a write was left in the log"
            );
        }
        Ok(())
    })
}

/// A briefed task over a fresh tenant whose gateway answers its first request
/// with `fault`; the exec child also gets `extra`. Returns its output and how
/// many requests the gateway served.
#[cfg(unix)]
fn under_fault(fault: Fault, extra: &[(&str, &OsStr)]) -> Result<(Output, u64), Box<dyn Error>> {
    let (state, origin) = fixture()?;
    let config = Config {
        script: vec![Some(fault)],
        ..Config::seeded(8)
    };
    run(config, |mock| {
        let tenant = Tenant::standard(&state, &origin, mock);
        tenant.add_route("main")?;
        let output = tenant.exec_with(&tenant.briefed(None, None)?, extra)?;
        mock.release_delayed();
        Ok((output, mock.served()))
    })
}

/// The model settings an operator exports still apply to a route's calls, and a
/// gateway's fault ends the task in a refusal sent once: a 401 whose message
/// carries escape bytes prints none of them, a reply slower than
/// `LARRY_MODEL_TIMEOUT_MS` times out and is not resent, and a reply padded the
/// way OpenRouter pads it is read.
#[cfg(unix)]
#[test]
fn a_route_keeps_the_model_settings_and_refuses_each_gateway_fault_once() -> TestResult {
    let (hostile, served) = under_fault(Fault::HostileRefusal { status: 401 }, &[])?;
    assert!(!hostile.status.success(), "a 401 fails the task");
    assert_eq!(served, 1, "a 401 is never retried");
    assert!(
        !stderr_of(&hostile).trim_end().chars().any(char::is_control),
        "no escape or bell reaches the terminal"
    );
    let timeout = OsStr::new("200");
    let (slow, served) = under_fault(Fault::Delay, &[("LARRY_MODEL_TIMEOUT_MS", timeout)])?;
    assert!(
        !slow.status.success(),
        "a gateway slower than the timeout fails"
    );
    assert_eq!(served, 1, "a timeout is never resent");
    let (padded, _) = under_fault(Fault::PaddedDone, &[])?;
    assert!(
        flag_of(&report_of(&padded)?, "accepted")?,
        "a padded reply is read: {}",
        stderr_of(&padded)
    );
    // larry#396: a reply cut at the token limit, or one with no content, refuses the task
    // naming why, and is never resent.
    for (fault, why) in [
        (Fault::Finish { reason: "length" }, "finish_reason length"),
        (Fault::EmptyContent, "reply is empty"),
    ] {
        let (cut, served) = under_fault(fault, &[])?;
        assert!(!cut.status.success(), "{fault:?} fails the task");
        assert!(
            stderr_of(&cut).contains(why),
            "{fault:?}: {}",
            stderr_of(&cut)
        );
        assert_eq!(served, 1, "{fault:?} is never resent");
    }
    Ok(())
}

/// One seeded run over the stored route `main`, and the gateway's trace hash.
#[cfg(unix)]
fn traced(state: &TempDir, origin: &TempDir, seed: u64) -> Result<String, Box<dyn Error>> {
    run(Config::seeded(seed), |mock| {
        let tenant = Tenant::standard(state, origin, mock);
        tenant.add_route("main")?;
        tenant.assert_sealed_under(&tenant.exec(&tenant.briefed(None, None)?)?, "main")?;
        Ok(mock.trace_hash())
    })
}

/// Deterministic: the same seed over the same tenant gives the gateway the same
/// requests and so one trace hash, and another seed gives another.
#[cfg(unix)]
#[test]
fn the_same_seed_over_a_route_replays_one_trace() -> TestResult {
    let (state, origin) = fixture()?;
    for seed in 0..4_u64 {
        let first = traced(&state, &origin, seed)?;
        assert_eq!(
            first,
            traced(&state, &origin, seed)?,
            "seed {seed}: one seed, one trace"
        );
        assert_ne!(
            first,
            traced(&state, &origin, seed.saturating_add(100))?,
            "seed {seed}: another seed, another trace"
        );
    }
    Ok(())
}
