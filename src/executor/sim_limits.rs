//! Seeded simulations of the limits a command runs under (larry#499): a tenant's row reaches
//! the command's own `ulimit`, a command past one ends named, a refused word changes nothing
//! and a damaged row runs nothing. Sources: POSIX `ulimit`, setrlimit(2) for the signals a
//! passed limit sends (SIGXCPU, SIGXFSZ).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use lgwks_deps::storefront::rusqlite;
use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::{CommandLimits, LimitError, Which, holds_space_and_time, record};
use crate::executor::command::{CommandResult, Place};
use crate::executor::run::{RunHooks, run_command};
use crate::executor::sim_tree::{path_env, scratch};
use crate::executor::{ExecError, Ledger, command_limits};
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), SimError>;

/// Seeds each process sweep runs; each seed starts one process.
const SEEDS: u64 = 48;

/// Seeds each pure sweep runs.
const PURE_SEEDS: u64 = 2_000;

/// Seeds the row sweep runs; each opens the store twice.
const ROW_SEEDS: u64 = 200;

/// Reads the six rlimits back with the gate's own shell, builtins only, so nothing forks
/// under the processes limit.
const READ_BACK: &str = "ulimit -S -t; ulimit -H -t; ulimit -f; ulimit -n; ulimit -v; ulimit -p";

/// A value inside `least..=most`.
fn within(rng: &mut Seeded, least: u64, most: u64) -> Result<u64, SimError> {
    let span = usize::try_from(most.saturating_sub(least).saturating_add(1))?;
    Ok(least.saturating_add(u64::try_from(rng.index(span)?)?))
}

/// One limit drawn from `rng`.
fn any(rng: &mut Seeded) -> Result<Which, SimError> {
    Ok(*Which::ALL
        .get(rng.index(Which::ALL.len())?)
        .ok_or(SimError::Missing("a limit"))?)
}

/// A limit the row refused where the simulation needs it granted.
fn granted(row: Result<CommandLimits, LimitError>) -> Result<CommandLimits, SimError> {
    Ok(row.map_err(ExecError::Limit)?)
}

/// A row whose values every supported host can grant and a shell can start under.
fn grantable(rng: &mut Seeded) -> Result<CommandLimits, SimError> {
    let drawn = [
        (Which::Cpu, within(rng, 60, 3_000)?),
        (Which::FileSize, within(rng, 1, 512)?),
        (Which::OpenFiles, within(rng, 32, 200)?),
        (Which::AddressSpace, within(rng, 1_024, 4_096)?),
        (Which::Processes, within(rng, 200, 1_000)?),
    ];
    let mut row = CommandLimits::SHIPPED;
    for (which, value) in drawn {
        row = granted(row.with(which, value))?;
    }
    Ok(row)
}

/// Runs `script` through the executor's own run path under `limits`.
fn run(
    script: &str,
    directory: &Path,
    ledger: &Ledger,
    limits: CommandLimits,
) -> Result<CommandResult, SimError> {
    let argv = ["/bin/dash", "-c", script].map(String::from);
    Ok(run_command(
        &argv,
        Place::Open(directory),
        &path_env()?,
        Duration::from_secs(120),
        ledger,
        "limits-sim",
        RunHooks::new(&|| false, None, limits, "limits-tenant"),
    )?)
}

#[test]
fn sim_limits_of_every_row_reach_the_commands_own_ulimit() -> TestResult {
    let directory = scratch("larry-limits-read")?;
    let ledger = Ledger::open(&directory.join("state"))?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let limits = grantable(&mut rng)?;
        let result = run(READ_BACK, &directory, &ledger, limits)?;
        assert!(result.passed(), "seed {seed}: {}", result.stderr());
        let cpu = limits.get(Which::Cpu);
        // Where the kernel holds neither, the gate leaves CPU and address space as they were.
        let held = |value: u64| {
            if holds_space_and_time() {
                value.to_string()
            } else {
                String::from("unlimited")
            }
        };
        let space = held(limits.get(Which::AddressSpace).saturating_mul(1_024));
        let want = [
            held(cpu),
            held(cpu.saturating_add(5)),
            limits
                .get(Which::FileSize)
                .saturating_mul(2_048)
                .to_string(),
            limits.get(Which::OpenFiles).to_string(),
            space,
            limits.get(Which::Processes).to_string(),
        ];
        let got: Vec<&str> = result.stdout().lines().collect();
        assert_eq!(got, want, "seed {seed}");
    }
    Ok(())
}

