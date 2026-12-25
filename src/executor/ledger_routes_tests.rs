//! The store round trip, the tenant wall, the bound and the damage refusal of the route
//! table (larry#201, larry#204, larry#518, larry#671), through `Ledger` only.

use std::path::Path;

use super::{Draft, Kind, Ledger, Route, RouteError};
use crate::executor::ExecError;

/// A route over `id` with `model`.
fn route(id: &str, model: &str) -> Result<Route, RouteError> {
    Route::new(&Draft {
        id,
        kind: Kind::OpenAiChat,
        base_url: "https://gateway.test:9/v1",
        model,
        key_env: "LARRY_KEY_TEST",
        temperature: Some(0.5),
        request_bytes: None,
        residency: Some("CA"),
        prompt: None,
        describe: "a test route",
    })
}

/// A fresh ledger in its own directory, and the directory: empty when it is made and removed
/// when its guard drops, so a reused process id never lands a test in a stale tree (larry#267).
fn open() -> Result<(crate::executor::sim_tree::Scratch, Ledger), Box<dyn std::error::Error>> {
    let directory = crate::executor::sim_tree::scratch("larry-routes")?;
    let ledger = Ledger::open(&directory)?;
    Ok((directory, ledger))
}

/// Routes put, read back, defaulted, replaced and removed round trip; two
/// tenants on one id never see each other's row; a row edited into damage is refused.
#[test]
fn route_store_round_trips_through_the_ledger() -> Result<(), Box<dyn std::error::Error>> {
    let (directory, ledger) = open()?;
    ledger.put_route("tenant-a", &route("alpha", "model-a1")?, true)?;
    ledger.put_route("tenant-a", &route("beta", "model-a2")?, false)?;
    ledger.put_route("tenant-b", &route("alpha", "model-b1")?, false)?;
    let table = ledger.routes("tenant-a")?;
    let ids: Vec<&str> = table.routes().iter().map(Route::id).collect();
    assert_eq!(ids, ["alpha", "beta"], "ordered by id, only this tenant's");
    assert_eq!(table.default_id(), Some("alpha"), "the first default");
    assert_eq!(
        ledger.routes("tenant-b")?.default_id(),
        None,
        "another tenant's default is its own"
    );

    ledger.set_default_route("tenant-a", "beta")?;
    assert_eq!(
        ledger.routes("tenant-a")?.default_id(),
        Some("beta"),
        "the default moved"
    );
    ledger.put_route("tenant-a", &route("alpha", "model-a3")?, false)?;
    let replaced = ledger.routes("tenant-a")?;
    assert_eq!(
        replaced.default_id(),
        Some("beta"),
        "a replacement without --default keeps the default where it was"
    );
    assert_eq!(
        replaced.lookup(Some("alpha")).map(Route::model),
        Some("model-a3"),
        "the replacement changed the fields"
    );
    assert_eq!(
        ledger
            .routes("tenant-b")?
            .lookup(Some("alpha"))
            .map(Route::model),
        Some("model-b1"),
        "tenant b's alpha is untouched by tenant a's"
    );

    assert!(
        matches!(
            ledger.set_default_route("tenant-a", "nope"),
            Err(ExecError::Route(RouteError::NoSuchId { .. }))
        ),
        "an unknown default is refused"
    );
    assert_eq!(
        ledger.routes("tenant-a")?.default_id(),
        Some("beta"),
        "a refused default changes nothing"
    );
    ledger.remove_route("tenant-a", "beta")?;
    assert_eq!(
        ledger.routes("tenant-a")?.default_id(),
        None,
        "a removed default leaves none"
    );
    assert!(
        matches!(
            ledger.remove_route("tenant-a", "beta"),
            Err(ExecError::Route(RouteError::NoSuchId { .. }))
        ),
        "removing twice is refused"
    );

    ledger.conn.execute(
        "UPDATE routes SET key_env = 'GH_TOKEN' WHERE tenant = 'tenant-b'",
        [],
    )?;
    assert!(
        matches!(
            ledger.routes("tenant-b"),
            Err(ExecError::Route(RouteError::Damaged { cause: Some(ref inner), .. }))
                if **inner == RouteError::KeyEnvOutsideNamespace
        ),
        "a row naming a variable outside LARRY_KEY_ is damaged, not read"
    );
    ledger.conn.execute(
        "UPDATE routes SET key_env = 'LARRY_KEY_TEST', kind = 'bogus' WHERE tenant = 'tenant-b'",
        [],
    )?;
    assert!(
        matches!(
            ledger.routes("tenant-b"),
            Err(ExecError::Route(RouteError::Damaged { .. }))
        ),
        "a damaged row is refused, never skipped"
    );
    assert!(
        ledger.routes("tenant-a").is_ok(),
        "tenant a still reads: the damage is tenant b's"
    );
    // A cleanup that fails is a test failure, never a dropped error.
    drop(ledger);
    std::fs::remove_dir_all(&directory)?;
    Ok(())
}

