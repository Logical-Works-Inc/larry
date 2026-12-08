//! Simulations of the store of added MCP servers (larry#685, larry#726). Source: CWE-427 (an
//! uncontrolled search path) and CWE-770 (no bound on an allocation).
//! Requirement: the store holds its bounds when adds race, one tenant never reaches another's
//! rows, what could run a file nobody named is refused unwritten, and a row that cannot be
//! read is named.

use std::collections::BTreeMap;
use std::path::Path;

use lgwks_macros::Error;

use super::{MAX_SERVERS, ServerError, open, run};
use crate::executor::sim_tree::scratch;
use crate::executor::{ExecError, command_limits};

/// Why a simulation could not be driven to its assertions.
#[derive(Debug, Error)]
enum SimError {
    /// The scratch directory could not be made.
    #[error("scratch: {0}")]
    Scratch(#[from] crate::sim_error::SimError),
    /// A command was refused.
    #[error("servers: {0}")]
    Server(#[from] ServerError),
    /// The store refused.
    #[error("executor: {0}")]
    Exec(#[from] ExecError),
}

/// The variables a state directory at `state` is read with, plus `extra`.
fn read_over(
    state: &Path,
    extra: &[(&str, &str)],
) -> impl Fn(&str) -> Option<String> + Clone + Send + Sync + 'static {
    let mut table: BTreeMap<String, String> = extra
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    table.insert(String::from("LARRY_STATE_DIR"), state.display().to_string());
    table.insert(String::from("PATH"), String::from("/usr/bin:/bin"));
    move |name: &str| table.get(name).cloned()
}

/// Runs `larry mcp <words>` over `read` and returns what it printed.
fn mcp(read: &impl Fn(&str) -> Option<String>, words: &[&str]) -> Result<String, ServerError> {
    let mut out = Vec::new();
    run(read, words, &mut out)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The refusal `words` meets, as its text.
fn refusal(read: &impl Fn(&str) -> Option<String>, words: &[&str]) -> String {
    match mcp(read, words) {
        Ok(printed) => format!("accepted: {printed}"),
        Err(cause) => cause.to_string(),
    }
}

/// A store left by the build before this one (sixteen steps: command limits and receipt
/// signer rows, no server table) gains the table on its next open, and each tenant keeps the
/// limits it had. The steps are positional, so a server step put before the sixteenth would
/// never run on such a store.
#[test]
fn sim_a_store_with_command_limits_gains_the_mcp_servers() -> Result<(), SimError> {
    let state = scratch("larry-mcp-migrate")?;
    let tenants = [
        (read_over(&state, &[]), "processes=7"),
        (read_over(&state, &[("LARRY_TENANT", "other")]), "tasks=9"),
    ];
    let mut kept = Vec::new();
    for tenant in &tenants {
        kept.push(command_limits(&tenant.0, &[tenant.1])?);
    }
    let before = lgwks_deps::sqlite::open(&state.join("executor.db")).map_err(ExecError::Ledger)?;
    before
        .execute_batch(
            // The later steps 18 (larry#781) and 24 (larry#502) go too, so every step past 16
            // runs again.
            "DROP TABLE mcp_servers; DROP INDEX reports_tenant; DROP TABLE report_usage; \
             DROP TRIGGER report_added; DROP TRIGGER report_filled; DROP TRIGGER report_removed; \
             DROP TRIGGER evidence_added; DROP TRIGGER evidence_removed; \
             DROP INDEX run_evidence_tenant; DROP TABLE run_evidence; DROP TABLE evidence_usage; \
             ALTER TABLE reports DROP COLUMN tenant; ALTER TABLE reports DROP COLUMN bytes; \
             ALTER TABLE reports DROP COLUMN kept_at; ALTER TABLE reports DROP COLUMN held; \
             ALTER TABLE live_groups DROP COLUMN tenant; \
             ALTER TABLE tenant_command_limits DROP COLUMN report_rows; \
             ALTER TABLE tenant_command_limits DROP COLUMN report_mib; \
             ALTER TABLE tenant_command_limits DROP COLUMN report_days; \
             ALTER TABLE tenant_command_limits DROP COLUMN evidence_rows; \
             ALTER TABLE tenant_command_limits DROP COLUMN evidence_mib; \
             ALTER TABLE tenant_command_limits DROP COLUMN evidence_days; \
             PRAGMA user_version = 16;",
        )
        .map_err(ExecError::Sql)?;
    drop(before);

    for ((read, word), limits) in tenants.into_iter().zip(&kept) {
        mcp(&read, &["add", "mine", "/bin/true"])?;
        assert_eq!(mcp(&read, &["list"])?, "mine\t/bin/true\n", "{word}");
        assert_eq!(&command_limits(read, &[])?, limits, "{word} is kept");
    }
    assert_ne!(kept.first(), kept.last(), "each tenant set its own row");
    Ok(())
}

/// Adds racing from many threads never pass the bound; each tenant holds its own servers;
/// what could run a file nobody named, or hold unbounded bytes, is refused unwritten.
#[test]
fn sim_the_store_holds_its_bounds_for_two_tenants() -> Result<(), SimError> {
    let state = scratch("larry-mcp-store")?;
    let read = read_over(&state, &[]);
    open(&read)?;
    let outcomes: Vec<String> = std::thread::scope(|scope| {
        // Every add is started before the first is joined.
        let mut adds = Vec::new();
        for number in 0..40 {
            let read = read.clone();
            adds.push(
                scope.spawn(move || refusal(&read, &["add", &format!("s{number}"), "server"])),
            );
        }
        adds.into_iter()
            .map(|add| match add.join() {
                Ok(line) => line,
                Err(payload) => crate::panic_text(payload.as_ref()),
            })
            .collect()
    });
    let written = outcomes
        .iter()
        .filter(|line| line.starts_with("accepted: added"))
        .count();
    let full = outcomes
        .iter()
        .filter(|line| line.contains("16 servers are added"))
        .count();
    assert_eq!((written, full), (16, 24), "{outcomes:?}");
    assert_eq!(mcp(&read, &["list"])?.lines().count(), 16, "sixteen rows");
    assert_eq!(MAX_SERVERS, 16, "the message names the bound");

    let other = read_over(&state, &[("LARRY_TENANT", "other")]);
    assert!(
        mcp(&other, &["list"])?.contains("no MCP servers"),
        "its own"
    );
    mcp(&other, &["add", "mine", "/bin/true"])?;
    assert!(
        refusal(&other, &["add", "mine", "/bin/false"]).contains("already added"),
        "a name is one row"
    );
    assert!(
        refusal(&read, &["remove", "mine"]).contains("no server named"),
        "another tenant's row is not reached"
    );
    let long = "a".repeat(8 * 1024);
    for (words, why) in [
        (&["add", "x", "./server"][..], "full path"),
        (&["add", "x", "a/b"][..], "full path"),
        (&["add", "x", "-c"][..], "full path"),
        (&["add", "x", ""][..], "full path"),
        (&["add", "X", "server"][..], "server name"),
        (&["add", "x", "server", &long][..], "over 8 KiB"),
        (&["add", "x"][..], "mcp takes"),
        (&["list", "extra"][..], "mcp takes"),
    ] {
        let said = refusal(&other, words);
        assert!(said.contains(why), "{words:?}: {said}");
        assert_eq!(said.lines().count(), 1, "one line: {said}");
    }
    assert_eq!(mcp(&other, &["list"])?, "mine\t/bin/true\n", "unwritten");

    let (ledger, tenant) = open(&other)?;
    ledger.add_mcp_server(&tenant, "damaged", "not json", MAX_SERVERS)?;
    assert!(
        refusal(&other, &["list"]).contains("stored command of damaged cannot be read"),
        "a damaged row is named"
    );
    mcp(&other, &["remove", "damaged"])?;
    assert_eq!(mcp(&other, &["list"])?, "mine\t/bin/true\n", "removed");
    Ok(())
}
