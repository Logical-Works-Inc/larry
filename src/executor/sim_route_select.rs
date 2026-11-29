//! Adversarial simulations of the route a briefed task sends its model calls to
//! (larry#635): a real ledger holds the rows, then each row, table, policy and
//! setting is damaged the way a broken disk, a hand-edited store, a second tenant
//! or a hostile environment damages it. Requirement: no byte leaves for a route the
//! tenant did not choose and may not use. Sources: ADR 0039, ADR 0117, ADR 0131,
//! CWE-200 (a key sent to another tenant's host), CWE-636 (failing open).

use std::collections::BTreeMap;

use lgwks_deps::storefront::rusqlite;
use lgwks_std::json::Value;
use lgwks_std::seeded::Seeded;

use crate::executor::route_select::select_for;
use crate::executor::routes::tenant_text;
use crate::executor::sim_tree::{Scratch, scratch};
use crate::executor::{ExecError, Ledger};
use crate::model::{Draft, Kind, ModelError, Route, RouteError, Selection};
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The settings one selection reads; every other variable is unset.
type Environment = BTreeMap<&'static str, String>;

/// A choice as the sealed record names it (route id and method), or the route refusal.
type Choice = Result<(String, String), RouteError>;

/// Every drawn world against a reference model; a build with a ranker orders the
/// survivors by score, which the model does not.
#[cfg(not(feature = "rerank"))]
#[path = "sim_route_select_reference.rs"]
mod reference_model;

/// A ledger in its own state directory and the tenant it selects by default.
fn store(label: &str) -> Result<(Scratch, Ledger, String), SimError> {
    let directory = scratch(label)?;
    let ledger = Ledger::open(&directory)?;
    let tenant = tenant_text(&ledger, &directory, &|_| None)?;
    Ok((directory, ledger, tenant))
}

/// A route of `tenant` over `id`, declaring `residency`, with its own key variable.
fn route(tenant: &str, id: &str, residency: Option<&str>) -> Result<Route, RouteError> {
    let key_env = format!("{}MAIN", crate::model::tenant_namespace(tenant));
    Route::new(&Draft {
        id,
        kind: Kind::OpenAiChat,
        base_url: "https://gateway.test:9/v1",
        model: "mock-model",
        key_env: key_env.as_str(),
        temperature: None,
        request_bytes: None,
        residency,
        prompt: None,
        describe: "a test route",
    })
}

/// The environment route's three required settings.
fn environment_route(settings: &mut Environment) {
    settings.insert("LARRY_MODEL_URL", String::from("https://env.test:9/v1"));
    settings.insert("LARRY_MODEL", String::from("env-model"));
    settings.insert("LARRY_MODEL_KEY", String::from("unit-key"));
}

/// `select_for` over this ledger and these settings, with no ranking text.
fn ask(
    ledger: &Ledger,
    directory: &Scratch,
    named: Option<&str>,
    settings: &Environment,
) -> Result<Selection, ExecError> {
    select_for(ledger, directory, named, None, &|name: &str| {
        settings.get(name).cloned()
    })
}

/// The choice or route refusal a selection ended in; any other error fails the test.
fn choice(result: Result<Selection, ExecError>) -> Result<Choice, SimError> {
    match result {
        Ok(selection) => {
            let seal = selection.seal();
            let method = seal
                .get("method")
                .and_then(Value::as_str)
                .ok_or(SimError::Missing("the sealed method"))?;
            Ok(Ok((selection.route().id().to_owned(), method.to_owned())))
        }
        Err(ExecError::Route(refusal)) => Ok(Err(refusal)),
        Err(other) => Err(SimError::Exec(other)),
    }
}

/// The route id and method of a choice made by name.
fn named_pair(id: &str) -> (String, String) {
    (id.to_owned(), String::from("named"))
}

/// Each fault of the store or the settings is its own typed refusal, and a named
/// route that is whole never reads the broken environment beside it.
#[test]
fn sim_select_for_gives_every_route_fault_its_exact_refusal() -> TestResult {
    let (directory, ledger, tenant) = store("select-faults")?;
    let mut settings = Environment::new();

    // Nothing stored and nothing in the environment: there is nowhere to send.
    assert_eq!(
        choice(ask(&ledger, &directory, None, &settings))?,
        Err(RouteError::NoRoute),
        "an empty table"
    );
    ledger.put_route(&tenant, &route(&tenant, "main", Some("US"))?, false)?;
    assert_eq!(
        choice(ask(&ledger, &directory, Some("ghost"), &settings))?,
        Err(RouteError::NoSuchId {
            id: String::from("ghost")
        }),
        "a name nothing has never falls through to a stored route"
    );

    // A broken environment is never read beside a whole named route, and is a typed
    // refusal when the environment is all there is to read.
    environment_route(&mut settings);
    settings.insert("LARRY_MODEL_KIND", String::from("bogus"));
    assert_eq!(
        choice(ask(&ledger, &directory, Some("main"), &settings))?,
        Ok(named_pair("main"))
    );
    let broken = ask(&ledger, &directory, Some("ghost"), &settings);
    assert!(
        matches!(
            broken,
            Err(ExecError::ModelConfig(ModelError::BadRoute(
                RouteError::BadKind
            )))
        ),
        "{broken:?}"
    );
    settings.clear();

    // A knob that does not parse refuses before any route is chosen.
    for (variable, value, want) in [
        ("LARRY_RESIDENCY", "ca;DROP", RouteError::BadResidencyRule),
        ("LARRY_ROUTE_RANK_SECONDS", "0", RouteError::BadRankSeconds),
        (
            "LARRY_ROUTE_RANK_SECONDS",
            "18446744073709551616",
            RouteError::BadRankSeconds,
        ),
    ] {
        settings.insert(variable, String::from(value));
        assert_eq!(
            choice(ask(&ledger, &directory, Some("main"), &settings))?,
            Err(want),
            "{variable}={value}"
        );
        settings.clear();
    }

    // A tenant name that is no name, and a second tenant naming this one's route.
    settings.insert("LARRY_TENANT", String::from("../other"));
    let bad = ask(&ledger, &directory, Some("main"), &settings);
    assert!(
        matches!(bad, Err(ExecError::BadTenant { ref value }) if value == "../other"),
        "{bad:?}"
    );
    settings.insert("LARRY_TENANT", String::from("other"));
    assert_eq!(
        choice(ask(&ledger, &directory, Some("main"), &settings))?,
        Err(RouteError::NoSuchId {
            id: String::from("main")
        }),
        "another tenant's route is no route of this tenant"
    );
    settings.clear();

    // The stored policy refuses the chosen route, declared outside it or not at all.
    ledger.set_residency(&tenant, &[String::from("CA")])?;
    for declared in [Some("US"), None] {
        ledger.put_route(&tenant, &route(&tenant, "main", declared)?, false)?;
        assert_eq!(
            choice(ask(&ledger, &directory, Some("main"), &settings))?,
            Err(RouteError::ResidencyNotAllowed {
                route: String::from("main"),
                residency: declared.map(str::to_owned),
                allowed: vec![String::from("CA")],
            }),
            "declared {declared:?}"
        );
    }
    ledger.clear_residency(&tenant)?;
    store_damage(&ledger, &directory, &tenant)
}

