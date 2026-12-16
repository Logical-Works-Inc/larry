//! The seeded reference model of the choice on a build with no ranker (larry#635):
//! every drawn world's choice, or its exact refusal, against one written from ADR 0039,
//! ADR 0117 and ADR 0131. Source: CWE-636 (failing open). Requirement proved: a filter
//! or a fallback never picks a route the tenant's rules refuse, and both residency rules
//! filter before the choice (larry#202, larry#743).

use std::collections::BTreeSet;

use lgwks_std::seeded::Seeded;

use super::{Choice, Environment, TestResult, ask, choice, environment_route, route, store};
use crate::model::RouteError;
use crate::sim_error::SimError;

/// The countries a route, a rule or a policy draws from.
const COUNTRIES: [&str; 3] = ["CA", "DE", "US"];

/// The route ids a table draws from, in the order the ledger reads them.
const IDS: [&str; 3] = ["alpha", "beta", "gamma"];

/// One drawn world: the stored routes, the default, the two residency rules and the
/// environment route.
struct World {
    /// Each stored route's id and declared country.
    routes: Vec<(&'static str, Option<&'static str>)>,
    /// The tenant's default route.
    default: Option<&'static str>,
    /// `LARRY_RESIDENCY`'s one country.
    rule: Option<&'static str>,
    /// The tenant's stored policy's one country.
    policy: Option<&'static str>,
    /// The environment's route, when it has one.
    environment: Option<EnvRoute>,
}

