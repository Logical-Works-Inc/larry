//! `larry serve`, its tenant keys and its executor roots (larry#88, larry#228, ADR 0054).
//!
//! `larry serve` runs the HTTP edge, `serve key <tenant>` and `serve revoke <tenant>` write the
//! tenant's key digest, and `serve provision <root>` records the operator's policy for the doors.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::process::ExitCode;

use larry_demo::executor::{ExecError, process_env};
use larry_demo::serve::ServeError;

use super::{Failed, Refusal, print_line, ran};

/// `larry serve`: bind `LARRY_SERVE_ADDR` (loopback by default), print one JSON line naming
/// the bound address, the edge's liveness path, the tenant probe and how many tenants hold a
/// key in `LARRY_STATE_DIR`, then serve until SIGTERM or SIGINT and exit 0.
fn serve_once() -> Result<(), Failed<ServeError>> {
    let read = process_env().map_err(Failed::Env)?;
    let settings = larry_demo::serve::Settings::from_env(read).map_err(Failed::Run)?;
    larry_demo::serve::run(settings, |addr, keyed| {
        let path = larry_demo::serve::HEALTH_PATH;
        let line = lgwks_std::json::json!({
            "serving": format!("http://{addr}"),
            "health": format!("http://{addr}{path}"),
            "probe": format!("http://{addr}/t/{{tenant}}{path}"),
            "keyed_tenants": keyed,
        });
        let mut out = io::stdout().lock();
        writeln!(out, "{line}").and_then(|()| out.flush())
    })
    .map_err(Failed::Run)
}

/// `larry serve key <tenant>`: issue (or rotate) the tenant's bearer key and print it once,
/// as JSON; only its digest is kept in `LARRY_STATE_DIR`.
fn serve_key_once(tenant: &str) -> Result<(), Failed<ServeError>> {
    let read = process_env().map_err(Failed::Env)?;
    let key = larry_demo::serve::issue_key(read, tenant).map_err(Failed::Run)?;
    let line = lgwks_std::json::json!({
        "tenant": tenant,
        "key": key,
        "shown": "once: only its digest is stored; issuing again rotates it",
    });
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|cause| Failed::Run(ServeError::Announce(cause)))
}

/// `larry serve revoke <tenant>`: delete the tenant's key digest from `LARRY_STATE_DIR`, so a
/// running serve refuses it from its next SIGHUP and a stopped one at its next start.
fn serve_revoke_once(tenant: &str) -> Result<(), Failed<ServeError>> {
    let read = process_env().map_err(Failed::Env)?;
    larry_demo::serve::revoke_key(read, tenant).map_err(Failed::Run)?;
    let line = lgwks_std::json::json!({
        "tenant": tenant,
        "revoked": true,
        "takes_effect": "a running serve on SIGHUP; a stopped one at its next start",
    });
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|cause| Failed::Run(ServeError::Announce(cause)))
}

/// `larry serve provision <root>`: persist the current operator policy and one
/// repository root in the executor's tenant ledger for remote doors.
fn serve_provision_once(root: &str) -> Result<(), ExecError> {
    let read = process_env()?;
    let policy = read("LARRY_POLICY").ok_or(ExecError::PolicyUnset)?;
    larry_demo::executor::provision_tenant(read, &policy, &[std::path::Path::new(root)])?;
    print_line(&format!("provisioned executor tenant root {root}"))
}

/// What one `serve` command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Verb<'a> {
    /// `larry serve`.
    Listen,
    /// `larry serve key <tenant>`.
    Key(&'a OsStr),
    /// `larry serve revoke <tenant>`.
    Revoke(&'a OsStr),
    /// `larry serve provision <root>`.
    Provision(&'a OsStr),
}

/// The verb `rest` names, `None` for any shape `larry help` does not describe.
fn verb(rest: &[OsString]) -> Option<Verb<'_>> {
    match *rest {
        [] => Some(Verb::Listen),
        [ref sub, ref tenant] if sub == "key" => Some(Verb::Key(tenant)),
        [ref sub, ref tenant] if sub == "revoke" => Some(Verb::Revoke(tenant)),
        [ref sub, ref root] if sub == "provision" => Some(Verb::Provision(root)),
        _ => None,
    }
}

/// `larry serve`, `larry serve key <tenant>`, `larry serve revoke <tenant>` and
/// `larry serve provision <root>`; any other shape is refused before anything binds or writes.
pub(super) fn run_serve(rest: &[OsString]) -> Result<ExitCode, Refusal> {
    match verb(rest).ok_or(Refusal::Unknown)? {
        Verb::Listen => ran("", serve_once()),
        Verb::Key(tenant) => ran("", serve_key_once(&tenant.to_string_lossy())),
        Verb::Revoke(tenant) => ran("", serve_revoke_once(&tenant.to_string_lossy())),
        Verb::Provision(root) => ran("", serve_provision_once(&root.to_string_lossy())),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};

    use super::{Verb, verb};

    /// A command line of `words`.
    fn line(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    /// Each `serve` word names its own verb, and every near miss of one (a letter dropped,
    /// upper case, a letter added) or a wrong arity names none (larry#88, ADR 0054; CWE-20).
    #[test]
    fn every_serve_word_names_its_own_verb() {
        let operand = OsStr::new("t1");
        let words = [
            ("key", Verb::Key(operand)),
            ("revoke", Verb::Revoke(operand)),
            ("provision", Verb::Provision(operand)),
        ];
        assert_eq!(verb(&[]), Some(Verb::Listen));
        for (word, named) in words {
            assert_eq!(verb(&line(&[word, "t1"])), Some(named), "{word}");
            assert_eq!(verb(&line(&[word])), None, "{word} alone");
            assert_eq!(verb(&line(&[word, "t1", "t2"])), None, "{word} and two");
            let mut near: Vec<String> = (0..word.len())
                .map(|dropped| {
                    let kept = word.char_indices().filter(|&(at, _)| at != dropped);
                    kept.map(|(_, letter)| letter).collect()
                })
                .collect();
            near.extend([word.to_uppercase(), format!("{word}s")]);
            for miss in near {
                assert_eq!(verb(&line(&[&miss, "t1"])), None, "{miss:?}");
            }
        }
    }
}
