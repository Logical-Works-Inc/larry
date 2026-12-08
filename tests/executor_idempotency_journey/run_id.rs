//! The run id a keyed task is filed under (larry#497), as an operator reads it from a report:
//! the UUID version it declares, and a retry whose earlier run was filed by a build that set no
//! version bits.

use super::{
    Connection, Error, Output, TempDir, TestResult, Value, denial_lines, fixture, fs,
    keyed_document, report_of, run_counted, spawn_exec_in, text_of,
};

/// The version the run id of `report` declares, or `None` for a text with no RFC variant.
fn declared_version(report: &Value) -> Result<Option<u8>, Box<dyn Error>> {
    Ok(lgwks_std::id::Uuid::parse(text_of(report, "task_id")?)?.version())
}

#[test]
fn a_keyed_run_id_parses_with_its_declared_version() -> TestResult {
    // RFC 9562 sections 4.1, 4.2 and 5.8: a UUID states its version and variant, and a value
    // derived by an application's own rule is version 8. The fresh id of an unkeyed task is
    // version 7. Eight keys, so a hash that lands on the bits by chance passes nothing (larry#497).
    let (state, origin) = fixture()?;
    let marker = TempDir::new()?;
    let count = marker.path().join("runs");
    for key in 0..8 {
        let task = keyed_document(origin.path(), &format!("version-{key}"), &count);
        let report = report_of(&run_counted(state.path(), &task)?)?;
        assert_eq!(
            declared_version(&report)?,
            Some(8),
            "a keyed run id is a version 8 UUID: {}",
            text_of(&report, "task_id")?
        );
    }
    let unkeyed = keyed_document(origin.path(), "", &count);
    let report = report_of(&run_counted(state.path(), &unkeyed)?)?;
    assert_eq!(
        declared_version(&report)?,
        Some(7),
        "an unkeyed run id is version 7"
    );
    Ok(())
}

/// The first sixteen bytes of the BLAKE3 digest of `parts`.
fn first_sixteen(parts: &[&[u8]]) -> Result<[u8; 16], Box<dyn Error>> {
    let mut hasher = lgwks_std::hash::Hasher::new();
    for part in parts {
        hasher.update(part);
    }
    Ok(*hasher
        .finalize()
        .as_bytes()
        .first_chunk::<16>()
        .ok_or("a BLAKE3 digest is 32 bytes")?)
}

/// The id a build before larry#497 filed the keyed run of `tenant` under: the hash with no
/// version or variant bits, computed here as that build computed it.
fn unversioned_id(tenant: &str, digest: &str, key: &str) -> Result<String, Box<dyn Error>> {
    let tenant = first_sixteen(&[b"larry/executor/tenant/v1\0", tenant.as_bytes()])?;
    let bytes = first_sixteen(&[
        b"larry/executor/idempotency/v1\0",
        &tenant,
        digest.as_bytes(),
        key.as_bytes(),
    ])?;
    Ok(lgwks_std::id::Uuid::from(bytes).to_string())
}

#[test]
fn a_retry_across_the_upgrade_is_answered_from_what_the_earlier_build_kept() -> TestResult {
    // The idempotency key outlives the binary: draft-ietf-httpapi-idempotency-key-header-07
    // section 2. A report row, a recovered journal or a journal a fault kept, each filed by an
    // earlier build under the unversioned id, still answers the retry and nothing runs again.
    use std::os::unix::fs::PermissionsExt;

    let (state, origin) = fixture()?;
    let marker = TempDir::new()?;
    let env = [("LARRY_EXEC_OPEN", "1"), ("LARRY_TENANT", "upgrade")];
    // A hash that already carries the version 8 and variant bits names one id under both
    // derivations, 1 key in 64 (the digest holds the temporary origin path, so CI drew one on
    // larry#906). The upgrade is played on the first of eight keys whose derivations differ.
    let mut drawn = None;
    for attempt in 0..8 {
        let count = marker.path().join(format!("runs-{attempt}"));
        let key = format!("upgrade-{attempt}");
        let task = keyed_document(origin.path(), &key, &count);
        let first = spawn_exec_in(Some(state.path()), None, &task, &env)?.wait_with_output()?;
        let first_report = report_of(&first)?;
        let current = text_of(&first_report, "task_id")?.to_owned();
        let former = unversioned_id("upgrade", text_of(&first_report, "task_digest")?, &key)?;
        if former != current {
            drawn = Some((count, task, first, current, former));
            break;
        }
    }
    let (count, task, first, current, former) =
        drawn.ok_or("eight keys each landed on the version bits")?;
    let run = || -> Result<Output, Box<dyn Error>> {
        Ok(spawn_exec_in(Some(state.path()), None, &task, &env)?.wait_with_output()?)
    };

    let store = Connection::open(state.path().join("executor.db"))?;
    let moved = store.execute(
        "UPDATE reports SET task_id = ?1 WHERE task_id = ?2",
        [&former, &current],
    )?;
    assert_eq!(moved, 1, "the run kept one row under its id");
    assert_eq!(
        run()?.stdout,
        first.stdout,
        "the earlier build's row answers the retry"
    );
    assert_eq!(
        fs::read_to_string(&count)?,
        "ran\n",
        "nothing ran for the row"
    );

    store.execute("DELETE FROM reports", [])?;
    let journals = state.path().join("journals");
    let recovered = journals.join(format!("{former}.recovered"));
    fs::write(&recovered, b"")?;
    let answered = report_of(&run()?)?;
    assert_eq!(text_of(&answered, "task_id")?, former);
    assert!(
        denial_lines(&answered)?
            .first()
            .is_some_and(|line| line.contains("recovered")),
        "the earlier build's recovered journal answers the retry"
    );
    assert!(
        !recovered.exists(),
        "the earlier build's evidence file is read into the store once and removed"
    );
    let adopted: i64 = store.query_row(
        "SELECT COUNT(*) FROM run_evidence WHERE task_id = ?1",
        [&former],
        |row| row.get(0),
    )?;
    assert_eq!(
        adopted, 1,
        "the earlier build's evidence is the store's row"
    );
    store.execute("DELETE FROM run_evidence", [])?;

    store.execute("DELETE FROM reports", [])?;
    let kept = journals.join(format!("{former}.journal"));
    fs::write(&kept, b"")?;
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o000))?;
    let faulted = run()?;
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o600))?;
    assert_ne!(
        faulted.status.code(),
        Some(0),
        "a journal a fault keeps is never run over"
    );
    assert_eq!(
        fs::read_to_string(&count)?,
        "ran\n",
        "nothing ran for a journal"
    );
    fs::remove_file(&kept)?;

    // With no evidence left the key is the new request it looks like, under the new id.
    store.execute("DELETE FROM reports", [])?;
    store.execute("DELETE FROM run_evidence", [])?;
    let fresh = report_of(&run()?)?;
    assert_eq!(text_of(&fresh, "task_id")?, current);
    assert_eq!(fs::read_to_string(&count)?, "ran\nran\n");
    Ok(())
}