/// The environment's route, with the country it declares, if any.
#[derive(Clone, Copy)]
struct EnvRoute(Option<&'static str>);

/// One of `from`, or none.
fn draw(rng: &mut Seeded, from: &[&'static str]) -> Result<Option<&'static str>, SimError> {
    Ok(from.get(rng.index(from.len().saturating_add(1))?).copied())
}

/// The world one seed draws.
fn world(rng: &mut Seeded) -> Result<World, SimError> {
    let mut routes = Vec::new();
    let count = rng.index(IDS.len().saturating_add(1))?;
    for id in IDS.iter().copied().take(count) {
        routes.push((id, draw(rng, &COUNTRIES)?));
    }
    let ids: Vec<&'static str> = routes.iter().map(|&(id, _)| id).collect();
    let default = draw(rng, &ids)?;
    let environment = match rng.index(2)? {
        0 => None,
        _ => Some(EnvRoute(draw(rng, &COUNTRIES)?)),
    };
    Ok(World {
        routes,
        default,
        rule: draw(rng, &COUNTRIES)?,
        policy: draw(rng, &COUNTRIES)?,
        environment,
    })
}

/// The reference winner without a ranker, with its declared country, written from
/// ADR 0039, ADR 0117 and ADR 0131: a name wins; else both residency rules filter, a
/// sole survivor wins, else the surviving default, else the surviving environment route.
fn winner(
    world: &World,
    named: Option<&str>,
) -> Result<(&'static str, Option<&'static str>, &'static str), RouteError> {
    let admits = |country: Option<&str>| {
        [world.rule, world.policy]
            .into_iter()
            .flatten()
            .all(|allowed| country == Some(allowed))
    };
    // The environment is read only when the name, or the default, is not stored.
    let stored = named
        .or(world.default)
        .and_then(|id| world.routes.iter().find(|&&(held, _)| held == id));
    let environment = world.environment.filter(|_| stored.is_none());
    if let Some(name) = named {
        return match (stored, environment) {
            (Some(&(id, country)), _) => Ok((id, country, "named")),
            (None, Some(EnvRoute(country))) if name == "env" => Ok(("env", country, "environment")),
            (None, _) => Err(RouteError::NoSuchId {
                id: name.to_owned(),
            }),
        };
    }
    let eligible: Vec<(&'static str, Option<&'static str>)> = world
        .routes
        .iter()
        .copied()
        .filter(|&(_, country)| admits(country))
        .collect();
    let default = eligible
        .iter()
        .find(|&&(held, _)| world.default == Some(held));
    let fallback = environment.filter(|&EnvRoute(country)| admits(country));
    match (eligible.as_slice(), default, fallback) {
        (&[], _, Some(EnvRoute(country))) => Ok(("env", country, "environment")),
        (&[], _, None) if environment.is_none() && world.routes.is_empty() => {
            Err(RouteError::NoRoute)
        }
        (&[], _, None) => Err(RouteError::NoEligibleRoute),
        (&[(id, country)], _, _) => Ok((id, country, "sole")),
        (_, Some(&(id, country)), _) => Ok((id, country, "default")),
        (_, None, Some(EnvRoute(country))) => Ok(("env", country, "environment")),
        (_, None, None)
            if world.default.is_none()
                && environment.is_none()
                && eligible.len() == world.routes.len() =>
        {
            Err(RouteError::NoRoute)
        }
        (_, None, None) => Err(RouteError::NoEligibleRoute),
    }
}

/// The refusal of `id`, declaring `country`, when the stored policy turns it away.
fn refused(world: &World, id: &str, country: Option<&str>) -> Option<RouteError> {
    let allowed = world.policy.filter(|&allowed| country != Some(allowed))?;
    Some(RouteError::ResidencyNotAllowed {
        route: id.to_owned(),
        residency: country.map(str::to_owned),
        allowed: vec![allowed.to_owned()],
    })
}

/// The reference choice (ADR 0117): a name that wins is refused by the stored policy;
/// when no route survives an unnamed choice, the refusal names the default, or with no
/// default the environment route, that the policy turned away.
fn reference(world: &World, named: Option<&str>) -> Choice {
    match winner(world, named) {
        Ok((id, country, method)) => match refused(world, id, country) {
            Some(refusal) => Err(refusal),
            None => Ok((id.to_owned(), method.to_owned())),
        },
        Err(RouteError::NoEligibleRoute) => {
            let first = match world.default {
                Some(default) => world.routes.iter().find(|&&(id, _)| id == default).copied(),
                None => world.environment.map(|EnvRoute(country)| ("env", country)),
            };
            match first.and_then(|(id, country)| refused(world, id, country)) {
                Some(refusal) => Err(refusal),
                None => Err(RouteError::NoEligibleRoute),
            }
        }
        Err(refusal) => Err(refusal),
    }
}

/// How a choice ended, as one word: its method, or its refusal.
fn ending(choice: &Choice) -> &str {
    match *choice {
        Ok((_, ref method)) => method,
        Err(RouteError::NoRoute) => "no route",
        Err(RouteError::NoEligibleRoute) => "no eligible route",
        Err(RouteError::NoSuchId { .. }) => "no such id",
        Err(RouteError::ResidencyNotAllowed { .. }) => "residency",
        Err(_) => "another refusal",
    }
}

/// Every drawn table, rule, policy, environment and name gets the reference's choice
/// or its exact refusal, on a build with no ranker.
#[test]
fn sim_select_for_matches_the_reference_for_every_seed() -> TestResult {
    let mut seen = BTreeSet::new();
    for seed in 0..192 {
        let mut rng = Seeded::from_seed(seed);
        let world = world(&mut rng)?;
        let (directory, ledger, tenant) = store("select-reference")?;
        for &(id, country) in &world.routes {
            let stored = route(&tenant, id, country)?;
            ledger.put_route(&tenant, &stored, world.default == Some(id))?;
        }
        if let Some(code) = world.policy {
            ledger.set_residency(&tenant, &[code.to_owned()])?;
        }
        let mut settings = Environment::new();
        if let Some(code) = world.rule {
            settings.insert("LARRY_RESIDENCY", code.to_owned());
        }
        if let Some(EnvRoute(country)) = world.environment {
            environment_route(&mut settings);
            if let Some(code) = country {
                settings.insert("LARRY_MODEL_RESIDENCY", code.to_owned());
            }
        }
        let named = draw(&mut rng, &["alpha", "beta", "gamma", "env", "ghost"])?;
        let got = choice(ask(&ledger, &directory, named, &settings))
            .map_err(|cause| format!("seed {seed}: {cause}"))?;
        let want = reference(&world, named);
        assert_eq!(got, want, "seed {seed} named {named:?}");
        seen.insert(ending(&want).to_owned());
    }
    // The seeds reach every way a choice ends, so no arm of the reference is untried.
    assert_eq!(
        seen.into_iter().collect::<Vec<String>>(),
        [
            "default",
            "environment",
            "named",
            "no eligible route",
            "no route",
            "no such id",
            "residency",
            "sole",
        ]
    );
    Ok(())
}