/// Gives `tenant` exactly `rows` routes under `r00000` upward, written straight into
/// the store past the one the ledger puts, as an edit or a damaged file leaves them.
fn fill(ledger: &Ledger, tenant: &str, rows: u32) -> Result<(), Box<dyn std::error::Error>> {
    if rows == 0 {
        return Ok(());
    }
    ledger.put_route(tenant, &route("r00000", "model-a")?, false)?;
    ledger.conn.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?2) \
         INSERT INTO routes (tenant, id, kind, base_url, key_env, model, temperature, \
         request_bytes, residency, describe, is_default, price_version, price_input, \
         price_output) SELECT tenant, printf('r%05d', i), kind, base_url, key_env, model, \
         temperature, request_bytes, residency, describe, 0, price_version, price_input, \
         price_output FROM routes, n WHERE tenant = ?1 AND id = 'r00000' AND i < ?2",
        lgwks_deps::storefront::rusqlite::params![tenant, rows],
    )?;
    Ok(())
}

/// Tables of 0, 255, 256, 257 and 10,000 rows, the default drawn anywhere among them:
/// up to the bound every row and the default are read; past it the read is refused with
/// the count, the bound and the first id past it, even with a row damaged, and another
/// tenant reads its own table. Bug caught: rows past 256 cut with no word, the default
/// among them (larry#518).
#[test]
fn sim_a_store_past_the_bound_is_refused_and_never_cut() -> Result<(), Box<dyn std::error::Error>> {
    for seed in 0..4_u64 {
        let mut draws = lgwks_std::seeded::Seeded::from_seed(seed);
        for rows in [0_u32, 255, 256, 257, 10_000] {
            let (_directory, ledger) = open()?;
            fill(&ledger, "tenant-a", rows)?;
            fill(&ledger, "tenant-b", 3)?;
            let mut chosen = None;
            if rows > 0 {
                let id = format!("r{:05}", draws.below(u64::from(rows))?);
                // The default is set as the edit that overfills a store would leave it.
                ledger.conn.execute(
                    "UPDATE routes SET is_default = (id = ?1) WHERE tenant = 'tenant-a'",
                    [&id],
                )?;
                if rows > 256 {
                    ledger.conn.execute(
                        "UPDATE routes SET kind = 'bogus' WHERE tenant = 'tenant-a' AND id = ?1",
                        [&id],
                    )?;
                }
                chosen = Some(id);
            }
            match ledger.routes("tenant-a") {
                Ok(table) => {
                    assert!(rows <= 256, "seed {seed}: {rows} rows were read");
                    assert_eq!(table.routes().len(), usize::try_from(rows)?, "seed {seed}");
                    assert_eq!(table.default_id(), chosen.as_deref(), "seed {seed}");
                }
                Err(ExecError::Route(RouteError::Overfull { stored, limit, id })) => {
                    assert_eq!(
                        (stored, limit, id.as_str()),
                        (u64::from(rows), 256, "r00256"),
                        "seed {seed}"
                    );
                    assert!(rows > 256, "seed {seed}: {rows} rows are within the bound");
                }
                Err(other) => return Err(other.into()),
            }
            assert_eq!(ledger.routes("tenant-b")?.routes().len(), 3, "seed {seed}");
        }
    }
    Ok(())
}