/// A route outside the stored policy gives way to the next one the tenant may use, in
/// whatever order the table holds them; with none left the default is named (larry#743).
#[test]
fn sim_a_stored_policy_filters_before_the_choice() -> TestResult {
    for seed in 0..32 {
        let mut rng = Seeded::from_seed(seed);
        let (directory, ledger, tenant) = store("select-policy-filter")?;
        let outside = [Some("US"), Some("DE"), None];
        let drawn = outside
            .get(rng.index(outside.len())?)
            .copied()
            .ok_or(SimError::Missing("a drawn country"))?;
        // The default is the first or the second id, so table order never decides.
        let (default, other) = if rng.index(2)? == 0 {
            ("alpha", "beta")
        } else {
            ("beta", "alpha")
        };
        ledger.put_route(&tenant, &route(&tenant, default, drawn)?, true)?;
        ledger.put_route(&tenant, &route(&tenant, other, Some("CA"))?, false)?;
        ledger.set_residency(&tenant, &[String::from("CA")])?;
        let settings = Environment::new();
        assert_eq!(
            choice(ask(&ledger, &directory, None, &settings))?,
            Ok((other.to_owned(), String::from("sole"))),
            "seed {seed}: the next route the tenant may use"
        );
        let refusal = Err(RouteError::ResidencyNotAllowed {
            route: default.to_owned(),
            residency: drawn.map(str::to_owned),
            allowed: vec![String::from("CA")],
        });
        assert_eq!(
            choice(ask(&ledger, &directory, Some(default), &settings))?,
            refusal,
            "seed {seed}: a name is never replaced"
        );
        ledger.put_route(&tenant, &route(&tenant, other, drawn)?, false)?;
        assert_eq!(
            choice(ask(&ledger, &directory, None, &settings))?,
            refusal,
            "seed {seed}: nothing is left, so the default is named"
        );
    }
    Ok(())
}

/// A row edited in the store (another tenant's key variable, then damage) and a lost
/// table, each refused typed; the repaired row between them resolves.
fn store_damage(ledger: &Ledger, directory: &Scratch, tenant: &str) -> TestResult {
    let settings = Environment::new();
    let foreign = format!("{}MAIN", crate::model::tenant_namespace("other"));
    // A second writer of the same file, as a hand edit or another process is one.
    let editor = rusqlite::Connection::open(directory.join("executor.db"))?;
    editor.execute("UPDATE routes SET key_env = ?1", rusqlite::params![foreign])?;
    assert_eq!(
        choice(ask(ledger, directory, Some("main"), &settings))?,
        Err(RouteError::KeyEnvNotThisTenants {
            variable: foreign,
            prefix: crate::model::tenant_namespace(tenant),
        }),
        "a key of another tenant is never sent to this route's host"
    );
    for (damage, cause) in [
        ("UPDATE routes SET kind = 'bogus'", None),
        (
            "UPDATE routes SET kind = 'openai-chat', describe = printf('%.*c', 1025, 'x')",
            Some(RouteError::BadDescribe),
        ),
        (
            "UPDATE routes SET describe = '', request_bytes = -1",
            Some(RouteError::BadRequestBytes),
        ),
    ] {
        editor.execute(damage, [])?;
        assert_eq!(
            choice(ask(ledger, directory, Some("main"), &settings))?,
            Err(RouteError::Damaged {
                id: String::from("main"),
                cause: cause.map(Box::new),
            }),
            "{damage}"
        );
    }

    editor.execute(
        "UPDATE routes SET request_bytes = 65536, key_env = ?1",
        rusqlite::params![format!("{}MAIN", crate::model::tenant_namespace(tenant))],
    )?;
    assert_eq!(
        choice(ask(ledger, directory, Some("main"), &settings))?,
        Ok(named_pair("main")),
        "the repaired row resolves"
    );
    // A lost table is a store fault, never a tenant with no routes and no policy.
    for table in ["tenant_residency", "routes"] {
        editor.execute(&format!("DROP TABLE {table}"), [])?;
        let lost = ask(ledger, directory, Some("main"), &settings);
        assert!(matches!(lost, Err(ExecError::Sql(_))), "{table}: {lost:?}");
    }
    Ok(())
}