#[test]
fn sim_a_write_past_the_file_size_limit_is_named_and_never_passes() -> TestResult {
    let directory = scratch("larry-limits-write")?;
    let ledger = Ledger::open(&directory.join("state"))?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let most = within(&mut rng, 1, 3)?;
        let asked = within(&mut rng, 1, 5)?;
        let limits = granted(CommandLimits::SHIPPED.with(Which::FileSize, most))?;
        let script = format!("exec dd if=/dev/zero of=big-{seed} bs=1048576 count={asked}");
        let result = run(&script, &directory, &ledger, limits)?;
        let written = std::fs::metadata(directory.join(format!("big-{seed}")))?.len();
        let bound = most.saturating_mul(1_048_576);
        assert!(written <= bound, "seed {seed}: {written} bytes");
        let over = asked > most;
        assert_eq!(result.passed(), !over, "seed {seed}: {asked} of {most}");
        let named: &[&str] = if over { &["file_size_mib"] } else { &[] };
        assert_eq!(result.exceeded(), named, "seed {seed}");
        let shown = result.into_json();
        assert_eq!(
            shown
                .get("limits")
                .and_then(|limits| limits.get("exceeded")),
            Some(&json!(named)),
            "seed {seed}: the report names what was passed"
        );
    }
    Ok(())
}

// Linux only: Darwin does not enforce the limit (`holds_space_and_time`), so there is none to pass.
#[cfg(target_os = "linux")]
#[test]
fn sim_a_command_past_its_cpu_limit_is_named() -> TestResult {
    let directory = scratch("larry-limits-cpu")?;
    let ledger = Ledger::open(&directory.join("state"))?;
    let limits = granted(CommandLimits::SHIPPED.with(Which::Cpu, 1))?;
    let result = run("while :; do :; done", &directory, &ledger, limits)?;
    assert_eq!(result.exceeded(), ["cpu_seconds"]);
    assert!(!result.passed() && !result.timed_out());
    Ok(())
}

#[test]
fn sim_limit_words_change_one_value_or_are_refused_whole() -> TestResult {
    for seed in 0..PURE_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let which = any(&mut rng)?;
        let (name, least, most) = which.spec();
        let value = within(&mut rng, least, most)?;
        let changed = granted(CommandLimits::SHIPPED.applied(&format!("{name}={value}")))?;
        for other in Which::ALL {
            let want = if other == which {
                value
            } else {
                CommandLimits::SHIPPED.get(other)
            };
            assert_eq!(changed.get(other), want, "seed {seed}: {other:?}");
        }
        for edge in [least, most] {
            let kept = granted(CommandLimits::SHIPPED.applied(&format!("{name}={edge}")))?;
            assert_eq!(kept.get(which), edge, "seed {seed}: the bounds are held");
        }
        let past = most
            .saturating_add(1)
            .saturating_add(within(&mut rng, 0, 1_000)?);
        // Every least is at least one, so one under it is a value of its own.
        for outside in [least.saturating_sub(1), past] {
            let refused = CommandLimits::SHIPPED.applied(&format!("{name}={outside}"));
            assert!(
                matches!(refused, Err(LimitError::OutOfRange { .. })),
                "seed {seed}: {name}={outside}: {refused:?}"
            );
        }
        for word in [
            name.to_owned(),
            format!("{name}x={value}"),
            format!("={value}"),
        ] {
            let refused = CommandLimits::SHIPPED.applied(&word);
            assert!(
                matches!(refused, Err(LimitError::NoSuchLimit { .. })),
                "seed {seed}: {word}: {refused:?}"
            );
        }
        for word in [
            format!("{name}="),
            format!("{name}=-{value}"),
            format!("{name}={value}m"),
        ] {
            let refused = CommandLimits::SHIPPED.applied(&word);
            assert!(
                matches!(refused, Err(LimitError::NotANumber { .. })),
                "seed {seed}: {word}: {refused:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn sim_a_limit_record_names_what_was_set_and_passed() -> TestResult {
    for seed in 0..PURE_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let limits = grantable(&mut rng)?;
        let mut passed = Vec::new();
        for which in Which::ALL {
            if rng.below(4)? == 0 {
                passed.push(which);
            }
        }
        let slice = json!({ "state": "unsupported" });
        let shown = record(limits, &slice, &passed);
        for which in [Which::AddressSpace, Which::Cpu] {
            let want = if holds_space_and_time() {
                json!(limits.get(which))
            } else {
                Value::Null
            };
            assert_eq!(
                shown.get(which.name()),
                Some(&want),
                "seed {seed}: {which:?}"
            );
        }
        for which in [Which::Processes, Which::OpenFiles, Which::FileSize] {
            assert_eq!(
                shown.get(which.name()),
                Some(&json!(limits.get(which))),
                "seed {seed}: {which:?}"
            );
        }
        assert_eq!(shown.get("cgroup"), Some(&slice), "seed {seed}");
        let names: Vec<&str> = passed.iter().map(|which| which.name()).collect();
        assert_eq!(shown.get("exceeded"), Some(&json!(names)), "seed {seed}");
    }
    Ok(())
}

/// The environment `larry limits` reads: the state directory and the tenant.
fn environment<'a>(state: &'a Path, tenant: &'a str) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| match name {
        "LARRY_STATE_DIR" => Some(state.display().to_string()),
        "LARRY_TENANT" => Some(tenant.to_owned()),
        _ => None,
    }
}