/// Every byte of the store: the database and its write-ahead log, when there is one.
fn bytes(directory: &Path) -> Result<Vec<u8>, std::io::Error> {
    let mut bytes = std::fs::read(directory.join("executor.db"))?;
    match std::fs::read(directory.join("executor.db-wal")) {
        Ok(log) => bytes.extend(log),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(bytes)
}

/// Past the bound, 257 rows and more drawn from the seed, every price, add and default is
/// refused with the count and leaves the store byte for byte as it was; a remove of an id
/// the tenant does not hold changes nothing either; another tenant at exactly the bound
/// still writes. Bug caught: `route price` writing the rate and then reporting the refusal
/// (larry#671).
#[test]
fn sim_a_store_past_the_bound_refuses_every_write_and_keeps_its_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    for seed in 0..16_u64 {
        let mut draws = lgwks_std::seeded::Seeded::from_seed(seed);
        let rows = match seed {
            0 => 257,
            _ => 257 + u32::try_from(draws.below(300)?)?,
        };
        let (directory, ledger) = open()?;
        fill(&ledger, "tenant-a", rows)?;
        fill(&ledger, "tenant-b", 256)?;
        let held = format!("r{:05}", draws.below(u64::from(rows))?);
        let before = bytes(&directory)?;
        let writes = [
            ledger.set_route_price("tenant-a", &held, 7, 9).map(drop),
            ledger.set_route_price("tenant-a", "absent", 7, 9).map(drop),
            ledger.put_route("tenant-a", &route(&held, "model-b")?, true),
            ledger.put_route("tenant-a", &route("fresh", "model-b")?, false),
            ledger.set_default_route("tenant-a", &held),
        ];
        for (number, write) in writes.into_iter().enumerate() {
            assert!(
                matches!(
                    write,
                    Err(ExecError::Route(RouteError::Overfull { stored, limit: 256, .. }))
                        if stored == u64::from(rows)
                ),
                "seed {seed}, write {number}: {write:?}"
            );
        }
        assert!(
            matches!(
                ledger.remove_route("tenant-a", "absent"),
                Err(ExecError::Route(RouteError::NoSuchId { .. }))
            ),
            "seed {seed}"
        );
        assert!(
            bytes(&directory)? == before,
            "seed {seed}: a refused command changed the store"
        );
        ledger.set_route_price("tenant-b", "r00000", 7, 9)?;
        ledger.set_default_route("tenant-b", "r00255")?;
        ledger.put_route("tenant-b", &route("r00001", "model-b")?, false)?;
        assert_eq!(
            ledger.routes("tenant-b")?.default_id(),
            Some("r00255"),
            "seed {seed}: a tenant at the bound still writes"
        );
    }
    Ok(())
}

/// A price over a table the read would refuse, here a damaged row beside the priced one, is
/// not kept; and a remove the store cannot finish removes neither the row nor its prompt.
/// Bug caught: a command that wrote first and was refused after (larry#671).
#[test]
fn a_refused_price_or_remove_leaves_the_store_as_it_was() -> Result<(), Box<dyn std::error::Error>>
{
    let (directory, ledger) = open()?;
    ledger.put_route("tenant-a", &route("alpha", "model-a")?, true)?;
    ledger.put_route("tenant-a", &route("beta", "model-a")?, false)?;
    ledger.conn.execute(
        "UPDATE routes SET kind = 'bogus' WHERE tenant = 'tenant-a' AND id = 'beta'",
        [],
    )?;
    let before = bytes(&directory)?;
    let priced = ledger.set_route_price("tenant-a", "alpha", 7, 9).map(drop);
    assert!(
        matches!(priced, Err(ExecError::Route(RouteError::Damaged { ref id, .. })) if id == "beta"),
        "{priced:?}"
    );
    assert!(bytes(&directory)? == before, "the refused price was kept");

    ledger.conn.execute("DROP TABLE route_prompts", [])?;
    let removed = ledger.remove_route("tenant-a", "alpha");
    assert!(
        matches!(removed, Err(ExecError::Sql(_))),
        "a remove with no prompt table is refused: {removed:?}"
    );
    let held: u32 = ledger.conn.query_row(
        "SELECT COUNT(*) FROM routes WHERE tenant = 'tenant-a'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(held, 2, "the refused remove took no row");
    Ok(())
}

/// Prices round trip beside the route: a new row carries revision 1 with no
/// rates, `set_route_price` bumps the revision and sets the rates, re-adding
/// the route keeps its priced table, and a row edited past the bound or
/// negative is damaged with the rate named (larry#204, part of #533).
#[test]
fn route_prices_round_trip_bump_and_refuse_damage() -> Result<(), Box<dyn std::error::Error>> {
    let (directory, ledger) = open()?;
    ledger.put_route("tenant-a", &route("alpha", "model-a1")?, true)?;
    let stored = ledger.routes("tenant-a")?;
    let first = stored.lookup(Some("alpha")).ok_or("stored route")?;
    assert_eq!(first.price_version(), 1, "a new row carries revision 1");
    assert_eq!(first.price_input(), 0, "no input rate until priced");
    assert_eq!(first.price_output(), 0, "no output rate until priced");
    ledger.set_route_price("tenant-a", "alpha", 300_000, 1_200_000)?;
    let priced = ledger.routes("tenant-a")?;
    let second = priced.lookup(Some("alpha")).ok_or("priced route")?;
    assert_eq!(second.price_version(), 2, "the set bumps the revision");
    assert_eq!(second.price_input(), 300_000, "thirty cents a million in");
    assert_eq!(second.price_output(), 1_200_000, "a dollar twenty out");
    ledger.set_route_price("tenant-a", "alpha", 300_000, 1_200_000)?;
    let bumped = ledger.routes("tenant-a")?;
    let third = bumped.lookup(Some("alpha")).ok_or("repriced route")?;
    assert_eq!(third.price_version(), 3, "every set bumps the revision");
    assert!(
        matches!(
            ledger.set_route_price("tenant-a", "nope", 1, 1),
            Err(ExecError::Route(RouteError::NoSuchId { .. }))
        ),
        "an unknown id is refused"
    );
    ledger.put_route("tenant-a", &route("alpha", "model-a2")?, false)?;
    let kept = ledger.routes("tenant-a")?;
    let fourth = kept.lookup(Some("alpha")).ok_or("re-added route")?;
    assert_eq!(fourth.price_version(), 3, "re-adding keeps the table");
    assert_eq!(
        fourth.model(),
        "model-a2",
        "re-adding still replaces the fields it names"
    );
    ledger.conn.execute(
        "UPDATE routes SET price_input = -1 WHERE tenant = 'tenant-a'",
        [],
    )?;
    assert!(
        matches!(
            ledger.routes("tenant-a"),
            Err(ExecError::Route(RouteError::Damaged { cause: Some(ref inner), .. }))
                if **inner == RouteError::BadPrice { field: "input" }
        ),
        "a negative rate is damaged, not read"
    );
    ledger.conn.execute(
        "UPDATE routes SET price_input = 0, price_output = 10000000001 WHERE tenant = 'tenant-a'",
        [],
    )?;
    assert!(
        matches!(
            ledger.routes("tenant-a"),
            Err(ExecError::Route(RouteError::Damaged { cause: Some(ref inner), .. }))
                if **inner == RouteError::BadPrice { field: "output" }
        ),
        "a rate past the bound is damaged, not read"
    );
    drop(ledger);
    std::fs::remove_dir_all(&directory)?;
    Ok(())
}