#[test]
fn sim_each_tenants_limit_row_holds_only_its_own_whole_writes() -> TestResult {
    let state = scratch("larry-limits-row")?;
    let tenants = ["ada", "bo", "cy"];
    let mut model: BTreeMap<&str, CommandLimits> = BTreeMap::new();
    for seed in 0..ROW_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let tenant = *tenants
            .get(rng.index(tenants.len())?)
            .ok_or(SimError::Missing("a tenant"))?;
        let before = *model.entry(tenant).or_insert(CommandLimits::SHIPPED);
        let which = any(&mut rng)?;
        let (name, least, most) = which.spec();
        let value = within(&mut rng, least, most)?;
        let good = format!("{name}={value}");
        let refused = rng.below(3)? == 0;
        let words: &[&str] = if refused {
            &[good.as_str(), "tasks=0"]
        } else {
            &[good.as_str()]
        };
        let answer = command_limits(environment(&state, tenant), words);
        if refused {
            assert!(
                matches!(answer, Err(ExecError::Limit(LimitError::OutOfRange { .. }))),
                "seed {seed}: {answer:?}"
            );
        } else {
            let changed = granted(before.with(which, value))?;
            model.insert(tenant, changed);
            assert_eq!(answer?, changed.listed(), "seed {seed}");
        }
        let read = command_limits(environment(&state, tenant), &[])?;
        let want = model
            .get(tenant)
            .ok_or(SimError::Missing("the model's row"))?
            .listed();
        assert_eq!(read, want, "seed {seed}: {tenant}");
    }
    Ok(())
}

/// A store that ran the fourteen steps main shipped before the limits step existed gains the
/// limits table on its next open: the step is appended after them, never in their place.
#[test]
fn sim_a_store_at_the_earlier_steps_gains_the_limit_row() -> TestResult {
    let state = scratch("larry-limits-migrate")?;
    command_limits(environment(&state, "ada"), &[])?;
    let database =
        lgwks_deps::sqlite::open(&state.join("executor.db")).map_err(ExecError::Ledger)?;
    // The steps past the fourteenth are undone, so the next open runs each of them again.
    database.execute_batch(
        "DROP TABLE tenant_command_limits; DROP INDEX reports_tenant; DROP TABLE report_usage; \
         DROP TRIGGER report_added; DROP TRIGGER report_filled; DROP TRIGGER report_removed; \
         DROP TRIGGER evidence_added; DROP TRIGGER evidence_removed; \
         DROP INDEX run_evidence_tenant; DROP TABLE run_evidence; DROP TABLE evidence_usage; \
         ALTER TABLE reports DROP COLUMN tenant; ALTER TABLE reports DROP COLUMN bytes; \
         ALTER TABLE reports DROP COLUMN kept_at; ALTER TABLE reports DROP COLUMN held; \
         ALTER TABLE live_groups DROP COLUMN tenant; PRAGMA user_version = 14;",
    )?;
    let read = command_limits(environment(&state, "ada"), &[])?;
    assert_eq!(read, CommandLimits::SHIPPED.listed());
    Ok(())
}

/// The first read of a tenant seeds the shipped row. Another process may store the tenant's
/// own row between that read and its seed, so the seed keeps what is there; only
/// `larry limits` replaces it.
#[test]
fn sim_a_first_reads_seed_never_replaces_a_stored_row() -> TestResult {
    let state = scratch("larry-limits-seed")?;
    for seed in 0..ROW_SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let which = any(&mut rng)?;
        let (name, least, most) = which.spec();
        let value = within(&mut rng, least, most)?;
        let tenant = format!("tenant-{seed}");
        let word = format!("{name}={value}");
        let stored = command_limits(environment(&state, &tenant), &[word.as_str()])?;
        let ledger = Ledger::open(&state)?;
        // A row is keyed by the tenant's id, not by the name the environment gives.
        let (_, key) = ledger.selected_tenant(&state, &environment(&state, &tenant))?;
        // The late seed of a reader that found no row before that write landed.
        ledger.seed_limits(&key)?;
        assert_eq!(ledger.command_limits(&key)?.listed(), stored, "seed {seed}");
    }
    Ok(())
}

#[test]
fn sim_a_damaged_limit_row_is_refused_typed() -> TestResult {
    let state = scratch("larry-limits-damage")?;
    command_limits(environment(&state, "ada"), &[])?;
    let database =
        lgwks_deps::sqlite::open(&state.join("executor.db")).map_err(ExecError::Ledger)?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let which = any(&mut rng)?;
        let (name, least, most) = which.spec();
        let damage = match rng.below(3)? {
            0 => -1_i64,
            1 => i64::try_from(least)?.saturating_sub(1),
            _ => i64::try_from(most)?.saturating_add(1),
        };
        let change = format!("UPDATE tenant_command_limits SET {name} = ?1");
        database.execute(&change, rusqlite::params![damage])?;
        let read = command_limits(environment(&state, "ada"), &[]);
        assert!(
            matches!(read, Err(ExecError::Limit(_))),
            "seed {seed}: {name}={damage}: {read:?}"
        );
        let sound = i64::try_from(CommandLimits::SHIPPED.get(which))?;
        database.execute(&change, rusqlite::params![sound])?;
    }
    Ok(())
}
